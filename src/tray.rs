//! Notification area icons, without Explorer's notification area.
//!
//! Apps hand their icons to whatever window is called `Shell_TrayWnd`. Ours lies on top of Explorer's
//! and hears of them first, then passes everything on unchanged. So Explorer always knows them too:
//! notifications work as ever, and nothing is lost when we quit.

use crate::apps;
use crate::icons;
use crate::taskbar;
use crate::wnd;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering::Relaxed};
use std::sync::{mpsc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;
use windows::core::{w, GUID, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Input::KeyboardAndMouse::GetDoubleClickTime;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub struct Icon {
    /// Ours, and good for as long as the icon is there.
    pub key: u32,
    window: isize,
    id: u32,
    guid: u128,
    message: u32,
    version: u32,
    hidden: bool,
    /// What the app says it is, or how it is doing.
    tip: String,
    /// `size` x `size`, premultiplied BGRA.
    pub px: Vec<u8>,
    /// All white or all black, so it takes on the colour of the text around it.
    pub plain: bool,
}

impl Icon {
    pub fn seen(&self) -> bool {
        !self.hidden && !self.px.is_empty() && !OURS.contains(&self.guid)
    }
}

/// Volume, network, power and the action centre: the bar has its own.
const OURS: [u128; 4] = [0x7820AE73_23E3_4229_82C1_E41CB67D5B9C, 0x7820AE74_23E3_4229_82C1_E41CB67D5B9C, 0x7820AE75_23E3_4229_82C1_E41CB67D5B9C, 0x7820AE76_23E3_4229_82C1_E41CB67D5B9C];

static ICONS: Mutex<Vec<Icon>> = Mutex::new(vec![]);
static MANAGED_IDS: Mutex<Vec<(u32, u64)>> = Mutex::new(vec![]);
/// Original RGBA source pixels for managed icons so size/DPI changes re-render cleanly (#18).
static MANAGED_SRC: Mutex<Vec<(u64, u32, u32, Vec<u8>)>> = Mutex::new(vec![]);
static MANAGED_NEXT_KEY: AtomicU32 = AtomicU32::new(100_000);
static WINDOW: AtomicIsize = AtomicIsize::new(0);
/// The thread it all happens on, and its number.
static THREAD: Mutex<Option<(JoinHandle<()>, u32)>> = Mutex::new(None);
/// Icon size in pixels.
static SIZE: AtomicU32 = AtomicU32::new(16);
static PLACE: Mutex<Vec<(u32, RECT)>> = Mutex::new(vec![]);
/// We are the ones who asked all apps for their icons, as Explorer does when it starts.
static ASKED: AtomicBool = AtomicBool::new(false);

/// The icon whose name is on screen, which has to follow what the app says.
pub static NAMED: AtomicU32 = AtomicU32::new(0);

const RAISE: u32 = WM_APP;
const ASK: u32 = WM_APP + 1;

/// Whether that news was our own doing.
pub fn asked() -> bool {
    ASKED.swap(false, Relaxed)
}

pub fn is_ours(h: HWND) -> bool {
    !h.is_invalid() && h.0 as isize == WINDOW.load(Relaxed)
}

/// Icons of another size have to come from the apps.
pub fn resize(size: u32) {
    if crate::managed::active() {
        SIZE.store(size, Relaxed);
        return;
    }
    if SIZE.swap(size, Relaxed) != size && running() {
        let _ = unsafe { PostMessageW(Some(HWND(WINDOW.load(Relaxed) as *mut _)), ASK, WPARAM(0), LPARAM(0)) };
    }
}

pub fn running() -> bool {
    crate::managed::active() || WINDOW.load(Relaxed) != 0
}

pub fn with<T>(f: impl FnOnce(&[Icon]) -> T) -> T {
    f(&ICONS.lock().unwrap_or_else(|e| e.into_inner()))
}

/// What to call an icon: what its app says, or else the name of the app.
pub fn name(key: u32) -> Option<String> {
    let (tip, window) = with(|all| all.iter().find(|i| i.key == key).map(|i| (i.tip.clone(), i.window)))?;
    if !tip.trim().is_empty() {
        return Some(tip);
    }
    let name = apps::program(HWND(window as *mut _)).filter(|n| !n.is_empty())?;
    // Kept, because finding it out takes a look at the disk.
    if let Some(i) = ICONS.lock().unwrap_or_else(|e| e.into_inner()).iter_mut().find(|i| i.key == key) {
        i.tip = name.clone();
    }
    Some(name)
}

/// Where the icons are drawn, for apps that ask.
pub fn placed(at: Vec<(u32, RECT)>) {
    if crate::managed::active() {
        let map = MANAGED_IDS.lock().unwrap_or_else(|e| e.into_inner());
        let rects = at
            .iter()
            .filter_map(|(k, r)| {
                let id = map.iter().find(|(mk, _)| mk == k)?.1;
                Some(crate::managed::proto::IconRectMsg {
                    id,
                    left: r.left,
                    top: r.top,
                    right: r.right,
                    bottom: r.bottom,
                })
            })
            .collect();
        drop(map);
        crate::managed::send_icon_rects(rects);
    }
    *PLACE.lock().unwrap_or_else(|e| e.into_inner()) = at;
}

fn managed_key_for(id: u64) -> u32 {
    let mut map = MANAGED_IDS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((k, _)) = map.iter().find(|(_, mid)| *mid == id) {
        return *k;
    }
    let key = MANAGED_NEXT_KEY.fetch_add(1, Relaxed);
    map.push((key, id));
    key
}

fn icon_from_managed(m: crate::managed::proto::TrayIconMsg, size: usize) -> Icon {
    let key = managed_key_for(m.id);
    let (px, plain) = crate::managed::rgba_to_premul_bgra_sized(&m.rgba, m.width, m.height, size);
    Icon {
        key,
        window: 0,
        id: m.uid,
        guid: m.guid,
        message: 0,
        version: m.version,
        hidden: !m.visible,
        tip: m.tip,
        px,
        plain,
    }
}

pub fn replace_managed(icons: Vec<crate::managed::proto::TrayIconMsg>) {
    let size = SIZE.load(Relaxed).max(16) as usize;
    let mut next_map = Vec::with_capacity(icons.len());
    let mut next_icons = Vec::with_capacity(icons.len());
    let mut next_src = Vec::with_capacity(icons.len());
    for m in icons {
        let id = m.id;
        next_src.push((id, m.width, m.height, m.rgba.clone()));
        let icon = icon_from_managed(m, size);
        next_map.push((icon.key, id));
        next_icons.push(icon);
    }
    *MANAGED_SRC.lock().unwrap_or_else(|e| e.into_inner()) = next_src;
    *MANAGED_IDS.lock().unwrap_or_else(|e| e.into_inner()) = next_map;
    *ICONS.lock().unwrap_or_else(|e| e.into_inner()) = next_icons;
}

pub fn upsert_managed(m: crate::managed::proto::TrayIconMsg) {
    let size = SIZE.load(Relaxed).max(16) as usize;
    {
        let mut srcs = MANAGED_SRC.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(slot) = srcs.iter_mut().find(|(id, ..)| *id == m.id) {
            *slot = (m.id, m.width, m.height, m.rgba.clone());
        } else {
            srcs.push((m.id, m.width, m.height, m.rgba.clone()));
        }
    }
    let icon = icon_from_managed(m, size);
    let mut all = ICONS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(slot) = all.iter_mut().find(|i| i.key == icon.key) {
        *slot = icon;
    } else {
        all.push(icon);
    }
}

pub fn remove_managed(id: u64) {
    MANAGED_SRC.lock().unwrap_or_else(|e| e.into_inner()).retain(|(sid, ..)| *sid != id);
    let removed_key = {
        let mut map = MANAGED_IDS.lock().unwrap_or_else(|e| e.into_inner());
        let pos = map.iter().position(|(_, mid)| *mid == id);
        pos.map(|i| map.remove(i).0)
    };
    if let Some(key) = removed_key {
        ICONS.lock().unwrap_or_else(|e| e.into_inner()).retain(|i| i.key != key);
    }
}

/// Re-renders all managed icons from their stored source RGBA pixels at `size` x `size` (#18).
pub fn resize_managed(size: usize) {
    let size = size.max(16);
    SIZE.store(size as u32, Relaxed);
    let srcs = MANAGED_SRC.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let map = MANAGED_IDS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut all = ICONS.lock().unwrap_or_else(|e| e.into_inner());
    for (id, w, h, rgba) in srcs {
        if let Some((key, _)) = map.iter().find(|(_, mid)| *mid == id) {
            if let Some(icon) = all.iter_mut().find(|i| i.key == *key) {
                let (px, plain) = crate::managed::rgba_to_premul_bgra_sized(&rgba, w, h, size);
                icon.px = px;
                icon.plain = plain;
            }
        }
    }
}

pub fn start(size: u32) {
    if crate::managed::active() {
        resize_managed(size as usize);
        return;
    }
    SIZE.store(size, Relaxed);
    let mut thread = THREAD.lock().unwrap_or_else(|e| e.into_inner());
    if cfg!(feature = "snapshot") || thread.as_ref().is_some_and(|t| !t.0.is_finished()) {
        return;
    }
    let (tell, told) = mpsc::channel();
    let spawned = std::thread::Builder::new().name("tray".into()).stack_size(256 << 10).spawn(move || unsafe {
        // Creates the message queue. Only from then on can the thread be told to stop.
        let _ = PeekMessageW(&mut MSG::default(), None, WM_USER, WM_USER, PM_NOREMOVE);
        let _ = tell.send(GetCurrentThreadId());
        run();
    });
    *thread = spawned.ok().and_then(|t| Some((t, told.recv().ok()?)));
}

/// Gives the name back, and waits until Explorer's window is the only one that has it.
pub fn stop() {
    if crate::managed::active() {
        return;
    }
    let thread = THREAD.lock().unwrap_or_else(|e| e.into_inner());
    let Some((t, id)) = &*thread else { return };
    let _ = unsafe { PostThreadMessageW(*id, WM_QUIT, WPARAM(0), LPARAM(0)) };
    // One that takes longer, for a busy Explorer, still stops. Until then no other one starts.
    for _ in 0..100 {
        if t.is_finished() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Explorer's window comes to the top now and then. Then icons would go past us.
pub fn stay_first() {
    if crate::managed::active() {
        return;
    }
    let ours = WINDOW.load(Relaxed);
    if ours != 0 {
        unsafe {
            if FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()).is_ok_and(|h| h.0 as isize != ours) {
                let _ = PostMessageW(Some(HWND(ours as *mut _)), RAISE, WPARAM(0), LPARAM(0));
            }
        }
        forget_dead();
    }
}

/// Apps that crash do not take their icons with them.
fn forget_dead() {
    let mut all = ICONS.lock().unwrap_or_else(|e| e.into_inner());
    let n = all.len();
    all.retain(|i| unsafe { IsWindow(Some(HWND(i.window as *mut _))).as_bool() });
    if all.len() != n {
        wnd::post(wnd::WM_TRAY, 0);
    }
}

unsafe fn run() {
    let Ok(module) = GetModuleHandleW(None) else { return };
    let class = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: module.into(), lpszClassName: w!("Shell_TrayWnd"), ..Default::default() };
    RegisterClassW(&class);
    loop {
        // An Explorer that starts while there is a taskbar already may think it is not needed.
        // So ours comes after its own, and goes when Explorer does.
        let real = taskbar::tray();
        let mut pid = 0;
        GetWindowThreadProcessId(real, Some(&mut pid));
        let explorer = if real.is_invalid() { Err(windows::core::Error::empty()) } else { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) };
        let Ok(explorer) = explorer else {
            if !pump(None, 250) {
                return;
            }
            continue;
        };
        let ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE;
        let window = CreateWindowExW(ex, w!("Shell_TrayWnd"), PCWSTR::null(), WS_POPUP, 0, 0, 0, 0, None, None, Some(module.into()), None);
        let mut go_on = true;
        if let Ok(h) = window {
            let _ = ChangeWindowMessageFilterEx(h, WM_COPYDATA, MSGFLT_ALLOW, None); // store apps, too
            raise(h);
            ask();
            go_on = pump(Some(explorer), INFINITE);
            let _ = DestroyWindow(h);
        }
        WINDOW.store(0, Relaxed);
        let _ = CloseHandle(explorer);
        ICONS.lock().unwrap_or_else(|e| e.into_inner()).clear();
        wnd::post(wnd::WM_TRAY, 0);
        if !go_on || window.is_err() {
            return;
        }
    }
}

/// Handles messages until the process ends or the time is up. False when it is time to stop.
unsafe fn pump(until: Option<HANDLE>, ms: u32) -> bool {
    let on = until.map(|h| vec![h]);
    loop {
        let r = MsgWaitForMultipleObjectsEx(on.as_deref(), ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        if r == WAIT_TIMEOUT || r == WAIT_FAILED || on.is_some() && r == WAIT_OBJECT_0 {
            return true;
        }
        let mut m = MSG::default();
        while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
            if m.message == WM_QUIT {
                return false;
            }
            DispatchMessageW(&m);
        }
    }
}

/// Has all apps hand in their icons again.
unsafe fn ask() {
    ASKED.store(true, Relaxed);
    let _ = SendNotifyMessageW(HWND_BROADCAST, RegisterWindowMessageW(w!("TaskbarCreated")), WPARAM(0), LPARAM(0));
}

unsafe fn raise(h: HWND) {
    let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
}

unsafe extern "system" fn proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        // From the very start nobody may take it for Explorer's.
        WM_NCCREATE => {
            WINDOW.store(h.0 as isize, Relaxed);
            DefWindowProcW(h, msg, wp, lp)
        }
        WM_COPYDATA if lp.0 != 0 => {
            let c = &*(lp.0 as *const COPYDATASTRUCT);
            let data = if c.lpData.is_null() { &[] } else { std::slice::from_raw_parts(c.lpData.cast::<u8>(), c.cbData as usize) };
            if c.dwData == 3 {
                if let Some(r) = place(data) {
                    return LRESULT(r);
                }
            }
            // Before Explorer gets it: by then the app may have destroyed the picture.
            let known = if c.dwData == 1 { note(data) } else { false };
            let theirs = forward(msg, wp, lp);
            // Explorer may have known it already, which is no failure. Not answering at all is one,
            // and the app should try again.
            LRESULT(if known && theirs.is_some() { 1 } else { theirs.unwrap_or(0) })
        }
        RAISE => {
            raise(h);
            LRESULT(0)
        }
        ASK => {
            ask();
            LRESULT(0)
        }
        WM_CLOSE => LRESULT(0),
        // Scripts ask the taskbar to minimise everything, for one.
        WM_COMMAND | WM_USER..RAISE => LRESULT(forward(msg, wp, lp).unwrap_or(0)),
        _ => DefWindowProcW(h, msg, wp, lp),
    }
}

