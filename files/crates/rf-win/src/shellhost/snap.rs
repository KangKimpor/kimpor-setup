//! Window snapping, monitor moves, `Win+Home` minimize-others, `Win+T` window cycling, and `DisplaySwitch.exe` (`Win+P`) for
//! shell mode (when no Explorer owns the shell window).
//!
//! Geometry and cycling decisions are pure ([`plan`], [`next_cycle_window`], [`display_switch_path`]) and unit-tested without
//! moving any real window.

use std::sync::Mutex;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorkRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl WorkRect {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self { left, top, right, bottom }
    }

    pub const fn width(self) -> i32 {
        self.right - self.left
    }

    pub const fn height(self) -> i32 {
        self.bottom - self.top
    }

    pub const fn is_valid(self) -> bool {
        self.right > self.left && self.bottom > self.top
    }

    pub fn approx_eq(self, other: Self, tol: i32) -> bool {
        (self.left - other.left).abs() <= tol
            && (self.top - other.top).abs() <= tol
            && (self.right - other.right).abs() <= tol
            && (self.bottom - other.bottom).abs() <= tol
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WindowState {
    pub rect: WorkRect,
    pub maximized: bool,
    pub minimized: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapAction {
    Left,
    Right,
    Up,
    Down,
    MoveMonitorLeft,
    MoveMonitorRight,
    StretchVertical,
    RestoreOrMinimize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapDecision {
    Place(WorkRect),
    MoveAndMaximize(WorkRect),
    Maximize,
    Restore,
    Minimize,
    None,
}

/// Tolerance in physical px when matching a window rectangle against a half/quarter snap slot
/// (accounts for invisible DWM resize borders).
const SNAP_TOL: i32 = 12;

fn left_half(w: WorkRect) -> WorkRect {
    let mid = w.left + w.width() / 2;
    WorkRect::new(w.left, w.top, mid, w.bottom)
}

fn right_half(w: WorkRect) -> WorkRect {
    let mid = w.left + w.width() / 2;
    WorkRect::new(mid, w.top, w.right, w.bottom)
}

fn top_left(w: WorkRect) -> WorkRect {
    let mx = w.left + w.width() / 2;
    let my = w.top + w.height() / 2;
    WorkRect::new(w.left, w.top, mx, my)
}

fn top_right(w: WorkRect) -> WorkRect {
    let mx = w.left + w.width() / 2;
    let my = w.top + w.height() / 2;
    WorkRect::new(mx, w.top, w.right, my)
}

fn bottom_left(w: WorkRect) -> WorkRect {
    let mx = w.left + w.width() / 2;
    let my = w.top + w.height() / 2;
    WorkRect::new(w.left, my, mx, w.bottom)
}

fn bottom_right(w: WorkRect) -> WorkRect {
    let mx = w.left + w.width() / 2;
    let my = w.top + w.height() / 2;
    WorkRect::new(mx, my, w.right, w.bottom)
}

fn sorted_monitors(monitors: &[WorkRect]) -> Vec<WorkRect> {
    let mut out: Vec<WorkRect> = monitors.iter().copied().filter(|m| m.is_valid()).collect();
    out.sort_by_key(|m| (m.left, m.top));
    out
}

fn monitor_index(sorted: &[WorkRect], current: WorkRect) -> Option<usize> {
    sorted.iter().position(|m| m.approx_eq(current, 4)).or_else(|| {
        let cx = current.left + current.width() / 2;
        let cy = current.top + current.height() / 2;
        sorted.iter().position(|m| cx >= m.left && cx < m.right && cy >= m.top && cy < m.bottom)
    })
}

fn neighbor_monitor(sorted: &[WorkRect], current: WorkRect, dir: i32) -> Option<WorkRect> {
    if sorted.len() < 2 {
        return None;
    }
    let idx = monitor_index(sorted, current)?;
    let n = sorted.len() as i32;
    let next = (idx as i32 + dir).rem_euclid(n) as usize;
    (next != idx).then_some(sorted[next])
}

fn fit_into(rect: WorkRect, from: WorkRect, to: WorkRect) -> WorkRect {
    let w = rect.width().max(100).min(to.width());
    let h = rect.height().max(80).min(to.height());
    let dx = (rect.left - from.left).max(0);
    let dy = (rect.top - from.top).max(0);
    let left = (to.left + dx).min(to.right - w).max(to.left);
    let top = (to.top + dy).min(to.bottom - h).max(to.top);
    WorkRect::new(left, top, left + w, top + h)
}

/// Pure window-snap decision for `Win+Arrows` and `Win+Shift+Arrows`.
pub fn plan(state: WindowState, work: WorkRect, monitors: &[WorkRect], action: SnapAction) -> SnapDecision {
    if !work.is_valid() {
        return SnapDecision::None;
    }
    let sorted = sorted_monitors(monitors);
    let r = state.rect;
    let at_lh = !state.maximized && r.approx_eq(left_half(work), SNAP_TOL);
    let at_rh = !state.maximized && r.approx_eq(right_half(work), SNAP_TOL);
    let at_tl = !state.maximized && r.approx_eq(top_left(work), SNAP_TOL);
    let at_tr = !state.maximized && r.approx_eq(top_right(work), SNAP_TOL);
    let at_bl = !state.maximized && r.approx_eq(bottom_left(work), SNAP_TOL);
    let at_br = !state.maximized && r.approx_eq(bottom_right(work), SNAP_TOL);

    match action {
        SnapAction::Left => {
            if at_tr {
                SnapDecision::Place(top_left(work))
            } else if at_br {
                SnapDecision::Place(bottom_left(work))
            } else if at_lh || at_tl || at_bl {
                if let Some(prev) = neighbor_monitor(&sorted, work, -1) {
                    if at_tl {
                        SnapDecision::Place(top_right(prev))
                    } else if at_bl {
                        SnapDecision::Place(bottom_right(prev))
                    } else {
                        SnapDecision::Place(right_half(prev))
                    }
                } else {
                    SnapDecision::Place(left_half(work))
                }
            } else {
                SnapDecision::Place(left_half(work))
            }
        }
        SnapAction::Right => {
            if at_tl {
                SnapDecision::Place(top_right(work))
            } else if at_bl {
                SnapDecision::Place(bottom_right(work))
            } else if at_rh || at_tr || at_br {
                if let Some(next) = neighbor_monitor(&sorted, work, 1) {
                    if at_tr {
                        SnapDecision::Place(top_left(next))
                    } else if at_br {
                        SnapDecision::Place(bottom_left(next))
                    } else {
                        SnapDecision::Place(left_half(next))
                    }
                } else {
                    SnapDecision::Place(right_half(work))
                }
            } else {
                SnapDecision::Place(right_half(work))
            }
        }
        SnapAction::Up => {
            if state.minimized {
                SnapDecision::Restore
            } else if state.maximized {
                SnapDecision::None
            } else if at_lh {
                SnapDecision::Place(top_left(work))
            } else if at_rh {
                SnapDecision::Place(top_right(work))
            } else if at_bl {
                SnapDecision::Place(left_half(work))
            } else if at_br {
                SnapDecision::Place(right_half(work))
            } else {
                SnapDecision::Maximize
            }
        }
        SnapAction::Down => {
            if state.minimized {
                SnapDecision::None
            } else if state.maximized {
                SnapDecision::Restore
            } else if at_tl {
                SnapDecision::Place(left_half(work))
            } else if at_tr {
                SnapDecision::Place(right_half(work))
            } else if at_lh {
                SnapDecision::Place(bottom_left(work))
            } else if at_rh {
                SnapDecision::Place(bottom_right(work))
            } else {
                SnapDecision::Minimize
            }
        }
        SnapAction::MoveMonitorLeft => {
            let Some(prev) = neighbor_monitor(&sorted, work, -1) else {
                return SnapDecision::None;
            };
            if state.maximized {
                SnapDecision::MoveAndMaximize(prev)
            } else {
                SnapDecision::Place(fit_into(r, work, prev))
            }
        }
        SnapAction::MoveMonitorRight => {
            let Some(next) = neighbor_monitor(&sorted, work, 1) else {
                return SnapDecision::None;
            };
            if state.maximized {
                SnapDecision::MoveAndMaximize(next)
            } else {
                SnapDecision::Place(fit_into(r, work, next))
            }
        }
        SnapAction::StretchVertical => {
            if state.maximized || state.minimized {
                SnapDecision::None
            } else {
                let left = r.left.max(work.left).min(work.right - 100);
                let right = r.right.min(work.right).max(left + 100).min(work.right);
                SnapDecision::Place(WorkRect::new(left, work.top, right, work.bottom))
            }
        }
        SnapAction::RestoreOrMinimize => {
            if state.maximized {
                SnapDecision::Restore
            } else if !state.minimized {
                SnapDecision::Minimize
            } else {
                SnapDecision::None
            }
        }
    }
}

/// Pure cycling helper for `Win+T`: given stably ordered taskbar windows, returns the next window after `current_fg`
/// (wrapping around to the first).
pub fn next_cycle_window(ordered_hwnds: &[isize], current_fg: isize) -> Option<isize> {
    if ordered_hwnds.is_empty() {
        return None;
    }
    match ordered_hwnds.iter().position(|&h| h == current_fg) {
        Some(i) => Some(ordered_hwnds[(i + 1) % ordered_hwnds.len()]),
        None => Some(ordered_hwnds[0]),
    }
}

/// Path to Windows' standalone display projection switcher (`DisplaySwitch.exe`).
pub fn display_switch_path(windows_dir: &str) -> String {
    format!("{}\\System32\\DisplaySwitch.exe", windows_dir.trim_end_matches(['\\', '/']))
}

/// Performs `action` on the foreground window (skipped for shell windows, our own process, and desktop covers).
pub fn snap_foreground(action: SnapAction) -> bool {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetClassNameW, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsZoomed,
    };

    let h = unsafe { GetForegroundWindow() };
    if h.0.is_null() {
        return false;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    if pid == 0 || pid == unsafe { GetCurrentProcessId() } {
        return false;
    }
    if crate::desktop::cover::is_cover(h.0 as isize) {
        return false;
    }
    let mut class = [0u16; 128];
    let n = unsafe { GetClassNameW(h, &mut class) };
    let class = String::from_utf16_lossy(&class[..n.max(0) as usize]);
    if crate::dock::fullscreen::is_shell_class(&class) {
        return false;
    }
    let mut r = RECT::default();
    if unsafe { GetWindowRect(h, &mut r) }.is_err() {
        return false;
    }
    let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !unsafe { GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut mi) }.as_bool() {
        return false;
    }
    let work = WorkRect::new(mi.rcWork.left, mi.rcWork.top, mi.rcWork.right, mi.rcWork.bottom);
    let monitors: Vec<WorkRect> = crate::dock::monitors::displays()
        .into_iter()
        .map(|d| WorkRect::new(d.info.work.left, d.info.work.top, d.info.work.right, d.info.work.bottom))
        .collect();
    let state = WindowState {
        rect: WorkRect::new(r.left, r.top, r.right, r.bottom),
        maximized: unsafe { IsZoomed(h) }.as_bool(),
        minimized: unsafe { IsIconic(h) }.as_bool(),
    };
    let decision = plan(state, work, &monitors, action);
    apply_decision(h, state.maximized || state.minimized, decision)
}

fn apply_decision(h: windows::Win32::Foundation::HWND, restore_first: bool, decision: SnapDecision) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        SW_MAXIMIZE, SW_RESTORE, SW_SHOWMINNOACTIVE, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos, ShowWindowAsync,
    };
    unsafe {
        match decision {
            SnapDecision::Place(t) => {
                if restore_first {
                    let _ = ShowWindowAsync(h, SW_RESTORE);
                }
                SetWindowPos(h, None, t.left, t.top, t.width(), t.height(), SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS).is_ok()
            }
            SnapDecision::MoveAndMaximize(t) => {
                let _ = ShowWindowAsync(h, SW_RESTORE);
                let ok = SetWindowPos(h, None, t.left, t.top, t.width(), t.height(), SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS).is_ok();
                let _ = ShowWindowAsync(h, SW_MAXIMIZE);
                ok
            }
            SnapDecision::Maximize => ShowWindowAsync(h, SW_MAXIMIZE).as_bool(),
            SnapDecision::Restore => ShowWindowAsync(h, SW_RESTORE).as_bool(),
            SnapDecision::Minimize => ShowWindowAsync(h, SW_SHOWMINNOACTIVE).as_bool(),
            SnapDecision::None => false,
        }
    }
}

