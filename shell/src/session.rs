//! Windows shell session integration: Winlogon ready events, shell window registration,
//! `ShellAppRuntime.exe` coexistence, work area reservation, minimized window metrics (`ARW_HIDE`),
//! and logon session LUID.
//!
//! All system-mutating calls are gated behind `is_real_shell`: `--preview` never calls them.

use crate::guard_core::ShellOwner;
use std::ffi::c_void;
use std::path::Path;
use windows::core::{s, w, BOOL};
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
    claimed_taskman: bool,
    saved_min_metrics: Option<MINIMIZEDMETRICS>,
    saved_work_area: Option<RECT>,
    host_hwnd: HWND,
}

impl SessionRegistration {
    /// Registers the shell with Windows. Must NEVER be called in `--preview` mode.
    ///
    /// When Windows 11's `ShellAppRuntime.exe` already owns `GetShellWindow()` (started by
    /// `kimpor-guard.exe` for Store/UWP apps), `SetShellWindow` will return `false` — that is
    /// expected. We hide `ShellAppRuntime`'s solid-colour desktop window if visible, keep our own
    /// desktop window at `HWND_BOTTOM`, and still claim `SetTaskmanWindow`, `RegisterShellHookWindow`,
    /// `ARW_HIDE`, and the work area.
    pub fn activate(&mut self, desktop: HWND, taskbar: HWND, host: HWND) {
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
        self.claimed_taskman = call_user32_set_handle(s!("SetTaskmanWindow"), taskbar);

        unsafe {
            let _ = RegisterShellHookWindow(host);
            self.shell_hook_msg = RegisterWindowMessageW(w!("SHELLHOOK"));
        }
        self.saved_min_metrics = set_minimized_metrics_hide();
        signal_winlogon_ready();
    }

    /// Reserves bottom work area on the primary monitor (0 restores full primary monitor rect).
    pub fn reserve_taskbar_area(&mut self, taskbar_height_px: i32) {
        if !self.active {
            return;
        }
        let mon = primary_monitor_rect();
        if self.saved_work_area.is_none() {
            self.saved_work_area = Some(mon);
        }
        let work = compute_work_area(mon, taskbar_height_px);
        set_work_area(work);
    }

    pub fn update_taskman_window(&mut self, taskbar: HWND) {
        if self.active {
            if taskbar.is_invalid() {
                if self.claimed_taskman {
                    let _ = call_user32_set_handle(s!("SetTaskmanWindow"), HWND::default());
                    self.claimed_taskman = false;
                }
            } else {
                self.claimed_taskman = call_user32_set_handle(s!("SetTaskmanWindow"), taskbar);
            }
        }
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
        if self.claimed_taskman {
            let _ = call_user32_set_handle(s!("SetTaskmanWindow"), HWND::default());
            self.claimed_taskman = false;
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

/// Pure decision rule: run as the real shell ONLY when not `--preview` AND either nobody owns
/// `GetShellWindow()` or Windows 11's `ShellAppRuntime.exe` owns it (started by `kimpor-guard`).
/// When `explorer.exe` (or another shell) owns `GetShellWindow()`, stay in safe side-by-side mode.
pub fn should_run_as_real_shell(preview: bool, owner: &ShellOwner) -> bool {
    !preview && matches!(owner, ShellOwner::None | ShellOwner::ShellAppRuntime)
}

pub fn is_real_shell(preview: bool) -> bool {
    if preview {
        return false;
    }
    should_run_as_real_shell(false, &query_shell_window_owner())
}

/// Hides the visible shell window ONLY if it belongs to `ShellAppRuntime.exe` (never Explorer).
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

/// Signals Winlogon that the shell has initialized so the Welcome screen dismisses immediately.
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

/// Sets `ARW_HIDE` so minimized windows disappear instead of drawing legacy title bars on desktop.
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

pub fn compute_work_area(monitor: RECT, taskbar_height_px: i32) -> RECT {
    let h = taskbar_height_px.clamp(0, (monitor.bottom - monitor.top) / 2);
    RECT {
        left: monitor.left,
        top: monitor.top,
        right: monitor.right,
        bottom: monitor.bottom - h,
    }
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

/// Unique identifier for the current Windows logon session (changes on every sign-in).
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
        // --preview is NEVER real shell regardless of who owns GetShellWindow().
        assert!(!should_run_as_real_shell(true, &ShellOwner::None));
        assert!(!should_run_as_real_shell(true, &ShellOwner::ShellAppRuntime));
        assert!(!should_run_as_real_shell(true, &ShellOwner::Explorer));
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
    }

    #[test]
    fn dip_scaling_rounds_cleanly() {
        assert_eq!(scale_dip(48, 96), 48);
        assert_eq!(scale_dip(48, 120), 60);
        assert_eq!(scale_dip(48, 144), 72);
        assert_eq!(scale_dip(48, 192), 96);
    }
}
