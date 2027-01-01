//! Settings › General › "Replace Windows Explorer": the per-user Winlogon `Shell` value, which Windows reads at sign-in instead of
//! starting Explorer. It names our guard, the watchdog that starts Files as the shell and gives the user Explorer back when it cannot (a
//! crash loop, Safe Mode, the host missing: see rf-shellguard's `machine`).
//!
//! Only that one value of the user's own is written: no administrator rights, nothing machine-wide. It takes effect at the next sign-in;
//! switching it off and signing out again brings Explorer back. A running Explorer is never closed from here. A test copy works on a key of
//! its own (`rf_shellguard::winro::winlogon_key`).

use std::path::{Path, PathBuf};

use rf_shellguard::statefile::{self, ShellStateFile};
use rf_shellguard::winro::winlogon_key;
pub use rf_shellguard::{GUARD_FILE, is_ours};

/// Path to Windows' `ShellAppRuntime.exe` (present on Windows 11 22H2+; absent on Windows 10),
/// matching `rf-shellguard`'s lookup.
pub fn shell_app_runtime_path_in(system_root: Option<&std::ffi::OsStr>) -> PathBuf {
    let root = system_root.filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    root.join("System32").join("ShellAppRuntime.exe")
}

/// Whether `ShellAppRuntime.exe` exists on this Windows installation. Without it (such as on Windows 10), packaged UWP apps,
/// Windows Settings, and some native file dialogs cannot complete activation or RPC when `explorer.exe` is not running.
pub fn has_shell_app_runtime() -> bool {
    shell_app_runtime_path_in(std::env::var_os("SystemRoot").as_deref()).is_file()
}

/// The value written for `guard`: its path in quotes (a path with spaces is one program to Winlogon then).
pub fn value_for(guard: &Path) -> String {
    format!("\"{}\"", guard.display())
}

/// The user's `Shell` value now, when there is one.
pub fn current() -> Option<String> {
    windows_registry::CURRENT_USER.open(winlogon_key()).ok()?.get_string("Shell").ok().filter(|v| !v.trim().is_empty())
}

/// Whether the switch is on: the user's `Shell` value names a guard of ours.
pub fn is_on() -> bool {
    current().is_some_and(|v| is_ours(&v))
}

/// The guard's own word that a sign-in with it would work (its `--check`), tried before the value is written.
fn check(guard: &Path, state_dir: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = std::process::Command::new(guard)
        .arg("--check")
        .arg("--state-dir")
        .arg(state_dir)
        .stdin(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map_err(|e| format!("{}: {e}", guard.display()))?;
    if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stdout).trim().to_string()) }
}

/// Turns it on from the next sign-in: `guard` will start `host` (this Files program). The value is written last, when the guard said that
/// it can do its work, and the one that was there before is kept for the way back. Blocking; an error leaves everything as it was.
pub fn turn_on(guard: &Path, host: &Path, state_dir: &Path) -> Result<(), String> {
    let path = statefile::path_in(state_dir);
    let before = current();
    let mut state = ShellStateFile::load(&path);
    state.set_host_exe(&host.display().to_string());
    if !before.as_deref().is_some_and(is_ours) {
        state.set_previous_shell(before.as_deref());
    }
    state.forget_fallback();
    state.save(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    check(guard, state_dir)?;
    let value = value_for(guard);
    windows_registry::CURRENT_USER.create(winlogon_key()).and_then(|k| k.set_string("Shell", &value)).map_err(|e| e.to_string())?;
    if current().as_deref() == Some(value.as_str()) { Ok(()) } else { Err("Windows did not keep the setting".into()) }
}

/// Turns it off: Explorer, or whatever was the shell before ours, at the next sign-in. A value that is not ours is left alone.
pub fn turn_off(state_dir: &Path) -> Result<(), String> {
    use rf_shellguard::sys::Registry as _;
    let state = ShellStateFile::peek(&statefile::path_in(state_dir));
    rf_shellguard::win::registry::RealRegistry.take_shell_value_back(state.previous_shell()).map(|_| ())
}

/// Why the shell went back to Explorer since this was last asked, for a notice; `None` too for the ways back the user chose.
pub fn take_failure(state_dir: &Path) -> Option<&'static str> {
    use rf_shellguard::machine::Reason;
    let path = statefile::path_in(state_dir);
    let mut state = ShellStateFile::peek(&path);
    let reason = state.take_untold_fallback()?;
    state.save(&path).ok()?;
    matches!(reason, Reason::CrashLoop | Reason::SelfTestFailed).then(|| reason.as_str())
}

