//! Standalone notification area (`Shell_TrayWnd` + `TrayNotifyWnd`) host for `kimpor-shell`.
//!
//! Only started in real shell mode when `taskbar=windows11`. Never started in `--preview` mode
//! and cleanly torn down when switching to `taskbar=kimpor`.

use crate::util::{hicon_to_bgra, RgbaIcon};
use std::ffi::c_void;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering::Relaxed};
use std::sync::{mpsc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;
use windows::core::{w, GUID, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Custom notification posted to the shell host window when tray icons change.
pub const WM_TRAY_UPDATED: u32 = WM_APP + 20;

const MAGIC: u32 = 0x3475_3423;

/// System built-in tray GUIDs (volume, network, power, action center) rendered natively by our taskbar.
const BUILTIN_GUIDS: [u128; 4] = [
    0x7820AE73_23E3_4229_82C1_E41CB67D5B9C,
    0x7820AE74_23E3_4229_82C1_E41CB67D5B9C,
    0x7820AE75_23E3_4229_82C1_E41CB67D5B9C,
    0x7820AE76_23E3_4229_82C1_E41CB67D5B9C,
];

#[derive(Clone, Debug)]
pub struct TrayIcon {
    pub key: u32,
    pub window: isize,
    pub id: u32,
    pub guid: u128,
    pub message: u32,
    pub version: u32,
    pub hidden: bool,
    pub tip: String,
    pub icon: Option<RgbaIcon>,
}

impl TrayIcon {
    pub fn visible(&self) -> bool {
        !self.hidden && self.icon.is_some() && !BUILTIN_GUIDS.contains(&self.guid)
    }
}

static ICONS: Mutex<Vec<TrayIcon>> = Mutex::new(Vec::new());
static ICON_RECTS: Mutex<Vec<(u32, RECT)>> = Mutex::new(Vec::new());
static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);
static NOTIFY_TARGET: AtomicIsize = AtomicIsize::new(0);
static ICON_SIZE: AtomicU32 = AtomicU32::new(16);
static WORKER: Mutex<Option<(JoinHandle<()>, u32)>> = Mutex::new(None);
static LAST_CLICK: Mutex<(u32, u32)> = Mutex::new((0, 0));

/// Starts the `Shell_TrayWnd` host thread and waits briefly for window creation to succeed.
/// Returns `true` ONLY when `Shell_TrayWnd` is genuinely created and running.
/// Must NEVER be called in `--preview` mode.
pub fn start(notify_hwnd: HWND, icon_px: u32) -> bool {
    NOTIFY_TARGET.store(notify_hwnd.0 as isize, Relaxed);
    ICON_SIZE.store(icon_px.clamp(16, 48), Relaxed);
    let mut guard = WORKER.lock().unwrap_or_else(|e| e.into_inner());
    if guard.as_ref().is_some_and(|(h, _)| !h.is_finished()) {
        return TRAY_HWND.load(Relaxed) != 0;
    }
    let (tx, rx) = mpsc::channel::<Result<u32, ()>>();
    let spawned = std::thread::Builder::new()
        .name("tray-host".into())
        .stack_size(256 << 10)
        .spawn(move || unsafe {
            let mut m = MSG::default();
            let _ = PeekMessageW(&mut m, None, WM_USER, WM_USER, PM_NOREMOVE);
            run_tray_thread(tx);
        });
    let Ok(handle) = spawned else {
        return false;
    };
    match rx.recv_timeout(Duration::from_millis(2_000)) {
        Ok(Ok(tid)) => {
            *guard = Some((handle, tid));
            true
        }
        _ => {
            let _ = handle.join();
            false
        }
    }
}

pub fn is_running() -> bool {
    TRAY_HWND.load(Relaxed) != 0
}

/// Tears down `Shell_TrayWnd` cleanly so Kimpor's Dock or Explorer can take ownership.
pub fn stop() {
    let mut guard = WORKER.lock().unwrap_or_else(|e| e.into_inner());
    let Some((handle, tid)) = guard.take() else {
        return;
    };
    unsafe {
        let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
    }
    for _ in 0..80 {
        if handle.is_finished() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let _ = handle.join();
    ICONS.lock().unwrap_or_else(|e| e.into_inner()).clear();
    ICON_RECTS.lock().unwrap_or_else(|e| e.into_inner()).clear();
    TRAY_HWND.store(0, Relaxed);
}

pub fn visible_icons() -> Vec<TrayIcon> {
    prune_dead_windows();
    ICONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|i| i.visible())
        .cloned()
        .collect()
}

pub fn update_icon_rects(rects: Vec<(u32, RECT)>) {
    *ICON_RECTS.lock().unwrap_or_else(|e| e.into_inner()) = rects;
}

pub fn broadcast_taskbar_created() {
    unsafe {
        let msg = RegisterWindowMessageW(w!("TaskbarCreated"));
        let _ = SendNotifyMessageW(HWND_BROADCAST, msg, WPARAM(0), LPARAM(0));
    }
}

fn prune_dead_windows() {
    let mut all = ICONS.lock().unwrap_or_else(|e| e.into_inner());
    let before = all.len();
    all.retain(|i| unsafe { IsWindow(Some(HWND(i.window as *mut c_void))).as_bool() });
    if all.len() != before {
        notify_host();
    }
}

fn notify_host() {
    let h = NOTIFY_TARGET.load(Relaxed);
    if h != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(h as *mut c_void)), WM_TRAY_UPDATED, WPARAM(0), LPARAM(0));
        }
    }
}

