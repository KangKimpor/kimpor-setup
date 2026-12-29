//! Pure state machine and safety orchestration for `kimpor-guard.exe`.
//!
//! Zero Win32 dependencies live here so every recovery path can be tested deterministically
//! without ever touching the host registry, processes, or window system.

use std::time::Duration;

/// Exit code returned by `kimpor-shell.exe` when the user explicitly asks to restore Explorer.
pub const EXIT_RESTORE_EXPLORER: u32 = 42;
/// Exit code returned by `kimpor-shell.exe` when Windows is ending the user session (logoff/shutdown).
pub const EXIT_SESSION_END: u32 = 99;

/// Crash loop threshold: 3 crashes within 60 seconds falls back to Windows Explorer.
pub const MAX_CRASHES_IN_WINDOW: usize = 3;
pub const CRASH_WINDOW: Duration = Duration::from_secs(60);
pub const RESTART_DELAY: Duration = Duration::from_millis(300);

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
    fn has_shell_window(&self) -> bool;
    fn spawn_and_wait_shell(&mut self) -> ShellExit;
    fn signal_winlogon_ready(&mut self);
    fn delete_user_shell_value(&mut self) -> Result<bool, String>;
    fn launch_explorer(&mut self) -> Result<(), String>;
    fn sleep(&mut self, duration: Duration);
    fn log(&mut self, msg: &str);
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

/// Always clears `HKCU\...\Winlogon\Shell` BEFORE launching `explorer.exe` so Explorer takes over
/// the desktop instead of opening a folder window, and signals Winlogon ready events so the screen
/// never stays black.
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
        explorer_launched,
    }
}