/// What Explorer says, if it says anything.
unsafe fn forward(msg: u32, wp: WPARAM, lp: LPARAM) -> Option<isize> {
    let mut out = 0;
    let real = taskbar::tray();
    let ok = !real.is_invalid() && SendMessageTimeoutW(real, msg, wp, lp, SMTO_ABORTIFHUNG, 3000, Some(&mut out)).0 != 0;
    ok.then_some(out as isize)
}

/// What an app says about an icon. Handles are 32 bits wide in there, whatever the app is.
struct Word<'a>(&'a [u8]);

impl Word<'_> {
    fn u32(&self, at: usize) -> u32 {
        self.0.get(at..at + 4).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()))
    }

    /// At most `n` characters, up to the first zero.
    fn text(&self, at: usize, n: usize) -> String {
        let all = self.0.get(at..).unwrap_or_default().as_chunks::<2>().0.iter().take(n).map(|b| u16::from_le_bytes(*b)).take_while(|c| *c != 0);
        String::from_utf16_lossy(&all.collect::<Vec<_>>())
    }

    fn guid(&self, at: usize) -> u128 {
        let Some(b) = self.0.get(at..at + 16) else { return 0 };
        GUID::from_values(self.u32(at), u16::from_le_bytes([b[4], b[5]]), u16::from_le_bytes([b[6], b[7]]), b[8..].try_into().unwrap()).to_u128()
    }
}