/// Dispatches a mouse click on tray icon `key` at screen coordinates `(x, y)`.
pub fn click_icon(key: u32, right: bool, x: i32, y: i32) {
    let found = ICONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|i| i.key == key)
        .map(|i| (HWND(i.window as *mut c_void), i.id, i.message, i.version));
    let Some((hwnd, id, message, version)) = found.filter(|f| f.2 != 0) else {
        return;
    };
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let send = |m: u32| {
            let (wp, lp) = if version >= NOTIFYICON_VERSION_4 {
                (
                    (x as u16 as usize) | ((y as u16 as usize) << 16),
                    (m | (id << 16)) as i32 as isize,
                )
            } else {
                (id as usize, m as isize)
            };
            let _ = PostMessageW(Some(hwnd), message, WPARAM(wp), LPARAM(lp));
        };
        if right {
            send(WM_RBUTTONDOWN);
            send(WM_RBUTTONUP);
            if version >= NOTIFYICON_VERSION {
                send(WM_CONTEXTMENU);
            }
            return;
        }
        let now = GetMessageTime() as u32;
        let mut last = LAST_CLICK.lock().unwrap_or_else(|e| e.into_inner());
        let dbl = last.0 == key && now.wrapping_sub(last.1) <= GetDoubleClickTime();
        *last = if dbl { (0, 0) } else { (key, now) };
        send(if dbl { WM_LBUTTONDBLCLK } else { WM_LBUTTONDOWN });
        send(WM_LBUTTONUP);
        if version >= NOTIFYICON_VERSION && !dbl {
            send(NIN_SELECT);
        }
    }
}

