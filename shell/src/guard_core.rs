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
/// Consecutive-failure cap (S6): prevents infinite restarts when hangs/crashes occur just outside
/// the 60s window (e.g. every 31s). Reset ONLY when the shell runs healthy for >= 60s.
pub const MAX_CONSECUTIVE_FAILURES: usize = 5;
pub const SUSTAINED_HEALTH_DURATION: Duration = Duration::from_secs(60);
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
/// Named session-local mutex held while a recovery/restore transaction is actively running (S7),
/// preventing a timed-out `--restore` client from starting a second concurrent recovery.
pub const RESTORE_IN_PROGRESS_MUTEX: &str = r"Local\KimporGuardRestoreInProgress";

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
    /// Too many consecutive failures without sustained healthy uptime (S6).
    ConsecutiveFailures { failures: usize, last_code: u32 },
}

/// Outcome of asking an already-running `kimpor-guard.exe` to perform restore via IPC (S7).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RestoreIpcResult {
    /// No running supervisor guard was found; caller may run direct restore.
    NoRunningGuard,
    /// Running guard signalled completion; caller must still verify actual system state (S2).
    Completed,
    /// Running guard is actively executing recovery (lock held); refuse concurrent recovery (S7).
    InProgressTimedOut,
    /// IPC signalling failed before recovery started; caller may run direct restore.
    Failed(String),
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
    consecutive_failures: usize,
    max_consecutive_failures: usize,
    sustained_health: Duration,
    last_launch_time: Option<Duration>,
    last_incident_time: Option<Duration>,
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
            consecutive_failures: 0,
            max_consecutive_failures: MAX_CONSECUTIVE_FAILURES,
            sustained_health: SUSTAINED_HEALTH_DURATION,
            last_launch_time: None,
            last_incident_time: None,
        }
    }

    pub fn on_shell_launched(&mut self, now: Duration) {
        self.last_launch_time = Some(now);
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
        // Only reset the consecutive-failure counter after sustained healthy runtime (S6).
        let run_duration = self
            .last_launch_time
            .or(self.last_incident_time)
            .map(|start| now.saturating_sub(start));
        if run_duration.is_some_and(|d| d >= self.sustained_health) {
            self.consecutive_failures = 0;
        }
        self.consecutive_failures += 1;
        self.last_incident_time = Some(now);
        self.last_launch_time = None;

        self.crash_times
            .retain(|t| now.saturating_sub(*t) <= self.window);
        self.crash_times.push(now);
        let crashes = self.crash_times.len();
        if crashes >= self.max_crashes {
            Action::FallbackToExplorer(FallbackReason::CrashLoop {
                crashes,
                last_code: code,
            })
        } else if self.consecutive_failures >= self.max_consecutive_failures {
            Action::FallbackToExplorer(FallbackReason::ConsecutiveFailures {
                failures: self.consecutive_failures,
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

    #[cfg(test)]
    pub fn consecutive_failures(&self) -> usize {
        self.consecutive_failures
    }
}

// ============================================================================
// Shared install-state.json records & exact registry restoration (S2)
// ============================================================================

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegValueKind {
    String,
    ExpandString,
    DWord,
    Binary,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegValueData {
    String(String),
    DWord(u32),
    BinaryBase64(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegistryOriginalSnapshot {
    pub subkey: String,
    pub value_name: String,
    pub existed: bool,
    pub kind: RegValueKind,
    pub value: Option<RegValueData>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegistryEntryRecord {
    pub subkey: String,
    pub value_name: String,
    pub written: String,
    pub original: RegistryOriginalSnapshot,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallStateRecord {
    pub version_dir: String,
    pub registry_entries: Vec<RegistryEntryRecord>,
}

/// Abstract registry backend so exact `install-state.json` restoration is unit-tested with fakes
/// and used directly against real HKCU in `guard.rs` (S2).
pub trait RegistryBackend {
    fn read_value(&self, subkey: &str, value_name: &str) -> Option<(RegValueKind, RegValueData)>;
    fn write_value(
        &mut self,
        subkey: &str,
        value_name: &str,
        kind: &RegValueKind,
        value: &RegValueData,
    ) -> Result<(), String>;
    fn delete_value(&mut self, subkey: &str, value_name: &str) -> Result<(), String>;
}

/// Restores one `install-state.json` entry if still owned by Kimpor (or absent when an Original
/// existed), and verifies the post-restore state matches the saved `Original` (S2).
pub fn restore_state_entry<B: RegistryBackend>(
    backend: &mut B,
    entry: &RegistryEntryRecord,
) -> Result<bool, String> {
    let current = backend.read_value(&entry.subkey, &entry.value_name);
    let owned_by_kimpor = matches!(
        &current,
        Some((_, RegValueData::String(s))) if s == &entry.written
    );
    let needs_reapply_original = current.is_none() && entry.original.existed;

    if !owned_by_kimpor && !needs_reapply_original {
        // Either already absent (and originally absent) or replaced by another tool/shell.
        return Ok(false);
    }

    if entry.original.existed {
        let Some(val) = &entry.original.value else {
            return Err(format!(
                "corrupt install-state.json: Existed=true with null Value for {}\\{}",
                entry.subkey, entry.value_name
            ));
        };
        backend.write_value(&entry.original.subkey, &entry.original.value_name, &entry.original.kind, val)?;
        let after = backend.read_value(&entry.original.subkey, &entry.original.value_name);
        let verified = after
            .as_ref()
            .is_some_and(|(k, v)| k == &entry.original.kind && v == val);
        if !verified {
            return Err(format!(
                "verification failed after restoring {}\\{}",
                entry.original.subkey, entry.original.value_name
            ));
        }
    } else {
        backend.delete_value(&entry.subkey, &entry.value_name)?;
        if backend.read_value(&entry.subkey, &entry.value_name).is_some() {
            return Err(format!(
                "verification failed: value still present after delete at {}\\{}",
                entry.subkey, entry.value_name
            ));
        }
    }
    Ok(true)
}

/// Returns true if an entry in `install-state.json` is the `Winlogon\Shell` entry.
pub fn is_winlogon_shell_entry(entry: &RegistryEntryRecord) -> bool {
    entry.value_name.eq_ignore_ascii_case("Shell")
        && entry
            .subkey
            .to_ascii_lowercase()
            .ends_with(r"windows nt\currentversion\winlogon")
}

/// Minimal, zero-dependency JSON parser for `install-state.json` written by `install.ps1` (S2).
pub fn parse_install_state_json(input: &str) -> Result<InstallStateRecord, String> {
    let trimmed = input.trim_start_matches('\u{FEFF}');
    let mut p = JsonParser::new(trimmed);
    let root = p.parse_value()?;
    let obj = root
        .as_object()
        .ok_or_else(|| "install-state.json root must be an object".to_string())?;
    let version_dir = obj
        .get("VersionDir")
        .and_then(JsonValue::as_str)
        .unwrap_or_default()
        .to_string();
    let entries_arr = obj
        .get("RegistryEntries")
        .and_then(JsonValue::as_array)
        .ok_or_else(|| "install-state.json missing RegistryEntries array".to_string())?;

    let mut registry_entries = Vec::with_capacity(entries_arr.len());
    for item in entries_arr {
        let eo = item
            .as_object()
            .ok_or_else(|| "RegistryEntries item must be an object".to_string())?;
        let subkey = eo
            .get("SubKey")
            .and_then(JsonValue::as_str)
            .ok_or_else(|| "RegistryEntry missing SubKey".to_string())?
            .to_string();
        let value_name = eo
            .get("ValueName")
            .and_then(JsonValue::as_str)
            .unwrap_or_default()
            .to_string();
        let written = eo
            .get("Written")
            .and_then(JsonValue::as_str)
            .unwrap_or_default()
            .to_string();
        let orig = eo
            .get("Original")
            .and_then(JsonValue::as_object)
            .ok_or_else(|| "RegistryEntry missing Original".to_string())?;
        let orig_subkey = orig
            .get("SubKey")
            .and_then(JsonValue::as_str)
            .unwrap_or(&subkey)
            .to_string();
        let orig_val_name = orig
            .get("ValueName")
            .and_then(JsonValue::as_str)
            .unwrap_or(&value_name)
            .to_string();
        let existed = orig
            .get("Existed")
            .and_then(JsonValue::as_bool)
            .unwrap_or(false);
        let kind_str = orig
            .get("Kind")
            .and_then(JsonValue::as_str)
            .unwrap_or("String");
        let kind = match kind_str {
            "ExpandString" => RegValueKind::ExpandString,
            "DWord" => RegValueKind::DWord,
            "Binary" => RegValueKind::Binary,
            _ => RegValueKind::String,
        };
        let value = match orig.get("Value") {
            None | Some(JsonValue::Null) => None,
            Some(JsonValue::Str(s)) => match kind {
                RegValueKind::Binary => Some(RegValueData::BinaryBase64(s.clone())),
                RegValueKind::DWord => s.parse::<u32>().ok().map(RegValueData::DWord),
                _ => Some(RegValueData::String(s.clone())),
            },
            Some(JsonValue::Number(n)) => Some(RegValueData::DWord(*n as u32)),
            _ => None,
        };
        registry_entries.push(RegistryEntryRecord {
            subkey,
            value_name,
            written,
            original: RegistryOriginalSnapshot {
                subkey: orig_subkey,
                value_name: orig_val_name,
                existed,
                kind,
                value,
            },
        });
    }

    Ok(InstallStateRecord {
        version_dir,
        registry_entries,
    })
}

#[derive(Debug)]
enum JsonValue {
    Null,
    Bool(bool),
    Number(i64),
    Str(String),
    Array(Vec<JsonValue>),
    Object(std::collections::HashMap<String, JsonValue>),
}

impl JsonValue {
    fn as_object(&self) -> Option<&std::collections::HashMap<String, JsonValue>> {
        match self {
            JsonValue::Object(m) => Some(m),
            _ => None,
        }
    }
    fn as_array(&self) -> Option<&[JsonValue]> {
        match self {
            JsonValue::Array(a) => Some(a),
            _ => None,
        }
    }
    fn as_str(&self) -> Option<&str> {
        match self {
            JsonValue::Str(s) => Some(s),
            _ => None,
        }
    }
    fn as_bool(&self) -> Option<bool> {
        match self {
            JsonValue::Bool(b) => Some(*b),
            _ => None,
        }
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(s: &'a str) -> Self {
        Self {
            bytes: s.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self) -> Result<JsonValue, String> {
        self.skip_ws();
        match self.peek() {
            Some(b'{') => self.parse_object(),
            Some(b'[') => self.parse_array(),
            Some(b'"') => self.parse_string().map(JsonValue::Str),
            Some(b't') => self.expect_lit(b"true", JsonValue::Bool(true)),
            Some(b'f') => self.expect_lit(b"false", JsonValue::Bool(false)),
            Some(b'n') => self.expect_lit(b"null", JsonValue::Null),
            Some(b'-') | Some(b'0'..=b'9') => self.parse_number(),
            other => Err(format!("unexpected JSON token {:?} at {}", other, self.pos)),
        }
    }

    fn expect_lit(&mut self, lit: &[u8], val: JsonValue) -> Result<JsonValue, String> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err(format!("invalid literal at {}", self.pos))
        }
    }

    fn parse_number(&mut self) -> Result<JsonValue, String> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        while self
            .peek()
            .is_some_and(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-'))
        {
            self.pos += 1;
        }
        let s = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|e| e.to_string())?;
        let n = s
            .parse::<i64>()
            .or_else(|_| s.parse::<f64>().map(|f| f as i64))
            .map_err(|_| format!("invalid JSON number '{s}'"))?;
        Ok(JsonValue::Number(n))
    }

    fn parse_string(&mut self) -> Result<String, String> {
        if self.peek() != Some(b'"') {
            return Err(format!("expected '\"' at {}", self.pos));
        }
        self.pos += 1;
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            if b == b'"' {
                return Ok(out);
            }
            if b == b'\\' {
                if self.pos >= self.bytes.len() {
                    return Err("unterminated escape".into());
                }
                let esc = self.bytes[self.pos];
                self.pos += 1;
                match esc {
                    b'"' => out.push('"'),
                    b'\\' => out.push('\\'),
                    b'/' => out.push('/'),
                    b'b' => out.push('\u{0008}'),
                    b'f' => out.push('\u{000C}'),
                    b'n' => out.push('\n'),
                    b'r' => out.push('\r'),
                    b't' => out.push('\t'),
                    b'u' => {
                        let code = self.parse_hex4()?;
                        if (0xD800..=0xDBFF).contains(&code)
                            && self.bytes[self.pos..].starts_with(b"\\u")
                        {
                            self.pos += 2;
                            let low = self.parse_hex4()?;
                            if (0xDC00..=0xDFFF).contains(&low) {
                                let cp = 0x10000
                                    + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                                if let Some(ch) = char::from_u32(cp) {
                                    out.push(ch);
                                }
                            }
                        } else if let Some(ch) = char::from_u32(code as u32) {
                            out.push(ch);
                        }
                    }
                    _ => return Err(format!("invalid JSON escape \\{}", esc as char)),
                }
            } else {
                // Copy UTF-8 character cleanly.
                let start = self.pos - 1;
                let s = std::str::from_utf8(&self.bytes[start..])
                    .map_err(|_| "invalid UTF-8 in JSON string".to_string())?;
                let ch = s.chars().next().ok_or_else(|| "eof in string".to_string())?;
                out.push(ch);
                self.pos = start + ch.len_utf8();
            }
        }
        Err("unterminated JSON string".into())
    }

    fn parse_hex4(&mut self) -> Result<u16, String> {
        if self.pos + 4 > self.bytes.len() {
            return Err("truncated \\u escape".into());
        }
        let s = std::str::from_utf8(&self.bytes[self.pos..self.pos + 4])
            .map_err(|_| "invalid hex escape".to_string())?;
        self.pos += 4;
        u16::from_str_radix(s, 16).map_err(|_| format!("invalid hex '{s}'"))
    }

    fn parse_array(&mut self) -> Result<JsonValue, String> {
        self.pos += 1; // '['
        let mut items = Vec::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(b']') {
                self.pos += 1;
                return Ok(JsonValue::Array(items));
            }
            items.push(self.parse_value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array(items));
                }
                other => return Err(format!("expected ',' or ']' at {}, got {:?}", self.pos, other)),
            }
        }
    }

    fn parse_object(&mut self) -> Result<JsonValue, String> {
        self.pos += 1; // '{'
        let mut map = std::collections::HashMap::new();
        loop {
            self.skip_ws();
            if self.peek() == Some(b'}') {
                self.pos += 1;
                return Ok(JsonValue::Object(map));
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(format!("expected ':' after key '{key}' at {}", self.pos));
            }
            self.pos += 1;
            let val = self.parse_value()?;
            map.insert(key, val);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(map));
                }
                other => return Err(format!("expected ',' or '}}' at {}, got {:?}", self.pos, other)),
            }
        }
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
    /// Stops any running `kimpor-shell.exe` and `kimpors-dock.exe` cleanly and returns `true`
    /// only when BOTH are verified exited (S7).
    fn stop_shell_and_dock(&mut self) -> bool;
    /// Returns `true` if neither `kimpor-shell.exe` nor `kimpors-dock.exe` is currently running (S7).
    fn shell_and_dock_stopped(&self) -> bool;
    /// Spawns `kimpor-shell.exe`, waits for first-paint readiness with a timeout, and watches
    /// responsiveness + restore IPC with bounded waits until exit/hang/timeout/restore.
    fn spawn_and_supervise_shell(&mut self) -> ShellExit;
    fn signal_winlogon_ready(&mut self);
    /// Restores (from `install-state.json` backup if present) or deletes Kimpor-owned
    /// `HKCU\...\Winlogon\Shell`.
    fn delete_user_shell_value(&mut self) -> Result<bool, String>;
    /// Reads current `HKCU\...\Winlogon\Shell` to verify Kimpor is no longer registered.
    fn user_shell_value_points_to_kimpor(&self) -> bool;
    /// Restores (from `install-state.json` backup if present) or undoes Kimpor-owned HKCU
    /// folder/directory/drive handlers (S2).
    fn restore_folder_handlers(&mut self) -> Result<(), String>;
    /// Reads current HKCU folder/directory/drive open commands to verify none still point to
    /// Kimpor Explorer (S2).
    fn folder_handlers_point_to_kimpor(&self) -> bool;
    /// Acquires the session-local restore-in-progress lock (returns `true` if acquired, `false` if
    /// another recovery is already actively running - S7).
    fn acquire_restore_lock(&mut self) -> bool;
    /// Releases the session-local restore-in-progress lock (S7).
    fn release_restore_lock(&mut self);
    /// Launches `%SystemRoot%\explorer.exe` and waits (bounded) for Explorer to own `GetShellWindow()`.
    fn launch_and_verify_explorer(&mut self) -> Result<bool, String>;
    /// Signals `Local\KimporGuardRestoreDone` after completing an IPC restore.
    fn signal_restore_done(&mut self);
    /// Sends restore request to an already-running guard via named IPC and waits for completion.
    fn request_running_guard_restore(&mut self) -> RestoreIpcResult;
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
        machine.on_shell_launched(host.now());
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
    let _lock_held = host.acquire_restore_lock();

    let mut attempts = 0usize;
    let mut registry_verified = false;
    let mut runtime_verified_gone = false;
    let mut explorer_verified = false;
    let mut folder_handlers_restored = false;
    let mut shell_and_dock_stopped = false;
    let mut last_error = String::new();

    for attempt in 1..=MAX_FALLBACK_ATTEMPTS {
        attempts = attempt;
        shell_and_dock_stopped = host.stop_shell_and_dock();
        if !shell_and_dock_stopped {
            last_error = "kimpor-shell.exe or kimpors-dock.exe did not exit".into();
            host.log(&format!("attempt {attempt}: {last_error}"));
        }
        host.signal_winlogon_ready();

        if let Err(err) = host.delete_user_shell_value() {
            last_error = format!("restore Winlogon\\Shell failed: {err}");
            host.log(&format!("attempt {attempt}: {last_error}"));
        }
        registry_verified = !host.user_shell_value_points_to_kimpor();

        match host.restore_folder_handlers() {
            Ok(()) => folder_handlers_restored = !host.folder_handlers_point_to_kimpor(),
            Err(err) => {
                folder_handlers_restored = false;
                last_error = format!("restore folder handlers failed: {err}");
                host.log(&format!("attempt {attempt}: {last_error}"));
            }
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

        if registry_verified
            && folder_handlers_restored
            && shell_and_dock_stopped
            && runtime_verified_gone
            && explorer_verified
        {
            host.log(&format!("verified Explorer desktop recovery on attempt {attempt}"));
            host.signal_restore_done();
            host.release_restore_lock();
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
         Folder handlers restored: {folder_handlers_restored}\n\
         Shell & Dock stopped: {shell_and_dock_stopped}\n\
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
    host.release_restore_lock();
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
    pub shell_and_dock_stopped: bool,
    pub runtime_verified_gone: bool,
    pub explorer_verified: bool,
    pub message: String,
}

/// Manual escape hatch (`kimpor-guard.exe --restore`).
///
/// Prefers routing through the running supervisor guard via named IPC so it stops the shell and
/// dock cleanly without racing restarts; refuses to start a second concurrent recovery while the
/// running guard still holds the restore-in-progress lock (S7); verifies EVERY condition
/// truthfully (never hardcodes `folder_handlers_restored: true`, never returns `ok: true` when any
/// check failed - S2).
pub fn run_restore<H: GuardHost>(host: &mut H) -> RestoreReport {
    let ipc = host.request_running_guard_restore();
    let via_running_guard = match ipc {
        RestoreIpcResult::Completed => true,
        RestoreIpcResult::InProgressTimedOut => {
            // Running guard is actively recovering; DO NOT start a second concurrent recovery (S7)!
            let reg_ok = !host.user_shell_value_points_to_kimpor();
            let fh_ok = !host.folder_handlers_point_to_kimpor();
            let sd_ok = host.shell_and_dock_stopped();
            let rt_ok = host.shell_window_owner() != ShellOwner::ShellAppRuntime;
            let exp_ok = host.shell_window_owner() == ShellOwner::Explorer;
            let ok = reg_ok && fh_ok && sd_ok && rt_ok && exp_ok;
            return RestoreReport {
                ok,
                via_running_guard: true,
                registry_verified: reg_ok,
                folder_handlers_restored: fh_ok,
                shell_and_dock_stopped: sd_ok,
                runtime_verified_gone: rt_ok,
                explorer_verified: exp_ok,
                message: if ok {
                    "Running kimpor-guard completed recovery.".into()
                } else {
                    "Running kimpor-guard is still executing recovery (timed out waiting); refused to start a concurrent second recovery.".into()
                },
            };
        }
        RestoreIpcResult::NoRunningGuard => false,
        RestoreIpcResult::Failed(e) => {
            host.log(&format!(
                "--restore: running-guard IPC failed ({e}); performing direct restore"
            ));
            false
        }
    };

    if via_running_guard {
        let reg_ok = !host.user_shell_value_points_to_kimpor();
        let fh_ok = !host.folder_handlers_point_to_kimpor();
        let sd_ok = host.shell_and_dock_stopped();
        let rt_ok = host.shell_window_owner() != ShellOwner::ShellAppRuntime;
        let exp_ok = host.shell_window_owner() == ShellOwner::Explorer;
        if reg_ok && fh_ok && sd_ok && rt_ok && exp_ok {
            return RestoreReport {
                ok: true,
                via_running_guard: true,
                registry_verified: true,
                folder_handlers_restored: true,
                shell_and_dock_stopped: true,
                runtime_verified_gone: true,
                explorer_verified: true,
                message: "Restored Windows Explorer via running kimpor-guard.".into(),
            };
        }
        host.log(
            "--restore: running guard signalled done but verification incomplete; completing directly",
        );
    }

    if !host.acquire_restore_lock() {
        let reg_ok = !host.user_shell_value_points_to_kimpor();
        let fh_ok = !host.folder_handlers_point_to_kimpor();
        let sd_ok = host.shell_and_dock_stopped();
        let rt_ok = host.shell_window_owner() != ShellOwner::ShellAppRuntime;
        let exp_ok = host.shell_window_owner() == ShellOwner::Explorer;
        return RestoreReport {
            ok: false,
            via_running_guard,
            registry_verified: reg_ok,
            folder_handlers_restored: fh_ok,
            shell_and_dock_stopped: sd_ok,
            runtime_verified_gone: rt_ok,
            explorer_verified: exp_ok,
            message: "Another restore operation is already in progress; refused concurrent recovery.".into(),
        };
    }

    // Direct verified restore path (no running guard, or running guard didn't finish cleanly).
    let mut registry_verified = false;
    let mut folder_handlers_restored = false;
    let mut shell_and_dock_stopped = false;
    let mut runtime_verified_gone = false;
    let mut explorer_verified = false;
    let mut last_err = String::new();

    for attempt in 1..=MAX_FALLBACK_ATTEMPTS {
        shell_and_dock_stopped = host.stop_shell_and_dock();
        if !shell_and_dock_stopped {
            last_err = "kimpor-shell.exe or kimpors-dock.exe did not exit".into();
        }
        if let Err(e) = host.delete_user_shell_value() {
            last_err = format!("restore Winlogon\\Shell failed: {e}");
        }
        registry_verified = !host.user_shell_value_points_to_kimpor();

        match host.restore_folder_handlers() {
            Ok(()) => folder_handlers_restored = !host.folder_handlers_point_to_kimpor(),
            Err(e) => {
                folder_handlers_restored = false;
                last_err = format!("restore folder handlers failed: {e}");
            }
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

        if registry_verified
            && folder_handlers_restored
            && shell_and_dock_stopped
            && runtime_verified_gone
            && explorer_verified
        {
            break;
        }
        if attempt < MAX_FALLBACK_ATTEMPTS {
            host.sleep(Duration::from_millis(400));
        }
    }

    host.release_restore_lock();

    let ok = registry_verified
        && folder_handlers_restored
        && shell_and_dock_stopped
        && runtime_verified_gone
        && explorer_verified;
    let message = if ok {
        "Restored Windows Explorer and verified desktop ownership.".into()
    } else {
        format!(
            "Restore incomplete (registry_cleared={registry_verified}, folder_handlers={folder_handlers_restored}, shell_dock_stopped={shell_and_dock_stopped}, runtime_gone={runtime_verified_gone}, explorer_active={explorer_verified}): {last_err}"
        )
    };

    RestoreReport {
        ok,
        via_running_guard,
        registry_verified,
        folder_handlers_restored,
        shell_and_dock_stopped,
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
        kimpor_folder_handlers_set: bool,
        shell_and_dock_stopped_flag: bool,
        restore_lock_available: bool,
        exits: VecDeque<(ShellExit, Duration)>,
        events: Vec<String>,
        delete_result: Result<bool, String>,
        folder_restore_result: Result<(), String>,
        explorer_launch_succeeds_after: usize,
        explorer_launch_calls: usize,
        running_guard_ipc: RestoreIpcResult,
        ipc_clears_folder_handlers: bool,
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
                kimpor_folder_handlers_set: true,
                shell_and_dock_stopped_flag: true,
                restore_lock_available: true,
                exits: VecDeque::new(),
                events: Vec::new(),
                delete_result: Ok(true),
                folder_restore_result: Ok(()),
                explorer_launch_succeeds_after: 1,
                explorer_launch_calls: 0,
                running_guard_ipc: RestoreIpcResult::NoRunningGuard,
                ipc_clears_folder_handlers: true,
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
        fn stop_shell_and_dock(&mut self) -> bool {
            self.events.push("stop_shell_and_dock".into());
            self.shell_and_dock_stopped_flag
        }
        fn shell_and_dock_stopped(&self) -> bool {
            self.shell_and_dock_stopped_flag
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
            if self.folder_restore_result.is_ok() {
                self.kimpor_folder_handlers_set = false;
            }
            self.folder_restore_result.clone()
        }
        fn folder_handlers_point_to_kimpor(&self) -> bool {
            self.kimpor_folder_handlers_set
        }
        fn acquire_restore_lock(&mut self) -> bool {
            self.restore_lock_available
        }
        fn release_restore_lock(&mut self) {}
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
        fn request_running_guard_restore(&mut self) -> RestoreIpcResult {
            self.events.push("ipc_restore".into());
            if matches!(self.running_guard_ipc, RestoreIpcResult::Completed) {
                self.kimpor_shell_value_set = false;
                if self.ipc_clears_folder_handlers {
                    self.kimpor_folder_handlers_set = false;
                }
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
        ipc_ok.running_guard_ipc = RestoreIpcResult::Completed;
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
        assert_eq!(m.consecutive_failures(), 1);
        assert_eq!(
            m.on_shell_exit(ShellExit::Exited(1), Duration::from_secs(61)),
            Action::RestartShell { attempt: 2, last_code: 1 }
        );
        assert_eq!(m.consecutive_failures(), 2);
        assert_eq!(
            m.on_shell_exit(ShellExit::Exited(9), Duration::from_secs(62)),
            Action::FallbackToExplorer(FallbackReason::CrashLoop {
                crashes: 3,
                last_code: 9,
            })
        );
    }

    #[test]
    fn hangs_31s_apart_trigger_consecutive_failure_fallback_and_sustained_health_resets_counter() {
        // Hangs 31s apart never accumulate 3 within 60s, but hit MAX_CONSECUTIVE_FAILURES (5) -> fallback (S6)!
        let mut host = FakeHost::new();
        for _ in 0..MAX_CONSECUTIVE_FAILURES {
            host.exits
                .push_back((ShellExit::Hung, Duration::from_secs(31)));
        }
        let out = run_guard(&mut host);
        assert_eq!(
            out,
            GuardOutcome::RestoredExplorer {
                reason: FallbackReason::ConsecutiveFailures {
                    failures: MAX_CONSECUTIVE_FAILURES,
                    last_code: 0xDEAD_0002,
                },
                attempts: 1,
                registry_verified: true,
                runtime_verified_gone: true,
                explorer_verified: true,
                folder_handlers_restored: true,
            }
        );

        // Sustained health >= 60s resets the consecutive counter so normal long-running sessions survive!
        let mut healthy = FakeHost::new();
        for _ in 0..(MAX_CONSECUTIVE_FAILURES - 1) {
            healthy
                .exits
                .push_back((ShellExit::Hung, Duration::from_secs(31)));
        }
        healthy
            .exits
            .push_back((ShellExit::Hung, Duration::from_secs(65)));
        healthy
            .exits
            .push_back((ShellExit::Exited(EXIT_SESSION_END), Duration::from_secs(10)));
        assert_eq!(run_guard(&mut healthy), GuardOutcome::SessionEnded);
        assert!(!healthy.events.iter().any(|e| e == "launch_explorer"));
    }

    #[test]
    fn restore_reports_false_when_folder_handlers_fail_and_ipc_does_not_hardcode_true() {
        // 1. Direct restore where folder handler restoration fails MUST NOT report ok: true (S2).
        let mut fail_fh = FakeHost::new();
        fail_fh.folder_restore_result = Err("registry write denied".into());
        let rep = run_restore(&mut fail_fh);
        assert!(!rep.ok, "ok must be false when folder_handlers_restored is false");
        assert!(!rep.folder_handlers_restored);

        // 2. IPC restore where running guard did NOT restore folder handlers MUST NOT hardcode true!
        // It must detect folder_handlers_point_to_kimpor() == true and complete directly (or fail truthfully).
        let mut ipc_partial = FakeHost::new();
        ipc_partial.running_guard_ipc = RestoreIpcResult::Completed;
        ipc_partial.ipc_clears_folder_handlers = false;
        ipc_partial.folder_restore_result = Err("still locked".into());
        let rep2 = run_restore(&mut ipc_partial);
        assert!(!rep2.ok);
        assert!(!rep2.folder_handlers_restored);
        assert!(ipc_partial.events.contains(&"restore_folder_handlers".to_string()));
    }

    #[test]
    fn restore_refuses_concurrent_recovery_when_running_guard_in_progress_and_checks_shell_dock_exit()
    {
        // 1. Running guard timed out while still holding restore lock -> refuse concurrent recovery (S7)!
        let mut busy = FakeHost::new();
        busy.running_guard_ipc = RestoreIpcResult::InProgressTimedOut;
        let rep = run_restore(&mut busy);
        assert!(!rep.ok);
        assert!(rep.via_running_guard);
        assert_eq!(
            busy.events,
            vec!["ipc_restore"],
            "must NOT start a second concurrent recovery while guard is still restoring"
        );

        // 2. If kimpor-shell or kimpors-dock refuses to exit -> ok MUST be false (S7).
        let mut stuck = FakeHost::new();
        stuck.shell_and_dock_stopped_flag = false;
        let rep2 = run_restore(&mut stuck);
        assert!(!rep2.ok);
        assert!(!rep2.shell_and_dock_stopped);
    }

    #[test]
    fn install_state_json_parses_and_restores_exact_originals_preserving_types_and_non_owned_values()
    {
        let json = r#"{
            "VersionDir": "C:\\Users\\Test\\versions\\v-20261229-120000-123-abcdef",
            "RegistryEntries": [
                {
                    "SubKey": "Software\\Classes\\Folder\\shell\\open\\command",
                    "ValueName": "",
                    "Written": "\"C:\\Kimpor\\kimpors-dock.exe\" --explorer \"%1\"",
                    "Original": {
                        "SubKey": "Software\\Classes\\Folder\\shell\\open\\command",
                        "ValueName": "",
                        "Existed": true,
                        "Kind": "ExpandString",
                        "Value": "%SystemRoot%\\Explorer.exe"
                    }
                },
                {
                    "SubKey": "Software\\Classes\\Folder\\shell\\open\\command",
                    "ValueName": "DelegateExecute",
                    "Written": "",
                    "Original": {
                        "SubKey": "Software\\Classes\\Folder\\shell\\open\\command",
                        "ValueName": "DelegateExecute",
                        "Existed": false,
                        "Kind": "String",
                        "Value": null
                    }
                },
                {
                    "SubKey": "Software\\Microsoft\\Windows NT\\CurrentVersion\\Winlogon",
                    "ValueName": "Shell",
                    "Written": "C:\\Kimpor\\kimpor-guard.exe",
                    "Original": {
                        "SubKey": "Software\\Microsoft\\Windows NT\\CurrentVersion\\Winlogon",
                        "ValueName": "Shell",
                        "Existed": false,
                        "Kind": "String",
                        "Value": null
                    }
                }
            ],
            "Shortcuts": []
        }"#;

        let parsed = parse_install_state_json(json).expect("must parse install-state.json");
        assert_eq!(parsed.registry_entries.len(), 3);
        assert!(is_winlogon_shell_entry(&parsed.registry_entries[2]));
        assert!(!is_winlogon_shell_entry(&parsed.registry_entries[0]));

        struct FakeReg {
            map: std::collections::HashMap<(String, String), (RegValueKind, RegValueData)>,
        }
        impl RegistryBackend for FakeReg {
            fn read_value(&self, s: &str, v: &str) -> Option<(RegValueKind, RegValueData)> {
                self.map.get(&(s.to_string(), v.to_string())).cloned()
            }
            fn write_value(
                &mut self,
                s: &str,
                v: &str,
                k: &RegValueKind,
                d: &RegValueData,
            ) -> Result<(), String> {
                self.map
                    .insert((s.to_string(), v.to_string()), (k.clone(), d.clone()));
                Ok(())
            }
            fn delete_value(&mut self, s: &str, v: &str) -> Result<(), String> {
                self.map.remove(&(s.to_string(), v.to_string()));
                Ok(())
            }
        }

        let mut reg = FakeReg {
            map: std::collections::HashMap::new(),
        };
        // Folder command + DelegateExecute are Kimpor-owned; Winlogon\Shell was switched to third-party!
        reg.map.insert(
            (
                r"Software\Classes\Folder\shell\open\command".into(),
                "".into(),
            ),
            (
                RegValueKind::String,
                RegValueData::String(r#""C:\Kimpor\kimpors-dock.exe" --explorer "%1""#.into()),
            ),
        );
        reg.map.insert(
            (
                r"Software\Classes\Folder\shell\open\command".into(),
                "DelegateExecute".into(),
            ),
            (RegValueKind::String, RegValueData::String(String::new())),
        );
        reg.map.insert(
            (
                r"Software\Microsoft\Windows NT\CurrentVersion\Winlogon".into(),
                "Shell".into(),
            ),
            (
                RegValueKind::String,
                RegValueData::String(r"C:\OtherShell\other.exe".into()),
            ),
        );

        assert!(restore_state_entry(&mut reg, &parsed.registry_entries[0]).unwrap());
        assert!(restore_state_entry(&mut reg, &parsed.registry_entries[1]).unwrap());
        assert!(!restore_state_entry(&mut reg, &parsed.registry_entries[2]).unwrap());

        // Original REG_EXPAND_SZ restored verbatim!
        assert_eq!(
            reg.read_value(r"Software\Classes\Folder\shell\open\command", ""),
            Some((
                RegValueKind::ExpandString,
                RegValueData::String(r"%SystemRoot%\Explorer.exe".into())
            ))
        );
        // Originally-absent DelegateExecute removed!
        assert_eq!(
            reg.read_value(
                r"Software\Classes\Folder\shell\open\command",
                "DelegateExecute"
            ),
            None
        );
        // Third-party Winlogon\Shell untouched!
        assert_eq!(
            reg.read_value(
                r"Software\Microsoft\Windows NT\CurrentVersion\Winlogon",
                "Shell"
            ),
            Some((
                RegValueKind::String,
                RegValueData::String(r"C:\OtherShell\other.exe".into())
            ))
        );
    }
}
