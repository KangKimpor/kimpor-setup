//! Window snapping, monitor moves, `Win+Home` minimize-others, `Win+T` window cycling, and `DisplaySwitch.exe` (`Win+P`) for
//! shell mode (when no Explorer owns the shell window).
//!
//! Geometry, DPI scaling, DWM invisible-frame compensation, cycling, and `Win+Home` restore filtering are pure and unit-tested
//! without moving any real window.

use std::sync::{Mutex, OnceLock, mpsc};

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
    /// Visible window bounds (`DWMWA_EXTENDED_FRAME_BOUNDS` when available, else `GetWindowRect`).
    pub rect: WorkRect,
    /// Normal (restored) rectangle from `WINDOWPLACEMENT::rcNormalPosition` (#14).
    pub normal: WorkRect,
    pub dpi: u32,
    pub maximized: bool,
    pub minimized: bool,
    /// Whether the window has `WS_THICKFRAME`: non-resizable windows are only moved, never resized (#13).
    pub resizable: bool,
    /// Whether the window is full screen on its monitor: never snapped (#13).
    pub fullscreen: bool,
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
    /// Move only (keep width/height) for non-resizable windows (#13).
    MoveOnly(i32, i32),
    MoveAndMaximize(WorkRect),
    Maximize,
    Restore,
    Minimize,
    None,
}

/// Tolerance in physical px when matching a window rectangle against a half/quarter snap slot.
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MonitorWork {
    pub work: WorkRect,
    pub dpi: u32,
}

fn sorted_monitors(monitors: &[MonitorWork]) -> Vec<MonitorWork> {
    let mut out: Vec<MonitorWork> = monitors.iter().copied().filter(|m| m.work.is_valid()).collect();
    out.sort_by_key(|m| (m.work.left, m.work.top));
    out
}

fn monitor_index(sorted: &[MonitorWork], current: WorkRect) -> Option<usize> {
    sorted.iter().position(|m| m.work.approx_eq(current, 4)).or_else(|| {
        let cx = current.left + current.width() / 2;
        let cy = current.top + current.height() / 2;
        sorted.iter().position(|m| cx >= m.work.left && cx < m.work.right && cy >= m.work.top && cy < m.work.bottom)
    })
}

fn neighbor_monitor(sorted: &[MonitorWork], current: WorkRect, dir: i32) -> Option<MonitorWork> {
    if sorted.len() < 2 {
        return None;
    }
    let idx = monitor_index(sorted, current)?;
    let n = sorted.len() as i32;
    let next = (idx as i32 + dir).rem_euclid(n) as usize;
    (next != idx).then_some(sorted[next])
}

/// Scales a rectangle's size by `to_dpi / from_dpi` (#14).
pub fn scale_for_dpi(rect: WorkRect, from_dpi: u32, to_dpi: u32) -> WorkRect {
    if from_dpi == 0 || to_dpi == 0 || from_dpi == to_dpi {
        return rect;
    }
    let w = ((rect.width() as i64 * to_dpi as i64) + (from_dpi as i64 / 2)) / from_dpi as i64;
    let h = ((rect.height() as i64 * to_dpi as i64) + (from_dpi as i64 / 2)) / from_dpi as i64;
    WorkRect::new(rect.left, rect.top, rect.left + w as i32, rect.top + h as i32)
}

/// Expands `desired` (visible frame) outward to compensate for invisible DWM borders (`outer` vs `frame`) (#14).
pub fn compensate_frame(desired: WorkRect, outer: WorkRect, frame: WorkRect) -> WorkRect {
    let dl = frame.left - outer.left;
    let dt = frame.top - outer.top;
    let dr = outer.right - frame.right;
    let db = outer.bottom - frame.bottom;
    WorkRect::new(desired.left - dl, desired.top - dt, desired.right + dr, desired.bottom + db)
}

