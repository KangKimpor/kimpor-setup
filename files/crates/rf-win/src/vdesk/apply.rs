//! Applying virtual desktop hide/show changes using window marks only (no file journal).
//!
//! All Win32 calls sit behind [`WindowOps`] so mark write/read-back, integrity checks, family
//! rollback, and bounded visibility checks are tested cleanly with fakes.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Bounded wait step and total budget when checking `IsWindowVisible` after `ShowWindowAsync`.
pub const VERIFY_STEP: Duration = Duration::from_millis(25);
pub const VERIFY_BUDGET: Duration = Duration::from_millis(300);
/// Delay in recovery to catch asynchronous hide requests that landed late.
pub const LATE_HIDE_DELAY: Duration = Duration::from_millis(150);

/// Window operations required by the virtual desktop service. Faked in tests.
pub trait WindowOps {
    fn exists(&self, hwnd: isize) -> bool;
    fn is_visible(&self, hwnd: isize) -> bool;
    fn is_minimized(&self, hwnd: isize) -> bool;
    fn is_topmost(&self, hwnd: isize) -> bool;
    /// Sets [`super::journal::MARKER_PROP`] to `mark` (>= 1) AND reads it back to confirm it stuck.
    fn set_marker(&mut self, hwnd: isize, mark: u64) -> bool;
    /// Reads [`super::journal::MARKER_PROP`] from `hwnd`.
    fn get_marker(&self, hwnd: isize) -> Option<u64>;
    /// Removes [`super::journal::MARKER_PROP`] (only call on a confirmed-visible window!).
    fn clear_marker(&mut self, hwnd: isize);
    fn owner_of(&self, hwnd: isize) -> Option<isize>;
    /// Last enabled visible popup for activation (never activates a disabled owner behind a modal dialog).
    fn last_enabled_popup(&self, hwnd: isize) -> isize;
    fn is_foreground(&self, hwnd: isize) -> bool;
    /// True when Windows reports this window is not answering messages (`IsHungAppWindow`).
    fn is_hung(&self, _hwnd: isize) -> bool {
        false
    }
    /// Captures a bounded downscaled picture before hiding (helper thread, never blocks worker).
    fn capture_picture(&mut self, _hwnd: isize, _budget: Duration) -> super::pictures::CaptureOutcome {
        super::pictures::CaptureOutcome::None
    }
    /// Whether a capture that ran out of time has come back by now.
    fn capture_free(&self) -> bool {
        false
    }
    /// Excludes shell/Dock/desktop windows, hosted child windows, hidden helpers, and app-cloaked windows.
    fn is_managed(&self, hwnd: isize) -> bool;
    /// False for windows a normal-integrity host cannot reliably hide and show again (e.g. elevated apps).
    fn can_hide(&self, hwnd: isize) -> bool {
        self.is_managed(hwnd)
    }
    fn enum_windows(&self) -> Vec<isize>;
    fn hide_async(&mut self, hwnd: isize) -> bool;
    fn show_async(&mut self, hwnd: isize, minimized: bool) -> bool;
    fn activate(&mut self, hwnd: isize) -> bool;
    fn activate_desktop(&mut self);
    /// Is `hwnd` still a window of the program it belonged to when the user picked it? Handles are used again.
    fn is_window_of(&self, _hwnd: isize, _pid: u32) -> bool {
        true
    }
    /// Shows every window that carries our mark, known to the model or not. How many are back.
    fn recover_marked(&mut self) -> usize {
        0
    }
    fn sleep(&mut self, d: Duration);
    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// Polls `ops.is_visible(hwnd) == want` with a bounded wait so we never block on hung programs.
pub fn wait_visible(ops: &mut impl WindowOps, hwnd: isize, want: bool) -> bool {
    let deadline = ops.now() + VERIFY_BUDGET;
    loop {
        if !ops.exists(hwnd) {
            return true;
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

const NEVER_CLASSES: &[&str] = &[
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "Progman",
    "WorkerW",
    "DV2ControlHost",
    "Windows.UI.Core.CoreWindow",
    "MultitaskingViewFrame",
    "TaskListThumbnailWnd",
    "ForegroundStaging",
    "NotifyIconOverflowWindow",
];

/// Pure style filter deciding whether a top-level window may be managed by virtual desktops.
#[allow(clippy::too_many_arguments)]
pub fn is_manageable_style(
    class: &str,
    ex_style: u32,
    is_child: bool,
    is_own_process: bool,
    cloaked: u32,
    minimized: bool,
    has_real_size: bool,
) -> bool {
    const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
    const WS_EX_APPWINDOW: u32 = 0x0004_0000;
    const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
    if is_own_process || is_child || cloaked != 0 {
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

/// A tool window with a title bar that belongs to another window: a program's palette or tool dialog. It goes with its program to
/// another desktop. (A tool window without a title bar is a tooltip, a menu or a bar like our own Dock, and is left alone.)
pub fn is_owned_palette(style: u32, ex_style: u32, owned: bool) -> bool {
    const WS_CAPTION: u32 = 0x00C0_0000;
    const WS_EX_NOACTIVATE: u32 = 0x0800_0000;
    owned && style & WS_CAPTION == WS_CAPTION && ex_style & WS_EX_NOACTIVATE == 0
}

/// How long a desktop switch waits for a window to come to the front (a minimized one is restored first).
const ACTIVATE_BUDGET: Duration = Duration::from_millis(600);
static ACTIVATING: AtomicBool = AtomicBool::new(false);

/// Runs `job` on a thread of its own and waits for it at most `budget`. `None`: it is not done yet (a program that hangs), or the one
/// before it in the same `slot` still is not, and it was not started. So there is never more than one stuck thread.
pub fn on_helper<T: Send + 'static>(slot: &'static AtomicBool, budget: Duration, job: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    if slot.swap(true, Ordering::AcqRel) {
        return None;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new().name("rf-vdesk-help".into()).spawn(move || {
        let done = job();
        slot.store(false, Ordering::Release);
        let _ = tx.send(done);
    });
    if spawned.is_err() {
        slot.store(false, Ordering::Release);
        return None;
    }
    rx.recv_timeout(budget).ok()
}

/// Real Win32 implementation. Never sends synchronous messages to target windows.
pub struct Win32Ops;

fn hwnd_of(h: isize) -> windows::Win32::Foundation::HWND {
    windows::Win32::Foundation::HWND(h as *mut _)
}

fn marker_prop_name() -> windows::core::PCWSTR {
    windows::core::w!("Kimpors.VdeskMarker")
}

fn class_of(h: windows::Win32::Foundation::HWND) -> String {
    use windows::Win32::UI::WindowsAndMessaging::GetClassNameW;
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(h, &mut buf) };
    if n <= 0 { String::new() } else { String::from_utf16_lossy(&buf[..n as usize]) }
}

/// Integrity RID of a process token (e.g. 0x2000 = Medium, 0x3000 = High). `None` if unreadable.
fn process_integrity_rid(pid: u32) -> Option<u32> {
    use windows::Win32::Foundation::{CloseHandle, HANDLE};
    use windows::Win32::Security::{
        GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
        TokenIntegrityLevel,
    };
    use windows::Win32::System::Threading::{OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION};
    unsafe {
        let proc_h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut tok = HANDLE::default();
        let ok = OpenProcessToken(proc_h, TOKEN_QUERY, &mut tok).is_ok();
        let _ = CloseHandle(proc_h);
        if !ok {
            return None;
        }
        let mut len = 0u32;
        let _ = GetTokenInformation(tok, TokenIntegrityLevel, None, 0, &mut len);
        if len == 0 {
            let _ = CloseHandle(tok);
            return None;
        }
        let mut buf = vec![0u8; len as usize];
        let rid = if GetTokenInformation(tok, TokenIntegrityLevel, Some(buf.as_mut_ptr().cast()), len, &mut len).is_ok() {
            let tml = &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL);
            let count = *GetSidSubAuthorityCount(tml.Label.Sid);
            (count > 0).then(|| *GetSidSubAuthority(tml.Label.Sid, u32::from(count - 1)))
        } else {
            None
        };
        let _ = CloseHandle(tok);
        rid
    }
}

const MEDIUM_INTEGRITY: u32 = 0x2000;

/// May a window of a program with integrity `theirs` be hidden by us? Only when the guard, which always runs with ordinary rights, can
/// bring it back after our end, so never above medium, whatever our own rights are.
pub fn may_hide_integrity(theirs: Option<u32>, ours: u32) -> bool {
    theirs.is_some_and(|t| t <= ours.min(MEDIUM_INTEGRITY))
}

fn own_integrity_rid() -> u32 {
    static OWN: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    *OWN.get_or_init(|| process_integrity_rid(std::process::id()).unwrap_or(MEDIUM_INTEGRITY))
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

    fn set_marker(&mut self, hwnd: isize, mark: u64) -> bool {
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::UI::WindowsAndMessaging::{GetPropW, SetPropW};
        if hwnd == 0 || mark == 0 {
            return false;
        }
        let h = hwnd_of(hwnd);
        // Write AND immediately read back: if it did not stick, the window must NOT be hidden.
        unsafe {
            if SetPropW(h, marker_prop_name(), Some(HANDLE(mark as usize as *mut _))).is_err() {
                return false;
            }
            let back = GetPropW(h, marker_prop_name());
            !back.0.is_null() && back.0 as usize as u64 == mark
        }
    }

    fn get_marker(&self, hwnd: isize) -> Option<u64> {
        use windows::Win32::UI::WindowsAndMessaging::GetPropW;
        if hwnd == 0 {
            return None;
        }
        let back = unsafe { GetPropW(hwnd_of(hwnd), marker_prop_name()) };
        (!back.0.is_null()).then_some(back.0 as usize as u64)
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
        use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
        hwnd != 0 && unsafe { GetForegroundWindow().0 as isize } == hwnd
    }

    fn is_hung(&self, hwnd: isize) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::IsHungAppWindow;
        hwnd != 0 && unsafe { IsHungAppWindow(hwnd_of(hwnd)).as_bool() }
    }

    fn capture_picture(&mut self, hwnd: isize, budget: Duration) -> super::pictures::CaptureOutcome {
        super::pictures::capture_bounded(hwnd, budget)
    }

    fn capture_free(&self) -> bool {
        !super::pictures::is_helper_stuck()
    }

    fn is_managed(&self, hwnd: isize) -> bool {
        use windows::Win32::Foundation::RECT;
        use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
        use windows::Win32::UI::WindowsAndMessaging::{
            GWL_EXSTYLE, GWL_STYLE, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindow,
            WS_CHILD,
        };
        if hwnd == 0 {
            return false;
        }
        let h = hwnd_of(hwnd);
        unsafe {
            if !IsWindow(Some(h)).as_bool() {
                return false;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            let is_own = pid == 0 || pid == std::process::id();
            let style = GetWindowLongPtrW(h, GWL_STYLE) as u32;
            let mut ex_style = GetWindowLongPtrW(h, GWL_EXSTYLE) as u32;
            if is_owned_palette(style, ex_style, self.owner_of(hwnd).is_some()) {
                ex_style &= !0x80; // WS_EX_TOOLWINDOW
            }
            let is_child = style & WS_CHILD.0 != 0;
            let class = class_of(h);
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, (&mut cloaked as *mut u32).cast(), size_of::<u32>() as u32);
            let min = IsIconic(h).as_bool();
            let mut r = RECT::default();
            let has_size = GetWindowRect(h, &mut r).is_ok() && (r.right - r.left) > 0 && (r.bottom - r.top) > 0;
            is_manageable_style(&class, ex_style, is_child, is_own, cloaked, min, has_size)
        }
    }

    fn can_hide(&self, hwnd: isize) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
        if !self.is_managed(hwnd) {
            return false;
        }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd_of(hwnd), Some(&mut pid)) };
        if pid == 0 {
            return false;
        }
        may_hide_integrity(process_integrity_rid(pid), own_integrity_rid())
    }

