//! Pure state machine and safety orchestration for `kimpor-guard.exe`.
//!
//! Zero Win32 dependencies live here so every startup, `ShellAppRuntime.exe`, and Explorer
//! recovery path can be tested deterministically without ever touching the host registry,
//! processes, or window system.

use std::time::Duration;

/// Exit code returned by `kimpor-shell.exe` when the user explicitly asks to restore Explorer.
pub const EXIT_RESTORE_EXPLORER: u32 = 42;
/// Exit code returned by `kimpor-shell.exe` when Windows is ending the user session (logoff/shutdown).
pub const EXIT_SESSION_END: u32 = 99;

/// Crash loop threshold: 3 crashes within 60 seconds falls back to Windows Explorer.
pub const MAX_CRASHES_IN_WINDOW: usize = 3;
pub const CRASH_WINDOW: Duration = Duration::from_secs(60);
pub const RESTART_DELAY: Duration = Duration::from_millis(300);

/// Volatile per-session keys Explorer writes before running startup entries.
/// Writing them before launching `ShellAppRuntime.exe` stops it from running Run/Startup entries
/// itself (it ignores Task Manager's `StartupApproved` disabled switches), leaving startup
/// execution solely to `kimpor-shell.exe`.
pub const STARTUP_MARKERS: [&str; 2] = ["RunStuffHasBeenRun", "StartupHasBeenRun"];

/// Full `HKCU` subkey path for one of [`STARTUP_MARKERS`] in the given Windows session.
pub fn startup_marker_path(session_id: u32, marker: &str) -> String {
    format!(
        r"Software\Microsoft\Windows\CurrentVersion\Explorer\SessionInfo\{session_id}\{marker}"
    )
}

/// Which process currently owns `GetShellWindow()`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShellOwner {
    None,
    Explorer,
    ShellAppRuntime,
    Other(String),
}

impl ShellOwner {
    pub fn from_image_name(name: Option<&str>) -> Self {
        match name {
            None | Some("") => ShellOwner::None,
            Some(n) if n.eq_ignore_ascii_case("explorer.exe") => ShellOwner::Explorer,
            Some(n) if n.eq_ignore_ascii_case("ShellAppRuntime.exe") => {
                ShellOwner::ShellAppRuntime
            }
            Some(n) => ShellOwner::Other(n.to_string()),
        }
    }

    pub fn display_label(&self) -> String {
        match self {
            ShellOwner::None => "none".to_string(),
            ShellOwner::Explorer => "explorer.exe".to_string(),
            ShellOwner::ShellAppRuntime => "ShellAppRuntime.exe".to_string(),
            ShellOwner::Other(name) => name.clone(),
        }
    }
}

/// Why the guard fell back to Windows Explorer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FallbackReason {
    ShiftHeldAtSignIn,
    ShiftHeldDuringRestart,
    ShellMissing,
    SpawnFailed,
    WaitFailed,
    ShellRequestedExplorer,
    CrashLoop { crashes: usize, last_code: u32 },
}

/// Outcome of waiting on one `kimpor-shell.exe` process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellExit {
    /// Failed to start the shell process at all.
    SpawnFailed,
    /// Waiting on the process handle failed or returned an unexpected status.
    WaitFailed,
    /// The shell exited with this code.
    Exited(u32),
    /// The guard observed that the Windows user session is ending.
    SessionEnding,
}

/// Next step chosen by the pure state machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    LaunchShell,
    RestartShell { attempt: usize, last_code: u32 },
    FallbackToExplorer(FallbackReason),
    StopCleanly,
}

/// Final outcome of running the guard loop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GuardOutcome {
    SessionEnded,
    RestoredExplorer {
        reason: FallbackReason,
        registry_cleared: bool,
        shell_app_runtime_ended: bool,
        explorer_launched: bool,
    },
}

/// Pure state machine tracking the shell's crash window and recovery rules.
#[derive(Clone, Debug)]
pub struct GuardMachine {
    crash_times: Vec<Duration>,
    window: Duration,
    max_crashes: usize,
}

impl Default for GuardMachine {
    fn default() -> Self {
        Self::new(CRASH_WINDOW, MAX_CRASHES_IN_WINDOW)
    }
}

