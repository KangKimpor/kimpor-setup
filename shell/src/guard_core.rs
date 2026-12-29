//! Pure state machine and safety orchestration for `kimpor-guard.exe`.
//!
//! Zero Win32 dependencies live here so every startup, `ShellAppRuntime.exe`, readiness timeout,
//! hang watch, `--restore` IPC, and verified Explorer recovery path can be tested deterministically
//! without ever touching the host registry, processes, or window system.

use std::time::Duration;

/// Exit code returned by `kimpor-shell.exe` when the user explicitly asks to restore Explorer.
pub const EXIT_RESTORE_EXPLORER: u32 = 42;
/// Exit code returned by `kimpor-shell.exe` when Windows is ending the user session (logoff/shutdown).
pub const EXIT_SESSION_END: u32 = 99;

/// Crash loop threshold: 3 crashes/hangs/timeouts within 60 seconds falls back to Windows Explorer.
pub const MAX_CRASHES_IN_WINDOW: usize = 3;
pub const CRASH_WINDOW: Duration = Duration::from_secs(60);
pub const RESTART_DELAY: Duration = Duration::from_millis(300);
/// Maximum retries when verifying that Explorer has reclaimed the desktop.
pub const MAX_FALLBACK_ATTEMPTS: usize = 3;

/// Environment variable passed from `kimpor-guard.exe` to `kimpor-shell.exe` naming the
/// manual-reset event that the shell signals ONLY after desktop and taskbar paint succeed.
pub const READY_EVENT_ENV: &str = "KIMPOR_SHELL_READY_EVENT";

/// Named session-local IPC events allowing `kimpor-guard.exe --restore` to ask the running
/// supervisor guard to tear everything down cleanly and verify Explorer.
pub const RESTORE_IPC_EVENT: &str = r"Local\KimporGuardRestore";
pub const RESTORE_DONE_EVENT: &str = r"Local\KimporGuardRestoreDone";

/// Volatile per-session keys Explorer writes before running startup entries.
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
    RestoreIpcRequested,
    CrashLoop { crashes: usize, last_code: u32 },
}

/// Outcome of launching and supervising one `kimpor-shell.exe` process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShellExit {
    /// Failed to start the shell process at all.
    SpawnFailed,
    /// Waiting on the process handle failed or returned an unexpected status.
    WaitFailed,
    /// Shell did not signal first-paint readiness before the startup timeout and was killed.
    StartupTimeout,
    /// Shell became unresponsive to responsiveness checks and was killed.
    Hung,
    /// External `--restore` IPC asked the running guard to restore Explorer immediately.
    RestoreRequested,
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
        attempts: usize,
        registry_verified: bool,
        runtime_verified_gone: bool,
        explorer_verified: bool,
        folder_handlers_restored: bool,
    },
    FallbackFailed {
        reason: FallbackReason,
        attempts: usize,
        registry_verified: bool,
        runtime_verified_gone: bool,
        explorer_verified: bool,
    },
}