    fn enum_windows(&self) -> Vec<isize> {
        use windows::Win32::Foundation::{HWND, LPARAM};
        use windows::Win32::UI::WindowsAndMessaging::EnumWindows;
        use windows::core::BOOL;
        unsafe extern "system" fn cb(hwnd: HWND, lp: LPARAM) -> BOOL {
            let out = unsafe { &mut *(lp.0 as *mut Vec<isize>) };
            out.push(hwnd.0 as isize);
            BOOL(1)
        }
        let mut out = Vec::new();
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
        let target = self.last_enabled_popup(hwnd);
        let until = Instant::now() + ACTIVATE_BUDGET;
        on_helper(&ACTIVATING, ACTIVATE_BUDGET, move || {
            crate::switcher::activate::activate(&mut crate::switcher::activate::Unattached { until }, target) != crate::switcher::activate::Outcome::Gone
        })
        .unwrap_or(false)
    }

    fn activate_desktop(&mut self) {
        use windows::Win32::UI::WindowsAndMessaging::{GetShellWindow, SetForegroundWindow};
        // (asked here: a helper thread starts on the user's own desktop, whichever one this thread works on)
        let shell = unsafe { GetShellWindow() }.0 as isize;
        if shell != 0 {
            let _ = on_helper(&ACTIVATING, ACTIVATE_BUDGET, move || unsafe { SetForegroundWindow(hwnd_of(shell)).as_bool() });
        }
    }

