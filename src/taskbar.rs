//! Standing in for the Windows taskbar, and giving it back exactly as it was.

use crate::wnd::{Id, WM_APPBAR};
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering::Relaxed, Ordering::SeqCst};
use std::sync::mpsc::{channel, Sender};
use std::thread::JoinHandle;
use std::time::Duration;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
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

/// Explorer's own, not the one that we put in front of it.
pub fn tray() -> HWND {
    let mut h = HWND::default();
    let mut prev = None;
    while let Ok(next) = unsafe { FindWindowExW(None, prev, w!("Shell_TrayWnd"), PCWSTR::null()) } {
        if !crate::tray::is_ours(next) {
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
        let t = tray();
        if !t.is_invalid() {
            f(t);
        }
        let mut prev = None;
        while let Ok(h) = FindWindowExW(None, prev, w!("Shell_SecondaryTrayWnd"), PCWSTR::null()) {
            f(h);
            prev = Some(h);
        }
    }
}

fn is_taskbar_window(hwnd: HWND) -> bool {
    if crate::tray::is_ours(hwnd) {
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
    if crate::managed::active() {
        return;
    }
    PEEKING.store(false, SeqCst);
    HIDDEN.store(true, SeqCst);
    each_taskbar(|h| unsafe {
        let _ = ShowWindowAsync(h, SW_HIDE);
    });
}

/// Watches for Explorer re-showing any taskbar window and hides it at once (except during tray peek).
/// Must be called on the UI thread (which runs the message loop).
pub fn watch(on: bool) {
    if cfg!(feature = "snapshot") || crate::managed::active() {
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

/// Requests to Explorer. It can take seconds to answer while it rearranges the desktop, so they
/// run in order on their own thread and the UI never waits.
enum Ask {
    Hide,
    /// Shows the taskbar, then puts the keyboard in its notification area.
    Peek,
    Restore(u32),
    /// Reserve this many pixels along an edge of a monitor; zero releases it.
    Reserve { bar: isize, edge: u32, monitor: RECT, px: i32 },
    /// Answers once everything before it is done.
    Flush(Sender<()>),
}

pub struct Shell {
    asks: Option<Sender<Ask>>,
    thread: Option<JoinHandle<()>>,
}

impl Shell {
    pub fn new() -> Self {
        let (asks, rx) = channel();
        let thread = std::thread::Builder::new().name("shell".into()).stack_size(128 << 10).spawn(move || {
            let mut active = vec![];
            rx.into_iter().for_each(|a| run(a, &mut active));
        });
        Self { asks: Some(asks), thread: thread.ok() }
    }

    fn ask(&self, a: Ask) {
        if let Some(t) = &self.asks {
            let _ = t.send(a);
        }
    }

    pub fn hide(&self) {
        if crate::managed::active() {
            return;
        }
        PEEKING.store(false, SeqCst);
        HIDDEN.store(true, SeqCst);
        self.ask(Ask::Hide);
    }

    /// Lets the real taskbar slide in for access to tray icons.
    pub fn peek(&self) {
        if crate::managed::active() {
            return;
        }
        PEEKING.store(true, SeqCst);
        self.ask(Ask::Peek);
    }

    pub fn restore(&self, state: u32) {
        if crate::managed::active() {
            return;
        }
        PEEKING.store(false, SeqCst);
        self.ask(Ask::Restore(state));
    }

    /// Keeps maximised windows out of `px` pixels along the edge that belongs to `id`.
    pub fn reserve(&self, bar: HWND, id: Id, monitor: RECT, px: i32) {
        if crate::managed::active() {
            return;
        }
        self.ask(Ask::Reserve { bar: bar.0 as isize, edge: if id == Id::Bar { ABE_TOP } else { ABE_BOTTOM }, monitor, px });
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

fn run(a: Ask, active: &mut Vec<isize>) {
    match a {
        Ask::Hide => {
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
            PEEKING.store(true, SeqCst);
            show_all(true);
            crate::hooks::tap(&[VK_LWIN, VK_B]);
        }
        Ask::Flush(tx) => drop(tx.send(())),
        Ask::Restore(s) => restore(s),
        Ask::Reserve { bar, edge, monitor, px } => {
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
                d.uEdge = edge;
                d.rc = monitor;
                // Other bars may push us along the axis; keep the thickness we asked for.
                if edge == ABE_TOP {
                    d.rc.bottom = d.rc.top + px;
                    SHAppBarMessage(ABM_QUERYPOS, &mut d);
                    d.rc.bottom = d.rc.top + px;
                } else {
                    d.rc.top = d.rc.bottom - px;
                    SHAppBarMessage(ABM_QUERYPOS, &mut d);
                    d.rc.top = d.rc.bottom - px;
                }
                SHAppBarMessage(ABM_SETPOS, &mut d);
            }
        }
    }
}

/// Starts the desktop's icons `px` further down, out from under the bar, without taking that space
/// from windows. Explorer undoes it whenever the desktop is rearranged, so this is called again and
/// again; most of the time there is nothing to do.
pub fn lower_icons(px: i32) {
    if cfg!(feature = "snapshot") || crate::managed::active() {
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
    if crate::managed::active() {
        return;
    }
    crate::tray::stop();
    let mut cfg = crate::config::Config::load();
    let saved = cfg.taskbar.take();
    PEEKING.store(false, SeqCst);
    lower_icons(0);
    if HIDDEN.swap(false, SeqCst) || saved.is_some() || force {
        restore(saved.unwrap_or(0));
    }
    if saved.is_some() {
        cfg.save();
    }
}

pub fn class(hwnd: HWND) -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}
