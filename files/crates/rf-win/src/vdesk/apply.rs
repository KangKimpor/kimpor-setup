//! Applying virtual desktop hide/show changes to windows without blocking on hung programs.
//!
//! All Win32 calls sit behind [`WindowOps`] so identity verification, window-property markers,
//! bounded `IsWindowVisible` checks, late-hide recovery, family handling, and owner-before-dialog
//! ordering are tested thoroughly with a fake.

use std::time::Duration;

use super::journal::HiddenEntry;

/// Bounded wait step and attempt count when checking `IsWindowVisible` after `ShowWindowAsync`.
pub const VERIFY_STEP: Duration = Duration::from_millis(25);
pub const VERIFY_TRIES: usize = 12;
/// Short extra delay in recovery to catch asynchronous hide requests that landed late.
pub const LATE_HIDE_DELAY: Duration = Duration::from_millis(150);

/// Full identity of a window: handle reuse is caught even within the same process by `marker`
/// (a random value written via `SetPropW` before hiding).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WindowIdentity {
    pub pid: u32,
    /// Process creation time in FILETIME ticks (0 = unavailable -> cannot safely hide).
    pub start: u64,
    pub session_id: u32,
    pub class: String,
}

impl WindowIdentity {
    /// True when the window has enough identity to be safely recorded and recovered.
    pub fn is_complete(&self) -> bool {
        self.pid != 0 && self.start != 0 && !self.class.is_empty()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RestoreResult {
    /// Identity + marker matched, `ShowWindowAsync` succeeded, and the window is confirmed visible.
    Shown,
    /// Window is gone or its pid/start/session/class/marker no longer matches: forgotten, never shown.
    Forgotten,
    /// Identity matched, but showing failed or the window is not yet confirmed visible: keep in journal.
    Unresolved,
}

/// The window operations the service needs. Faked in tests.
pub trait WindowOps {
    fn exists(&self, hwnd: isize) -> bool;
    fn is_visible(&self, hwnd: isize) -> bool;
    fn is_minimized(&self, hwnd: isize) -> bool;
    fn is_topmost(&self, hwnd: isize) -> bool;
    fn identity(&self, hwnd: isize) -> Option<WindowIdentity>;
    fn get_marker(&self, hwnd: isize) -> Option<u64>;
    fn set_marker(&mut self, hwnd: isize, marker: u64) -> bool;
    fn clear_marker(&mut self, hwnd: isize);
    fn owner_of(&self, hwnd: isize) -> Option<isize>;
    /// Last enabled visible popup for activation (never activates a disabled owner behind a modal dialog).
    fn last_enabled_popup(&self, hwnd: isize) -> isize;
    fn is_foreground(&self, hwnd: isize) -> bool;
    /// Whether this window is a regular top-level app window we may manage.
    /// Excludes shell/Dock/desktop windows, hosted child windows, hidden helpers, and app-cloaked windows.
    fn is_managed(&self, hwnd: isize) -> bool;
    fn enum_windows(&self) -> Vec<isize>;
    fn hide_async(&mut self, hwnd: isize) -> bool;
    fn show_async(&mut self, hwnd: isize, minimized: bool) -> bool;
    fn activate(&mut self, hwnd: isize) -> bool;
    fn activate_desktop(&mut self);
    fn sleep(&mut self, d: Duration);
}

/// Verifies every identity field **and** the window-property marker.
pub fn matches_entry(entry: &HiddenEntry, now: &WindowIdentity, live_marker: Option<u64>) -> bool {
    now.pid == entry.pid
        && now.start == entry.start
        && now.session_id == entry.session_id
        && now.class == entry.class
        && entry.marker != 0
        && live_marker == Some(entry.marker)
}

/// Waits briefly (bounded) until `ops.is_visible(hwnd) == want`.
pub fn wait_visible<O: WindowOps>(ops: &mut O, hwnd: isize, want: bool) -> bool {
    for _ in 0..VERIFY_TRIES {
        if !ops.exists(hwnd) {
            return !want;
        }
        if ops.is_visible(hwnd) == want {
            return true;
        }
        ops.sleep(VERIFY_STEP);
    }
    ops.exists(hwnd) && ops.is_visible(hwnd) == want
}

/// Checks full identity + marker before showing `entry`. Confirms visibility with a bounded wait.
/// Removes the marker only after the window is confirmed visible.
pub fn restore_entry<O: WindowOps>(ops: &mut O, entry: &HiddenEntry) -> RestoreResult {
    let Some(now) = ops.identity(entry.hwnd) else {
        return RestoreResult::Forgotten;
    };
    let live_marker = ops.get_marker(entry.hwnd);
    if !matches_entry(entry, &now, live_marker) {
        return RestoreResult::Forgotten;
    }
    if ops.is_visible(entry.hwnd) {
        ops.clear_marker(entry.hwnd);
        return RestoreResult::Shown;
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

fn session_id_of(pid: u32) -> u32 {
    use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    let mut sid = 0u32;
    if unsafe { ProcessIdToSessionId(pid, &mut sid) }.is_ok() { sid } else { 0 }
}

fn class_of(h: windows::Win32::Foundation::HWND) -> String {
    use windows::Win32::UI::WindowsAndMessaging::GetClassNameW;
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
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

    fn identity(&self, hwnd: isize) -> Option<WindowIdentity> {
        use windows::Win32::UI::WindowsAndMessaging::{GetWindowThreadProcessId, IsWindow};
        if hwnd == 0 || !unsafe { IsWindow(Some(hwnd_of(hwnd))).as_bool() } {
            return None;
        }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd_of(hwnd), Some(&mut pid)) };
        if pid == 0 {
            return None;
        }
        let start = rf_shellguard::win::tbwin::process_start_time(pid).unwrap_or(0);
        let session_id = session_id_of(pid);
        let class = class_of(hwnd_of(hwnd));
        Some(WindowIdentity { pid, start, session_id, class })
    }

    fn get_marker(&self, hwnd: isize) -> Option<u64> {
        use windows::Win32::UI::WindowsAndMessaging::GetPropW;
        if hwnd == 0 {
            return None;
        }
        let h = unsafe { GetPropW(hwnd_of(hwnd), marker_prop_name()) };
        if h.0.is_null() { None } else { Some(h.0 as usize as u64) }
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
        let class = class_of(h);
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
        ids: std::collections::HashMap<isize, WindowIdentity>,
        markers: std::collections::HashMap<isize, u64>,
        visible: std::collections::HashSet<isize>,
        shown: Vec<(isize, bool)>,
    }

    impl WindowOps for FakeOps {
        fn exists(&self, h: isize) -> bool { self.ids.contains_key(&h) }
        fn is_visible(&self, h: isize) -> bool { self.visible.contains(&h) }
        fn is_minimized(&self, _h: isize) -> bool { false }
        fn is_topmost(&self, _h: isize) -> bool { false }
        fn identity(&self, h: isize) -> Option<WindowIdentity> { self.ids.get(&h).cloned() }
        fn get_marker(&self, h: isize) -> Option<u64> { self.markers.get(&h).copied() }
        fn set_marker(&mut self, h: isize, m: u64) -> bool { self.markers.insert(h, m); true }
        fn clear_marker(&mut self, h: isize) { self.markers.remove(&h); }
        fn owner_of(&self, _h: isize) -> Option<isize> { None }
        fn last_enabled_popup(&self, h: isize) -> isize { h }
        fn is_foreground(&self, _h: isize) -> bool { false }
        fn is_managed(&self, h: isize) -> bool { self.ids.contains_key(&h) }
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
        let mut ops = FakeOps { ids: Default::default(), markers: Default::default(), visible: Default::default(), shown: Vec::new() };
        // Same pid, start, session, class, BUT marker differs (handle reused inside same process!).
        ops.ids.insert(10, WindowIdentity { pid: 100, start: 500, session_id: 1, class: "Notepad".into() });
        ops.markers.insert(10, 222);
        let entry = HiddenEntry { hwnd: 10, pid: 100, start: 500, session_id: 1, class: "Notepad".into(), marker: 111, minimized: false, topmost: false, depth: 0 };
        assert_eq!(restore_entry(&mut ops, &entry), RestoreResult::Forgotten);
        assert!(ops.shown.is_empty(), "marker mismatch must NEVER show the window");

        // Matching marker shows it and clears the marker.
        ops.markers.insert(10, 111);
        assert_eq!(restore_entry(&mut ops, &entry), RestoreResult::Shown);
        assert_eq!(ops.shown, vec![(10, false)]);
        assert_eq!(ops.get_marker(10), None);
    }

    #[test]
    fn restore_rejects_session_or_class_mismatch() {
        let now = WindowIdentity { pid: 100, start: 500, session_id: 2, class: "Other".into() };
        let base = HiddenEntry { hwnd: 10, pid: 100, start: 500, session_id: 1, class: "Other".into(), marker: 7, minimized: false, topmost: false, depth: 0 };
        assert!(!matches_entry(&base, &now, Some(7)), "session mismatch");
        let class_bad = HiddenEntry { session_id: 2, class: "Notepad".into(), ..base };
        assert!(!matches_entry(&class_bad, &now, Some(7)), "class mismatch");
    }

    #[test]
    fn manageable_style_excludes_shell_child_app_cloaked_tool_and_noactivate() {
        assert!(is_manageable_style("Notepad", 0, false, false, 0, true, false));
        assert!(is_manageable_style("Notepad", 0, false, false, 0, false, true));
        assert!(!is_manageable_style("Notepad", 0, true, false, 0, true, false));
        assert!(!is_manageable_style("Notepad", 0, false, true, 0, true, false));
        assert!(!is_manageable_style("Notepad", 0, false, false, 1, true, false)); // DWM_CLOAKED_APP
        assert!(!is_manageable_style("Shell_TrayWnd", 0, false, false, 0, true, false));
        assert!(!is_manageable_style("MyTool", 0x80, false, false, 0, true, false));
        assert!(!is_manageable_style("Overlay", 0x0800_0000, false, false, 0, true, false));
    }
}