unsafe fn run_tray_thread(ready_tx: mpsc::Sender<Result<u32, ()>>) {
    let Ok(hinst) = GetModuleHandleW(None) else {
        let _ = ready_tx.send(Err(()));
        return;
    };
    let tray_cls = WNDCLASSW {
        lpfnWndProc: Some(tray_wnd_proc),
        hInstance: hinst.into(),
        lpszClassName: w!("Shell_TrayWnd"),
        ..Default::default()
    };
    RegisterClassW(&tray_cls);
    let notify_cls = WNDCLASSW {
        lpfnWndProc: Some(def_wnd_proc),
        hInstance: hinst.into(),
        lpszClassName: w!("TrayNotifyWnd"),
        ..Default::default()
    };
    RegisterClassW(&notify_cls);

    let Ok(hwnd) = CreateWindowExW(
        WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE,
        w!("Shell_TrayWnd"),
        PCWSTR::null(),
        WS_POPUP,
        0,
        0,
        0,
        0,
        None,
        None,
        Some(hinst.into()),
        None,
    ) else {
        let _ = ready_tx.send(Err(()));
        return;
    };
    TRAY_HWND.store(hwnd.0 as isize, Relaxed);
    let _ = CreateWindowExW(
        WINDOW_EX_STYLE(0),
        w!("TrayNotifyWnd"),
        PCWSTR::null(),
        WS_CHILD,
        0,
        0,
        0,
        0,
        Some(hwnd),
        None,
        Some(hinst.into()),
        None,
    );
    let _ = ChangeWindowMessageFilterEx(hwnd, WM_COPYDATA, MSGFLT_ALLOW, None);
    let _ = ready_tx.send(Ok(GetCurrentThreadId()));
    broadcast_taskbar_created();

    let mut msg = MSG::default();
    while GetMessageW(&mut msg, None, 0, 0).as_bool() {
        DispatchMessageW(&msg);
    }
    let _ = DestroyWindow(hwnd);
    TRAY_HWND.store(0, Relaxed);
}

unsafe extern "system" fn def_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    DefWindowProcW(hwnd, msg, wp, lp)
}

unsafe extern "system" fn tray_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    match msg {
        WM_COPYDATA if lp.0 != 0 => {
            let cds = &*(lp.0 as *const COPYDATASTRUCT);
            let bytes = if cds.lpData.is_null() {
                &[]
            } else {
                std::slice::from_raw_parts(cds.lpData.cast::<u8>(), cds.cbData as usize)
            };
            match cds.dwData {
                1 => LRESULT(if handle_notify_icon_data(bytes) { 1 } else { 0 }),
                3 => LRESULT(handle_icon_rect_query(bytes).unwrap_or(0)),
                _ => LRESULT(0),
            }
        }
        WM_CLOSE => LRESULT(0),
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn u32(&self, off: usize) -> u32 {
        self.0
            .get(off..off + 4)
            .map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()))
    }

    fn utf16(&self, off: usize, max_chars: usize) -> String {
        let Some(slice) = self.0.get(off..) else {
            return String::new();
        };
        let words: Vec<u16> = slice
            .chunks_exact(2)
            .take(max_chars)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&c| c != 0)
            .collect();
        String::from_utf16_lossy(&words)
    }

    fn guid(&self, off: usize) -> u128 {
        let Some(b) = self.0.get(off..off + 16) else {
            return 0;
        };
        GUID::from_values(
            self.u32(off),
            u16::from_le_bytes([b[4], b[5]]),
            u16::from_le_bytes([b[6], b[7]]),
            b[8..16].try_into().unwrap(),
        )
        .to_u128()
    }
}

