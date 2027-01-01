//! The shell host tells the guard that started it that the desktop is usable.
//!
//! The guard (`rustyfiles-shellguard`, rustyfiles as the Windows shell) makes a named event, starts the host with its name in
//! `RUSTYFILES_SHELL_READY_EVENT`, and waits for it: a host that has not signalled within its deadline counts as crashed, and a few
//! of those in a row give the session back to Explorer.
//!
//! WHY THIS IS HERE (issue 757, 1.0.7): the host half of that handshake was missing. Nothing in the app read the variable or set the
//! event, so every sign-in with the switch on went through six "crashes" in three minutes and ended in the guard's fall-back, with
//! the switch off again. Only a host the guard started has the variable; a dock started by the file manager has none.

use std::ffi::{OsStr, OsString};
use std::time::Duration;

use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Threading::{EVENT_MODIFY_STATE, OpenEventW, SetEvent};
use windows::core::PCWSTR;

/// The variable the guard puts the event's name in.
pub const VAR: &str = "RUSTYFILES_SHELL_READY_EVENT";
/// How often the host pulses the life-sign event.
pub const ALIVE_INTERVAL: Duration = Duration::from_secs(3);
/// Both the UI thread and the tray thread must have ticked within this window to pulse life sign.
pub const ALIVE_MAX_AGE: Duration = Duration::from_secs(5);

/// Name of the life-sign event paired with `ready_name` (`<ready>-alive`).
pub fn alive_name(ready_name: &OsStr) -> OsString {
    let mut name = ready_name.to_os_string();
    name.push("-alive");
    name
}

/// True only when both the interface thread and the tray thread ran their loops within `max_age`.
pub fn alive_is_fresh(ui_age: Duration, tray_age: Duration, max_age: Duration) -> bool {
    ui_age <= max_age && tray_age <= max_age
}

/// Tracks the three prerequisites before telling the guard the shell is ready:
/// desktop shown, tray window answering, and bar (own or managed) on screen or failed over.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReadinessGate {
    pub desktop_shown: bool,
    pub tray_ready: bool,
    pub bar_ready: bool,
    signaled: bool,
}

impl ReadinessGate {
    pub const fn new() -> Self {
        Self { desktop_shown: false, tray_ready: false, bar_ready: false, signaled: false }
    }

    pub fn is_ready(&self) -> bool {
        self.desktop_shown && self.tray_ready && self.bar_ready
    }

    /// Returns `true` exactly once when all three prerequisites become true.
    pub fn should_signal_now(&mut self) -> bool {
        if !self.signaled && self.is_ready() {
            self.signaled = true;
            true
        } else {
            false
        }
    }

    pub fn signaled(&self) -> bool {
        self.signaled
    }
}

/// Signals the guard's event when this process was started by the guard. `Ok(false)`: not started so, nothing to do.
pub fn signal_if_asked() -> Result<bool, String> {
    match std::env::var_os(VAR) {
        Some(name) if !name.is_empty() => signal(&name).map(|_| true),
        _ => Ok(false),
    }
}

/// Signals the guard's life-sign event (`<ready>-alive`) when present. Missing event is silently ignored.
pub fn signal_alive_if_asked() -> bool {
    let Some(name) = std::env::var_os(VAR).filter(|n| !n.is_empty()) else {
        return false;
    };
    signal(&alive_name(&name)).is_ok()
}

/// Sets the named event `name` (opened for that alone, closed again).
pub fn signal(name: &OsStr) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    let w: Vec<u16> = name.encode_wide().chain(std::iter::once(0)).collect();
    unsafe {
        let h = OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(w.as_ptr())).map_err(|e| format!("open {}: {e}", name.to_string_lossy()))?;
        let r = SetEvent(h).map_err(|e| format!("set {}: {e}", name.to_string_lossy()));
        let _ = CloseHandle(h);
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
    use windows::core::PCWSTR;

    /// As the guard makes it (manual reset, not signalled): after `signal` it is signalled.
    #[test]
    fn the_guards_event_is_signalled() {
        let name = format!("Local\\kimpors-shell-ready-test-{}", std::process::id());
        let w: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let ev = CreateEventW(None, true, false, PCWSTR(w.as_ptr())).unwrap();
            assert_eq!(WaitForSingleObject(ev, 0), WAIT_TIMEOUT, "not signalled yet");
            super::signal(std::ffi::OsStr::new(&name)).unwrap();
            assert_eq!(WaitForSingleObject(ev, 0), WAIT_OBJECT_0, "signalled");
            let _ = CloseHandle(ev);
        }
    }

    #[test]
    fn alive_name_and_freshness_rule() {
        assert_eq!(alive_name(OsStr::new(r"Local\kimpors-ready-1")), OsString::from(r"Local\kimpors-ready-1-alive"));
        assert!(alive_is_fresh(Duration::from_secs(1), Duration::from_secs(5), ALIVE_MAX_AGE));
        assert!(!alive_is_fresh(Duration::from_secs(6), Duration::from_secs(1), ALIVE_MAX_AGE));
        assert!(!alive_is_fresh(Duration::from_secs(1), Duration::from_secs(6), ALIVE_MAX_AGE));
    }

    #[test]
    fn readiness_gate_fires_once_after_all_three() {
        let mut gate = ReadinessGate::new();
        assert!(!gate.should_signal_now());
        gate.desktop_shown = true;
        assert!(!gate.should_signal_now());
        gate.tray_ready = true;
        assert!(!gate.should_signal_now());
        gate.bar_ready = true;
        assert!(gate.should_signal_now());
        assert!(gate.signaled());
        assert!(!gate.should_signal_now(), "fires only once");
    }

    /// An event that does not exist is an error, not a panic.
    #[test]
    fn a_missing_event_is_an_error() {
        assert!(super::signal(std::ffi::OsStr::new("Local\\kimpors-no-such-event-for-a-test")).is_err());
    }
}
