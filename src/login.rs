//! Instant launch at Windows login via a per-user Task Scheduler logon task,
//! falling back to the HKCU Run key if Task Scheduler is unavailable.

use crate::reg;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

const RUN_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const WINLOGON_KEY: &str = "Software\\Microsoft\\Windows NT\\CurrentVersion\\Winlogon";
const NAME: &str = "KimporsDock";
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

static ENABLED: AtomicBool = AtomicBool::new(false);

/// True when the HKCU Winlogon `Shell` string names `kimpor-guard.exe` (read-only check).
pub fn winlogon_shell_names_guard(value: Option<&str>) -> bool {
    let Some(s) = value.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let is_guard = |p: &str| {
        Path::new(p)
            .file_name()
            .is_some_and(|n| n.eq_ignore_ascii_case(kimpor_common::GUARD_EXE))
    };
    if let Some(rest) = s.strip_prefix('"') {
        return rest.split('"').next().is_some_and(is_guard);
    }
    is_guard(s) || s.split_whitespace().next().is_some_and(is_guard)
}

/// With `--autostart`, when Kimpor shell is the user's shell (running, or HKCU Winlogon `Shell`
/// names `kimpor-guard.exe`) and the stored taskbar choice is not `Kimpor`, exit quietly so an
/// old logon task or Run entry never starts the dock beside the Windows 11 taskbar.
pub fn should_exit_on_autostart(
    autostart: bool,
    kimpor_shell_running: bool,
    winlogon_shell: Option<&str>,
    stored_taskbar: kimpor_common::Taskbar,
) -> bool {
    let kimpor_is_shell = kimpor_shell_running || winlogon_shell_names_guard(winlogon_shell);
    autostart && kimpor_is_shell && stored_taskbar != kimpor_common::Taskbar::Kimpor
}

/// Read-only startup guard for `--autostart`: does not modify registry or login tasks.
pub fn autostart_blocked_by_kimpor_shell() -> bool {
    let winlogon = reg::string(WINLOGON_KEY, "Shell");
    let stored = kimpor_common::read_taskbar(&kimpor_common::config_dir());
    should_exit_on_autostart(true, kimpor_common::shell_running(), winlogon.as_deref(), stored)
}

/// Whether `init` should check HKCU Run and Task Scheduler at startup.
/// Under Kimpor shell, the shell itself owns login startup based on `shell.ini`.
pub fn should_probe_at_start(snapshot: bool, kimpor_shell: bool) -> bool {
    !snapshot && !kimpor_shell
}

/// Populates the cached login state without blocking startup.
pub fn init(kimpor_shell: bool) {
    if !should_probe_at_start(cfg!(feature = "snapshot"), kimpor_shell) {
        ENABLED.store(false, Relaxed);
        return;
    }
    let run = reg::exists(RUN_KEY, NAME);
    ENABLED.store(run, Relaxed);
    let _ = std::thread::Builder::new().name("login".into()).stack_size(128 << 10).spawn(|| {
        if task_enabled() {
            ENABLED.store(true, Relaxed);
        }
    });
}

/// True when Kimpor's Dock is configured to open at login.
pub fn enabled() -> bool {
    ENABLED.load(Relaxed) || reg::exists(RUN_KEY, NAME)
}

/// Enables or disables instant launch at login for `exe`.
pub fn set(on: bool, exe: &Path) -> bool {
    if !on {
        reg::delete(RUN_KEY, NAME);
        let _ = schtasks(&["/Delete", "/TN", NAME, "/F"]);
        ENABLED.store(false, Relaxed);
        return true;
    }
    if install_task(exe) {
        // Avoid double-launching from the delayed Run key when the instant logon task is active.
        reg::delete(RUN_KEY, NAME);
        ENABLED.store(true, Relaxed);
        return true;
    }
    reg::set_string(RUN_KEY, NAME, &format!("\"{}\" --autostart", exe.display()));
    ENABLED.store(true, Relaxed);
    true
}

fn task_enabled() -> bool {
    let Ok(out) = Command::new("schtasks.exe")
        .args(["/Query", "/TN", NAME, "/XML"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return false;
    };
    if !out.status.success() {
        return false;
    }
    let xml = decode_xml(&out.stdout);
    !xml.contains("<Enabled>false</Enabled>")
}

fn install_task(exe: &Path) -> bool {
    let xml = task_xml(exe, &current_user());
    let path = std::env::temp_dir().join(format!("kimpors-dock-login-{}.xml", std::process::id()));
    let mut bytes = Vec::with_capacity(2 + xml.len() * 2);
    bytes.extend_from_slice(&[0xFF, 0xFE]); // UTF-16LE BOM for schtasks /XML
    for u in xml.encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    if std::fs::write(&path, bytes).is_err() {
        return false;
    }
    let ok = path.to_str().is_some_and(|p| schtasks(&["/Create", "/TN", NAME, "/XML", p, "/F"]));
    let _ = std::fs::remove_file(&path);
    ok
}

fn schtasks(args: &[&str]) -> bool {
    Command::new("schtasks.exe")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .is_ok_and(|s| s.success())
}

fn current_user() -> String {
    let user = std::env::var("USERNAME").unwrap_or_default();
    match std::env::var("USERDOMAIN") {
        Ok(dom) if !dom.is_empty() && !user.is_empty() => format!("{dom}\\{user}"),
        _ => user,
    }
}

fn xml_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(c),
        }
    }
    out
}