/// Report from `kimpor-guard.exe --restore`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoreReport {
    pub value_deleted: bool,
    pub delete_error: Option<String>,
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

    if host.has_shell_window() {
        return RestoreReport {
            value_deleted,
            delete_error,
            explorer_launched: false,
            launch_error: None,
        };
    }

    host.signal_winlogon_ready();
    match host.launch_explorer() {
        Ok(()) => {
            host.log("--restore: no shell window was active, launched explorer.exe");
            RestoreReport {
                value_deleted,
                delete_error,
                explorer_launched: true,
                launch_error: None,
            }
        }
        Err(e) => {
            host.log(&format!("--restore: failed to launch explorer.exe: {e}"));
            RestoreReport {
                value_deleted,
                delete_error,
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
    pub any_shell_window_active: bool,
    pub configured_taskbar: &'static str,
}

impl StatusSnapshot {
    pub fn format_report(&self) -> String {
        let hkcu = self.hkcu_shell.as_deref().unwrap_or("<not set (uses HKLM default)>");
        let hklm = self.hklm_shell.as_deref().unwrap_or("<not set>");
        format!(
            "Kimpor Shell Guard Status\n\
             HKCU Winlogon\\Shell : {hkcu}\n\
             HKLM Winlogon\\Shell : {hklm}\n\
             kimpor-shell.exe    : {}\n\
             KimporShellHost     : {}\n\
             Active Shell Window : {}\n\
             Taskbar Setting     : {}\n",
            if self.shell_binary_present { "present" } else { "MISSING" },
            if self.kimpor_shell_running { "running" } else { "not running" },
            if self.any_shell_window_active { "present" } else { "none" },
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
        has_shell_window: bool,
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
                has_shell_window: false,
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
        fn has_shell_window(&self) -> bool {
            self.has_shell_window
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
    fn shift_at_sign_in_immediately_restores_explorer_before_launching_shell() {
        let mut host = FakeHost::new();
        host.shift_held = true;

        let out = run_guard(&mut host);
        assert_eq!(
            out,
            GuardOutcome::RestoredExplorer {
                reason: FallbackReason::ShiftHeldAtSignIn,
                registry_cleared: true,
                explorer_launched: true,
            }
        );
        // Must delete Shell value BEFORE launching explorer.exe, and never spawn shell.
        assert_eq!(
            host.events,
            vec!["signal_ready", "delete_shell_value", "launch_explorer"]
        );
    }

    #[test]
    fn missing_shell_immediately_restores_explorer() {
        let mut host = FakeHost::new();
        host.shell_exists = false;

        let out = run_guard(&mut host);
        assert_eq!(
            out,
            GuardOutcome::RestoredExplorer {
                reason: FallbackReason::ShellMissing,
                registry_cleared: true,
                explorer_launched: true,
            }
        );
        assert_eq!(
            host.events,
            vec!["signal_ready", "delete_shell_value", "launch_explorer"]
        );
    }

    #[test]
    fn three_crashes_within_one_minute_triggers_fallback() {
        let mut host = FakeHost::new();
        host.exits.push_back((ShellExit::Exited(1), Duration::from_secs(5)));
        host.exits.push_back((ShellExit::Exited(0xC0000005), Duration::from_secs(10)));
        host.exits.push_back((ShellExit::Exited(2), Duration::from_secs(20)));

        let out = run_guard(&mut host);
        assert_eq!(
            out,
            GuardOutcome::RestoredExplorer {
                reason: FallbackReason::CrashLoop {
                    crashes: 3,
                    last_code: 2,
                },
                registry_cleared: true,
                explorer_launched: true,
            }
        );
        let del_pos = host.events.iter().position(|e| e == "delete_shell_value").unwrap();
        let exp_pos = host.events.iter().position(|e| e == "launch_explorer").unwrap();
        assert!(del_pos < exp_pos, "Shell value must be deleted before Explorer starts");
    }

    #[test]
    fn crashes_spread_past_60s_window_do_not_trigger_fallback() {
        let mut host = FakeHost::new();
        // Crash 1 at t=10s, Crash 2 at t=20s, Crash 3 at t=90s (prunes t=10s & t=20s -> only 1 in window!),
        // Crash 4 at t=100s (2 in window), then clean session end.
        host.exits.push_back((ShellExit::Exited(1), Duration::from_secs(10)));
        host.exits.push_back((ShellExit::Exited(1), Duration::from_secs(10)));
        host.exits.push_back((ShellExit::Exited(1), Duration::from_secs(70)));
        host.exits.push_back((ShellExit::Exited(1), Duration::from_secs(10)));
        host.exits.push_back((ShellExit::Exited(EXIT_SESSION_END), Duration::from_secs(5)));

        let out = run_guard(&mut host);
        assert_eq!(out, GuardOutcome::SessionEnded);
        assert!(!host.events.iter().any(|e| e == "launch_explorer"));
    }

    #[test]
    fn shell_requesting_explorer_falls_back_immediately() {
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
                explorer_launched: true,
            }
        );
    }

    #[test]
    fn spawn_or_wait_failure_always_ends_in_explorer() {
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
                    explorer_launched: true,
                }
            );
        }
    }

    #[test]
    fn unexpected_zero_exit_still_counts_as_crash_not_black_screen() {
        let mut host = FakeHost::new();
        host.exits.push_back((ShellExit::Exited(0), Duration::from_secs(1)));
        host.exits.push_back((ShellExit::Exited(0), Duration::from_secs(1)));
        host.exits.push_back((ShellExit::Exited(0), Duration::from_secs(1)));

        let out = run_guard(&mut host);
        assert_eq!(
            out,
            GuardOutcome::RestoredExplorer {
                reason: FallbackReason::CrashLoop {
                    crashes: 3,
                    last_code: 0,
                },
                registry_cleared: true,
                explorer_launched: true,
            }
        );
    }

    #[test]
    fn shift_held_during_restart_delay_falls_back_to_explorer() {
        let mut host = FakeHost::new();
        host.shift_after_sleep = true;
        host.exits.push_back((ShellExit::Exited(1), Duration::from_secs(1)));

        let out = run_guard(&mut host);
        assert_eq!(
            out,
            GuardOutcome::RestoredExplorer {
                reason: FallbackReason::ShiftHeldDuringRestart,
                registry_cleared: true,
                explorer_launched: true,
            }
        );
    }

    #[test]
    fn registry_delete_error_still_launches_explorer() {
        let mut host = FakeHost::new();
        host.shift_held = true;
        host.delete_result = Err("access denied".into());

        let out = run_guard(&mut host);
        assert_eq!(
            out,
            GuardOutcome::RestoredExplorer {
                reason: FallbackReason::ShiftHeldAtSignIn,
                registry_cleared: false,
                explorer_launched: true,
            }
        );
        assert!(host.events.contains(&"launch_explorer".to_string()));
    }

    #[test]
    fn manual_restore_deletes_value_and_launches_explorer_only_when_no_shell_window() {
        let mut host_with_shell = FakeHost::new();
        host_with_shell.has_shell_window = true;
        let rep = run_restore(&mut host_with_shell);
        assert!(rep.value_deleted);
        assert!(!rep.explorer_launched);

        let mut host_no_shell = FakeHost::new();
        host_no_shell.has_shell_window = false;
        let rep = run_restore(&mut host_no_shell);
        assert!(rep.value_deleted);
        assert!(rep.explorer_launched);
        assert_eq!(
            host_no_shell.events,
            vec!["delete_shell_value", "signal_ready", "launch_explorer"]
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
    fn pure_machine_window_pruning_boundary() {
        let mut m = GuardMachine::new(Duration::from_secs(60), 3);
        assert_eq!(
            m.on_shell_exit(ShellExit::Exited(1), Duration::from_secs(0)),
            Action::RestartShell { attempt: 1, last_code: 1 }
        );
        assert_eq!(
            m.on_shell_exit(ShellExit::Exited(1), Duration::from_secs(60)),
            Action::RestartShell { attempt: 2, last_code: 1 }
        );
        assert_eq!(m.crashes_in_window(), 2);
        // At t=61, t=0 is outside the 60s window, so only t=60 and t=61 remain (2 crashes).
        assert_eq!(
            m.on_shell_exit(ShellExit::Exited(1), Duration::from_secs(61)),
            Action::RestartShell { attempt: 2, last_code: 1 }
        );
        // At t=62, t=60, t=61, t=62 are all in window -> 3 crashes -> fallback!
        assert_eq!(
            m.on_shell_exit(ShellExit::Exited(9), Duration::from_secs(62)),
            Action::FallbackToExplorer(FallbackReason::CrashLoop {
                crashes: 3,
                last_code: 9,
            })
        );
    }
}
