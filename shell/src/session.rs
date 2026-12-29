//! Windows shell session integration: Winlogon ready events, guard readiness handshake,
//! `ShellAppRuntime.exe` coexistence, work area preservation/reservation, minimized window
//! metrics (`ARW_HIDE`), and logon session LUID.
//!
//! Deliberately does NOT claim `SetTaskmanWindow` so `Ctrl+Shift+Esc` is always dispatched
//! natively by Windows (`winlogon`/`win32k`) even if our UI thread is hung.
//! All system-mutating calls are gated behind `is_real_shell`: `--preview` never calls them.

use crate::guard_core::{ShellOwner, READY_EVENT_ENV};
use std::ffi::c_void;
use std::path::Path;
use windows::core::{s, w, BOOL, HSTRING};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTOPRIMARY,
};
use windows::Win32::Security::{
    GetTokenInformation, TokenStatistics, TOKEN_QUERY, TOKEN_STATISTICS,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Threading::{
    GetCurrentProcess, OpenEventW, OpenProcessToken, SetEvent, EVENT_MODIFY_STATE,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::*;

/// Height of the Windows 11 taskbar in device-independent pixels.
pub const TASKBAR_HEIGHT_DIP: i32 = 48;

/// Tracks session-wide state modified by the real shell so it can be restored on clean exit.
#[derive(Default)]
pub struct SessionRegistration {
    pub active: bool,
    pub shell_hook_msg: u32,
    claimed_shell_window: bool,
    claimed_progman: bool,
    saved_min_metrics: Option<MINIMIZEDMETRICS>,
    /// Existing work area queried BEFORE we modified `SPI_SETWORKAREA` (never blindly the full monitor).
    saved_work_area: Option<RECT>,
    host_hwnd: HWND,
}

impl SessionRegistration {
    /// Registers the shell with Windows. Must NEVER be called in `--preview` mode.
    pub fn activate(&mut self, desktop: HWND, host: HWND) {
        if self.active {
            return;
        }
        self.active = true;
        self.host_hwnd = host;

        hide_shell_app_runtime_desktop();

        if query_shell_window_owner() == ShellOwner::None {
            self.claimed_shell_window = call_user32_set_handle(s!("SetShellWindow"), desktop);
            self.claimed_progman = call_user32_set_handle(s!("SetProgmanWindow"), desktop);
        }
        // NOTE: Do NOT call SetTaskmanWindow — keeping Taskman unclaimed ensures Ctrl+Shift+Esc
        // never routes through or depends on our UI thread being responsive.

        unsafe {
            let _ = RegisterShellHookWindow(host);
            self.shell_hook_msg = RegisterWindowMessageW(w!("SHELLHOOK"));
        }
        self.saved_min_metrics = set_minimized_metrics_hide();
        signal_winlogon_ready();
    }

    /// Reserves bottom work area on the primary monitor; `0` restores the previously saved work area.
    pub fn reserve_taskbar_area(&mut self, taskbar_height_px: i32) {
        if !self.active {
            return;
        }
        if self.saved_work_area.is_none() {
            self.saved_work_area = Some(primary_work_area_rect());
        }
        if taskbar_height_px <= 0 {
            if let Some(prev) = self.saved_work_area {
                set_work_area(prev);
            }
            return;
        }
        let mon = primary_monitor_rect();
        let base = self.saved_work_area.unwrap_or(mon);
        let work = compute_work_area_from_base(base, mon, taskbar_height_px);
        set_work_area(work);
    }

    /// Reverses only the session registrations we actually claimed.
    pub fn deactivate(&mut self) {
        if !self.active {
            return;
        }
        self.active = false;
        unsafe {
            if !self.host_hwnd.is_invalid() {
                let _ = DeregisterShellHookWindow(self.host_hwnd);
            }
        }
        if self.claimed_progman {
            let _ = call_user32_set_handle(s!("SetProgmanWindow"), HWND::default());
            self.claimed_progman = false;
        }
        if self.claimed_shell_window {
            let _ = call_user32_set_handle(s!("SetShellWindow"), HWND::default());
            self.claimed_shell_window = false;
        }
        if let Some(prev) = self.saved_min_metrics.take() {
            restore_minimized_metrics(prev);
        }
        if let Some(rect) = self.saved_work_area.take() {
            set_work_area(rect);
        }
    }
}

impl Drop for SessionRegistration {
    fn drop(&mut self) {
        self.deactivate();
    }
}

/// Signals `kimpor-guard.exe`'s named readiness event (`KIMPOR_SHELL_READY_EVENT`).
/// Must ONLY be called after Desktop and Taskbar (or Dock) have rendered successfully.
pub fn signal_guard_ready() {
    let Ok(name) = std::env::var(READY_EVENT_ENV) else {
        return;
    };
    if name.trim().is_empty() {
        return;
    }
    unsafe {
        if let Ok(h) = OpenEventW(EVENT_MODIFY_STATE, false, &HSTRING::from(name)) {
            let _ = SetEvent(h);
            let _ = CloseHandle(h);
        }
    }
}

/// Identifies which process currently owns `GetShellWindow()`.
pub fn query_shell_window_owner() -> ShellOwner {
    unsafe {
        let hwnd = GetShellWindow();
        if hwnd.is_invalid() {
            return ShellOwner::None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let exe_name = crate::util::process_exe_path(pid).and_then(|p| {
            Path::new(&p)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
        });
        ShellOwner::from_image_name(exe_name.as_deref())
    }
}

pub fn should_run_as_real_shell(preview: bool, owner: &ShellOwner) -> bool {
    !preview && matches!(owner, ShellOwner::None | ShellOwner::ShellAppRuntime)
}

pub fn is_real_shell(preview: bool) -> bool {
    if preview {
        return false;
    }
    should_run_as_real_shell(false, &query_shell_window_owner())
}

pub fn hide_shell_app_runtime_desktop() -> bool {
    unsafe {
        let hwnd = GetShellWindow();
        if hwnd.is_invalid() || !IsWindowVisible(hwnd).as_bool() {
            return false;
        }
        if query_shell_window_owner() != ShellOwner::ShellAppRuntime {
            return false;
        }
        ShowWindowAsync(hwnd, SW_HIDE).as_bool()
    }
}

pub fn signal_winlogon_ready() {
    for name in [
        w!("ShellReadyEvent"),
        w!("ShellDesktopSwitchEvent"),
        w!("msgina: ShellReadyEvent"),
    ] {
        unsafe {
            if let Ok(h) = OpenEventW(EVENT_MODIFY_STATE, false, name) {
                let _ = SetEvent(h);
                let _ = CloseHandle(h);
            }
        }
    }
}

type SetWindowHandleFn = unsafe extern "system" fn(HWND) -> BOOL;

fn call_user32_set_handle(name: windows::core::PCSTR, hwnd: HWND) -> bool {
    unsafe {
        let Ok(user32) = GetModuleHandleW(w!("user32.dll")) else {
            return false;
        };
        let Some(proc) = GetProcAddress(user32, name) else {
            return false;
        };
        let f: SetWindowHandleFn = std::mem::transmute(proc);
        f(hwnd).as_bool()
    }
}

fn set_minimized_metrics_hide() -> Option<MINIMIZEDMETRICS> {
    unsafe {
        let mut prev = MINIMIZEDMETRICS {
            cbSize: std::mem::size_of::<MINIMIZEDMETRICS>() as u32,
            ..Default::default()
        };
        let got = SystemParametersInfoW(
            SPI_GETMINIMIZEDMETRICS,
            prev.cbSize,
            Some((&mut prev as *mut MINIMIZEDMETRICS).cast::<c_void>()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok();

        let mut next = if got {
            prev
        } else {
            MINIMIZEDMETRICS {
                cbSize: std::mem::size_of::<MINIMIZEDMETRICS>() as u32,
                iWidth: 154,
                iHorzGap: 0,
                iVertGap: 0,
                iArrange: MINIMIZEDMETRICS_ARRANGE(0),
            }
        };
        next.iArrange = MINIMIZEDMETRICS_ARRANGE(ARW_HIDE);
        let _ = SystemParametersInfoW(
            SPI_SETMINIMIZEDMETRICS,
            next.cbSize,
            Some((&mut next as *mut MINIMIZEDMETRICS).cast::<c_void>()),
            SPIF_SENDCHANGE,
        );
        got.then_some(prev)
    }
}

fn restore_minimized_metrics(mut prev: MINIMIZEDMETRICS) {
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_SETMINIMIZEDMETRICS,
            prev.cbSize,
            Some((&mut prev as *mut MINIMIZEDMETRICS).cast::<c_void>()),
            SPIF_SENDCHANGE,
        );
    }
}

pub fn primary_monitor_rect() -> RECT {
    unsafe {
        let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(mon, &mut info).as_bool() {
            info.rcMonitor
        } else {
            RECT {
                left: 0,
                top: 0,
                right: GetSystemMetrics(SM_CXSCREEN).max(1280),
                bottom: GetSystemMetrics(SM_CYSCREEN).max(720),
            }
        }
    }
}

/// Queries the current existing work area on the primary monitor via `SPI_GETWORKAREA`
/// (falling back to `MONITORINFO::rcWork`).
pub fn primary_work_area_rect() -> RECT {
    unsafe {
        let mut rc = RECT::default();
        if SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some((&mut rc as *mut RECT).cast::<c_void>()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
            && rc.right > rc.left
            && rc.bottom > rc.top
        {
            return rc;
        }
        let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(mon, &mut info).as_bool() {
            info.rcWork
        } else {
            primary_monitor_rect()
        }
    }
}

pub fn primary_monitor_dpi() -> u32 {
    unsafe {
        let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let (mut dx, mut dy) = (96u32, 96u32);
        if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok() && dx >= 96 {
            dx
        } else {
            96
        }
    }
}

pub fn scale_dip(dip: i32, dpi: u32) -> i32 {
    ((dip as i64 * dpi.max(96) as i64) + 48) as i32 / 96
}

/// Safe clamp that never panics even when `lo > hi`.
pub fn safe_clamp_i32(val: i32, lo: i32, hi: i32) -> i32 {
    if lo <= hi {
        val.clamp(lo, hi)
    } else {
        lo
    }
}

/// Fits a popup window of desired DIP size into `work_area` above `anchor` with `gap_dip` margin.
/// Never panics at any resolution or DPI (including 1920x1080 @ 175% / 1280x720 @ 200%).
pub fn fit_popup_above_anchor(
    desired_w_dip: i32,
    desired_h_dip: i32,
    gap_dip: i32,
    dpi: u32,
    anchor: RECT,
    work_area: RECT,
) -> RECT {
    let gap = scale_dip(gap_dip, dpi).max(4);
    let avail_w = (work_area.right - work_area.left - gap * 2).max(120);
    let avail_h = (work_area.bottom - work_area.top - gap * 2).max(120);

    let w = scale_dip(desired_w_dip, dpi).min(avail_w);
    let h = scale_dip(desired_h_dip, dpi).min(avail_h);

    let cx = (anchor.left + anchor.right) / 2;
    let x_min = work_area.left + gap;
    let x_max = (work_area.right - w - gap).max(x_min);
    let x = safe_clamp_i32(cx - w / 2, x_min, x_max);

    let y_min = work_area.top + gap;
    let y_max = (work_area.bottom - h - gap).max(y_min);
    let preferred_y = anchor.top - h - gap;
    let y = safe_clamp_i32(preferred_y, y_min, y_max);

    RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}

/// Computes the new work area starting from `base_work_area` (preserving any existing top, left,
/// right, or deeper bottom reservations) while ensuring at least `taskbar_height_px` is reserved
/// at the bottom edge of `monitor`.
pub fn compute_work_area_from_base(
    base_work_area: RECT,
    monitor: RECT,
    taskbar_height_px: i32,
) -> RECT {
    let max_h = ((monitor.bottom - monitor.top) / 2).max(0);
    let h = taskbar_height_px.clamp(0, max_h);
    let taskbar_top = monitor.bottom - h;
    let min_bottom = (base_work_area.top + 1).min(monitor.bottom);
    RECT {
        left: base_work_area.left,
        top: base_work_area.top,
        right: base_work_area.right,
        bottom: base_work_area.bottom.min(taskbar_top).max(min_bottom),
    }
}

#[cfg(test)]
pub fn compute_work_area(monitor: RECT, taskbar_height_px: i32) -> RECT {
    compute_work_area_from_base(monitor, monitor, taskbar_height_px)
}

fn set_work_area(mut rect: RECT) {
    unsafe {
        let _ = SystemParametersInfoW(
            SPI_SETWORKAREA,
            0,
            Some((&mut rect as *mut RECT).cast::<c_void>()),
            SPIF_SENDCHANGE,
        );
    }
}

pub fn current_logon_session_luid() -> Option<u64> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
        let mut stats = TOKEN_STATISTICS::default();
        let mut len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenStatistics,
            Some((&mut stats as *mut TOKEN_STATISTICS).cast()),
            std::mem::size_of::<TOKEN_STATISTICS>() as u32,
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok.then(|| {
            ((stats.AuthenticationId.HighPart as u32 as u64) << 32)
                | (stats.AuthenticationId.LowPart as u64)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_shell_detection_handles_shell_app_runtime_and_explorer_safely() {
        assert!(should_run_as_real_shell(false, &ShellOwner::None));
        assert!(should_run_as_real_shell(false, &ShellOwner::ShellAppRuntime));
        assert!(!should_run_as_real_shell(false, &ShellOwner::Explorer));
        assert!(!should_run_as_real_shell(
            false,
            &ShellOwner::Other("other-shell.exe".into())
        ));
        assert!(!should_run_as_real_shell(true, &ShellOwner::None));
        assert!(!should_run_as_real_shell(true, &ShellOwner::ShellAppRuntime));
    }

    #[test]
    fn start_menu_and_preview_fit_never_panic_at_1920x1080_175pct_or_small_screens() {
        // Regression test for review #9: 1920x1080 @ 175% (DPI 168) where 640 DIP = 1120px > 1080px!
        let work_1080 = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 996, // 1080 - 84px taskbar
        };
        let anchor = RECT {
            left: 0,
            top: 996,
            right: 1920,
            bottom: 1080,
        };
        let r = fit_popup_above_anchor(620, 640, 12, 168, anchor, work_1080);
        assert!(r.left >= work_1080.left && r.right <= work_1080.right);
        assert!(r.top >= work_1080.top && r.bottom <= work_1080.bottom);
        assert!(r.right - r.left > 0 && r.bottom - r.top > 0);

        // Even tighter: 1280x720 @ 200% (DPI 192) and 800x600 @ 150% (DPI 144).
        for (w, h, dpi) in [(1280, 720, 192), (800, 600, 144), (320, 240, 192)] {
            let wa = RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h - 48,
            };
            let an = RECT {
                left: 0,
                top: h - 48,
                right: w,
                bottom: h,
            };
            let pr = fit_popup_above_anchor(620, 640, 12, dpi, an, wa);
            assert!(pr.right > pr.left && pr.bottom > pr.top);
            let card = fit_popup_above_anchor(240, 166, 8, dpi, an, wa);
            assert!(card.right > card.left && card.bottom > card.top);
        }
    }

    #[test]
    fn work_area_subtracts_taskbar_and_clamps() {
        let m = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        assert_eq!(
            compute_work_area(m, 48),
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1032
            }
        );
        assert_eq!(compute_work_area(m, 0), m);
        assert_eq!(compute_work_area(m, 9999).bottom, 540);

        // Starting from an existing work area with a top bar (32px) and left dock (64px) MUST
        // preserve those reservations instead of resetting them to full monitor bounds!
        let existing = RECT {
            left: 64,
            top: 32,
            right: 1920,
            bottom: 1080,
        };
        assert_eq!(
            compute_work_area_from_base(existing, m, 48),
            RECT {
                left: 64,
                top: 32,
                right: 1920,
                bottom: 1032,
            }
        );
        // If existing work area already had a larger bottom reservation, keep it!
        let deeper_bottom = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1000,
        };
        assert_eq!(
            compute_work_area_from_base(deeper_bottom, m, 48),
            deeper_bottom
        );
    }

    #[test]
    fn dip_scaling_rounds_cleanly() {
        assert_eq!(scale_dip(48, 96), 48);
        assert_eq!(scale_dip(48, 120), 60);
        assert_eq!(scale_dip(48, 144), 72);
        assert_eq!(scale_dip(48, 192), 96);
    }
}
