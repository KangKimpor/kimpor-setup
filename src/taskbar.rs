//! Standing in for the Windows taskbar, and giving it back exactly as it was.

use crate::wnd::WM_APPBAR;
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering::Relaxed, Ordering::SeqCst};
use std::sync::mpsc::{channel, Sender};
use std::thread::JoinHandle;
use std::time::Duration;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromRect, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_B, VK_LWIN};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Set while the taskbar is hidden, so crash handlers and the visibility watcher know to keep it hidden.
static HIDDEN: AtomicBool = AtomicBool::new(false);
/// Set only while the user explicitly asked to peek at the system tray.
static PEEKING: AtomicBool = AtomicBool::new(false);
/// Cached primary taskbar handle to avoid class-name lookups on every window show event.
static TRAY_HWND: AtomicIsize = AtomicIsize::new(0);

thread_local! {
    static HOOK: Cell<HWINEVENTHOOK> = const { Cell::new(HWINEVENTHOOK(std::ptr::null_mut())) };
}

fn data(hwnd: HWND) -> APPBARDATA {
    APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: hwnd, uCallbackMessage: WM_APPBAR, ..Default::default() }
}

/// Process id of the running Kimpor shell host, if any.
pub fn shell_host_pid() -> Option<u32> {
    unsafe {
        let hwnd = FindWindowW(kimpor_common::SHELL_WINDOW_CLASS, PCWSTR::null()).ok()?;
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        (pid != 0).then_some(pid)
    }
}

fn belongs_to_pid(hwnd: HWND, target: Option<u32>) -> bool {
    let Some(target) = target else { return false };
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    pid == target
}

/// True when Explorer is the active desktop/taskbar shell (either Kimpor shell is not running,
/// or an Explorer `Shell_TrayWnd` is present alongside it).
pub fn explorer_shell(kimpor_shell: bool, has_explorer_taskbar: bool) -> bool {
    !kimpor_shell || has_explorer_taskbar
}

/// Whether Explorer's taskbar/shell environment is present right now.
pub fn has_explorer() -> bool {
    explorer_shell(kimpor_common::shell_running(), !tray().is_invalid())
}

/// Whether the dock should act as the active taskbar/hotkey/tray replacement.
/// Under Kimpor shell there is no other taskbar, so replacement is always active.
pub fn effective_replace(cfg_replace: bool, kimpor_shell: bool) -> bool {
    cfg_replace || kimpor_shell
}