const MAGIC: u32 = 0x3475_3423;

/// Takes note of a new, changed or removed icon. True if it is one we know, or do now.
fn note(data: &[u8]) -> bool {
    let d = Word(data);
    if d.u32(0) != MAGIC || data.len() < 32 {
        return false;
    }
    let (what, window, id, flags) = (NOTIFY_ICON_MESSAGE(d.u32(4)), d.u32(12) as i32 as isize, d.u32(16), NOTIFY_ICON_DATA_FLAGS(d.u32(20)));
    let guid = if flags.contains(NIF_GUID) { d.guid(944) } else { 0 };
    // Drawn before anybody has to wait for the list.
    let picture = (matches!(what, NIM_ADD | NIM_MODIFY) && flags.contains(NIF_ICON) && !OURS.contains(&guid)).then(|| icons::small(HICON(d.u32(28) as i32 as isize as *mut _), SIZE.load(Relaxed) as usize)).flatten();
    let mut all = ICONS.lock().unwrap_or_else(|e| e.into_inner());
    let at = all.iter().position(|i| if guid != 0 { i.guid == guid } else { i.window == window && i.id == id });
    let changed = match what {
        NIM_DELETE => {
            at.map(|i| all.remove(i));
            at.is_some()
        }
        NIM_SETVERSION => {
            if let Some(i) = at {
                all[i].version = d.u32(808);
            }
            return at.is_some();
        }
        NIM_ADD | NIM_MODIFY => {
            // An app that has not heard of us yet changes an icon it added before.
            let whole = flags.contains(NIF_ICON | NIF_MESSAGE);
            if at.is_none() && what == NIM_MODIFY && !whole {
                return false;
            }
            let i = at.unwrap_or_else(|| {
                static NEXT: AtomicU32 = AtomicU32::new(1);
                all.push(Icon { key: NEXT.fetch_add(1, Relaxed), window, id, guid, message: 0, version: 0, hidden: false, tip: String::new(), px: vec![], plain: false });
                all.len() - 1
            });
            let icon = &mut all[i];
            let before = (icon.hidden, icon.px.is_empty());
            (icon.window, icon.id) = (window, id);
            if flags.contains(NIF_MESSAGE) {
                icon.message = d.u32(24);
            }
            if flags.contains(NIF_STATE) && d.u32(292) & NIS_HIDDEN.0 != 0 {
                icon.hidden = d.u32(288) & NIS_HIDDEN.0 != 0;
            }
            if flags.contains(NIF_TIP) {
                let tip = d.text(32, 128);
                if tip != icon.tip {
                    icon.tip = tip;
                    if NAMED.load(Relaxed) == icon.key {
                        wnd::post(wnd::WM_TRAY, 1);
                    }
                }
            }
            let mut drawn = false;
            // Without a new one that can be drawn it keeps the one it had.
            if let Some(px) = picture {
                drawn = px != icon.px;
                icon.plain = plain(&px);
                icon.px = px;
            }
            drawn || before != (icon.hidden, icon.px.is_empty())
        }
        _ => return false,
    };
    if changed {
        wnd::post(wnd::WM_TRAY, 0);
    }
    at.is_some() || what != NIM_DELETE
}

