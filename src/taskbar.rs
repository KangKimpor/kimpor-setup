//! Standing in for the Windows taskbar, and giving it back exactly as it was.

use crate::wnd::{Id, WM_APPBAR};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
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

/// Auto-hide first, so the taskbar gives up its screen space, then hide the window itself.
pub fn hide() {
    HIDDEN.store(true, Relaxed);
    if state() & ABS_AUTOHIDE == 0 {
        set_state(ABS_AUTOHIDE);
    }
    each_taskbar(|h| unsafe {
        let _ = ShowWindow(h, SW_HIDE);
    });
}

/// Explorer shows the taskbar again on its own at times.
pub fn is_showing() -> bool {
    unsafe { IsWindowVisible(tray()).as_bool() }
}

/// Lets the real taskbar slide in for access to tray icons.
pub fn peek() {
    each_taskbar(|h| unsafe {
        let _ = ShowWindow(h, SW_SHOWNA);
    });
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
    each_taskbar(|h| unsafe {
        let _ = ShowWindow(h, SW_SHOWNA);
    });
    set_state(state);
}

/// Last-resort restore for panics and unhandled exceptions.
pub fn emergency_restore() {
    if HIDDEN.swap(false, Relaxed) {
        restore(crate::config::Config::load().taskbar.unwrap_or(0));
    }
}

pub fn class(hwnd: HWND) -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// A strip of screen that maximised windows stay out of.
pub struct Reserve {
    hwnd: HWND,
    edge: u32,
    active: bool,
}

impl Reserve {
    pub fn new(hwnd: HWND, id: Id) -> Self {
        Self { hwnd, edge: if id == Id::Bar { ABE_TOP } else { ABE_BOTTOM }, active: false }
    }

    /// Reserves `px` pixels along the edge of `monitor`; zero releases it.
    pub fn set(&mut self, monitor: RECT, px: i32) {
        unsafe {
            let mut d = data(self.hwnd);
            if px == 0 {
                self.release();
                return;
            }
            if !self.active {
                SHAppBarMessage(ABM_NEW, &mut d);
                self.active = true;
            }
            d.uEdge = self.edge;
            d.rc = monitor;
            if self.edge == ABE_TOP {
                d.rc.bottom = d.rc.top + px;
            } else {
                d.rc.top = d.rc.bottom - px;
            }
            let want = d.rc;
            SHAppBarMessage(ABM_QUERYPOS, &mut d);
            // Other bars may push us along the axis; keep the thickness we asked for.
            if self.edge == ABE_TOP {
                d.rc.bottom = d.rc.top + (want.bottom - want.top);
            } else {
                d.rc.top = d.rc.bottom - (want.bottom - want.top);
            }
            SHAppBarMessage(ABM_SETPOS, &mut d);
        }
    }

    pub fn release(&mut self) {
        if std::mem::take(&mut self.active) {
            unsafe { SHAppBarMessage(ABM_REMOVE, &mut data(self.hwnd)) };
        }
    }

    /// Explorer restarted and forgot about us.
    pub fn forget(&mut self) {
        self.active = false;
    }
}