impl GuardMachine {
    pub fn new(window: Duration, max_crashes: usize) -> Self {
        Self {
            crash_times: Vec::new(),
            window,
            max_crashes: max_crashes.max(1),
        }
    }

    pub fn decide_startup(&self, shift_held: bool, shell_exists: bool) -> Action {
        if shift_held {
            return Action::FallbackToExplorer(FallbackReason::ShiftHeldAtSignIn);
        }
        if !shell_exists {
            return Action::FallbackToExplorer(FallbackReason::ShellMissing);
        }
        Action::LaunchShell
    }

    pub fn on_shell_exit(&mut self, exit: ShellExit, now: Duration) -> Action {
        match exit {
            ShellExit::SessionEnding => Action::StopCleanly,
            ShellExit::SpawnFailed => Action::FallbackToExplorer(FallbackReason::SpawnFailed),
            ShellExit::WaitFailed => Action::FallbackToExplorer(FallbackReason::WaitFailed),
            ShellExit::Exited(code) if code == EXIT_SESSION_END => Action::StopCleanly,
            ShellExit::Exited(code) if code == EXIT_RESTORE_EXPLORER => {
                Action::FallbackToExplorer(FallbackReason::ShellRequestedExplorer)
            }
            ShellExit::Exited(code) => {
                self.crash_times
                    .retain(|t| now.saturating_sub(*t) <= self.window);
                self.crash_times.push(now);
                let crashes = self.crash_times.len();
                if crashes >= self.max_crashes {
                    Action::FallbackToExplorer(FallbackReason::CrashLoop {
                        crashes,
                        last_code: code,
                    })
                } else {
                    Action::RestartShell {
                        attempt: crashes,
                        last_code: code,
                    }
                }
            }
        }
    }

    #[cfg(test)]
    pub fn crashes_in_window(&self) -> usize {
        self.crash_times.len()
    }
}

/// System boundary for `kimpor-guard.exe`. Implemented by Win32 in `guard.rs` and mocked in tests.
pub trait GuardHost {
    fn now(&self) -> Duration;
    fn is_shift_held(&self) -> bool;
    fn is_session_ending(&self) -> bool;
    fn shell_exists(&self) -> bool;
    fn shell_window_owner(&self) -> ShellOwner;
    fn shell_app_runtime_exists(&self) -> bool;
    fn darken_desktop_colour(&mut self) -> bool;
    fn mark_session_startup_run(&mut self) -> bool;
    fn start_shell_app_runtime(&mut self) -> Result<bool, String>;
    fn hide_shell_app_runtime_desktop(&mut self) -> bool;
    fn end_shell_app_runtime(&mut self) -> bool;
    fn spawn_and_wait_shell(&mut self) -> ShellExit;
    fn signal_winlogon_ready(&mut self);
    fn delete_user_shell_value(&mut self) -> Result<bool, String>;
    fn launch_explorer(&mut self) -> Result<(), String>;
    fn sleep(&mut self, duration: Duration);
    fn log(&mut self, msg: &str);
}

/// Prepares Windows 11's `ShellAppRuntime.exe` BEFORE `kimpor-shell.exe` starts so Store/UWP
/// apps and `ms-settings:` can activate without `explorer.exe`.
fn prepare_shell_app_runtime<H: GuardHost>(host: &mut H) {
    let owner = host.shell_window_owner();
    match owner {
        ShellOwner::Explorer => {
            host.log("explorer.exe already owns the shell window; skipping ShellAppRuntime");
            return;
        }
        ShellOwner::ShellAppRuntime => {
            host.log("ShellAppRuntime.exe already owns the shell window");
            if host.hide_shell_app_runtime_desktop() {
                host.log("hid ShellAppRuntime desktop window");
            }
            return;
        }
        ShellOwner::None | ShellOwner::Other(_) => {}
    }

    if host.darken_desktop_colour() {
        host.log("darkened bare desktop background colour for this session");
    }

    if !host.shell_app_runtime_exists() {
        host.log("ShellAppRuntime.exe not present on this Windows build; continuing without it");
        return;
    }

    // Must write volatile session startup markers BEFORE starting ShellAppRuntime.exe so it
    // does not run Run/Startup entries (including disabled ones) on its own.
    if host.mark_session_startup_run() {
        host.log("wrote volatile RunStuffHasBeenRun and StartupHasBeenRun session markers");
    } else {
        host.log("warning: could not write volatile session startup markers");
    }

    match host.start_shell_app_runtime() {
        Ok(true) => host.log("started ShellAppRuntime.exe"),
        Ok(false) => host.log("ShellAppRuntime.exe start skipped"),
        Err(e) => host.log(&format!("warning: ShellAppRuntime.exe failed to start: {e}")),
    }

    if host.hide_shell_app_runtime_desktop() {
        host.log("hid ShellAppRuntime solid-colour desktop window");
    }
}

