//! Notification area icons, with or without Explorer's notification area.
//!
//! Apps hand their icons to whatever window is called `Shell_TrayWnd`. When Explorer is running,
//! ours lies on top of Explorer's and passes everything on unchanged so notifications keep working
//! and nothing is lost when we quit. When Kimpor's shell is running without Explorer, ours owns
//! `Shell_TrayWnd` directly and answers icon messages itself.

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
static WINDOW: AtomicIsize = AtomicIsize::new(0);
/// The thread it all happens on, and its number.
static THREAD: Mutex<Option<(JoinHandle<()>, u32)>> = Mutex::new(None);
/// Icon size in pixels.
static SIZE: AtomicU32 = AtomicU32::new(16);
static PLACE: Mutex<Vec<(u32, RECT)>> = Mutex::new(vec![]);
/// We are the ones who asked all apps for their icons, as Explorer does when it starts.
static ASKED: AtomicBool = AtomicBool::new(false);
/// True while forwarding to Explorer's own `Shell_TrayWnd`.
static HAS_HOST: AtomicBool = AtomicBool::new(false);

/// The icon whose name is on screen, which has to follow what the app says.
pub static NAMED: AtomicU32 = AtomicU32::new(0);

const STANDALONE_WAIT_ATTEMPTS: u32 = 120;
const STANDALONE_WAIT_MS: u32 = 25;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    /// Wait for Explorer's `Shell_TrayWnd`, sit above it, and forward messages to it.
    Forward,
    /// Own `Shell_TrayWnd` directly with no host to forward to (under Kimpor shell).
    Standalone,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StandaloneAction {
    /// Kimpor shell's tray host is gone: safe to create our standalone `Shell_TrayWnd`.
    CreateHost,
    /// Kimpor shell's tray host is still tearing down and wait budget remains.
    Wait,
    /// Kimpor shell's tray host stayed active past the wait budget: never create a second host;
    /// exit quietly instead.
    ExitQuietly,
}

pub fn standalone_tray_action(shell_tray_present: bool, attempts: u32, max_attempts: u32) -> StandaloneAction {
    if !shell_tray_present {
        StandaloneAction::CreateHost
    } else if attempts < max_attempts {
        StandaloneAction::Wait
    } else {
        StandaloneAction::ExitQuietly
    }
}

pub fn tray_mode(kimpor_shell: bool, has_explorer_host: bool) -> Mode {
    if kimpor_shell && !has_explorer_host {
        Mode::Standalone
    } else {
        Mode::Forward
    }
}

pub fn should_forward(has_host: bool) -> bool {
    has_host
}

/// LRESULT for `WM_COPYDATA` on `Shell_TrayWnd`, both with an Explorer host and standalone.
pub fn copydata_result(dw_data: usize, known: bool, placed: Option<isize>, has_host: bool, host_reply: Option<isize>) -> isize {
    if dw_data == 3 {
        if let Some(r) = placed {
            return r;
        }
        return if has_host { host_reply.unwrap_or(0) } else { 0 };
    }
    if has_host {
        // Explorer may have known it already, which is no failure. Not answering at all is one,
        // and the app should try again.
        if known && host_reply.is_some() { 1 } else { host_reply.unwrap_or(0) }
    } else if dw_data == 1 && known {
        1
    } else {
        0
    }
}

/// True when we are forwarding to Explorer's own `Shell_TrayWnd`.
pub fn has_host() -> bool {
    HAS_HOST.load(Relaxed)
}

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
    if SIZE.swap(size, Relaxed) != size && running() {
        let _ = unsafe { PostMessageW(Some(HWND(WINDOW.load(Relaxed) as *mut _)), ASK, WPARAM(0), LPARAM(0)) };
    }
}

pub fn running() -> bool {
    WINDOW.load(Relaxed) != 0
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
    *PLACE.lock().unwrap_or_else(|e| e.into_inner()) = at;
}

