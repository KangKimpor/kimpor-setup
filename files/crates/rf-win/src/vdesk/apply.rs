//! Applying virtual desktop hide/show changes to windows without blocking on hung programs.
//!
//! All Win32 calls sit behind [`WindowOps`] so identity verification, window-property markers,
//! unreadable identity handling, bounded `IsWindowVisible` checks, late-hide recovery, family
//! rollback, and owner-before-dialog ordering are tested with a fake.

use std::time::{Duration, Instant};

use super::journal::{HiddenEntry, IdentityCheck, LiveIdentity, check_identity};

/// Bounded wait step and attempt count when checking `IsWindowVisible` after `ShowWindowAsync`.
pub const VERIFY_STEP: Duration = Duration::from_millis(25);
pub const VERIFY_BUDGET: Duration = Duration::from_millis(300);
/// Short extra delay in recovery to catch asynchronous hide requests that landed late.
pub const LATE_HIDE_DELAY: Duration = Duration::from_millis(150);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestoreResult {
    /// Show was queued after the last hide and the window was confirmed visible (marker cleared).
    Shown,
    /// Window is confirmed gone or confirmed another window (all readable fields differ).
    Forgotten,
    /// Identity unreadable, show refused, or not yet confirmed visible: keep entry & marker.
    Unresolved,
}

/// Returns true when `live` has every field needed to safely record and hide a window.
pub fn is_complete_identity(live: &LiveIdentity) -> bool {
    live.exists
        && live.pid.is_some_and(|p| p != 0)
        && live.start.is_some_and(|s| s != 0)
        && live.session_id.is_some()
        && live.class.as_deref().is_some_and(|c| !c.is_empty())
        && !live.marker_unreadable
}