/// Whether a picture is nothing but a white or a black shape. Premultiplied BGRA.
fn plain(px: &[u8]) -> bool {
    let (mut low, mut high, mut any) = (255, 0, false);
    for p in px.as_chunks::<4>().0.iter().filter(|p| p[3] > 128) {
        for c in &p[..3] {
            let c = (*c as u32 * 255 / p[3] as u32).min(255);
            (low, high, any) = (low.min(c), high.max(c), true);
        }
    }
    any && (low >= 225 || high <= 40)
}

/// Answers an app that asks where its icon is: first the top left corner, then the size.
fn place(data: &[u8]) -> Option<isize> {
    let d = Word(data);
    if d.u32(0) != MAGIC {
        return None;
    }
    let (window, id, guid) = (d.u32(16) as i32 as isize, d.u32(20), d.guid(24));
    let key = with(|all| all.iter().find(|i| if guid != 0 { i.guid == guid } else { i.window == window && i.id == id }).map(|i| i.key))?;
    let r = PLACE.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|p| p.0 == key)?.1;
    let pack = |x: i32, y: i32| (x as u16 as u32 | (y as u16 as u32) << 16) as i32 as isize;
    match d.u32(4) {
        1 => Some(pack(r.left, r.top)),
        2 => Some(pack(r.right - r.left, r.bottom - r.top)),
        _ => None,
    }
}