pub fn start(size: u32) {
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
    'outer: loop {
        let real = taskbar::tray();
        let ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE;
        match tray_mode(kimpor_common::shell_running(), !real.is_invalid()) {
            Mode::Standalone => {
                // Only create our own Shell_TrayWnd once Kimpor shell's tray host is gone.
                // If the shell keeps its tray host (e.g. dock started independently while
                // Windows 11 taskbar is active), exit quietly instead of creating two hosts.
                let mut attempts = 0u32;
                loop {
                    if tray_mode(kimpor_common::shell_running(), !taskbar::tray().is_invalid()) != Mode::Standalone {
                        continue 'outer;
                    }
                    match standalone_tray_action(taskbar::kimpor_shell_tray_present(), attempts, STANDALONE_WAIT_ATTEMPTS) {
                        StandaloneAction::CreateHost => break,
                        StandaloneAction::Wait => {
                            attempts += 1;
                            if !pump(None, STANDALONE_WAIT_MS) {
                                return;
                            }
                        }
                        StandaloneAction::ExitQuietly => {
                            wnd::post(WM_CLOSE, 0);
                            return;
                        }
                    }
                }
                HAS_HOST.store(false, Relaxed);
                let window = CreateWindowExW(ex, w!("Shell_TrayWnd"), PCWSTR::null(), WS_POPUP, 0, 0, 0, 0, None, None, Some(module.into()), None);
                let mut go_on = false;
                if let Ok(h) = window {
                    let _ = ChangeWindowMessageFilterEx(h, WM_COPYDATA, MSGFLT_ALLOW, None);
                    raise(h);
                    ask();
                    go_on = pump(None, INFINITE);
                    let _ = DestroyWindow(h);
                }
                WINDOW.store(0, Relaxed);
                ICONS.lock().unwrap_or_else(|e| e.into_inner()).clear();
                wnd::post(wnd::WM_TRAY, 0);
                if !go_on || window.is_err() {
                    return;
                }
            }
            Mode::Forward => {
                // An Explorer that starts while there is a taskbar already may think it is not needed.
                // So ours comes after its own, and goes when Explorer does.
                let mut pid = 0;
                GetWindowThreadProcessId(real, Some(&mut pid));
                let explorer = if real.is_invalid() { Err(windows::core::Error::empty()) } else { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) };
                let Ok(explorer) = explorer else {
                    if !pump(None, 250) {
                        return;
                    }
                    continue;
                };
                HAS_HOST.store(true, Relaxed);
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
                HAS_HOST.store(false, Relaxed);
                let _ = CloseHandle(explorer);
                ICONS.lock().unwrap_or_else(|e| e.into_inner()).clear();
                wnd::post(wnd::WM_TRAY, 0);
                if !go_on || window.is_err() {
                    return;
                }
            }
        }
    }
}