fn handle_notify_icon_data(data: &[u8]) -> bool {
    let r = Reader(data);
    if r.u32(0) != MAGIC || data.len() < 32 {
        return false;
    }
    let cmd = NOTIFY_ICON_MESSAGE(r.u32(4));
    let hwnd = r.u32(12) as i32 as isize;
    let id = r.u32(16);
    let flags = NOTIFY_ICON_DATA_FLAGS(r.u32(20));
    let guid = if flags.contains(NIF_GUID) { r.guid(944) } else { 0 };
    let icon_bmp = (matches!(cmd, NIM_ADD | NIM_MODIFY)
        && flags.contains(NIF_ICON)
        && !BUILTIN_GUIDS.contains(&guid))
    .then(|| {
        let hicon = HICON(r.u32(28) as i32 as isize as *mut c_void);
        hicon_to_bgra(hicon, ICON_SIZE.load(Relaxed) as i32)
    })
    .flatten();

    let mut all = ICONS.lock().unwrap_or_else(|e| e.into_inner());
    let pos = all.iter().position(|i| {
        if guid != 0 {
            i.guid == guid
        } else {
            i.window == hwnd && i.id == id
        }
    });

    let changed = match cmd {
        NIM_DELETE => {
            if let Some(i) = pos {
                all.remove(i);
                true
            } else {
                false
            }
        }
        NIM_SETVERSION => {
            if let Some(i) = pos {
                all[i].version = r.u32(808);
            }
            return pos.is_some();
        }
        NIM_ADD | NIM_MODIFY => {
            let idx = pos.unwrap_or_else(|| {
                static NEXT_KEY: AtomicU32 = AtomicU32::new(1);
                all.push(TrayIcon {
                    key: NEXT_KEY.fetch_add(1, Relaxed),
                    window: hwnd,
                    id,
                    guid,
                    message: 0,
                    version: 0,
                    hidden: false,
                    tip: String::new(),
                    icon: None,
                });
                all.len() - 1
            });
            let item = &mut all[idx];
            item.window = hwnd;
            item.id = id;
            if flags.contains(NIF_MESSAGE) {
                item.message = r.u32(24);
            }
            if flags.contains(NIF_STATE) && (r.u32(292) & NIS_HIDDEN.0) != 0 {
                item.hidden = (r.u32(288) & NIS_HIDDEN.0) != 0;
            }
            if flags.contains(NIF_TIP) {
                item.tip = r.utf16(32, 128);
            }
            if let Some(bmp) = icon_bmp {
                item.icon = Some(bmp);
            }
            true
        }
        _ => return false,
    };
    drop(all);
    if changed {
        notify_host();
    }
    true
}

fn handle_icon_rect_query(data: &[u8]) -> Option<isize> {
    let r = Reader(data);
    if r.u32(0) != MAGIC {
        return None;
    }
    let hwnd = r.u32(16) as i32 as isize;
    let id = r.u32(20);
    let guid = r.guid(24);
    let key = ICONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|i| {
            if guid != 0 {
                i.guid == guid
            } else {
                i.window == hwnd && i.id == id
            }
        })
        .map(|i| i.key)?;
    let rect = ICON_RECTS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(k, _)| *k == key)?
        .1;
    let pack = |a: i32, b: i32| ((a as u16 as u32) | ((b as u16 as u32) << 16)) as i32 as isize;
    match r.u32(4) {
        1 => Some(pack(rect.left, rect.top)),
        2 => Some(pack(rect.right - rect.left, rect.bottom - rect.top)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_packet(cmd: NOTIFY_ICON_MESSAGE, hwnd: u32, id: u32, flags: NOTIFY_ICON_DATA_FLAGS) -> Vec<u8> {
        let mut buf = vec![0u8; 964];
        for (off, v) in [
            (0, MAGIC),
            (4, cmd.0),
            (8, 956),
            (12, hwnd),
            (16, id),
            (20, flags.0),
            (24, 0x8001),
        ] {
            buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
        }
        buf
    }

    #[test]
    fn tray_protocol_add_modify_version_delete() {
        assert!(handle_notify_icon_data(&make_packet(NIM_ADD, 9001, 7, NIF_MESSAGE)));
        let mut tip_pkt = make_packet(NIM_MODIFY, 9001, 7, NIF_TIP);
        tip_pkt[32..38].copy_from_slice(&[b'O', 0, b'K', 0, 0, 0]);
        assert!(handle_notify_icon_data(&tip_pkt));
        let mut ver_pkt = make_packet(NIM_SETVERSION, 9001, 7, NIF_MESSAGE);
        ver_pkt[808] = 4;
        assert!(handle_notify_icon_data(&ver_pkt));

        {
            let all = ICONS.lock().unwrap();
            let found = all.iter().find(|i| i.window == 9001 && i.id == 7).unwrap();
            assert_eq!(found.tip, "OK");
            assert_eq!(found.version, 4);
        }

        assert!(handle_notify_icon_data(&make_packet(NIM_DELETE, 9001, 7, NIF_MESSAGE)));
        assert!(!ICONS.lock().unwrap().iter().any(|i| i.window == 9001 && i.id == 7));
    }
}