/// Tells the app that its icon was activated from the keyboard (`Enter`/`Space` or `Menu`/`Shift+F10`).
pub fn key_action(key: u32, context: bool, x: i32, y: i32) {
    if crate::managed::active() {
        let id = MANAGED_IDS.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(k, _)| *k == key).map(|(_, id)| *id);
        if let Some(id) = id {
            let kind = if context {
                crate::managed::proto::TrayClickKind::KeyContext
            } else {
                crate::managed::proto::TrayClickKind::KeySelect
            };
            crate::managed::send_icon_click(id, kind, x, y);
        }
        return;
    }
    click(key, context, x, y);
}

/// Tells the app that its icon was clicked, the way Explorer would. `x, y` is on the icon.
pub fn click(key: u32, right: bool, x: i32, y: i32) {
    if crate::managed::active() {
        let id = MANAGED_IDS.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(k, _)| *k == key).map(|(_, id)| *id);
        if let Some(id) = id {
            let kind = if right {
                crate::managed::proto::TrayClickKind::Right
            } else {
                static LAST: Mutex<(u32, u32)> = Mutex::new((0, 0));
                let now = unsafe { GetMessageTime() as u32 };
                let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
                let twice = last.0 == key && now.wrapping_sub(last.1) <= unsafe { GetDoubleClickTime() };
                *last = if twice { (0, 0) } else { (key, now) };
                if twice {
                    crate::managed::proto::TrayClickKind::LeftDouble
                } else {
                    crate::managed::proto::TrayClickKind::Left
                }
            };
            crate::managed::send_icon_click(id, kind, x, y);
        }
        return;
    }
    let found = with(|all| all.iter().find(|i| i.key == key).map(|i| (HWND(i.window as *mut _), i.id, i.message, i.version)));
    let Some((window, id, message, version)) = found.filter(|f| f.2 != 0) else { return };
    /// The last left click: which icon, and when.
    static LAST: Mutex<(u32, u32)> = Mutex::new((0, 0));
    unsafe {
        // For its menu, which may well belong to another process of the app.
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let send = |m: u32| {
            let (wp, lp) = if version >= NOTIFYICON_VERSION_4 {
                (x as u16 as usize | (y as u16 as usize) << 16, m | id << 16)
            } else {
                (id as usize, m)
            };
            let _ = PostMessageW(Some(window), message, WPARAM(wp), LPARAM(lp as i32 as isize));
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
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        let twice = last.0 == key && now.wrapping_sub(last.1) <= GetDoubleClickTime();
        *last = if twice { (0, 0) } else { (key, now) };
        send(if twice { WM_LBUTTONDBLCLK } else { WM_LBUTTONDOWN });
        send(WM_LBUTTONUP);
        if version >= NOTIFYICON_VERSION && !twice {
            send(NIN_SELECT);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(what: NOTIFY_ICON_MESSAGE, window: u32, id: u32, flags: NOTIFY_ICON_DATA_FLAGS) -> Vec<u8> {
        let mut v = vec![0u8; 964];
        for (at, x) in [(0, MAGIC), (4, what.0), (8, 956), (12, window), (16, id), (20, flags.0), (24, 0x8001)] {
            v[at..at + 4].copy_from_slice(&x.to_le_bytes());
        }
        v
    }

    #[test]
    fn tells_shapes_from_pictures() {
        assert!(plain(&[[255; 4], [0; 4], [200, 200, 200, 200], [9, 90, 9, 90]].concat()));
        assert!(plain(&[[0, 0, 0, 255], [20, 20, 20, 255]].concat()));
        assert!(!plain(&[[255; 4], [0, 0, 0, 255]].concat()), "black on white");
        assert!(!plain(&[[255; 4], [30, 30, 240, 255]].concat()) && !plain(&[0; 16]));
    }

    #[test]
    fn keeps_track_of_icons() {
        let count = || with(|all| all.iter().filter(|i| i.window == 77).count());
        assert!(!note(&word(NIM_MODIFY, 77, 1, NIF_TIP)), "nobody we know");
        assert!(note(&word(NIM_ADD, 77, 1, NIF_MESSAGE)) && count() == 1);
        assert!(note(&word(NIM_ADD, 77, 1, NIF_MESSAGE)) && count() == 1, "adding it again changes nothing");
        assert!(note(&word(NIM_ADD, 77, 2, NIF_MESSAGE)) && count() == 2);
        let mut version = word(NIM_SETVERSION, 77, 2, NIF_MESSAGE);
        version[808] = 4;
        assert!(note(&version) && with(|all| all.iter().any(|i| i.window == 77 && i.id == 2 && i.version == 4)));
        let mut named = word(NIM_MODIFY, 77, 2, NIF_TIP);
        named[32..38].copy_from_slice(&[b'H', 0, b'i', 0, 0, 0]);
        assert!(note(&named) && with(|all| all.iter().any(|i| i.window == 77 && i.id == 2 && i.tip == "Hi")));
        assert!(note(&word(NIM_DELETE, 77, 1, NIF_MESSAGE)) && count() == 1);
        assert!(!note(&word(NIM_DELETE, 77, 1, NIF_MESSAGE)));
        assert!(!note(&[1, 2, 3]) && !note(&[0; 40]) && place(&[0; 8]).is_none());
        assert!(note(&word(NIM_DELETE, 77, 2, NIF_MESSAGE)) && count() == 0);
    }

    #[test]
    fn resizes_managed_icons_from_stored_source_pixels() {
        // Use upsert_managed (not replace_managed) so parallel tests checking window == 77 keep their icons.
        let rgba = vec![255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255];
        let test_id = u64::MAX - 42;
        upsert_managed(crate::managed::proto::TrayIconMsg {
            id: test_id,
            guid: 0,
            uid: 99999,
            owner_exe: "app.exe".into(),
            width: 2,
            height: 2,
            rgba,
            tip: "Test".into(),
            visible: true,
            version: 4,
        });
        let prev_size = SIZE.load(Relaxed);
        resize_managed(24);
        let len_24 = ICONS.lock().unwrap().iter().find(|i| i.window == 0 && i.id == 99999).map(|i| i.px.len());
        resize_managed(40);
        let len_40 = ICONS.lock().unwrap().iter().find(|i| i.window == 0 && i.id == 99999).map(|i| i.px.len());
        SIZE.store(prev_size, Relaxed);
        assert_eq!(len_24, Some(24 * 24 * 4));
        assert_eq!(len_40, Some(40 * 40 * 4));
        remove_managed(test_id);
        assert!(MANAGED_SRC.lock().unwrap().iter().all(|(id, ..)| *id != test_id));
    }
}