/// The window operations the service needs. Faked in tests.
pub trait WindowOps {
    fn exists(&self, hwnd: isize) -> bool;
    fn is_visible(&self, hwnd: isize) -> bool;
    fn is_minimized(&self, hwnd: isize) -> bool;
    fn is_topmost(&self, hwnd: isize) -> bool;
    /// Reads full live window identity using `Option` fields so unreadable != mismatched.
    fn identity(&self, hwnd: isize) -> LiveIdentity;
    fn set_marker(&mut self, hwnd: isize, marker: u64) -> bool;
    fn clear_marker(&mut self, hwnd: isize);
    fn owner_of(&self, hwnd: isize) -> Option<isize>;
    /// Last enabled visible popup for activation (never activates a disabled owner behind a modal dialog).
    fn last_enabled_popup(&self, hwnd: isize) -> isize;
    fn is_foreground(&self, hwnd: isize) -> bool;
    /// Excludes shell/Dock/desktop windows, hosted child windows, hidden helpers, and app-cloaked windows.
    fn is_managed(&self, hwnd: isize) -> bool;
    fn enum_windows(&self) -> Vec<isize>;
    fn hide_async(&mut self, hwnd: isize) -> bool;
    fn show_async(&mut self, hwnd: isize, minimized: bool) -> bool;
    fn activate(&mut self, hwnd: isize) -> bool;
    fn activate_desktop(&mut self);
    fn sleep(&mut self, d: Duration);
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// Waits briefly (bounded by [`VERIFY_BUDGET`]) until `ops.is_visible(hwnd) == want`.
pub fn wait_visible<O: WindowOps>(ops: &mut O, hwnd: isize, want: bool) -> bool {
    let deadline = ops.now() + VERIFY_BUDGET;
    loop {
        if !ops.exists(hwnd) {
            return !want;
        }
        if ops.is_visible(hwnd) == want {
            return true;
        }
        if ops.now() >= deadline {
            return false;
        }
        let left = deadline.saturating_duration_since(ops.now());
        ops.sleep(VERIFY_STEP.min(left));
    }
}

/// Single-entry check/show following Rules 1 & 2:
/// - `Unreadable` keeps the entry (never dropped).
/// - `Match` ALWAYS queues `show_async`, even if `is_visible` is currently true!
pub fn restore_entry<O: WindowOps>(ops: &mut O, entry: &HiddenEntry) -> RestoreResult {
    let live = ops.identity(entry.hwnd);
    match check_identity(entry, &live) {
        IdentityCheck::GoneOrDifferent => return RestoreResult::Forgotten,
        IdentityCheck::Unreadable => return RestoreResult::Unresolved,
        IdentityCheck::Match => {}
    }
    let minimized = entry.minimized || ops.is_minimized(entry.hwnd);
    if !ops.show_async(entry.hwnd, minimized) {
        return RestoreResult::Unresolved;
    }
    if wait_visible(ops, entry.hwnd, true) {
        ops.clear_marker(entry.hwnd);
        RestoreResult::Shown
    } else if !ops.exists(entry.hwnd) {
        RestoreResult::Forgotten
    } else {
        RestoreResult::Unresolved
    }
}

/// Window classes that are never touched by virtual desktops.
pub const NEVER_CLASSES: &[&str] = &[
    "Progman",
    "WorkerW",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "NotifyIconOverflowWindow",
    "TopLevelWindowForOverflowXamlIsland",
    "Windows.UI.Core.CoreWindow",
    "tooltips_class32",
    "#32768",
];

/// Pure check for whether a window's class, style, and cloak bits allow virtual desktop management.
pub fn is_manageable_style(
    class: &str,
    ex_style: u32,
    shell_window: bool,
    is_child: bool,
    cloak: u32,
    has_real_size: bool,
    minimized: bool,
) -> bool {
    const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
    const WS_EX_APPWINDOW: u32 = 0x0004_0000;
    const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
    const DWM_CLOAKED_APP: u32 = 1;

    if shell_window || is_child {
        return false;
    }
    if cloak & DWM_CLOAKED_APP != 0 {
        return false;
    }
    if NEVER_CLASSES.iter().any(|&c| c.eq_ignore_ascii_case(class)) {
        return false;
    }
    if ex_style & WS_EX_TOOLWINDOW != 0 {
        return false;
    }
    if ex_style & WS_EX_NOACTIVATE != 0 && ex_style & WS_EX_APPWINDOW == 0 {
        return false;
    }
    if !minimized && !has_real_size {
        return false;
    }
    true
}

/// Real Win32 implementation. Never sends synchronous messages to target windows.
pub struct Win32Ops;

fn hwnd_of(h: isize) -> windows::Win32::Foundation::HWND {
    windows::Win32::Foundation::HWND(h as *mut _)
}

fn marker_prop_name() -> windows::core::PCWSTR {
    windows::core::w!("Kimpors.VdeskMarker")
}

fn class_of(h: windows::Win32::Foundation::HWND) -> Option<String> {
    use windows::Win32::UI::WindowsAndMessaging::GetClassNameW;
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(h, &mut buf) };
    (n > 0).then(|| String::from_utf16_lossy(&buf[..n as usize]))
}