/// Runs the guard supervisor loop. Every unknown or failing case ends in Explorer.
pub fn run_guard<H: GuardHost>(host: &mut H) -> GuardOutcome {
    let mut machine = GuardMachine::default();

    match machine.decide_startup(host.is_shift_held(), host.shell_exists()) {
        Action::LaunchShell => {}
        Action::FallbackToExplorer(reason) => return execute_fallback(host, reason),
        Action::StopCleanly => return GuardOutcome::SessionEnded,
        Action::RestartShell { .. } => {}
    }

    // Start ShellAppRuntime BEFORE the shell so UWP/Store apps and ms-settings: can activate.
    prepare_shell_app_runtime(host);

    loop {
        if host.is_session_ending() {
            host.log("session ending; guard exiting cleanly");
            return GuardOutcome::SessionEnded;
        }
        if !host.shell_exists() {
            return execute_fallback(host, FallbackReason::ShellMissing);
        }

        host.log("starting kimpor-shell.exe");
        let exit = host.spawn_and_wait_shell();
        if host.is_session_ending() {
            host.log("session ending observed after shell exit; guard exiting cleanly");
            return GuardOutcome::SessionEnded;
        }
        let now = host.now();

        match machine.on_shell_exit(exit, now) {
            Action::StopCleanly => {
                host.log("shell exited for session end; guard exiting cleanly");
                return GuardOutcome::SessionEnded;
            }
            Action::FallbackToExplorer(reason) => {
                return execute_fallback(host, reason);
            }
            Action::RestartShell { attempt, last_code } => {
                host.log(&format!(
                    "kimpor-shell.exe exited unexpectedly (code={last_code}, crash {attempt}/{MAX_CRASHES_IN_WINDOW} in 60s); restarting"
                ));
                host.sleep(RESTART_DELAY);
                if host.is_shift_held() {
                    return execute_fallback(host, FallbackReason::ShiftHeldDuringRestart);
                }
            }
            Action::LaunchShell => {}
        }
    }
}

/// Always clears `HKCU\...\Winlogon\Shell` AND ends `ShellAppRuntime.exe` BEFORE launching
/// `explorer.exe`, otherwise Explorer exits immediately or only opens a folder window.
fn execute_fallback<H: GuardHost>(host: &mut H, reason: FallbackReason) -> GuardOutcome {
    host.log(&format!("falling back to Windows Explorer: {reason:?}"));
    host.signal_winlogon_ready();

    let registry_cleared = match host.delete_user_shell_value() {
        Ok(existed) => {
            host.log(if existed {
                "deleted HKCU Winlogon\\Shell value"
            } else {
                "HKCU Winlogon\\Shell value already absent"
            });
            true
        }
        Err(err) => {
            host.log(&format!(
                "warning: failed to delete HKCU Winlogon\\Shell: {err}"
            ));
            false
        }
    };

    let shell_app_runtime_ended = host.end_shell_app_runtime();
    if shell_app_runtime_ended {
        host.log("ended ShellAppRuntime.exe before launching explorer.exe");
    }

    let explorer_launched = match host.launch_explorer() {
        Ok(()) => {
            host.log("launched explorer.exe");
            true
        }
        Err(err) => {
            host.log(&format!("error: failed to launch explorer.exe: {err}"));
            false
        }
    };

    GuardOutcome::RestoredExplorer {
        reason,
        registry_cleared,
        shell_app_runtime_ended,
        explorer_launched,
    }
}