    fn is_window_of(&self, hwnd: isize, pid: u32) -> bool {
        crate::dock::winops::same_window(crate::dock::winops::WinRef { hwnd, pid })
    }

    fn recover_marked(&mut self) -> usize {
        super::journal::recover(&mut |s| log::info!("{s}")).shown
    }

    fn sleep(&mut self, d: Duration) {
        std::thread::sleep(d);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_with_more_than_ordinary_rights_is_never_hidden() {
        assert!(may_hide_integrity(Some(0x2000), 0x2000));
        assert!(may_hide_integrity(Some(0x1000), 0x2000));
        assert!(!may_hide_integrity(Some(0x3000), 0x2000));
        assert!(!may_hide_integrity(Some(0x3000), 0x3000), "the guard could not bring it back");
        assert!(!may_hide_integrity(None, 0x3000));
    }

    #[test]
    fn a_stuck_helper_holds_nobody_up_and_has_no_company() {
        static SLOT: AtomicBool = AtomicBool::new(false);
        let (free, wait) = std::sync::mpsc::channel::<()>();
        let t0 = Instant::now();
        assert_eq!(on_helper(&SLOT, Duration::from_millis(40), move || wait.recv().is_ok()), None);
        assert_eq!(on_helper(&SLOT, Duration::from_secs(5), || 1), None, "not started beside the stuck one");
        assert!(t0.elapsed() < Duration::from_secs(2));
        free.send(()).unwrap();
        let end = Instant::now() + Duration::from_secs(5);
        while SLOT.load(Ordering::Acquire) && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(on_helper(&SLOT, Duration::from_secs(5), || 2), Some(2));
    }

    #[test]
    fn a_palette_goes_with_its_program_and_a_tooltip_does_not() {
        assert!(is_owned_palette(0x94C0_0000, 0x80, true));
        assert!(!is_owned_palette(0x94C0_0000, 0x80, false), "no owner: a bar or a gadget");
        assert!(!is_owned_palette(0x9400_0000, 0x80, true), "no title bar: a tooltip or a menu");
        assert!(!is_owned_palette(0x94C0_0000, 0x0800_0080, true));
    }

    #[test]
    fn manageable_style_excludes_shell_child_app_cloaked_tool_and_noactivate() {
        assert!(is_manageable_style("Notepad", 0, false, false, 0, false, true));
        assert!(!is_manageable_style("Notepad", 0, true, false, 0, true, false));
        assert!(!is_manageable_style("Notepad", 0, false, true, 0, true, false));
        assert!(!is_manageable_style("Notepad", 0, false, false, 1, true, false));
        assert!(!is_manageable_style("Shell_TrayWnd", 0, false, false, 0, true, false));
        assert!(!is_manageable_style("MyTool", 0x80, false, false, 0, true, false));
        assert!(!is_manageable_style("Overlay", 0x0800_0000, false, false, 0, true, false));
        assert!(is_manageable_style("OverlayApp", 0x0804_0000, false, false, 0, false, true));
        assert!(!is_manageable_style("Zero", 0, false, false, 0, false, false));
        assert!(is_manageable_style("MinApp", 0, false, false, 0, true, false));
    }
}