/// Handles messages until the process ends or the time is up. False when it is time to stop.
unsafe fn pump(until: Option<HANDLE>, ms: u32) -> bool {
    let on = until.as_ref().map(std::slice::from_ref);
    loop {
        let r = MsgWaitForMultipleObjectsEx(on, ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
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
            let has_host = HAS_HOST.load(Relaxed);
            if c.dwData == 3 {
                let placed = place(data);
                let theirs = if placed.is_none() && should_forward(has_host) { forward(msg, wp, lp) } else { None };
                return LRESULT(copydata_result(c.dwData, false, placed, has_host, theirs));
            }
            // Before Explorer gets it: by then the app may have destroyed the picture.
            let known = if c.dwData == 1 { note(data) } else { false };
            let theirs = if should_forward(has_host) { forward(msg, wp, lp) } else { None };
            LRESULT(copydata_result(c.dwData, known, None, has_host, theirs))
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
        WM_COMMAND | WM_USER..RAISE => LRESULT(if should_forward(HAS_HOST.load(Relaxed)) { forward(msg, wp, lp).unwrap_or(0) } else { 0 }),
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
        let mut buf = [0u16; 128];
        let mut len = 0usize;
        for b in self.0.get(at..).unwrap_or_default().as_chunks::<2>().0.iter().take(n.min(buf.len())) {
            let c = u16::from_le_bytes(*b);
            if c == 0 {
                break;
            }
            buf[len] = c;
            len += 1;
        }
        String::from_utf16_lossy(&buf[..len])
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
        NIM_SETFOCUS => return at.is_some(),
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

/// Tells the app that its icon was clicked, the way Explorer would. `x, y` is on the icon.
pub fn click(key: u32, right: bool, x: i32, y: i32) {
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
    fn standalone_tray_waits_for_shell_host_and_exits_quietly_if_it_stays() {
        // Shell tray gone immediately -> create host.
        assert_eq!(standalone_tray_action(false, 0, STANDALONE_WAIT_ATTEMPTS), StandaloneAction::CreateHost);
        // Shell tray disappears partway through wait -> create host.
        assert_eq!(standalone_tray_action(false, 10, STANDALONE_WAIT_ATTEMPTS), StandaloneAction::CreateHost);
        // Shell tray disappears right at the deadline -> create host.
        assert_eq!(standalone_tray_action(false, STANDALONE_WAIT_ATTEMPTS, STANDALONE_WAIT_ATTEMPTS), StandaloneAction::CreateHost);
        // Shell tray still present before budget expires -> keep waiting.
        assert_eq!(standalone_tray_action(true, 0, STANDALONE_WAIT_ATTEMPTS), StandaloneAction::Wait);
        assert_eq!(standalone_tray_action(true, STANDALONE_WAIT_ATTEMPTS - 1, STANDALONE_WAIT_ATTEMPTS), StandaloneAction::Wait);
        // Shell tray still present at/past budget -> exit quietly, never create a duplicate host.
        assert_eq!(standalone_tray_action(true, STANDALONE_WAIT_ATTEMPTS, STANDALONE_WAIT_ATTEMPTS), StandaloneAction::ExitQuietly);
        assert_eq!(standalone_tray_action(true, STANDALONE_WAIT_ATTEMPTS + 1, STANDALONE_WAIT_ATTEMPTS), StandaloneAction::ExitQuietly);
        // Zero wait budget with host present -> exit quietly at once.
        assert_eq!(standalone_tray_action(true, 0, 0), StandaloneAction::ExitQuietly);
    }

    #[test]
    fn forwards_with_host_and_handles_locally_without_one() {
        assert_eq!(tray_mode(false, true), Mode::Forward);
        assert_eq!(tray_mode(false, false), Mode::Forward);
        assert_eq!(tray_mode(true, false), Mode::Standalone);
        assert_eq!(tray_mode(true, true), Mode::Forward);

        assert!(should_forward(true));
        assert!(!should_forward(false));

        // With Explorer host: known icon succeeds if host answered, fails if host hung.
        assert_eq!(copydata_result(1, true, None, true, Some(0)), 1);
        assert_eq!(copydata_result(1, true, None, true, Some(1)), 1);
        assert_eq!(copydata_result(1, true, None, true, None), 0);
        assert_eq!(copydata_result(1, false, None, true, Some(1)), 1);
        assert_eq!(copydata_result(3, false, Some(42), true, None), 42);
        assert_eq!(copydata_result(3, false, None, true, Some(99)), 99);

        // Without host (standalone under Kimpor shell): answer directly without forwarding.
        assert_eq!(copydata_result(1, true, None, false, None), 1);
        assert_eq!(copydata_result(1, false, None, false, None), 0);
        assert_eq!(copydata_result(3, false, Some(42), false, None), 42);
        assert_eq!(copydata_result(3, false, None, false, None), 0);
        assert_eq!(copydata_result(0, true, None, false, None), 0);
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
}