/// Report from `kimpor-guard.exe --restore`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoreReport {
    pub value_deleted: bool,
    pub delete_error: Option<String>,
    pub shell_app_runtime_ended: bool,
    pub explorer_launched: bool,
    pub launch_error: Option<String>,
}

/// Manual escape hatch (`kimpor-guard.exe --restore`).
pub fn run_restore<H: GuardHost>(host: &mut H) -> RestoreReport {
    let (value_deleted, delete_error) = match host.delete_user_shell_value() {
        Ok(existed) => {
            host.log(if existed {
                "--restore: deleted HKCU Winlogon\\Shell"
            } else {
                "--restore: HKCU Winlogon\\Shell was not set"
            });
            (existed, None)
        }
        Err(e) => {
            host.log(&format!("--restore: failed to delete Shell value: {e}"));
            (false, Some(e))
        }
    };

    // Only skip launching explorer.exe if explorer.exe ITSELF already owns the shell window.
    // If ShellAppRuntime.exe owns GetShellWindow(), we MUST end it first and launch Explorer.
    if host.shell_window_owner() == ShellOwner::Explorer {
        return RestoreReport {
            value_deleted,
            delete_error,
            shell_app_runtime_ended: false,
            explorer_launched: false,
            launch_error: None,
        };
    }

    let shell_app_runtime_ended = host.end_shell_app_runtime();
    host.signal_winlogon_ready();
    match host.launch_explorer() {
        Ok(()) => {
            host.log("--restore: launched explorer.exe");
            RestoreReport {
                value_deleted,
                delete_error,
                shell_app_runtime_ended,
                explorer_launched: true,
                launch_error: None,
            }
        }
        Err(e) => {
            host.log(&format!("--restore: failed to launch explorer.exe: {e}"));
            RestoreReport {
                value_deleted,
                delete_error,
                shell_app_runtime_ended,
                explorer_launched: false,
                launch_error: Some(e),
            }
        }
    }
}

/// Snapshot of shell replacement status for `kimpor-guard.exe --status`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusSnapshot {
    pub hkcu_shell: Option<String>,
    pub hklm_shell: Option<String>,
    pub shell_binary_present: bool,
    pub kimpor_shell_running: bool,
    pub shell_window_owner: ShellOwner,
    pub configured_taskbar: &'static str,
}