/// Pure state machine tracking the shell's crash/hang/timeout window and recovery rules.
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
            ShellExit::RestoreRequested => {
                Action::FallbackToExplorer(FallbackReason::RestoreIpcRequested)
            }
            ShellExit::Exited(code) if code == EXIT_SESSION_END => Action::StopCleanly,
            ShellExit::Exited(code) if code == EXIT_RESTORE_EXPLORER => {
                Action::FallbackToExplorer(FallbackReason::ShellRequestedExplorer)
            }
            ShellExit::StartupTimeout => self.record_crash(0xDEAD_0001, now),
            ShellExit::Hung => self.record_crash(0xDEAD_0002, now),
            ShellExit::Exited(code) => self.record_crash(code, now),
        }
    }

    fn record_crash(&mut self, code: u32, now: Duration) -> Action {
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
    /// Stops any running `kimpor-shell.exe` and `kimpors-dock.exe` cleanly.
    fn stop_shell_and_dock(&mut self);
    /// Spawns `kimpor-shell.exe`, waits for first-paint readiness with a timeout, and watches
    /// responsiveness + restore IPC with bounded waits until exit/hang/timeout/restore.
    fn spawn_and_supervise_shell(&mut self) -> ShellExit;
    fn signal_winlogon_ready(&mut self);
    /// Deletes (or restores original non-Kimpor) `HKCU\...\Winlogon\Shell`.
    fn delete_user_shell_value(&mut self) -> Result<bool, String>;
    /// Reads current `HKCU\...\Winlogon\Shell` to verify Kimpor is no longer registered.
    fn user_shell_value_points_to_kimpor(&self) -> bool;
    /// Undoes Kimpor-owned HKCU folder/directory/drive handlers (respecting backup/ownership).
    fn restore_folder_handlers(&mut self) -> Result<(), String>;
    /// Launches `%SystemRoot%\explorer.exe` and waits (bounded) for Explorer to own `GetShellWindow()`.
    fn launch_and_verify_explorer(&mut self) -> Result<bool, String>;
    /// Signals `Local\KimporGuardRestoreDone` after completing an IPC restore.
    fn signal_restore_done(&mut self);
    /// Sends restore request to an already-running guard via named IPC and waits for completion.
    /// Returns `Ok(true)` if a running guard handled it, `Ok(false)` if no guard was running.
    fn request_running_guard_restore(&mut self) -> Result<bool, String>;
    /// Shows a visible manual recovery window when automated fallback still could not verify Explorer.
    fn show_recovery_window(&mut self, details: &str);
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

/// Runs the guard supervisor loop. Every unknown, hung, timed-out, or failing case ends in
/// verified Explorer restoration (or a visible manual recovery window if even retries fail).
pub fn run_guard<H: GuardHost>(host: &mut H) -> GuardOutcome {
    let mut machine = GuardMachine::default();

    match machine.decide_startup(host.is_shift_held(), host.shell_exists()) {
        Action::LaunchShell => {}
        Action::FallbackToExplorer(reason) => return execute_fallback(host, reason),
        Action::StopCleanly => return GuardOutcome::SessionEnded,
        Action::RestartShell { .. } => {}
    }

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
        let exit = host.spawn_and_supervise_shell();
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
                    "kimpor-shell.exe failed ({exit:?}, code={last_code}, incident {attempt}/{MAX_CRASHES_IN_WINDOW} in 60s); restarting"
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

/// Verified fallback to Windows Explorer with bounded retries and a visible recovery dialog if
/// every automated retry still fails to verify Explorer ownership.
fn execute_fallback<H: GuardHost>(host: &mut H, reason: FallbackReason) -> GuardOutcome {
    host.log(&format!("falling back to Windows Explorer: {reason:?}"));

    let mut attempts = 0usize;
    let mut registry_verified = false;
    let mut runtime_verified_gone = false;
    let mut explorer_verified = false;
    let mut folder_handlers_restored = false;
    let mut last_error = String::new();

    for attempt in 1..=MAX_FALLBACK_ATTEMPTS {
        attempts = attempt;
        host.stop_shell_and_dock();
        host.signal_winlogon_ready();

        if let Err(err) = host.delete_user_shell_value() {
            last_error = format!("delete Winlogon\\Shell failed: {err}");
            host.log(&format!("attempt {attempt}: {last_error}"));
        }
        registry_verified = !host.user_shell_value_points_to_kimpor();

        match host.restore_folder_handlers() {
            Ok(()) => folder_handlers_restored = true,
            Err(err) => host.log(&format!("attempt {attempt}: restore folder handlers warning: {err}")),
        }

        let _ = host.end_shell_app_runtime();
        runtime_verified_gone = host.shell_window_owner() != ShellOwner::ShellAppRuntime;

        match host.launch_and_verify_explorer() {
            Ok(true) => {
                explorer_verified = true;
            }
            Ok(false) => {
                explorer_verified = host.shell_window_owner() == ShellOwner::Explorer;
                if !explorer_verified {
                    last_error = format!(
                        "explorer.exe did not claim the desktop (owner={})",
                        host.shell_window_owner().display_label()
                    );
                    host.log(&format!("attempt {attempt}: {last_error}"));
                }
            }
            Err(err) => {
                explorer_verified = false;
                last_error = format!("launch explorer failed: {err}");
                host.log(&format!("attempt {attempt}: {last_error}"));
            }
        }

        if registry_verified && runtime_verified_gone && explorer_verified {
            host.log(&format!("verified Explorer desktop recovery on attempt {attempt}"));
            host.signal_restore_done();
            return GuardOutcome::RestoredExplorer {
                reason,
                attempts,
                registry_verified,
                runtime_verified_gone,
                explorer_verified,
                folder_handlers_restored,
            };
        }

        if attempt < MAX_FALLBACK_ATTEMPTS {
            host.sleep(Duration::from_millis(500));
        }
    }

    let details = format!(
        "Kimpor Shell Guard could not automatically verify Windows Explorer recovery after {attempts} attempts.\n\
         Reason: {reason:?}\n\
         Winlogon\\Shell cleared: {registry_verified}\n\
         ShellAppRuntime ended: {runtime_verified_gone}\n\
         Explorer owns desktop: {explorer_verified}\n\
         Last error: {last_error}\n\n\
         Manual recovery (works without Kimpor Guard):\n\
         1. Press Ctrl+Shift+Esc to open Task Manager\n\
         2. Click File -> Run new task -> type cmd -> Enter\n\
         3. Run: reg delete \"HKCU\\Software\\Microsoft\\Windows NT\\CurrentVersion\\Winlogon\" /v Shell /f\n\
         4. Run: explorer.exe"
    );
    host.log(&format!("ERROR: fallback verification failed: {last_error}"));
    host.signal_restore_done();
    host.show_recovery_window(&details);

    GuardOutcome::FallbackFailed {
        reason,
        attempts,
        registry_verified,
        runtime_verified_gone,
        explorer_verified,
    }
}

/// Report from `kimpor-guard.exe --restore`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RestoreReport {
    pub ok: bool,
    pub via_running_guard: bool,
    pub registry_verified: bool,
    pub folder_handlers_restored: bool,
    pub runtime_verified_gone: bool,
    pub explorer_verified: bool,
    pub message: String,
}

/// Manual escape hatch (`kimpor-guard.exe --restore`).
///
/// Prefers routing through the running supervisor guard via named IPC so it stops the shell and
/// dock cleanly without racing restarts; falls back to direct verified recovery if no guard is
/// running or the IPC wait fails.
pub fn run_restore<H: GuardHost>(host: &mut H) -> RestoreReport {
    let via_running_guard = match host.request_running_guard_restore() {
        Ok(true) => true,
        Ok(false) => false,
        Err(e) => {
            host.log(&format!("--restore: running-guard IPC failed ({e}); performing direct restore"));
            false
        }
    };

    if via_running_guard {
        let reg_ok = !host.user_shell_value_points_to_kimpor();
        let rt_ok = host.shell_window_owner() != ShellOwner::ShellAppRuntime;
        let exp_ok = host.shell_window_owner() == ShellOwner::Explorer;
        if reg_ok && rt_ok && exp_ok {
            return RestoreReport {
                ok: true,
                via_running_guard: true,
                registry_verified: true,
                folder_handlers_restored: true,
                runtime_verified_gone: true,
                explorer_verified: true,
                message: "Restored Windows Explorer via running kimpor-guard.".into(),
            };
        }
        host.log("--restore: running guard signalled done but verification incomplete; completing directly");
    }

    // Direct verified restore path (no running guard, or running guard didn't finish cleanly).
    let mut registry_verified = false;
    let mut folder_handlers_restored = false;
    let mut runtime_verified_gone = false;
    let mut explorer_verified = false;
    let mut last_err = String::new();

    for attempt in 1..=MAX_FALLBACK_ATTEMPTS {
        host.stop_shell_and_dock();
        if let Err(e) = host.delete_user_shell_value() {
            last_err = format!("delete Winlogon\\Shell failed: {e}");
        }
        registry_verified = !host.user_shell_value_points_to_kimpor();

        match host.restore_folder_handlers() {
            Ok(()) => folder_handlers_restored = true,
            Err(e) => last_err = format!("restore folder handlers failed: {e}"),
        }

        if host.shell_window_owner() == ShellOwner::Explorer {
            runtime_verified_gone = true;
            explorer_verified = true;
        } else {
            let _ = host.end_shell_app_runtime();
            runtime_verified_gone = host.shell_window_owner() != ShellOwner::ShellAppRuntime;
            host.signal_winlogon_ready();
            match host.launch_and_verify_explorer() {
                Ok(true) => explorer_verified = true,
                Ok(false) => {
                    explorer_verified = host.shell_window_owner() == ShellOwner::Explorer;
                    if !explorer_verified {
                        last_err = format!(
                            "Explorer did not claim desktop (owner={})",
                            host.shell_window_owner().display_label()
                        );
                    }
                }
                Err(e) => {
                    explorer_verified = false;
                    last_err = format!("launch explorer failed: {e}");
                }
            }
        }

        if registry_verified && runtime_verified_gone && explorer_verified {
            break;
        }
        if attempt < MAX_FALLBACK_ATTEMPTS {
            host.sleep(Duration::from_millis(400));
        }
    }

    let ok = registry_verified && runtime_verified_gone && explorer_verified;
    let message = if ok {
        "Restored Windows Explorer and verified desktop ownership.".into()
    } else {
        format!(
            "Restore incomplete (registry_cleared={registry_verified}, runtime_gone={runtime_verified_gone}, explorer_active={explorer_verified}): {last_err}"
        )
    };

    RestoreReport {
        ok,
        via_running_guard,
        registry_verified,
        folder_handlers_restored,
        runtime_verified_gone,
        explorer_verified,
        message,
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
        kimpor_shell_value_set: bool,
        exits: VecDeque<(ShellExit, Duration)>,
        events: Vec<String>,
        delete_result: Result<bool, String>,
        explorer_launch_succeeds_after: usize,
        explorer_launch_calls: usize,
        running_guard_ipc: Result<bool, String>,
        recovery_shown: bool,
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
                kimpor_shell_value_set: true,
                exits: VecDeque::new(),
                events: Vec::new(),
                delete_result: Ok(true),
                explorer_launch_succeeds_after: 1,
                explorer_launch_calls: 0,
                running_guard_ipc: Ok(false),
                recovery_shown: false,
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
            let was = self.runtime_running || self.shell_owner == ShellOwner::ShellAppRuntime;
            self.runtime_running = false;
            if self.shell_owner == ShellOwner::ShellAppRuntime {
                self.shell_owner = ShellOwner::None;
            }
            was
        }
        fn stop_shell_and_dock(&mut self) {
            self.events.push("stop_shell_and_dock".into());
        }
        fn spawn_and_supervise_shell(&mut self) -> ShellExit {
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
            if self.delete_result.is_ok() {
                self.kimpor_shell_value_set = false;
            }
            self.delete_result.clone()
        }
        fn user_shell_value_points_to_kimpor(&self) -> bool {
            self.kimpor_shell_value_set
        }
        fn restore_folder_handlers(&mut self) -> Result<(), String> {
            self.events.push("restore_folder_handlers".into());
            Ok(())
        }
        fn launch_and_verify_explorer(&mut self) -> Result<bool, String> {
            self.events.push("launch_explorer".into());
            self.explorer_launch_calls += 1;
            if self.explorer_launch_calls >= self.explorer_launch_succeeds_after {
                self.shell_owner = ShellOwner::Explorer;
                Ok(true)
            } else {
                Ok(false)
            }
        }
        fn signal_restore_done(&mut self) {
            self.events.push("signal_restore_done".into());
        }
        fn request_running_guard_restore(&mut self) -> Result<bool, String> {
            self.events.push("ipc_restore".into());
            if matches!(self.running_guard_ipc, Ok(true)) {
                self.kimpor_shell_value_set = false;
                self.runtime_running = false;
                self.shell_owner = ShellOwner::Explorer;
            }
            self.running_guard_ipc.clone()
        }
        fn show_recovery_window(&mut self, _details: &str) {
            self.events.push("show_recovery_window".into());
            self.recovery_shown = true;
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

        assert_eq!(run_guard(&mut host), GuardOutcome::SessionEnded);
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
    fn startup_timeout_and_hung_shell_count_as_crashes_and_trigger_verified_fallback() {
        let mut host = FakeHost::new();
        host.exits
            .push_back((ShellExit::StartupTimeout, Duration::from_secs(15)));
        host.exits
            .push_back((ShellExit::Hung, Duration::from_secs(10)));
        host.exits
            .push_back((ShellExit::Hung, Duration::from_secs(10)));

        let out = run_guard(&mut host);
        assert_eq!(
            out,
            GuardOutcome::RestoredExplorer {
                reason: FallbackReason::CrashLoop {
                    crashes: 3,
                    last_code: 0xDEAD_0002,
                },
                attempts: 1,
                registry_verified: true,
                runtime_verified_gone: true,
                explorer_verified: true,
                folder_handlers_restored: true,
            }
        );
        assert!(host.events.contains(&"restore_folder_handlers".to_string()));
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
    fn fallback_retries_when_explorer_fails_first_attempt_and_shows_recovery_if_all_fail() {
        // Succeeds on 2nd attempt.
        let mut retry_host = FakeHost::new();
        retry_host.shift_held = true;
        retry_host.explorer_launch_succeeds_after = 2;
        let out = run_guard(&mut retry_host);
        assert_eq!(
            out,
            GuardOutcome::RestoredExplorer {
                reason: FallbackReason::ShiftHeldAtSignIn,
                attempts: 2,
                registry_verified: true,
                runtime_verified_gone: true,
                explorer_verified: true,
                folder_handlers_restored: true,
            }
        );
        assert!(!retry_host.recovery_shown);

        // Fails all attempts -> shows visible recovery window!
        let mut fail_host = FakeHost::new();
        fail_host.shift_held = true;
        fail_host.explorer_launch_succeeds_after = 99;
        let out = run_guard(&mut fail_host);
        assert_eq!(
            out,
            GuardOutcome::FallbackFailed {
                reason: FallbackReason::ShiftHeldAtSignIn,
                attempts: MAX_FALLBACK_ATTEMPTS,
                registry_verified: true,
                runtime_verified_gone: true,
                explorer_verified: false,
            }
        );
        assert!(fail_host.recovery_shown);
    }

    #[test]
    fn restore_ipc_from_running_guard_stops_shell_and_verifies_explorer() {
        let mut host = FakeHost::new();
        host.exits
            .push_back((ShellExit::RestoreRequested, Duration::from_secs(30)));
        let out = run_guard(&mut host);
        assert_eq!(
            out,
            GuardOutcome::RestoredExplorer {
                reason: FallbackReason::RestoreIpcRequested,
                attempts: 1,
                registry_verified: true,
                runtime_verified_gone: true,
                explorer_verified: true,
                folder_handlers_restored: true,
            }
        );
        assert!(host.events.contains(&"signal_restore_done".to_string()));
    }

    #[test]
    fn cli_restore_routes_through_running_guard_and_reports_failure_nonzero() {
        // Running guard handles IPC restore cleanly.
        let mut ipc_ok = FakeHost::new();
        ipc_ok.running_guard_ipc = Ok(true);
        let rep = run_restore(&mut ipc_ok);
        assert!(rep.ok && rep.via_running_guard && rep.explorer_verified);
        assert_eq!(ipc_ok.events, vec!["ipc_restore"]);

        // No running guard, ShellAppRuntime owns desktop -> direct restore ends it & launches Explorer.
        let mut direct = FakeHost::new();
        direct.shell_owner = ShellOwner::ShellAppRuntime;
        direct.runtime_running = true;
        let rep = run_restore(&mut direct);
        assert!(rep.ok && !rep.via_running_guard && rep.explorer_verified && rep.runtime_verified_gone);
        let del_pos = direct
            .events
            .iter()
            .position(|e| e == "delete_shell_value")
            .unwrap();
        let end_pos = direct
            .events
            .iter()
            .position(|e| e == "end_shell_app_runtime")
            .unwrap();
        let exp_pos = direct
            .events
            .iter()
            .position(|e| e == "launch_explorer")
            .unwrap();
        assert!(del_pos < end_pos && end_pos < exp_pos);

        // Explorer cannot start -> ok is FALSE (so CLI exits non-zero!).
        let mut failing = FakeHost::new();
        failing.explorer_launch_succeeds_after = 99;
        let rep = run_restore(&mut failing);
        assert!(!rep.ok);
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
        assert_eq!(explorer.events, vec!["spawn_shell"]);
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
                attempts: 1,
                registry_verified: true,
                runtime_verified_gone: true,
                explorer_verified: true,
                folder_handlers_restored: true,
            }
        );
        // Must delete Shell value and end ShellAppRuntime BEFORE launching explorer.exe, and never spawn shell.
        assert_eq!(
            host.events,
            vec![
                "stop_shell_and_dock",
                "signal_ready",
                "delete_shell_value",
                "restore_folder_handlers",
                "end_shell_app_runtime",
                "launch_explorer",
                "signal_restore_done",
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
                attempts: 1,
                registry_verified: true,
                runtime_verified_gone: true,
                explorer_verified: true,
                folder_handlers_restored: true,
            }
        );
        assert_eq!(
            host.events,
            vec![
                "stop_shell_and_dock",
                "signal_ready",
                "delete_shell_value",
                "restore_folder_handlers",
                "end_shell_app_runtime",
                "launch_explorer",
                "signal_restore_done",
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
                attempts: 1,
                registry_verified: true,
                runtime_verified_gone: true,
                explorer_verified: true,
                folder_handlers_restored: true,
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
                attempts: 1,
                registry_verified: true,
                runtime_verified_gone: true,
                explorer_verified: true,
                folder_handlers_restored: true,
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
                    attempts: 1,
                    registry_verified: true,
                    runtime_verified_gone: true,
                    explorer_verified: true,
                    folder_handlers_restored: true,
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
                attempts: 1,
                registry_verified: true,
                runtime_verified_gone: true,
                explorer_verified: true,
                folder_handlers_restored: true,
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
                attempts: 1,
                registry_verified: true,
                runtime_verified_gone: true,
                explorer_verified: true,
                folder_handlers_restored: true,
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
    fn registry_delete_error_still_ends_runtime_and_launches_explorer() {
        let mut host = FakeHost::new();
        host.shift_held = true;
        host.shell_owner = ShellOwner::ShellAppRuntime;
        host.runtime_running = true;
        host.delete_result = Err("access denied".into());

        let out = run_guard(&mut host);
        assert_eq!(
            out,
            GuardOutcome::FallbackFailed {
                reason: FallbackReason::ShiftHeldAtSignIn,
                attempts: MAX_FALLBACK_ATTEMPTS,
                registry_verified: false,
                runtime_verified_gone: true,
                explorer_verified: true,
            }
        );
        assert!(host.recovery_shown);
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
        assert!(rep.ok);
        assert!(rep.registry_verified);
        assert!(rep.runtime_verified_gone);
        assert!(rep.explorer_verified);
        assert!(!with_explorer.events.iter().any(|e| e == "end_shell_app_runtime"));
        assert!(!with_explorer.events.iter().any(|e| e == "launch_explorer"));

        // ShellAppRuntime owns shell window -> MUST end ShellAppRuntime first and launch Explorer!
        let mut with_runtime = FakeHost::new();
        with_runtime.shell_owner = ShellOwner::ShellAppRuntime;
        with_runtime.runtime_running = true;
        let rep = run_restore(&mut with_runtime);
        assert!(rep.ok);
        assert!(rep.registry_verified);
        assert!(rep.runtime_verified_gone);
        assert!(rep.explorer_verified);
        assert_eq!(
            with_runtime.events,
            vec![
                "ipc_restore",
                "stop_shell_and_dock",
                "delete_shell_value",
                "restore_folder_handlers",
                "end_shell_app_runtime",
                "signal_ready",
                "launch_explorer",
            ]
        );

        // No shell window -> launch Explorer cleanly.
        let mut with_none = FakeHost::new();
        with_none.shell_owner = ShellOwner::None;
        let rep = run_restore(&mut with_none);
        assert!(rep.ok);
        assert!(rep.registry_verified);
        assert!(rep.runtime_verified_gone);
        assert!(rep.explorer_verified);
        assert_eq!(
            with_none.events,
            vec![
                "ipc_restore",
                "stop_shell_and_dock",
                "delete_shell_value",
                "restore_folder_handlers",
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
        assert_eq!(
            m.on_shell_exit(ShellExit::Exited(1), Duration::from_secs(61)),
            Action::RestartShell { attempt: 2, last_code: 1 }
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