/// Whether the dock should hide, watch and restore Explorer's taskbar.
pub fn should_manage_explorer_taskbar(replace: bool, kimpor_shell: bool, has_explorer_taskbar: bool) -> bool {
    replace && explorer_shell(kimpor_shell, has_explorer_taskbar)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkAreaMode {
    /// Register appbars with Explorer via `SHAppBarMessage`.
    AppBar,
    /// Update the monitor work area directly via `SPI_SETWORKAREA`.
    Direct,
}

pub fn work_area_mode(kimpor_shell: bool, has_explorer_taskbar: bool) -> WorkAreaMode {
    if explorer_shell(kimpor_shell, has_explorer_taskbar) {
        WorkAreaMode::AppBar
    } else {
        WorkAreaMode::Direct
    }
}

/// How far up the bottom of `monitor` a taskbar at `bar` reaches.
fn lift_for(monitor: RECT, bar: Option<RECT>) -> i32 {
    let along_bottom = |r: &RECT| {
        r.right - r.left > r.bottom - r.top
            && r.left < monitor.right
            && r.right > monitor.left
            && r.bottom >= monitor.bottom - 2
            && r.top < monitor.bottom - 2 // an auto-hidden one leaves only a hair showing
    };
    bar.filter(along_bottom).map_or(0, |r| (monitor.bottom - r.top).min((monitor.bottom - monitor.top) / 4))
}

/// The room a Windows taskbar we are leaving in place takes at the bottom of `monitor`.
/// Ours has to stand on top of it, or it would be drawn underneath.
pub fn lift(monitor: RECT, replaced: bool) -> i32 {
    // The test bench draws on a picture, whatever this computer's taskbar is doing.
    if replaced || cfg!(feature = "snapshot") {
        return 0;
    }
    let tray = tray();
    let mut rect = RECT::default();
    let showing = !tray.is_invalid() && unsafe { IsWindowVisible(tray).as_bool() && GetWindowRect(tray, &mut rect).is_ok() };
    lift_for(monitor, showing.then_some(rect))
}

/// Adjusts the monitor's live work area (`current_work`) from our previous reservation
/// (`prev_top`, `prev_bottom`) to (`new_top`, `new_bottom`), preserving left/right edges and any
/// other reservations along top/bottom, and recovering cleanly if a shell restart reset
/// `current_work` back to `monitor`.
///
/// Returns `(next_work, applied_top, applied_bottom)`.
pub fn adjust_work_area(
    monitor: RECT,
    current_work: RECT,
    prev_top: i32,
    prev_bottom: i32,
    new_top: i32,
    new_bottom: i32,
) -> (RECT, i32, i32) {
    let height = (monitor.bottom - monitor.top).max(1);
    let existing_top = (current_work.top - monitor.top).clamp(0, height - 1);
    let existing_bottom = (monitor.bottom - current_work.bottom).clamp(0, height - 1);
    let base_top = (existing_top - prev_top.max(0)).max(0);
    let base_bottom = (existing_bottom - prev_bottom.max(0)).max(0);

    let max_add_top = (height - 1 - base_top).max(0);
    let applied_top = new_top.clamp(0, max_add_top);
    let total_top = (base_top + applied_top).min(height - 1);

    let remaining = (height - 1 - total_top).max(0);
    let base_bottom = base_bottom.min(remaining);
    let max_add_bottom = (remaining - base_bottom).max(0);
    let applied_bottom = new_bottom.clamp(0, max_add_bottom);
    let total_bottom = (base_bottom + applied_bottom).min(remaining);

    let next = RECT {
        left: current_work.left,
        top: monitor.top + total_top,
        right: current_work.right,
        bottom: monitor.bottom - total_bottom,
    };
    (next, applied_top, applied_bottom)
}

fn live_monitor_work_area(fallback: RECT) -> (RECT, RECT) {
    unsafe {
        let m = MonitorFromRect(&fallback, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetMonitorInfoW(m, &mut info).as_bool() {
            (info.rcMonitor, info.rcWork)
        } else {
            (fallback, fallback)
        }
    }
}

/// Whether `rescue` should restore Explorer's taskbar, and with which saved state.
pub fn should_rescue_explorer(hidden: bool, saved: Option<u32>, force: bool, has_explorer_taskbar: bool) -> Option<u32> {
    if !has_explorer_taskbar {
        return None;
    }
    (hidden || saved.is_some() || force).then_some(saved.unwrap_or(0))
}

/// True while Kimpor shell still owns a `Shell_TrayWnd` (briefly during taskbar hand-off).
pub fn kimpor_shell_tray_present() -> bool {
    let Some(spid) = shell_host_pid() else { return false };
    let mut prev = None;
    while let Ok(next) = unsafe { FindWindowExW(None, prev, w!("Shell_TrayWnd"), PCWSTR::null()) } {
        if belongs_to_pid(next, Some(spid)) {
            return true;
        }
        prev = Some(next);
    }
    false
}

/// Explorer's own, never ours and never Kimpor shell's.
pub fn tray() -> HWND {
    let shell_pid = shell_host_pid();
    let mut h = HWND::default();
    let mut prev = None;
    while let Ok(next) = unsafe { FindWindowExW(None, prev, w!("Shell_TrayWnd"), PCWSTR::null()) } {
        if !crate::tray::is_ours(next) && !belongs_to_pid(next, shell_pid) {
            h = next;
            break;
        }
        prev = Some(next);
    }
    if !h.is_invalid() {
        TRAY_HWND.store(h.0 as isize, Relaxed);
    }
    h
}

fn each_taskbar(mut f: impl FnMut(HWND)) {
    unsafe {
        let shell_pid = shell_host_pid();
        let t = tray();
        if !t.is_invalid() {
            f(t);
        }
        let mut prev = None;
        while let Ok(h) = FindWindowExW(None, prev, w!("Shell_SecondaryTrayWnd"), PCWSTR::null()) {
            if !belongs_to_pid(h, shell_pid) {
                f(h);
            }
            prev = Some(h);
        }
    }
}

fn is_taskbar_window(hwnd: HWND) -> bool {
    if crate::tray::is_ours(hwnd) || belongs_to_pid(hwnd, shell_host_pid()) {
        return false;
    }
    if hwnd.0 as isize == TRAY_HWND.load(Relaxed) && !hwnd.is_invalid() {
        return true;
    }
    let c = class(hwnd);
    if c == "Shell_TrayWnd" {
        TRAY_HWND.store(hwnd.0 as isize, Relaxed);
        return true;
    }
    c == "Shell_SecondaryTrayWnd"
}

pub fn state() -> u32 {
    unsafe { SHAppBarMessage(ABM_GETSTATE, &mut data(tray())) as u32 }
}

fn set_state(s: u32) {
    let t = tray();
    if t.is_invalid() {
        return;
    }
    let mut d = data(t);
    d.lParam = LPARAM(s as isize);
    unsafe { SHAppBarMessage(ABM_SETSTATE, &mut d) };
}

fn show_all(on: bool) {
    each_taskbar(|h| unsafe {
        let _ = ShowWindow(h, if on { SW_SHOWNA } else { SW_HIDE });
    });
}

/// Hides every Windows taskbar window immediately without blocking on Explorer.
pub fn hide_now() {
    PEEKING.store(false, SeqCst);
    HIDDEN.store(true, SeqCst);
    each_taskbar(|h| unsafe {
        let _ = ShowWindowAsync(h, SW_HIDE);
    });
}

/// Watches for Explorer re-showing any taskbar window and hides it at once (except during tray peek).
/// Must be called on the UI thread (which runs the message loop).
pub fn watch(on: bool) {
    if cfg!(feature = "snapshot") {
        return;
    }
    HOOK.with(|cell| {
        let cur = cell.get();
        if on {
            if cur.0.is_null() {
                let h = unsafe { SetWinEventHook(EVENT_OBJECT_SHOW, EVENT_OBJECT_SHOW, None, Some(on_win_event), 0, 0, WINEVENT_OUTOFCONTEXT) };
                cell.set(h);
            }
        } else if !cur.0.is_null() {
            unsafe {
                let _ = UnhookWinEvent(cur);
            }
            cell.set(HWINEVENTHOOK(std::ptr::null_mut()));
        }
    });
}

unsafe extern "system" fn on_win_event(_hook: HWINEVENTHOOK, _event: u32, hwnd: HWND, id_object: i32, id_child: i32, _thread: u32, _time: u32) {
    if id_object != OBJID_WINDOW.0 || id_child != CHILDID_SELF as i32 || hwnd.is_invalid() {
        return;
    }
    if !HIDDEN.load(Relaxed) || PEEKING.load(Relaxed) {
        return;
    }
    if is_taskbar_window(hwnd) {
        let _ = ShowWindowAsync(hwnd, SW_HIDE);
    }
}

/// Requests to Explorer (or direct work-area updates when running without Explorer). They run in
/// order on their own thread so the UI never waits.
enum Ask {
    Hide,
    /// Shows the taskbar, then puts the keyboard in its notification area.
    Peek,
    Restore(u32),
    /// Reserve space along the bottom of the monitor. Zero releases it.
    Reserve { dock: isize, bottom_px: i32, monitor: RECT },
    /// Answers once everything before it is done.
    Flush(Sender<()>),
}

#[derive(Default)]
struct WorkState {
    appbars: Vec<isize>,
    applied_bottom: i32,
}

pub struct Shell {
    asks: Option<Sender<Ask>>,
    thread: Option<JoinHandle<()>>,
}

impl Shell {
    pub fn new() -> Self {
        let (asks, rx) = channel();
        let thread = std::thread::Builder::new().name("shell".into()).stack_size(128 << 10).spawn(move || {
            let mut work = WorkState::default();
            rx.into_iter().for_each(|a| run(a, &mut work));
        });
        Self { asks: Some(asks), thread: thread.ok() }
    }

    fn ask(&self, a: Ask) {
        if let Some(t) = &self.asks {
            let _ = t.send(a);
        }
    }

    pub fn hide(&self) {
        PEEKING.store(false, SeqCst);
        HIDDEN.store(true, SeqCst);
        self.ask(Ask::Hide);
    }

    /// Lets the real taskbar slide in for access to tray icons.
    pub fn peek(&self) {
        PEEKING.store(true, SeqCst);
        self.ask(Ask::Peek);
    }

    pub fn restore(&self, state: u32) {
        PEEKING.store(false, SeqCst);
        self.ask(Ask::Restore(state));
    }

    pub fn reserve(&self, dock: HWND, bottom_px: i32, monitor: RECT) {
        self.ask(Ask::Reserve { dock: dock.0 as isize, bottom_px, monitor });
    }

    /// Waits until Explorer has dealt with everything asked so far.
    pub fn flush(&self) {
        let (tx, rx) = channel();
        self.ask(Ask::Flush(tx));
        let _ = rx.recv();
    }

    /// The same, after which nothing can be asked any more.
    pub fn finish(&mut self) {
        self.asks = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// A start that fails halfway must not leave requests running behind the clean-up's back.
impl Drop for Shell {
    fn drop(&mut self) {
        self.finish();
    }
}

fn reserve_appbar(bar: isize, monitor: RECT, px: i32, active: &mut Vec<isize>) {
    let mut d = data(HWND(bar as *mut _));
    let known = active.contains(&bar);
    unsafe {
        if px == 0 {
            if known {
                SHAppBarMessage(ABM_REMOVE, &mut d);
                active.retain(|b| *b != bar);
            }
            return;
        }
        // Fails harmlessly when still registered; needed again after Explorer restarts.
        SHAppBarMessage(ABM_NEW, &mut d);
        if !known {
            active.push(bar);
        }
        d.uEdge = ABE_BOTTOM;
        d.rc = monitor;
        // Other bars may push us along the axis; keep the thickness we asked for.
        d.rc.top = d.rc.bottom - px;
        SHAppBarMessage(ABM_QUERYPOS, &mut d);
        d.rc.top = d.rc.bottom - px;
        SHAppBarMessage(ABM_SETPOS, &mut d);
    }
}

fn run(a: Ask, work: &mut WorkState) {
    match a {
        Ask::Hide => {
            if !explorer_shell(kimpor_common::shell_running(), !tray().is_invalid()) {
                HIDDEN.store(false, SeqCst);
                return;
            }
            // Auto-hide first, so the taskbar gives up its screen space. Explorer answers that by
            // showing the window again a moment later, so hiding it takes a few tries.
            // If somebody has restored it since we were asked, it stays restored.
            let wanted = || HIDDEN.load(SeqCst) && !PEEKING.load(SeqCst);
            // At login we can start before Explorer has finished creating Shell_TrayWnd.
            for _ in 0..100 {
                if !wanted() || !tray().is_invalid() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            if !wanted() || tray().is_invalid() {
                return;
            }
            show_all(false);
            let before = state();
            let fresh = before & ABS_AUTOHIDE == 0;
            if fresh && wanted() {
                set_state(ABS_AUTOHIDE);
            }
            for i in 0..if fresh { 9 } else { 2 } {
                if i > 0 {
                    std::thread::sleep(Duration::from_millis(50));
                }
                if wanted() {
                    show_all(false);
                }
            }
            if !HIDDEN.load(SeqCst) {
                // The clean-up may have run between a check and the call after it: have the last word.
                show_all(true);
                if fresh {
                    set_state(before);
                }
            }
        }
        Ask::Peek => {
            if tray().is_invalid() {
                PEEKING.store(false, SeqCst);
                return;
            }
            PEEKING.store(true, SeqCst);
            show_all(true);
            crate::hooks::tap(&[VK_LWIN, VK_B]);
        }
        Ask::Flush(tx) => drop(tx.send(())),
        Ask::Restore(s) => restore(s),
        Ask::Reserve { dock, bottom_px, monitor } => {
            match work_area_mode(kimpor_common::shell_running(), !tray().is_invalid()) {
                WorkAreaMode::AppBar => {
                    work.applied_bottom = 0;
                    reserve_appbar(dock, monitor, bottom_px, &mut work.appbars);
                }
                WorkAreaMode::Direct => {
                    work.appbars.clear();
                    if cfg!(feature = "snapshot") {
                        return;
                    }
                    let (live_mon, live_work) = live_monitor_work_area(monitor);
                    let (mut next, _, applied_bottom) =
                        adjust_work_area(live_mon, live_work, 0, work.applied_bottom, 0, bottom_px);
                    work.applied_bottom = applied_bottom;
                    if next != live_work {
                        unsafe {
                            // Update work area without SPIF_SENDCHANGE's synchronous broadcast, so
                            // flushing this worker thread from the UI thread can never deadlock.
                            let _ = SystemParametersInfoW(
                                SPI_SETWORKAREA,
                                0,
                                Some((&mut next as *mut RECT).cast()),
                                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
                            );
                            let _ = SendNotifyMessageW(
                                HWND_BROADCAST,
                                WM_SETTINGCHANGE,
                                WPARAM(SPI_SETWORKAREA.0 as usize),
                                LPARAM(0),
                            );
                        }
                    }
                }
            }
        }
    }
}

/// Starts the desktop's icons `px` further down, out from under the bar, without taking that space
/// from windows. Explorer undoes it whenever the desktop is rearranged, so this is called again and
/// again; most of the time there is nothing to do.
pub fn lower_icons(px: i32) {
    if cfg!(feature = "snapshot") || !has_explorer() {
        return;
    }
    unsafe {
        let view = |h: HWND| FindWindowExW(Some(h), None, w!("SHELLDLL_DefView"), PCWSTR::null()).ok().map(|v| (h, v));
        let mut found = FindWindowW(w!("Progman"), PCWSTR::null()).ok().and_then(view);
        let mut prev = None;
        // Some wallpaper programs make Explorer move the icons to another window.
        while let (None, Ok(h)) = (found, FindWindowExW(None, prev, w!("WorkerW"), PCWSTR::null())) {
            (found, prev) = (view(h), Some(h));
        }
        let Some((desk, view)) = found else { return };
        let (mut all, mut now) = (RECT::default(), RECT::default());
        if GetWindowRect(desk, &mut all).is_ok() && GetWindowRect(view, &mut now).is_ok() && now.top - all.top != px {
            if all.top < 0 && px > 0 {
                return; // the desktop starts on a display above ours, which has no bar
            }
            // Asynchronous: Explorer may be busy, and we are not going to wait for it.
            let _ = SetWindowPos(view, None, 0, px, all.right - all.left, all.bottom - all.top - px, SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS);
        }
    }
}

/// Explorer shows the primary or a secondary taskbar again on its own at times.
pub fn is_showing() -> bool {
    let mut shown = false;
    each_taskbar(|h| unsafe {
        shown |= IsWindowVisible(h).as_bool();
    });
    shown
}

/// True while the user is working in the taskbar or its overflow flyout.
pub fn in_use() -> bool {
    unsafe {
        let mut p = POINT::default();
        let _ = GetCursorPos(&mut p);
        let under = GetAncestor(WindowFromPoint(p), GA_ROOT);
        [GetForegroundWindow(), under].into_iter().any(|h| {
            let c = class(h);
            c == "Shell_TrayWnd" || c == "Shell_SecondaryTrayWnd" || c.contains("Overflow") || c == "#32768" || c == "XamlExplorerHostIslandWindow"
        })
    }
}

pub fn restore(state: u32) {
    PEEKING.store(false, SeqCst);
    HIDDEN.store(false, SeqCst);
    show_all(true);
    set_state(state);
}

/// Puts the taskbar back whatever state things are in, going by what was saved before we hid it.
/// Used for crashes, failed starts, the end of the session and `--restore`.
pub fn rescue(force: bool) {
    crate::tray::stop();
    let has_explorer = !tray().is_invalid();
    PEEKING.store(false, SeqCst);
    if has_explorer {
        lower_icons(0);
    }
    let mut cfg = crate::config::Config::load();
    let saved = cfg.taskbar;
    if let Some(state) = should_rescue_explorer(HIDDEN.swap(false, SeqCst), saved, force, has_explorer) {
        restore(state);
        if cfg.taskbar.take().is_some() {
            cfg.save();
        }
    }
}

pub fn class(hwnd: HWND) -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bar_stands_on_a_windows_taskbar_that_is_showing() {
        let screen = RECT { left: 0, top: 0, right: 1920, bottom: 1200 };
        let bar = |left, top, right, bottom| Some(RECT { left, top, right, bottom });
        assert_eq!(lift_for(screen, bar(0, 1152, 1920, 1200)), 48);
        // Auto-hidden: a hair of it is left on screen.
        assert_eq!(lift_for(screen, bar(0, 1198, 1920, 1246)), 0);
        // Down the side, on another screen, or not there at all.
        assert_eq!(lift_for(screen, bar(0, 0, 48, 1200)), 0);
        assert_eq!(lift_for(screen, bar(1920, 1152, 3840, 1200)), 0);
        assert_eq!(lift_for(screen, None), 0);
    }

    #[test]
    fn shell_and_work_area_modes() {
        assert!(explorer_shell(false, true));
        assert!(explorer_shell(false, false));
        assert!(!explorer_shell(true, false));
        assert!(explorer_shell(true, true));

        assert_eq!(work_area_mode(false, true), WorkAreaMode::AppBar);
        assert_eq!(work_area_mode(false, false), WorkAreaMode::AppBar);
        assert_eq!(work_area_mode(true, false), WorkAreaMode::Direct);
        assert_eq!(work_area_mode(true, true), WorkAreaMode::AppBar);

        assert!(effective_replace(false, true));
        assert!(!effective_replace(false, false));
        assert!(effective_replace(true, false));

        assert!(should_manage_explorer_taskbar(true, false, true));
        assert!(should_manage_explorer_taskbar(true, false, false));
        assert!(!should_manage_explorer_taskbar(true, true, false));
        assert!(!should_manage_explorer_taskbar(false, false, true));
    }

    #[test]
    fn preserves_existing_work_area_and_recovers_after_shell_restart() {
        let mon = RECT { left: 0, top: 0, right: 1920, bottom: 1200 };
        // Existing sidebar / top bar from another app: left=80, top=20, right=1800, bottom=1180.
        let other = RECT { left: 80, top: 20, right: 1800, bottom: 1180 };

        // Fullscreen mode (0, 0) with nothing previously applied leaves existing work area untouched.
        assert_eq!(adjust_work_area(mon, other, 0, 0, 0, 0), (other, 0, 0));

        // Reserving top=28, bottom=72 adds onto other reservations without touching left/right.
        let (work, at, ab) = adjust_work_area(mon, other, 0, 0, 28, 72);
        assert_eq!((work, at, ab), (RECT { left: 80, top: 48, right: 1800, bottom: 1108 }, 28, 72));

        // Re-applying the same reservation is a fixed point (no redundant SPI_SETWORKAREA).
        assert_eq!(adjust_work_area(mon, work, at, ab, 28, 72), (work, 28, 72));

        // Resizing dock from 72 -> 90 only shifts our share; other reservations stay intact.
        let (work2, at, ab) = adjust_work_area(mon, work, at, ab, 28, 90);
        assert_eq!((work2, at, ab), (RECT { left: 80, top: 48, right: 1800, bottom: 1090 }, 28, 90));

        // Releasing (0, 0) restores the other reservations exactly.
        assert_eq!(adjust_work_area(mon, work2, at, ab, 0, 0), (other, 0, 0));

        // Shell restart wipes rcWork back to full monitor while we remember (28, 90): re-applies cleanly!
        let (recovered, at, ab) = adjust_work_area(mon, mon, 28, 90, 28, 90);
        assert_eq!((recovered, at, ab), (RECT { left: 0, top: 28, right: 1920, bottom: 1110 }, 28, 90));

        // Non-zero origin monitor + oversized insets stay valid (non-inverted).
        let offset = RECT { left: 100, top: 50, right: 1100, bottom: 850 };
        let (clamped, _, _) = adjust_work_area(offset, offset, 0, 0, 2000, 500);
        assert!(clamped.bottom > clamped.top);
    }

    #[test]
    fn rescue_skips_when_no_explorer_taskbar() {
        assert_eq!(should_rescue_explorer(true, Some(1), true, false), None);
        assert_eq!(should_rescue_explorer(false, None, false, true), None);
        assert_eq!(should_rescue_explorer(true, Some(2), false, true), Some(2));
        assert_eq!(should_rescue_explorer(false, None, true, true), Some(0));
    }
}