impl WindowOps for Win32Ops {
    fn exists(&self, hwnd: isize) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::IsWindow;
        hwnd != 0 && unsafe { IsWindow(Some(hwnd_of(hwnd))).as_bool() }
    }

    fn is_visible(&self, hwnd: isize) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
        hwnd != 0 && unsafe { IsWindowVisible(hwnd_of(hwnd)).as_bool() }
    }

    fn is_minimized(&self, hwnd: isize) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::IsIconic;
        hwnd != 0 && unsafe { IsIconic(hwnd_of(hwnd)).as_bool() }
    }

    fn is_topmost(&self, hwnd: isize) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::{GWL_EXSTYLE, GetWindowLongPtrW, WS_EX_TOPMOST};
        hwnd != 0 && (unsafe { GetWindowLongPtrW(hwnd_of(hwnd), GWL_EXSTYLE) } as u32 & WS_EX_TOPMOST.0) != 0
    }

    fn identity(&self, hwnd: isize) -> LiveIdentity {
        use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SUCCESS, GetLastError, SetLastError};
        use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
        use windows::Win32::UI::WindowsAndMessaging::{GetPropW, GetWindowThreadProcessId, IsWindow};
        if hwnd == 0 {
            return LiveIdentity { exists: false, pid: None, start: None, session_id: None, class: None, marker: None, marker_unreadable: false };
        }
        let h = hwnd_of(hwnd);
        unsafe {
            if !IsWindow(Some(h)).as_bool() {
                return LiveIdentity { exists: false, pid: None, start: None, session_id: None, class: None, marker: None, marker_unreadable: false };
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            let pid_opt = (pid != 0).then_some(pid);
            let start = pid_opt.and_then(rf_shellguard::win::tbwin::process_start_time).filter(|&t| t != 0);
            let mut sid = 0u32;
            let session_id = pid_opt.and_then(|p| ProcessIdToSessionId(p, &mut sid).ok().map(|()| sid));
            let class = class_of(h);
            SetLastError(ERROR_SUCCESS);
            let prop = GetPropW(h, marker_prop_name());
            let (marker, marker_unreadable) = if !prop.0.is_null() {
                (Some(prop.0 as usize as u64), false)
            } else {
                (None, GetLastError() == ERROR_ACCESS_DENIED)
            };
            LiveIdentity { exists: true, pid: pid_opt, start, session_id, class, marker, marker_unreadable }
        }
    }

    fn set_marker(&mut self, hwnd: isize, marker: u64) -> bool {
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::UI::WindowsAndMessaging::SetPropW;
        if hwnd == 0 || marker == 0 {
            return false;
        }
        unsafe { SetPropW(hwnd_of(hwnd), marker_prop_name(), Some(HANDLE(marker as usize as *mut _))).is_ok() }
    }

    fn clear_marker(&mut self, hwnd: isize) {
        use windows::Win32::UI::WindowsAndMessaging::RemovePropW;
        if hwnd != 0 {
            unsafe {
                let _ = RemovePropW(hwnd_of(hwnd), marker_prop_name());
            }
        }
    }

    fn owner_of(&self, hwnd: isize) -> Option<isize> {
        use windows::Win32::UI::WindowsAndMessaging::{GW_OWNER, GetWindow};
        if hwnd == 0 {
            return None;
        }
        let o = unsafe { GetWindow(hwnd_of(hwnd), GW_OWNER) }.ok()?;
        let raw = o.0 as isize;
        (raw != 0 && raw != hwnd).then_some(raw)
    }

    fn last_enabled_popup(&self, hwnd: isize) -> isize {
        use windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
        use windows::Win32::UI::WindowsAndMessaging::{GetLastActivePopup, IsWindowVisible};
        if hwnd == 0 {
            return 0;
        }
        let h = hwnd_of(hwnd);
        let p = unsafe { GetLastActivePopup(h) };
        if !p.0.is_null() && unsafe { IsWindowVisible(p).as_bool() && IsWindowEnabled(p).as_bool() } {
            p.0 as isize
        } else {
            hwnd
        }
    }

    fn is_foreground(&self, hwnd: isize) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::{GA_ROOTOWNER, GetAncestor, GetForegroundWindow};
        if hwnd == 0 {
            return false;
        }
        let front = unsafe { GetForegroundWindow() };
        if front.0.is_null() {
            return false;
        }
        if front.0 as isize == hwnd {
            return true;
        }
        unsafe { GetAncestor(front, GA_ROOTOWNER) }.0 as isize == hwnd
    }

    fn is_managed(&self, hwnd: isize) -> bool {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
        use windows::Win32::UI::WindowsAndMessaging::{
            GA_PARENT, GWL_EXSTYLE, GetAncestor, GetDesktopWindow, GetWindowLongPtrW, GetWindowRect, IsIconic, IsWindow, IsWindowVisible,
        };
        if hwnd == 0 {
            return false;
        }
        let h = hwnd_of(hwnd);
        if !unsafe { IsWindow(Some(h)).as_bool() } || !unsafe { IsWindowVisible(h).as_bool() } {
            return false;
        }
        let parent = unsafe { GetAncestor(h, GA_PARENT) };
        let is_child = !parent.is_invalid() && parent != unsafe { GetDesktopWindow() };
        let shell_window = crate::switcher::is_shell_window(hwnd);
        let ex_style = unsafe { GetWindowLongPtrW(h, GWL_EXSTYLE) } as u32;
        let minimized = unsafe { IsIconic(h).as_bool() };
        let Some(class) = class_of(h) else { return false };
        let mut cloak: u32 = 0;
        let _ = unsafe { DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut cloak as *mut u32 as *mut _, 4) };
        let mut r = RECT::default();
        let has_real_size = unsafe { GetWindowRect(h, &mut r) }.is_ok()
            && ((r.right - r.left) > 8 || (r.bottom - r.top) > 8)
            && (r.right - r.left) > 0
            && (r.bottom - r.top) > 0;
        is_manageable_style(&class, ex_style, shell_window, is_child, cloak, has_real_size, minimized)
    }

    fn enum_windows(&self) -> Vec<isize> {
        use windows::Win32::Foundation::{HWND, LPARAM};
        use windows::Win32::UI::WindowsAndMessaging::EnumWindows;
        use windows::core::BOOL;
        unsafe extern "system" fn cb(h: HWND, lp: LPARAM) -> BOOL {
            let out = unsafe { &mut *(lp.0 as *mut Vec<isize>) };
            out.push(h.0 as isize);
            BOOL(1)
        }
        let mut out = Vec::with_capacity(256);
        unsafe {
            let _ = EnumWindows(Some(cb), LPARAM(&mut out as *mut Vec<isize> as isize));
        }
        out
    }

    fn hide_async(&mut self, hwnd: isize) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, ShowWindowAsync};
        hwnd != 0 && unsafe { ShowWindowAsync(hwnd_of(hwnd), SW_HIDE).as_bool() }
    }

    fn show_async(&mut self, hwnd: isize, minimized: bool) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::{SW_SHOWMINNOACTIVE, SW_SHOWNA, ShowWindowAsync};
        if hwnd == 0 {
            return false;
        }
        let cmd = if minimized { SW_SHOWMINNOACTIVE } else { SW_SHOWNA };
        unsafe { ShowWindowAsync(hwnd_of(hwnd), cmd).as_bool() }
    }

    fn activate(&mut self, hwnd: isize) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow;
        hwnd != 0 && unsafe { SetForegroundWindow(hwnd_of(hwnd)).as_bool() }
    }

    fn activate_desktop(&mut self) {
        use windows::Win32::UI::WindowsAndMessaging::{GetShellWindow, SetForegroundWindow};
        let shell = unsafe { GetShellWindow() };
        if !shell.0.is_null() {
            unsafe {
                let _ = SetForegroundWindow(shell);
            }
        }
    }

    fn sleep(&mut self, d: Duration) {
        std::thread::sleep(d);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeOps {
        ids: std::collections::HashMap<isize, LiveIdentity>,
        visible: std::collections::HashSet<isize>,
        shown: Vec<(isize, bool)>,
    }

    impl WindowOps for FakeOps {
        fn exists(&self, h: isize) -> bool { self.ids.get(&h).is_some_and(|i| i.exists) }
        fn is_visible(&self, h: isize) -> bool { self.visible.contains(&h) }
        fn is_minimized(&self, _h: isize) -> bool { false }
        fn is_topmost(&self, _h: isize) -> bool { false }
        fn identity(&self, h: isize) -> LiveIdentity {
            self.ids.get(&h).cloned().unwrap_or(LiveIdentity {
                exists: false, pid: None, start: None, session_id: None, class: None, marker: None, marker_unreadable: false,
            })
        }
        fn set_marker(&mut self, h: isize, m: u64) -> bool {
            if let Some(i) = self.ids.get_mut(&h) {
                i.marker = Some(m);
            }
            true
        }
        fn clear_marker(&mut self, h: isize) {
            if let Some(i) = self.ids.get_mut(&h) {
                i.marker = None;
            }
        }
        fn owner_of(&self, _h: isize) -> Option<isize> { None }
        fn last_enabled_popup(&self, h: isize) -> isize { h }
        fn is_foreground(&self, _h: isize) -> bool { false }
        fn is_managed(&self, h: isize) -> bool { self.exists(h) }
        fn enum_windows(&self) -> Vec<isize> { self.ids.keys().copied().collect() }
        fn hide_async(&mut self, h: isize) -> bool { self.visible.remove(&h); true }
        fn show_async(&mut self, h: isize, min: bool) -> bool {
            self.visible.insert(h);
            self.shown.push((h, min));
            true
        }
        fn activate(&mut self, _h: isize) -> bool { true }
        fn activate_desktop(&mut self) {}
        fn sleep(&mut self, _d: Duration) {}
    }

    #[test]
    fn restore_rejects_reused_handle_even_within_same_process_via_marker() {
        let mut ops = FakeOps { ids: Default::default(), visible: Default::default(), shown: Vec::new() };
        ops.ids.insert(10, LiveIdentity::readable(100, 500, 1, "Notepad", Some(222)));
        let entry = HiddenEntry { hwnd: 10, pid: 100, start: 500, session_id: 1, class: "Notepad".into(), marker: 111, minimized: false, topmost: false, depth: 0 };
        assert_eq!(restore_entry(&mut ops, &entry), RestoreResult::Forgotten);
        assert!(ops.shown.is_empty(), "marker mismatch must NEVER show the window");

        ops.ids.insert(10, LiveIdentity::readable(100, 500, 1, "Notepad", Some(111)));
        assert_eq!(restore_entry(&mut ops, &entry), RestoreResult::Shown);
        assert_eq!(ops.shown, vec![(10, false)]);
        assert_eq!(ops.identity(10).marker, None);
    }

    #[test]
    fn restore_keeps_entry_unresolved_when_identity_unreadable() {
        let mut ops = FakeOps { ids: Default::default(), visible: Default::default(), shown: Vec::new() };
        ops.ids.insert(10, LiveIdentity { exists: true, pid: Some(100), start: None, session_id: Some(1), class: Some("App".into()), marker: Some(42), marker_unreadable: false });
        let entry = HiddenEntry { hwnd: 10, pid: 100, start: 500, session_id: 1, class: "App".into(), marker: 42, minimized: false, topmost: false, depth: 0 };
        assert_eq!(restore_entry(&mut ops, &entry), RestoreResult::Unresolved, "unreadable start time MUST stay unresolved");
    }

    #[test]
    fn restore_always_queues_show_even_if_window_is_currently_visible() {
        let mut ops = FakeOps { ids: Default::default(), visible: Default::default(), shown: Vec::new() };
        ops.ids.insert(10, LiveIdentity::readable(100, 500, 1, "App", Some(42)));
        ops.visible.insert(10);
        let entry = HiddenEntry { hwnd: 10, pid: 100, start: 500, session_id: 1, class: "App".into(), marker: 42, minimized: false, topmost: false, depth: 0 };
        assert_eq!(restore_entry(&mut ops, &entry), RestoreResult::Shown);
        assert_eq!(ops.shown, vec![(10, false)], "must queue show even when already visible");
    }

    #[test]
    fn manageable_style_excludes_shell_child_app_cloaked_tool_and_noactivate() {
        assert!(is_manageable_style("Notepad", 0, false, false, 0, true, false));
        assert!(is_manageable_style("Notepad", 0, false, false, 0, false, true));
        assert!(!is_manageable_style("Notepad", 0, true, false, 0, true, false));
        assert!(!is_manageable_style("Notepad", 0, false, true, 0, true, false));
        assert!(!is_manageable_style("Notepad", 0, false, false, 1, true, false));
        assert!(!is_manageable_style("Shell_TrayWnd", 0, false, false, 0, true, false));
        assert!(!is_manageable_style("MyTool", 0x80, false, false, 0, true, false));
        assert!(!is_manageable_style("Overlay", 0x0800_0000, false, false, 0, true, false));
    }
}