fn fit_into(rect: WorkRect, from: WorkRect, from_dpi: u32, to: MonitorWork) -> WorkRect {
    let scaled = scale_for_dpi(rect, from_dpi, to.dpi);
    let w = scaled.width().max(100).min(to.work.width());
    let h = scaled.height().max(80).min(to.work.height());
    let dx = ((rect.left - from.left).max(0) as i64 * to.dpi.max(1) as i64 / from_dpi.max(1) as i64) as i32;
    let dy = ((rect.top - from.top).max(0) as i64 * to.dpi.max(1) as i64 / from_dpi.max(1) as i64) as i32;
    let left = (to.work.left + dx).min(to.work.right - w).max(to.work.left);
    let top = (to.work.top + dy).min(to.work.bottom - h).max(to.work.top);
    WorkRect::new(left, top, left + w, top + h)
}

fn place_or_move(state: WindowState, target: WorkRect) -> SnapDecision {
    if state.resizable {
        SnapDecision::Place(target)
    } else {
        SnapDecision::MoveOnly(target.left, target.top)
    }
}

/// Pure window-snap decision for `Win+Arrows` and `Win+Shift+Arrows` (#13, #14).
pub fn plan(state: WindowState, work: WorkRect, monitors: &[MonitorWork], action: SnapAction) -> SnapDecision {
    if !work.is_valid() || state.fullscreen {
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
            if !state.resizable {
                let target = if at_lh {
                    neighbor_monitor(&sorted, work, -1).map(|m| m.work).unwrap_or(work)
                } else {
                    work
                };
                return SnapDecision::MoveOnly(target.left, r.top.max(target.top).min(target.bottom - r.height().min(target.height())));
            }
            if at_tr {
                place_or_move(state, top_left(work))
            } else if at_br {
                place_or_move(state, bottom_left(work))
            } else if at_lh || at_tl || at_bl {
                if let Some(prev) = neighbor_monitor(&sorted, work, -1) {
                    if at_tl {
                        place_or_move(state, top_right(prev.work))
                    } else if at_bl {
                        place_or_move(state, bottom_right(prev.work))
                    } else {
                        place_or_move(state, right_half(prev.work))
                    }
                } else {
                    place_or_move(state, left_half(work))
                }
            } else {
                place_or_move(state, left_half(work))
            }
        }
        SnapAction::Right => {
            if !state.resizable {
                let target = if r.right >= work.right - SNAP_TOL {
                    neighbor_monitor(&sorted, work, 1).map(|m| m.work).unwrap_or(work)
                } else {
                    work
                };
                let left = (target.right - r.width()).max(target.left);
                return SnapDecision::MoveOnly(left, r.top.max(target.top).min(target.bottom - r.height().min(target.height())));
            }
            if at_tl {
                place_or_move(state, top_right(work))
            } else if at_bl {
                place_or_move(state, bottom_right(work))
            } else if at_rh || at_tr || at_br {
                if let Some(next) = neighbor_monitor(&sorted, work, 1) {
                    if at_tr {
                        place_or_move(state, top_left(next.work))
                    } else if at_br {
                        place_or_move(state, bottom_left(next.work))
                    } else {
                        place_or_move(state, left_half(next.work))
                    }
                } else {
                    place_or_move(state, right_half(work))
                }
            } else {
                place_or_move(state, right_half(work))
            }
        }
        SnapAction::Up => {
            if state.minimized {
                SnapDecision::Restore
            } else if !state.resizable || state.maximized {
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
            if state.maximized && state.resizable {
                SnapDecision::MoveAndMaximize(prev.work)
            } else {
                let src = if state.maximized && state.normal.is_valid() { state.normal } else { r };
                place_or_move(state, fit_into(src, work, state.dpi, prev))
            }
        }
        SnapAction::MoveMonitorRight => {
            let Some(next) = neighbor_monitor(&sorted, work, 1) else {
                return SnapDecision::None;
            };
            if state.maximized && state.resizable {
                SnapDecision::MoveAndMaximize(next.work)
            } else {
                let src = if state.maximized && state.normal.is_valid() { state.normal } else { r };
                place_or_move(state, fit_into(src, work, state.dpi, next))
            }
        }
        SnapAction::StretchVertical => {
            if !state.resizable || state.maximized || state.minimized {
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

/// Pure cycling helper for `Win+T`: given stably ordered taskbar windows, returns the next window after `current_fg`.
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

/// Identity of a window minimized by `Win+Home` (#15).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SavedMin {
    pub hwnd: isize,
    pub pid: u32,
    pub desktop: u64,
}

/// Pure partition for `Win+Home` restore (#15):
/// returns `(to_restore, to_keep)`. Dead windows or reused PIDs are dropped; windows on another
/// virtual desktop are kept for later; matching minimized windows on `current_desktop` are restored.
pub fn partition_saved_min(
    saved: &[SavedMin],
    current_desktop: u64,
    inspect: impl Fn(isize) -> Option<(u32, bool)>,
) -> (Vec<isize>, Vec<SavedMin>) {
    let mut restore = Vec::new();
    let mut keep = Vec::new();
    for &entry in saved {
        let Some((pid, iconic)) = inspect(entry.hwnd) else {
            continue; // window gone
        };
        if pid != entry.pid {
            continue; // handle recycled by another process
        }
        if !iconic {
            continue; // user already restored it
        }
        if entry.desktop != current_desktop {
            keep.push(entry);
        } else {
            restore.push(entry.hwnd);
        }
    }
    (restore, keep)
}

/// Single ordered worker for all snap requests so rapid chords run in exact key order (#13).
pub fn enqueue_snap(hwnd: isize, action: SnapAction) {
    static TX: OnceLock<Option<mpsc::Sender<(isize, SnapAction)>>> = OnceLock::new();
    let tx = TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<(isize, SnapAction)>();
        let spawned = std::thread::Builder::new().name("rf-snap".into()).spawn(move || {
            while let Ok((h, act)) = rx.recv() {
                let _ = snap_window(h, act);
            }
        });
        match spawned {
            Ok(_) => Some(tx),
            Err(e) => {
                log::warn!("snap: worker failed to start: {e}");
                None
            }
        }
    });
    if let Some(tx) = tx.as_ref() {
        let _ = tx.send((hwnd, action));
    }
}

/// Performs `action` on the specified `hwnd` captured at key-press time (#13, #14).
pub fn snap_window(hwnd: isize, action: SnapAction) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow};
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::HiDpi::GetDpiForWindow;
    use windows::Win32::UI::WindowsAndMessaging::{
        GWL_STYLE, GetClassNameW, GetWindowLongPtrW, GetWindowPlacement,
        GetWindowThreadProcessId, IsIconic, IsWindow, IsZoomed, WINDOWPLACEMENT, WS_THICKFRAME,
    };

    if hwnd == 0 {
        return false;
    }
    let h = HWND(hwnd as *mut _);
    if !unsafe { IsWindow(Some(h)).as_bool() } {
        return false;
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    if pid == 0 || pid == unsafe { GetCurrentProcessId() } {
        return false;
    }
    if crate::desktop::cover::is_cover(hwnd) {
        return false;
    }
    let mut class = [0u16; 128];
    let n = unsafe { GetClassNameW(h, &mut class) };
    let class = String::from_utf16_lossy(&class[..n.max(0) as usize]);
    if crate::dock::fullscreen::is_shell_class(&class) {
        return false;
    }
    let Some((outer, frame)) = measure(h) else { return false };
    let mut wp = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
    let normal = if unsafe { GetWindowPlacement(h, &mut wp) }.is_ok() {
        let nr = wp.rcNormalPosition;
        WorkRect::new(nr.left, nr.top, nr.right, nr.bottom)
    } else {
        frame
    };
    let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    if !unsafe { GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut mi) }.as_bool() {
        return false;
    }
    let mon_full = crate::dock::layout::Rect::new(mi.rcMonitor.left, mi.rcMonitor.top, mi.rcMonitor.right, mi.rcMonitor.bottom);
    let fg_info = crate::dock::fullscreen::window_info(h);
    let fullscreen = crate::dock::fullscreen::is_fullscreen(fg_info.as_ref(), mon_full);
    let style = unsafe { GetWindowLongPtrW(h, GWL_STYLE) } as u32;
    let dpi = unsafe { GetDpiForWindow(h) }.max(96);
    let work = WorkRect::new(mi.rcWork.left, mi.rcWork.top, mi.rcWork.right, mi.rcWork.bottom);
    let monitors: Vec<MonitorWork> = crate::dock::monitors::displays()
        .into_iter()
        .map(|d| MonitorWork {
            work: WorkRect::new(d.info.work.left, d.info.work.top, d.info.work.right, d.info.work.bottom),
            dpi: d.info.dpi.max(96),
        })
        .collect();
    let state = WindowState {
        rect: frame,
        normal,
        dpi,
        maximized: unsafe { IsZoomed(h) }.as_bool(),
        minimized: unsafe { IsIconic(h) }.as_bool(),
        resizable: (style & WS_THICKFRAME.0) != 0,
        fullscreen,
    };
    let decision = plan(state, work, &monitors, action);
    apply_decision(h, outer, frame, state.maximized || state.minimized, decision)
}