impl StatusSnapshot {
    pub fn format_report(&self) -> String {
        let hkcu = self
            .hkcu_shell
            .as_deref()
            .unwrap_or("<not set (uses HKLM default)>");
        let hklm = self.hklm_shell.as_deref().unwrap_or("<not set>");
        format!(
            "Kimpor Shell Guard Status\n\
             HKCU Winlogon\\Shell : {hkcu}\n\
             HKLM Winlogon\\Shell : {hklm}\n\
             kimpor-shell.exe    : {}\n\
             KimporShellHost     : {}\n\
             Shell Window Owner  : {}\n\
             Taskbar Setting     : {}\n",
            if self.shell_binary_present {
                "present"
            } else {
                "MISSING"
            },
            if self.kimpor_shell_running {
                "running"
            } else {
                "not running"
            },
            self.shell_window_owner.display_label(),
            self.configured_taskbar,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    struct FakeHost {
        clock: Duration,
        shift_held: bool,
        shift_after_sleep: bool,
        session_ending: bool,
        shell_exists: bool,
        shell_owner: ShellOwner,
        runtime_exists: bool,
        runtime_running: bool,
        exits: VecDeque<(ShellExit, Duration)>,
        events: Vec<String>,
        delete_result: Result<bool, String>,
        launch_result: Result<(), String>,
    }

    impl FakeHost {
        fn new() -> Self {
            Self {
                clock: Duration::from_secs(0),
                shift_held: false,
                shift_after_sleep: false,
                session_ending: false,
                shell_exists: true,
                shell_owner: ShellOwner::None,
                runtime_exists: true,
                runtime_running: false,
                exits: VecDeque::new(),
                events: Vec::new(),
                delete_result: Ok(true),
                launch_result: Ok(()),
            }
        }
    }

    impl GuardHost for FakeHost {
        fn now(&self) -> Duration {
            self.clock
        }
        fn is_shift_held(&self) -> bool {
            self.shift_held
        }
        fn is_session_ending(&self) -> bool {
            self.session_ending
        }
        fn shell_exists(&self) -> bool {
            self.shell_exists
        }
        fn shell_window_owner(&self) -> ShellOwner {
            self.shell_owner.clone()
        }
        fn shell_app_runtime_exists(&self) -> bool {
            self.runtime_exists
        }
        fn darken_desktop_colour(&mut self) -> bool {
            self.events.push("darken_desktop_colour".into());
            true
        }
        fn mark_session_startup_run(&mut self) -> bool {
            self.events.push("mark_startup_run".into());
            true
        }
        fn start_shell_app_runtime(&mut self) -> Result<bool, String> {
            self.events.push("start_shell_app_runtime".into());
            self.runtime_running = true;
            self.shell_owner = ShellOwner::ShellAppRuntime;
            Ok(true)
        }
        fn hide_shell_app_runtime_desktop(&mut self) -> bool {
            self.events.push("hide_shell_app_runtime_desktop".into());
            self.shell_owner == ShellOwner::ShellAppRuntime
        }
        fn end_shell_app_runtime(&mut self) -> bool {
            self.events.push("end_shell_app_runtime".into());
            let was_running = self.runtime_running || self.shell_owner == ShellOwner::ShellAppRuntime;
            self.runtime_running = false;
            if self.shell_owner == ShellOwner::ShellAppRuntime {
                self.shell_owner = ShellOwner::None;
            }
            was_running
        }
        fn spawn_and_wait_shell(&mut self) -> ShellExit {
            self.events.push("spawn_shell".into());
            match self.exits.pop_front() {
                Some((exit, dt)) => {
                    self.clock += dt;
                    exit
                }
                None => ShellExit::WaitFailed,
            }
        }
        fn signal_winlogon_ready(&mut self) {
            self.events.push("signal_ready".into());
        }
        fn delete_user_shell_value(&mut self) -> Result<bool, String> {
            self.events.push("delete_shell_value".into());
            self.delete_result.clone()
        }
        fn launch_explorer(&mut self) -> Result<(), String> {
            self.events.push("launch_explorer".into());
            self.launch_result.clone()
        }
        fn sleep(&mut self, duration: Duration) {
            self.events.push("sleep".into());
            self.clock += duration;
            if self.shift_after_sleep {
                self.shift_held = true;
            }
        }
        fn log(&mut self, _msg: &str) {}
    }

    #[test]
    fn startup_order_writes_markers_before_shell_app_runtime_before_hide_before_shell() {
        let mut host = FakeHost::new();
        host.exits
            .push_back((ShellExit::Exited(EXIT_SESSION_END), Duration::from_secs(60)));

        let out = run_guard(&mut host);
        assert_eq!(out, GuardOutcome::SessionEnded);
        assert_eq!(
            host.events,
            vec![
                "darken_desktop_colour",
                "mark_startup_run",
                "start_shell_app_runtime",
                "hide_shell_app_runtime_desktop",
                "spawn_shell",
            ]
        );
    }

    #[test]
    fn skips_shell_app_runtime_when_missing_or_when_explorer_owns_shell_window() {
        let mut missing = FakeHost::new();
        missing.runtime_exists = false;
        missing
            .exits
            .push_back((ShellExit::Exited(EXIT_SESSION_END), Duration::from_secs(5)));
        assert_eq!(run_guard(&mut missing), GuardOutcome::SessionEnded);
        assert_eq!(missing.events, vec!["darken_desktop_colour", "spawn_shell"]);

        let mut explorer = FakeHost::new();
        explorer.shell_owner = ShellOwner::Explorer;
        explorer
            .exits
            .push_back((ShellExit::Exited(EXIT_SESSION_END), Duration::from_secs(5)));
        assert_eq!(run_guard(&mut explorer), GuardOutcome::SessionEnded);
        // Never touches markers, ShellAppRuntime, or Explorer's desktop window.
        assert_eq!(explorer.events, vec!["spawn_shell"]);
    }

    #[test]
    fn already_running_shell_app_runtime_only_hides_desktop_without_restarting() {
        let mut host = FakeHost::new();
        host.shell_owner = ShellOwner::ShellAppRuntime;
        host.runtime_running = true;
        host.exits
            .push_back((ShellExit::Exited(EXIT_SESSION_END), Duration::from_secs(5)));

        assert_eq!(run_guard(&mut host), GuardOutcome::SessionEnded);
        assert_eq!(
            host.events,
            vec!["hide_shell_app_runtime_desktop", "spawn_shell"]
        );
    }

    #[test]
    fn shift_at_sign_in_immediately_restores_explorer_and_ends_runtime_first() {
        let mut host = FakeHost::new();
        host.shift_held = true;
        host.shell_owner = ShellOwner::ShellAppRuntime;
        host.runtime_running = true;

        let out = run_guard(&mut host);
        assert_eq!(
            out,
            GuardOutcome::RestoredExplorer {
                reason: FallbackReason::ShiftHeldAtSignIn,
                registry_cleared: true,
                shell_app_runtime_ended: true,
                explorer_launched: true,
            }
        );
        // Must delete Shell value and end ShellAppRuntime BEFORE launching explorer.exe, and never spawn shell.
        assert_eq!(
            host.events,
            vec![
                "signal_ready",
                "delete_shell_value",
                "end_shell_app_runtime",
                "launch_explorer",
            ]
        );
    }

    #[test]
    fn missing_shell_immediately_restores_explorer_and_ends_runtime_before_explorer() {
        let mut host = FakeHost::new();
        host.shell_exists = false;

        let out = run_guard(&mut host);
        assert_eq!(
            out,
            GuardOutcome::RestoredExplorer {
                reason: FallbackReason::ShellMissing,
                registry_cleared: true,
                shell_app_runtime_ended: false,
                explorer_launched: true,
            }
        );
        assert_eq!(
            host.events,
            vec![
                "signal_ready",
                "delete_shell_value",
                "end_shell_app_runtime",
                "launch_explorer",
            ]
        );
    }

    #[test]
    fn three_crashes_within_one_minute_ends_shell_app_runtime_before_launching_explorer() {
        let mut host = FakeHost::new();
        host.exits
            .push_back((ShellExit::Exited(1), Duration::from_secs(5)));
        host.exits
            .push_back((ShellExit::Exited(0xC0000005), Duration::from_secs(10)));
        host.exits
            .push_back((ShellExit::Exited(2), Duration::from_secs(20)));

        let out = run_guard(&mut host);
        assert_eq!(
            out,
            GuardOutcome::RestoredExplorer {
                reason: FallbackReason::CrashLoop {
                    crashes: 3,
                    last_code: 2,
                },
                registry_cleared: true,
                shell_app_runtime_ended: true,
                explorer_launched: true,
            }
        );
        let mark_pos = host
            .events
            .iter()
            .position(|e| e == "mark_startup_run")
            .unwrap();
        let start_rt_pos = host
            .events
            .iter()
            .position(|e| e == "start_shell_app_runtime")
            .unwrap();
        let shell_pos = host.events.iter().position(|e| e == "spawn_shell").unwrap();
        let del_pos = host
            .events
            .iter()
            .position(|e| e == "delete_shell_value")
            .unwrap();
        let end_rt_pos = host
            .events
            .iter()
            .position(|e| e == "end_shell_app_runtime")
            .unwrap();
        let exp_pos = host
            .events
            .iter()
            .position(|e| e == "launch_explorer")
            .unwrap();
        assert!(mark_pos < start_rt_pos);
        assert!(start_rt_pos < shell_pos);
        assert!(del_pos < end_rt_pos);
        assert!(end_rt_pos < exp_pos);
    }

    #[test]
    fn crashes_spread_past_60s_window_do_not_trigger_fallback() {
        let mut host = FakeHost::new();
        host.exits
            .push_back((ShellExit::Exited(1), Duration::from_secs(10)));
        host.exits
            .push_back((ShellExit::Exited(1), Duration::from_secs(10)));
        host.exits
            .push_back((ShellExit::Exited(1), Duration::from_secs(70)));
        host.exits
            .push_back((ShellExit::Exited(1), Duration::from_secs(10)));
        host.exits
            .push_back((ShellExit::Exited(EXIT_SESSION_END), Duration::from_secs(5)));

        let out = run_guard(&mut host);
        assert_eq!(out, GuardOutcome::SessionEnded);
        assert!(!host.events.iter().any(|e| e == "launch_explorer"));
    }

    #[test]
    fn shell_requesting_explorer_ends_runtime_before_launching_explorer() {
        let mut host = FakeHost::new();
        host.exits.push_back((
            ShellExit::Exited(EXIT_RESTORE_EXPLORER),
            Duration::from_secs(120),
        ));

        let out = run_guard(&mut host);
        assert_eq!(
            out,
            GuardOutcome::RestoredExplorer {
                reason: FallbackReason::ShellRequestedExplorer,
                registry_cleared: true,
                shell_app_runtime_ended: true,
                explorer_launched: true,
            }
        );
        let end_pos = host
            .events
            .iter()
            .position(|e| e == "end_shell_app_runtime")
            .unwrap();
        let exp_pos = host
            .events
            .iter()
            .position(|e| e == "launch_explorer")
            .unwrap();
        assert!(end_pos < exp_pos);
    }

    #[test]
    fn spawn_or_wait_failure_ends_runtime_and_launches_explorer() {
        for (exit, expected) in [
            (ShellExit::SpawnFailed, FallbackReason::SpawnFailed),
            (ShellExit::WaitFailed, FallbackReason::WaitFailed),
        ] {
            let mut host = FakeHost::new();
            host.exits.push_back((exit, Duration::from_secs(0)));
            let out = run_guard(&mut host);
            assert_eq!(
                out,
                GuardOutcome::RestoredExplorer {
                    reason: expected,
                    registry_cleared: true,
                    shell_app_runtime_ended: true,
                    explorer_launched: true,
                }
            );
            let end_pos = host
                .events
                .iter()
                .position(|e| e == "end_shell_app_runtime")
                .unwrap();
            let exp_pos = host
                .events
                .iter()
                .position(|e| e == "launch_explorer")
                .unwrap();
            assert!(end_pos < exp_pos);
        }
    }

    #[test]
    fn unexpected_zero_exit_still_counts_as_crash_not_black_screen() {
        let mut host = FakeHost::new();
        host.exits
            .push_back((ShellExit::Exited(0), Duration::from_secs(1)));
        host.exits
            .push_back((ShellExit::Exited(0), Duration::from_secs(1)));
        host.exits
            .push_back((ShellExit::Exited(0), Duration::from_secs(1)));

        let out = run_guard(&mut host);
        assert_eq!(
            out,
            GuardOutcome::RestoredExplorer {
                reason: FallbackReason::CrashLoop {
                    crashes: 3,
                    last_code: 0,
                },
                registry_cleared: true,
                shell_app_runtime_ended: true,
                explorer_launched: true,
            }
        );
    }

    #[test]
    fn shift_held_during_restart_delay_ends_runtime_and_restores_explorer() {
        let mut host = FakeHost::new();
        host.shift_after_sleep = true;
        host.exits
            .push_back((ShellExit::Exited(1), Duration::from_secs(1)));

        let out = run_guard(&mut host);
        assert_eq!(
            out,
            GuardOutcome::RestoredExplorer {
                reason: FallbackReason::ShiftHeldDuringRestart,
                registry_cleared: true,
                shell_app_runtime_ended: true,
                explorer_launched: true,
            }
        );
    }

    #[test]
    fn registry_delete_error_still_ends_runtime_and_launches_explorer() {
        let mut host = FakeHost::new();
        host.shift_held = true;
        host.shell_owner = ShellOwner::ShellAppRuntime;
        host.delete_result = Err("access denied".into());

        let out = run_guard(&mut host);
        assert_eq!(
            out,
            GuardOutcome::RestoredExplorer {
                reason: FallbackReason::ShiftHeldAtSignIn,
                registry_cleared: false,
                shell_app_runtime_ended: true,
                explorer_launched: true,
            }
        );
        let end_pos = host
            .events
            .iter()
            .position(|e| e == "end_shell_app_runtime")
            .unwrap();
        let exp_pos = host
            .events
            .iter()
            .position(|e| e == "launch_explorer")
            .unwrap();
        assert!(end_pos < exp_pos);
    }

    #[test]
    fn manual_restore_ends_shell_app_runtime_and_launches_explorer_even_though_shell_window_exists()
    {
        // Explorer owns shell window -> do not relaunch Explorer or touch ShellAppRuntime.
        let mut with_explorer = FakeHost::new();
        with_explorer.shell_owner = ShellOwner::Explorer;
        let rep = run_restore(&mut with_explorer);
        assert!(rep.value_deleted);
        assert!(!rep.shell_app_runtime_ended);
        assert!(!rep.explorer_launched);
        assert_eq!(with_explorer.events, vec!["delete_shell_value"]);

        // ShellAppRuntime owns shell window -> MUST end ShellAppRuntime first and launch Explorer!
        let mut with_runtime = FakeHost::new();
        with_runtime.shell_owner = ShellOwner::ShellAppRuntime;
        with_runtime.runtime_running = true;
        let rep = run_restore(&mut with_runtime);
        assert!(rep.value_deleted);
        assert!(rep.shell_app_runtime_ended);
        assert!(rep.explorer_launched);
        assert_eq!(
            with_runtime.events,
            vec![
                "delete_shell_value",
                "end_shell_app_runtime",
                "signal_ready",
                "launch_explorer",
            ]
        );

        // No shell window -> launch Explorer cleanly.
        let mut with_none = FakeHost::new();
        with_none.shell_owner = ShellOwner::None;
        let rep = run_restore(&mut with_none);
        assert!(rep.value_deleted);
        assert!(!rep.shell_app_runtime_ended);
        assert!(rep.explorer_launched);
        assert_eq!(
            with_none.events,
            vec![
                "delete_shell_value",
                "end_shell_app_runtime",
                "signal_ready",
                "launch_explorer",
            ]
        );
    }

    #[test]
    fn session_ending_stops_cleanly_without_restoring_explorer() {
        let mut host = FakeHost::new();
        host.exits
            .push_back((ShellExit::SessionEnding, Duration::from_secs(10)));
        assert_eq!(run_guard(&mut host), GuardOutcome::SessionEnded);
        assert!(!host.events.iter().any(|e| e == "delete_shell_value"));
        assert!(!host.events.iter().any(|e| e == "launch_explorer"));
    }

    #[test]
    fn startup_marker_paths_match_explorer_session_info_keys() {
        assert_eq!(
            startup_marker_path(2, "RunStuffHasBeenRun"),
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\SessionInfo\2\RunStuffHasBeenRun"
        );
        assert_eq!(
            startup_marker_path(2, "StartupHasBeenRun"),
            r"Software\Microsoft\Windows\CurrentVersion\Explorer\SessionInfo\2\StartupHasBeenRun"
        );
    }

    #[test]
    fn pure_machine_window_pruning_boundary() {
        let mut m = GuardMachine::new(Duration::from_secs(60), 3);
        assert_eq!(
            m.on_shell_exit(ShellExit::Exited(1), Duration::from_secs(0)),
            Action::RestartShell {
                attempt: 1,
                last_code: 1
            }
        );
        assert_eq!(
            m.on_shell_exit(ShellExit::Exited(1), Duration::from_secs(60)),
            Action::RestartShell {
                attempt: 2,
                last_code: 1
            }
        );
        assert_eq!(m.crashes_in_window(), 2);
        assert_eq!(
            m.on_shell_exit(ShellExit::Exited(1), Duration::from_secs(61)),
            Action::RestartShell {
                attempt: 2,
                last_code: 1
            }
        );
        assert_eq!(
            m.on_shell_exit(ShellExit::Exited(9), Duration::from_secs(62)),
            Action::FallbackToExplorer(FallbackReason::CrashLoop {
                crashes: 3,
                last_code: 9,
            })
        );
    }
}
