//! Standing in for the Windows taskbar, and giving it back exactly as it was.

use crate::wnd::{Id, WM_APPBAR};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{channel, Sender};
use std::thread::JoinHandle;
use std::time::Duration;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Set while the taskbar is hidden, so crash handlers know there is something to undo.
static HIDDEN: AtomicBool = AtomicBool::new(false);

fn data(hwnd: HWND) -> APPBARDATA {
    APPBARDATA { cbSize: size_of::<APPBARDATA>() as u32, hWnd: hwnd, uCallbackMessage: WM_APPBAR, ..Default::default() }
}

fn tray() -> HWND {
    unsafe { FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()).unwrap_or_default() }
}

fn each_taskbar(f: impl Fn(HWND)) {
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

pub fn state() -> u32 {
    unsafe { SHAppBarMessage(ABM_GETSTATE, &mut data(tray())) as u32 }
}

fn set_state(s: u32) {
    let mut d = data(tray());
    d.lParam = LPARAM(s as isize);
    unsafe { SHAppBarMessage(ABM_SETSTATE, &mut d) };
}

fn show_all(on: bool) {
    each_taskbar(|h| unsafe {
        let _ = ShowWindow(h, if on { SW_SHOWNA } else { SW_HIDE });
    });
}

/// Requests to Explorer. It can take seconds to answer while it rearranges the desktop, so they
/// run in order on their own thread and the UI never waits.
enum Ask {
    Hide,
    Peek,
    Restore(u32),
    /// Reserve this many pixels along an edge of a monitor; zero releases it.
    Reserve { bar: isize, edge: u32, monitor: RECT, px: i32 },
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
        HIDDEN.store(true, Relaxed);
        self.ask(Ask::Hide);
    }

    /// Lets the real taskbar slide in for access to tray icons.
    pub fn peek(&self) {
        self.ask(Ask::Peek);
    }

    pub fn restore(&self, state: u32) {
        self.ask(Ask::Restore(state));
    }

    /// Keeps maximised windows out of `px` pixels along the edge that belongs to `id`.
    pub fn reserve(&self, bar: HWND, id: Id, monitor: RECT, px: i32) {
        self.ask(Ask::Reserve { bar: bar.0 as isize, edge: if id == Id::Bar { ABE_TOP } else { ABE_BOTTOM }, monitor, px });
    }

    /// Waits until Explorer has dealt with everything asked so far; nothing can be asked after.
    pub fn finish(&mut self) {
        self.asks = None;
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run(a: Ask, active: &mut Vec<isize>) {
    match a {
        Ask::Hide => {
            // Auto-hide first, so the taskbar gives up its screen space. Explorer answers that by
            // showing the window again a moment later, so hiding it takes a few tries.
            let fresh = state() & ABS_AUTOHIDE == 0;
            if fresh {
                set_state(ABS_AUTOHIDE);
            }
            show_all(false);
            for _ in 0..if fresh { 8 } else { 0 } {
                std::thread::sleep(Duration::from_millis(50));
                show_all(false);
            }
        }
        Ask::Peek => show_all(true),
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

/// Explorer shows the taskbar again on its own at times.
pub fn is_showing() -> bool {
    unsafe { IsWindowVisible(tray()).as_bool() }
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
    HIDDEN.store(false, Relaxed);
    show_all(true);
    set_state(state);
}

/// Puts the taskbar back whatever state things are in, going by what was saved before we hid it.
/// Used for crashes, failed starts, the end of the session and `--restore`.
pub fn rescue(force: bool) {
    let mut cfg = crate::config::Config::load();
    let saved = cfg.taskbar.take();
    if HIDDEN.swap(false, Relaxed) || saved.is_some() || force {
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