/// The program the guard starts at sign-in, as it stands in its state.
pub fn host(state_dir: &Path) -> Option<PathBuf> {
    ShellStateFile::peek(&statefile::path_in(state_dir)).host_exe().map(PathBuf::from)
}

/// Whether Explorer is this session's shell right now: the shell's window is a visible window of an explorer.exe process.
pub fn explorer_is_shell() -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW};
    use windows::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId, IsWindowVisible};
    // SAFETY: plain queries; the process handle is closed here.
    unsafe {
        let hwnd = GetShellWindow();
        if hwnd.0.is_null() || !IsWindowVisible(hwnd).as_bool() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let named = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(process);
        named && Path::new(&String::from_utf16_lossy(&buf[..len as usize])).file_name().is_some_and(|n| n.eq_ignore_ascii_case("explorer.exe"))
    }
}

/// The event a guard watching this session's shell keeps open for its whole life (its escape chord's, see rf-shellguard's `main`).
pub const GUARD_EVENT: &str = "Local\\kimpors-shellguard-escape";

/// Whether a guard may be watching this session's shell: its event can be opened, or any `kimpors-shellguard.exe` runs in this
/// session. The process counts too because a guard Winlogon has just started makes its event only after it has started the app in
/// the background (the sign-in of 2026-12-11: that app saw no event, started a second guard, the two shell hosts met, and the first
/// guard fell back to Explorer with the Shell value deleted). After an update none runs at all: Velopack ends them all.
pub fn guard_running() -> bool {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};
    use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows::Win32::System::Threading::{GetCurrentProcessId, OpenEventW, SYNCHRONIZATION_SYNCHRONIZE};
    let name: Vec<u16> = GUARD_EVENT.encode_utf16().chain(Some(0)).collect();
    // SAFETY: `name` is NUL-terminated; every handle opened is closed here.
    unsafe {
        if let Ok(h) = OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, windows::core::PCWSTR(name.as_ptr())) {
            let _ = CloseHandle(h);
            return true;
        }
        let mut mine = 0u32;
        let _ = ProcessIdToSessionId(GetCurrentProcessId(), &mut mine);
        // a list that cannot be read counts as "a guard runs": starting a second one is the harm to avoid
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return true };
        let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut found = false;
        let mut more = Process32FirstW(snap, &mut e).is_ok();
        while more {
            let n = e.szExeFile.iter().position(|&c| c == 0).unwrap_or(e.szExeFile.len());
            if String::from_utf16_lossy(&e.szExeFile[..n]).eq_ignore_ascii_case(GUARD_FILE) {
                let mut session = u32::MAX;
                if ProcessIdToSessionId(e.th32ProcessID, &mut session).is_err() || session == mine {
                    found = true;
                    break;
                }
            }
            more = Process32NextW(snap, &mut e).is_ok();
        }
        let _ = CloseHandle(snap);
        found
    }
}

/// Lets this process, and every program it starts, take Ctrl+C again. A process started in a process group of its own (the Dock's,
/// started by the main app; the guard, when [`start_guard`] starts it again) has Ctrl+C turned off, and what it starts inherits
/// that: `ping -t` in a cmd opened from there could not be stopped (issue 3318; PowerShell and Windows Terminal turn it back on for
/// themselves, cmd does not).
pub fn allow_ctrl_c() {
    use windows::Win32::System::Console::SetConsoleCtrlHandler;
    // SAFETY: no handler is added; this only clears the process's "ignore Ctrl+C" mark.
    unsafe {
        let _ = SetConsoleCtrlHandler(None, false);
    }
}