/// The window's rectangle and the part of it that is seen (without the invisible resize borders).
fn measure(h: windows::Win32::Foundation::HWND) -> Option<(WorkRect, WorkRect)> {
    use windows::Win32::Foundation::RECT;
    use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
    let mut outer = RECT::default();
    unsafe { GetWindowRect(h, &mut outer) }.ok()?;
    let mut frame = outer;
    let _ = unsafe { DwmGetWindowAttribute(h, DWMWA_EXTENDED_FRAME_BOUNDS, (&mut frame as *mut RECT).cast(), size_of::<RECT>() as u32) };
    let rect = |r: RECT| WorkRect::new(r.left, r.top, r.right, r.bottom);
    Some((rect(outer), rect(frame)))
}

/// Brings a maximized or minimized window back to its normal size and measures it again: a maximized window hangs over the
/// screen's edges on all four sides, so its borders say nothing about the normal one's (the title bar would end up above the screen).
/// Runs on the snap worker; a program that does not answer is given up on after a moment.
fn restore_and_measure(h: windows::Win32::Foundation::HWND) -> Option<(WorkRect, WorkRect)> {
    use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsZoomed, SW_RESTORE, ShowWindowAsync};
    unsafe {
        let _ = ShowWindowAsync(h, SW_RESTORE);
        for _ in 0..30 {
            if !IsZoomed(h).as_bool() && !IsIconic(h).as_bool() {
                return measure(h);
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    None
}

fn apply_decision(
    h: windows::Win32::Foundation::HWND,
    outer: WorkRect,
    frame: WorkRect,
    restore_first: bool,
    decision: SnapDecision,
) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        SW_MAXIMIZE, SW_RESTORE, SW_SHOWMINNOACTIVE, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOSIZE,
        SWP_NOZORDER, SetWindowPos, ShowWindowAsync,
    };
    let moves = matches!(decision, SnapDecision::Place(_) | SnapDecision::MoveOnly(..) | SnapDecision::MoveAndMaximize(_));
    let (outer, frame) = if moves && restore_first {
        match restore_and_measure(h) {
            Some(m) => m,
            None => return false,
        }
    } else {
        (outer, frame)
    };
    unsafe {
        match decision {
            SnapDecision::Place(t) => {
                let adj = compensate_frame(t, outer, frame);
                SetWindowPos(h, None, adj.left, adj.top, adj.width(), adj.height(), SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS).is_ok()
            }
            SnapDecision::MoveOnly(x, y) => {
                let dl = frame.left - outer.left;
                let dt = frame.top - outer.top;
                SetWindowPos(h, None, x - dl, y - dt, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS).is_ok()
            }
            SnapDecision::MoveAndMaximize(t) => {
                let adj = compensate_frame(t, outer, frame);
                let ok = SetWindowPos(h, None, adj.left, adj.top, adj.width(), adj.height(), SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS).is_ok();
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

static HOME_MINIMIZED: Mutex<Vec<SavedMin>> = Mutex::new(Vec::new());

/// `Win+Home`: minimizes all other visible minimizable windows except the active foreground window,
/// or restores the ones minimized on this desktop (matching window, PID and virtual desktop) (#15).
pub fn toggle_minimize_others() -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId, IsIconic, IsWindow, SW_SHOWMINNOACTIVE,
        SW_SHOWNOACTIVATE, ShowWindowAsync,
    };
    use crate::desktop::showdesktop::{SystemOps, WindowOps};

    let desktop = crate::vdesk::current_desktop();
    let mut saved = HOME_MINIMIZED.lock().unwrap_or_else(|e| e.into_inner());
    let (to_restore, keep) = partition_saved_min(&saved, desktop, |h| {
        let w = HWND(h as *mut _);
        if !unsafe { IsWindow(Some(w)).as_bool() } {
            return None;
        }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(w, Some(&mut pid)) };
        (pid != 0).then_some((pid, unsafe { IsIconic(w).as_bool() }))
    });
    if !to_restore.is_empty() {
        *saved = keep;
        drop(saved);
        for h in to_restore.into_iter().rev() {
            unsafe {
                let _ = ShowWindowAsync(HWND(h as *mut _), SW_SHOWNOACTIVATE);
            }
        }
        return true;
    }
    *saved = keep;
    let fg = unsafe { GetForegroundWindow() }.0 as isize;
    if fg == 0 {
        return false;
    }
    let to_min: Vec<SavedMin> = SystemOps
        .z_order()
        .into_iter()
        .filter(|w| w.hwnd != fg && w.visible && !w.cloaked && !w.tool_window && w.minimizable && !w.minimized && !w.ours && !w.shell && !w.speck)
        .filter_map(|w| {
            let mut pid = 0u32;
            unsafe { GetWindowThreadProcessId(HWND(w.hwnd as *mut _), Some(&mut pid)) };
            (pid != 0).then_some(SavedMin { hwnd: w.hwnd, pid, desktop })
        })
        .collect();
    if to_min.is_empty() {
        return false;
    }
    saved.extend_from_slice(&to_min);
    drop(saved);
    for entry in to_min {
        unsafe {
            let _ = ShowWindowAsync(HWND(entry.hwnd as *mut _), SW_SHOWMINNOACTIVE);
        }
    }
    true
}

/// Launches `DisplaySwitch.exe` for `Win+P`.
pub fn open_display_switch() -> bool {
    let exe = display_switch_path(&crate::startup::system::windows_dir());
    std::process::Command::new(exe).spawn().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const M1: MonitorWork = MonitorWork { work: WorkRect::new(0, 0, 1920, 1040), dpi: 96 };
    const M2: MonitorWork = MonitorWork { work: WorkRect::new(1920, 0, 3840, 1040), dpi: 144 };

    fn normal(r: WorkRect) -> WindowState {
        WindowState { rect: r, normal: r, dpi: 96, maximized: false, minimized: false, resizable: true, fullscreen: false }
    }

    #[test]
    fn snap_left_and_right_cover_halves_and_cross_monitors() {
        let win = normal(WorkRect::new(200, 150, 1200, 800));
        assert_eq!(plan(win, M1.work, &[M1], SnapAction::Left), SnapDecision::Place(WorkRect::new(0, 0, 960, 1040)));
        assert_eq!(plan(win, M1.work, &[M1], SnapAction::Right), SnapDecision::Place(WorkRect::new(960, 0, 1920, 1040)));
        let lh = normal(WorkRect::new(0, 0, 960, 1040));
        assert_eq!(plan(lh, M1.work, &[M2, M1], SnapAction::Left), SnapDecision::Place(WorkRect::new(2880, 0, 3840, 1040)));
        let rh = normal(WorkRect::new(960, 0, 1920, 1040));
        assert_eq!(plan(rh, M1.work, &[M1, M2], SnapAction::Right), SnapDecision::Place(WorkRect::new(1920, 0, 2880, 1040)));
    }

    #[test]
    fn fullscreen_and_non_resizable_windows_obey_windows_rules() {
        let fs = WindowState { fullscreen: true, ..normal(M1.work) };
        assert_eq!(plan(fs, M1.work, &[M1], SnapAction::Left), SnapDecision::None);
        assert_eq!(plan(fs, M1.work, &[M1], SnapAction::Down), SnapDecision::None);

        let fixed = WindowState { resizable: false, ..normal(WorkRect::new(200, 100, 600, 400)) };
        assert_eq!(plan(fixed, M1.work, &[M1], SnapAction::Left), SnapDecision::MoveOnly(0, 100));
        assert_eq!(plan(fixed, M1.work, &[M1], SnapAction::Up), SnapDecision::None);
        assert_eq!(plan(fixed, M1.work, &[M1], SnapAction::StretchVertical), SnapDecision::None);
    }

    #[test]
    fn dpi_scaling_and_dwm_frame_compensation() {
        let r = WorkRect::new(100, 100, 900, 600);
        // 96 DPI -> 144 DPI scales 800x500 to 1200x750
        assert_eq!(scale_for_dpi(r, 96, 144), WorkRect::new(100, 100, 1300, 850));
        // Invisible 7 px left/right/bottom DWM border expands outward so visible frame sits flush
        let target = WorkRect::new(0, 0, 960, 1040);
        let outer = WorkRect::new(100, 100, 900, 600);
        let frame = WorkRect::new(107, 100, 893, 593);
        assert_eq!(compensate_frame(target, outer, frame), WorkRect::new(-7, 0, 967, 1047));
    }

    #[test]
    fn move_monitor_uses_normal_rect_and_dpi() {
        let max = WindowState {
            rect: M1.work,
            normal: WorkRect::new(100, 100, 900, 600),
            dpi: 96,
            maximized: true,
            minimized: false,
            resizable: true,
            fullscreen: false,
        };
        assert_eq!(plan(max, M1.work, &[M1, M2], SnapAction::MoveMonitorRight), SnapDecision::MoveAndMaximize(M2.work));
        let fixed_max = WindowState { resizable: false, ..max };
        assert_eq!(
            plan(fixed_max, M1.work, &[M1, M2], SnapAction::MoveMonitorRight),
            SnapDecision::MoveOnly(2070, 150)
        );
    }

    #[test]
    fn saved_min_restores_only_same_pid_and_desktop_and_keeps_other_desktops() {
        let saved = [
            SavedMin { hwnd: 1, pid: 10, desktop: 1 }, // matches -> restore
            SavedMin { hwnd: 2, pid: 20, desktop: 2 }, // other desktop -> keep
            SavedMin { hwnd: 3, pid: 30, desktop: 1 }, // pid recycled -> drop
            SavedMin { hwnd: 4, pid: 40, desktop: 1 }, // closed -> drop
            SavedMin { hwnd: 5, pid: 50, desktop: 1 }, // already restored -> drop
        ];
        let (restore, keep) = partition_saved_min(&saved, 1, |h| match h {
            1 => Some((10, true)),
            2 => Some((20, true)),
            3 => Some((99, true)),
            4 => None,
            5 => Some((50, false)),
            _ => None,
        });
        assert_eq!(restore, vec![1]);
        assert_eq!(keep, vec![SavedMin { hwnd: 2, pid: 20, desktop: 2 }]);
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