/// Cycles to and activates the next taskbar window on the current virtual desktop (`Win+T`).
pub fn cycle_taskbar_window() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    let mut hwnds: Vec<isize> = crate::tasklist::tasks_on(false).into_iter().map(|t| t.hwnd).collect();
    hwnds.sort_unstable();
    hwnds.dedup();
    let fg = unsafe { GetForegroundWindow() }.0 as isize;
    let Some(target) = next_cycle_window(&hwnds, fg) else { return false };
    !matches!(crate::switcher::activate::activate(&mut crate::switcher::activate::Win32Ops, target), crate::switcher::activate::Outcome::Gone)
}

static HOME_MINIMIZED: Mutex<Vec<isize>> = Mutex::new(Vec::new());

/// `Win+Home`: minimizes all other visible minimizable windows except the active foreground window, or restores the ones
/// minimized by the previous `Win+Home` press.
pub fn toggle_minimize_others() -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, IsIconic, IsWindow, SW_SHOWMINNOACTIVE, SW_SHOWNOACTIVATE, ShowWindowAsync};
    use crate::desktop::showdesktop::{SystemOps, WindowOps};

    let mut saved = HOME_MINIMIZED.lock().unwrap_or_else(|e| e.into_inner());
    let still_iconic: Vec<isize> = saved
        .iter()
        .copied()
        .filter(|&h| {
            let w = HWND(h as *mut _);
            unsafe { IsWindow(Some(w)).as_bool() && IsIconic(w).as_bool() }
        })
        .collect();
    if !still_iconic.is_empty() {
        saved.clear();
        drop(saved);
        for h in still_iconic.into_iter().rev() {
            unsafe {
                let _ = ShowWindowAsync(HWND(h as *mut _), SW_SHOWNOACTIVATE);
            }
        }
        return true;
    }
    saved.clear();
    let fg = unsafe { GetForegroundWindow() }.0 as isize;
    if fg == 0 {
        return false;
    }
    let to_min: Vec<isize> = SystemOps
        .z_order()
        .into_iter()
        .filter(|w| w.hwnd != fg && w.visible && !w.cloaked && !w.tool_window && w.minimizable && !w.minimized && !w.ours && !w.shell && !w.speck)
        .map(|w| w.hwnd)
        .collect();
    if to_min.is_empty() {
        return false;
    }
    *saved = to_min.clone();
    drop(saved);
    for h in to_min {
        unsafe {
            let _ = ShowWindowAsync(HWND(h as *mut _), SW_SHOWMINNOACTIVE);
        }
    }
    true
}