/// Starts `guard` as this session's shell, the way Winlogon starts it at sign-in: its own process, no console, its working folder
/// the user's profile (one inside the install folder would keep the next update from replacing it), and without the shell host's
/// ready event in its environment (the guard makes its own).
pub fn start_guard(guard: &Path) -> std::io::Result<()> {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    let mut cmd = std::process::Command::new(guard);
    if let Some(home) = std::env::var_os("USERPROFILE").filter(|h| !h.is_empty()) {
        cmd.current_dir(home);
    }
    cmd.env_remove(crate::shellhost::ready::VAR)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
        .spawn()
        .map(|_| ())
}

/// At uninstall: Windows gets Explorer back. Returns whether the switch was on.
///
/// WHY (issue 1086: "Uninstall leaves HKCU\...\Winlogon\Shell pointing to deleted kimpors-shellguard.exe"). The uninstall took
/// every other change in Windows back but not this one, so the next sign-in tried to start a file that was gone and the user had
/// no desktop and no taskbar until the value was deleted by hand. The value goes first, which is what the next sign-in reads. And
/// when rustyfiles is the shell of THIS session, Explorer is started so that the session is not left with no shell either: with
/// the value gone and no shell running, a started explorer.exe becomes the shell. When Explorer is the shell already (the switch
/// was only set for the next sign-in) nothing is started: a second explorer.exe would just open a folder window.
/// NOT tried on a session whose shell is rustyfiles (the real shell is never switched on this PC).
pub fn undo_for_uninstall(state_dir: &Path) -> bool {
    if !is_on() {
        return false;
    }
    if let Err(e) = turn_off(state_dir) {
        log::warn!("uninstall: the Winlogon Shell value could not be removed: {e}");
    }
    if !explorer_is_shell() {
        let root = std::env::var_os("SystemRoot").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
        if let Err(e) = std::process::Command::new(root.join("explorer.exe")).spawn() {
            log::warn!("uninstall: Explorer could not be started: {e}");
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shell_value_is_ours_when_it_names_the_guard_wherever_it_was_installed() {
        assert!(is_ours(r#""C:\Users\Me\AppData\Local\rustyfiles\current\kimpors-shellguard.exe""#));
        assert!(is_ours(r"D:\Apps\KIMPORS-SHELLGUARD.EXE"));
        assert!(!is_ours("explorer.exe"));
        assert!(!is_ours(r"C:\Program Files\OtherShell\shell.exe"));
    }

    /// (on a developer's or CI's ordinary session Explorer is the shell; where the tests run with no desktop there is no shell
    /// window at all and the answer is no)
    #[test]
    fn the_shell_question_answers_without_failing() {
        let _ = explorer_is_shell();
    }

    #[test]
    fn the_value_is_the_guard_in_quotes_and_is_recognised_either_way() {
        let g = Path::new(r"C:\Users\Me\AppData\Local\rustyfiles\current\kimpors-shellguard.exe");
        assert_eq!(value_for(g), r#""C:\Users\Me\AppData\Local\rustyfiles\current\kimpors-shellguard.exe""#);
        assert!(is_ours(&value_for(g)) && is_ours(r"c:\users\me\KIMPORS-SHELLGUARD.EXE"));
    }

    #[test]
    fn shell_app_runtime_path_falls_back_to_c_windows() {
        use std::ffi::OsStr;
        assert_eq!(shell_app_runtime_path_in(None), Path::new(r"C:\Windows\System32\ShellAppRuntime.exe"));
        assert_eq!(shell_app_runtime_path_in(Some(OsStr::new(""))), Path::new(r"C:\Windows\System32\ShellAppRuntime.exe"));
        assert_eq!(shell_app_runtime_path_in(Some(OsStr::new(r"D:\Win"))), Path::new(r"D:\Win\System32\ShellAppRuntime.exe"));
    }
}