fn decode_xml(raw: &[u8]) -> String {
    let utf16 = if raw.starts_with(&[0xFF, 0xFE]) {
        Some(&raw[2..])
    } else if raw.len() >= 4 && raw[1] == 0 && raw[3] == 0 {
        Some(raw)
    } else {
        None
    };
    if let Some(bytes) = utf16 {
        let u16s: Vec<u16> = bytes.as_chunks::<2>().0.iter().copied().map(u16::from_le_bytes).collect();
        String::from_utf16_lossy(&u16s)
    } else {
        String::from_utf8_lossy(raw).into_owned()
    }
}

/// Task Scheduler XML: fires immediately on interactive logon (no Explorer startup delay),
/// runs on battery, never times out, and launches with above-normal priority.
fn task_xml(exe: &Path, user: &str) -> String {
    let user_xml = xml_escape(user);
    let exe_xml = xml_escape(&exe.display().to_string());
    let trigger_user = if user_xml.is_empty() { String::new() } else { format!("\n      <UserId>{user_xml}</UserId>") };
    let principal_user = if user_xml.is_empty() { String::new() } else { format!("\n      <UserId>{user_xml}</UserId>") };
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <RegistrationInfo>
    <Description>Starts Kimpor&apos;s Dock immediately at login.</Description>
  </RegistrationInfo>
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>{trigger_user}
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">{principal_user}
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>LeastPrivilege</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <AllowHardTerminate>true</AllowHardTerminate>
    <StartWhenAvailable>true</StartWhenAvailable>
    <RunOnlyIfNetworkAvailable>false</RunOnlyIfNetworkAvailable>
    <AllowStartOnDemand>true</AllowStartOnDemand>
    <Enabled>true</Enabled>
    <Hidden>false</Hidden>
    <RunOnlyIfIdle>false</RunOnlyIfIdle>
    <WakeToRun>false</WakeToRun>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Priority>4</Priority>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{exe_xml}</Command>
      <Arguments>--autostart</Arguments>
    </Exec>
  </Actions>
</Task>
"#
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_login_probe_under_kimpor_shell_or_snapshot() {
        assert!(should_probe_at_start(false, false));
        assert!(!should_probe_at_start(true, false));
        assert!(!should_probe_at_start(false, true));
        assert!(!should_probe_at_start(true, true));
    }

    #[test]
    fn autostart_exits_quietly_when_kimpor_shell_wants_windows11() {
        use kimpor_common::Taskbar::*;
        assert!(winlogon_shell_names_guard(Some(r"C:\Users\Por\AppData\Local\KimporsDock\bin\kimpor-guard.exe")));
        assert!(winlogon_shell_names_guard(Some(r"C:\Users\Kim Por\bin\KIMPOR-GUARD.EXE")));
        assert!(winlogon_shell_names_guard(Some(r#""C:\Users\Kim Por\bin\kimpor-guard.exe" --flag"#)));
        assert!(winlogon_shell_names_guard(Some(r"C:\Users\ក\kimpor-guard.exe")));
        assert!(winlogon_shell_names_guard(Some("kimpor-guard.exe")));
        assert!(!winlogon_shell_names_guard(Some("explorer.exe")));
        assert!(!winlogon_shell_names_guard(Some(r"C:\kimpor-guard.exe\other.exe")));
        assert!(!winlogon_shell_names_guard(Some("")));
        assert!(!winlogon_shell_names_guard(None));

        let guard = Some(r"C:\Bin\kimpor-guard.exe");
        // Running Kimpor shell or Winlogon naming kimpor-guard.exe with non-Kimpor choice -> exit.
        assert!(should_exit_on_autostart(true, true, None, Windows11));
        assert!(should_exit_on_autostart(true, false, guard, Windows11));
        assert!(should_exit_on_autostart(true, true, guard, Windows11));
        // Stored choice is Kimpor -> allow autostart.
        assert!(!should_exit_on_autostart(true, true, guard, Kimpor));
        assert!(!should_exit_on_autostart(true, false, guard, Kimpor));
        // Explorer is the user's shell -> allow autostart.
        assert!(!should_exit_on_autostart(true, false, None, Windows11));
        assert!(!should_exit_on_autostart(true, false, Some("explorer.exe"), Windows11));
        // Manual launch (not --autostart) -> never blocked (used to switch dock ON).
        assert!(!should_exit_on_autostart(false, true, guard, Windows11));
        assert!(!should_exit_on_autostart(false, false, guard, Windows11));
    }

    #[test]
    fn escapes_xml_in_task() {
        let xml = task_xml(Path::new(r"C:\Apps\A&B\kimpors-dock.exe"), r"PC\Kim's");
        assert!(xml.contains(r"<Command>C:\Apps\A&amp;B\kimpors-dock.exe</Command>"));
        assert!(xml.contains(r"<UserId>PC\Kim&apos;s</UserId>"));
        assert!(xml.contains("<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>"));
        assert!(xml.contains("<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>"));
        assert!(xml.contains("<Arguments>--autostart</Arguments>"));
    }

    #[test]
    fn decodes_utf16_and_utf8_xml() {
        let mut utf16 = vec![0xFF, 0xFE];
        for u in "<Enabled>false</Enabled>".encode_utf16() {
            utf16.extend_from_slice(&u.to_le_bytes());
        }
        assert!(decode_xml(&utf16).contains("<Enabled>false</Enabled>"));
        assert!(decode_xml(b"<Enabled>true</Enabled>").contains("<Enabled>true</Enabled>"));
    }
}