/// Launches `DisplaySwitch.exe` for `Win+P`. (On Windows 11 builds where the XAML Project flyout depends on Explorer,
/// the command line flags `1..=4` still switch modes even when the UI flyout does not appear.)
pub fn open_display_switch() -> bool {
    let exe = display_switch_path(&crate::startup::system::windows_dir());
    std::process::Command::new(exe).spawn().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const M1: WorkRect = WorkRect::new(0, 0, 1920, 1040);
    const M2: WorkRect = WorkRect::new(1920, 0, 3840, 1040);

    fn normal(r: WorkRect) -> WindowState {
        WindowState { rect: r, maximized: false, minimized: false }
    }

    #[test]
    fn snap_left_and_right_cover_halves_and_cross_monitors() {
        let win = normal(WorkRect::new(200, 150, 1200, 800));
        assert_eq!(plan(win, M1, &[M1], SnapAction::Left), SnapDecision::Place(WorkRect::new(0, 0, 960, 1040)));
        assert_eq!(plan(win, M1, &[M1], SnapAction::Right), SnapDecision::Place(WorkRect::new(960, 0, 1920, 1040)));
        // Pressing Left while already on left half moves to right half of the other monitor.
        let lh = normal(WorkRect::new(0, 0, 960, 1040));
        assert_eq!(plan(lh, M1, &[M2, M1], SnapAction::Left), SnapDecision::Place(WorkRect::new(2880, 0, 3840, 1040)));
        // Pressing Right while already on right half moves to left half of the next monitor.
        let rh = normal(WorkRect::new(960, 0, 1920, 1040));
        assert_eq!(plan(rh, M1, &[M1, M2], SnapAction::Right), SnapDecision::Place(WorkRect::new(1920, 0, 2880, 1040)));
    }

    #[test]
    fn snap_up_and_down_handle_quarters_maximize_restore_and_minimize() {
        let win = normal(WorkRect::new(100, 100, 900, 700));
        assert_eq!(plan(win, M1, &[M1], SnapAction::Up), SnapDecision::Maximize);
        assert_eq!(plan(win, M1, &[M1], SnapAction::Down), SnapDecision::Minimize);
        let max = WindowState { rect: M1, maximized: true, minimized: false };
        assert_eq!(plan(max, M1, &[M1], SnapAction::Up), SnapDecision::None);
        assert_eq!(plan(max, M1, &[M1], SnapAction::Down), SnapDecision::Restore);
        let min = WindowState { rect: win.rect, maximized: false, minimized: true };
        assert_eq!(plan(min, M1, &[M1], SnapAction::Up), SnapDecision::Restore);
        // Quarter snap from halves.
        let lh = normal(WorkRect::new(0, 0, 960, 1040));
        assert_eq!(plan(lh, M1, &[M1], SnapAction::Up), SnapDecision::Place(WorkRect::new(0, 0, 960, 520)));
        assert_eq!(plan(lh, M1, &[M1], SnapAction::Down), SnapDecision::Place(WorkRect::new(0, 520, 960, 1040)));
        // DWM invisible-border tolerance (8 px).
        let lh_dwm = normal(WorkRect::new(-8, 0, 968, 1048));
        assert_eq!(plan(lh_dwm, M1, &[M1], SnapAction::Up), SnapDecision::Place(WorkRect::new(0, 0, 960, 520)));
    }

    #[test]
    fn move_monitor_stretch_vertical_and_restore_or_minimize() {
        let win = normal(WorkRect::new(200, 100, 1000, 600));
        assert_eq!(plan(win, M1, &[M1, M2], SnapAction::MoveMonitorRight), SnapDecision::Place(WorkRect::new(2120, 100, 2920, 600)));
        assert_eq!(plan(win, M1, &[M1], SnapAction::MoveMonitorRight), SnapDecision::None);
        let max = WindowState { rect: M1, maximized: true, minimized: false };
        assert_eq!(plan(max, M1, &[M1, M2], SnapAction::MoveMonitorLeft), SnapDecision::MoveAndMaximize(M2));
        assert_eq!(plan(win, M1, &[M1], SnapAction::StretchVertical), SnapDecision::Place(WorkRect::new(200, 0, 1000, 1040)));
        assert_eq!(plan(max, M1, &[M1], SnapAction::RestoreOrMinimize), SnapDecision::Restore);
        assert_eq!(plan(win, M1, &[M1], SnapAction::RestoreOrMinimize), SnapDecision::Minimize);
    }

    #[test]
    fn cycle_window_walks_stably_and_wraps() {
        assert_eq!(next_cycle_window(&[], 10), None);
        assert_eq!(next_cycle_window(&[10, 20, 30], 99), Some(10));
        assert_eq!(next_cycle_window(&[10, 20, 30], 10), Some(20));
        assert_eq!(next_cycle_window(&[10, 20, 30], 30), Some(10));
    }

    #[test]
    fn display_switch_path_uses_system32() {
        assert_eq!(display_switch_path(r"C:\Windows"), r"C:\Windows\System32\DisplaySwitch.exe");
        assert_eq!(display_switch_path(r"C:\Windows\"), r"C:\Windows\System32\DisplaySwitch.exe");
    }
}
