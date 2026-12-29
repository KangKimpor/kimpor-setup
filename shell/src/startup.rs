//! Runs Windows startup entries (`Run`, `RunOnce`, and `Startup` folders) once per sign-in,
//! honouring Task Manager / Settings `StartupApproved` disabled flags.
//!
//! Per Windows `RunOnce` rules:
//! - `!` and `*` prefixes belong to the registry **VALUE NAME** (not the command data).
//! - `!` means delete the value AFTER execution; otherwise delete BEFORE execution.
//! - `*` means eligible in Safe Mode as well; in Safe Mode only `*`-prefixed RunOnce values run.
//! - HKLM `RunOnce` entries require administrator/delete privilege (if deletion fails with access
//!   denied, we skip executing them so non-elevated users never loop the same HKLM RunOnce entry
//!   on every logon).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS};
use windows::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED,
    COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::Win32::UI::Shell::{
    FOLDERID_CommonStartup, FOLDERID_Startup, SHGetKnownFolderPath, ShellExecuteExW,
    KF_FLAG_DEFAULT, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS,
    SHELLEXECUTEINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CLEANBOOT, SW_SHOWNORMAL};

/// Maximum time to wait for a `!`-prefixed `RunOnce` command to exit before deleting its value.
const RUN_ONCE_WAIT_TIMEOUT_MS: u32 = 60_000;

static STARTUP_STARTED: AtomicBool = AtomicBool::new(false);

/// Where a startup item came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupOrigin {
    HklmRun,
    HklmRun32,
    HkcuRun,
    HklmRunOnce,
    HkcuRunOnce,
    CommonStartupFolder,
    UserStartupFolder,
}

/// One resolved startup entry ready to execute.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StartupItem {
    pub origin: StartupOrigin,
    /// Original registry value name (including any `!`/`*` prefix for `RunOnce`) or filename.
    pub name: String,
    pub command: String,
    /// For `RunOnce` entries whose VALUE NAME starts with `!`, Windows deletes AFTER execution.
    pub delete_after: bool,
    /// For `RunOnce` entries whose VALUE NAME starts with `*`, eligible in Safe Mode too.
    pub safe_mode_ok: bool,
}

/// Result summary from executing startup items (errors are returned, never silently dropped).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StartupRunReport {
    pub launched: Vec<String>,
    pub skipped: Vec<(String, String)>,
    pub errors: Vec<String>,
}

/// Evaluates Windows' `StartupApproved` `REG_BINARY` value.
pub fn is_approved(bytes: Option<&[u8]>) -> bool {
    match bytes {
        None | Some([]) => true,
        Some(b) => (b[0] & 1) == 0,
    }
}

/// True if this command launches one of Kimpor's own shell/dock binaries (managed separately).
pub fn is_kimpor_managed_binary(command: &str) -> bool {
    let lower = command.to_lowercase();
    [
        kimpor_common::DOCK_EXE,
        kimpor_common::SHELL_EXE,
        kimpor_common::GUARD_EXE,
    ]
    .iter()
    .any(|exe| lower.contains(exe))
}

/// Parses Windows `RunOnce` value-name prefixes (`!` = delete after run, `*` = run in Safe Mode).
/// Note: in Windows, these prefixes are on the VALUE NAME, NOT the command data!
pub fn parse_run_once_value_name(value_name: &str) -> (bool, bool) {
    let mut s = value_name;
    let mut delete_after = false;
    let mut safe_mode_ok = false;
    loop {
        if let Some(rest) = s.strip_prefix('!') {
            delete_after = true;
            s = rest;
        } else if let Some(rest) = s.strip_prefix('*') {
            safe_mode_ok = true;
            s = rest;
        } else {
            break;
        }
    }
    (delete_after, safe_mode_ok)
}

/// Abstract read/delete/launch access to startup locations for deterministic unit testing.
pub trait StartupStore {
    fn is_safe_mode(&self) -> bool;
    fn can_modify_hklm_run_once(&self) -> bool;
    fn reg_strings(&self, hklm: bool, subkey: &str) -> Vec<(String, String)>;
    fn reg_binary(&self, hklm: bool, subkey: &str, name: &str) -> Option<Vec<u8>>;
    fn reg_delete_value(&mut self, hklm: bool, subkey: &str, name: &str) -> Result<(), String>;
    fn folder_entries(&self, common: bool) -> Vec<(String, PathBuf)>;
    fn launch_command(&mut self, item: &StartupItem) -> Result<(), String>;
}

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN32_KEY: &str = r"Software\WOW6432Node\Microsoft\Windows\CurrentVersion\Run";
const RUNONCE_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\RunOnce";
const APPROVED_RUN: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
const APPROVED_RUN32: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run32";
const APPROVED_FOLDER: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\StartupFolder";

fn approved_in(
    store: &impl StartupStore,
    approved_key: &str,
    hklm_source: bool,
    name: &str,
) -> bool {
    if let Some(user_bytes) = store.reg_binary(false, approved_key, name) {
        return is_approved(Some(&user_bytes));
    }
    if hklm_source {
        if let Some(machine_bytes) = store.reg_binary(true, approved_key, name) {
            return is_approved(Some(&machine_bytes));
        }
    }
    true
}

/// Collects every startup entry eligible to run for this sign-in.
pub fn collect_startup_items(store: &impl StartupStore) -> Vec<StartupItem> {
    let safe_mode = store.is_safe_mode();
    let hklm_runonce_ok = store.can_modify_hklm_run_once();
    let mut out = Vec::new();
    let mut seen = HashSet::<String>::new();

    let mut push_unique = |item: StartupItem| {
        let cmd = item.command.trim();
        if cmd.is_empty() || is_kimpor_managed_binary(cmd) {
            return;
        }
        let norm = cmd.to_lowercase();
        if seen.insert(norm) {
            out.push(item);
        }
    };

    // 1. Run keys (skipped in Safe Mode just like Windows Explorer)
    if !safe_mode {
        for (origin, hklm, key, approved) in [
            (StartupOrigin::HklmRun, true, RUN_KEY, APPROVED_RUN),
            (StartupOrigin::HklmRun32, true, RUN32_KEY, APPROVED_RUN32),
            (StartupOrigin::HkcuRun, false, RUN_KEY, APPROVED_RUN),
        ] {
            for (name, cmd) in store.reg_strings(hklm, key) {
                if approved_in(store, approved, hklm, &name) {
                    push_unique(StartupItem {
                        origin,
                        name,
                        command: cmd,
                        delete_after: false,
                        safe_mode_ok: false,
                    });
                }
            }
        }
    }

    // 2. RunOnce keys: prefixes (`!`, `*`) are on VALUE NAME, never stripped from command data!
    for (origin, hklm) in [
        (StartupOrigin::HklmRunOnce, true),
        (StartupOrigin::HkcuRunOnce, false),
    ] {
        if hklm && !hklm_runonce_ok {
            continue;
        }
        for (name, cmd) in store.reg_strings(hklm, RUNONCE_KEY) {
            let (delete_after, safe_mode_ok) = parse_run_once_value_name(&name);
            if safe_mode && !safe_mode_ok {
                continue;
            }
            if !cmd.trim().is_empty() {
                push_unique(StartupItem {
                    origin,
                    name,
                    command: cmd,
                    delete_after,
                    safe_mode_ok,
                });
            }
        }
    }

    // 3. Startup folders (skipped in Safe Mode)
    if !safe_mode {
        for (origin, common) in [
            (StartupOrigin::CommonStartupFolder, true),
            (StartupOrigin::UserStartupFolder, false),
        ] {
            for (file_name, path) in store.folder_entries(common) {
                if file_name.eq_ignore_ascii_case("desktop.ini") {
                    continue;
                }
                if approved_in(store, APPROVED_FOLDER, common, &file_name) {
                    push_unique(StartupItem {
                        origin,
                        name: file_name,
                        command: path.to_string_lossy().into_owned(),
                        delete_after: false,
                        safe_mode_ok: false,
                    });
                }
            }
        }
    }

    out
}

/// Executes collected startup entries, reporting errors instead of silently ignoring them.
pub fn execute_startup_items(store: &mut impl StartupStore) -> StartupRunReport {
    let items = collect_startup_items(store);
    let mut report = StartupRunReport::default();

    for item in &items {
        let run_once_hklm = match item.origin {
            StartupOrigin::HklmRunOnce => Some(true),
            StartupOrigin::HkcuRunOnce => Some(false),
            _ => None,
        };
        if let Some(hklm) = run_once_hklm {
            if !item.delete_after {
                if let Err(err) = store.reg_delete_value(hklm, RUNONCE_KEY, &item.name) {
                    report.skipped.push((item.name.clone(), err.clone()));
                    report.errors.push(format!(
                        "RunOnce '{}' could not be deleted before launch (skipped): {err}",
                        item.name
                    ));
                    continue;
                }
            }
        }

        match store.launch_command(item) {
            Ok(()) => {
                report.launched.push(item.name.clone());
                if let Some(hklm) = run_once_hklm {
                    if item.delete_after {
                        if let Err(err) = store.reg_delete_value(hklm, RUNONCE_KEY, &item.name) {
                            report.errors.push(format!(
                                "RunOnce '{}' could not be deleted after launch: {err}",
                                item.name
                            ));
                        }
                    }
                }
            }
            Err(err) => {
                report
                    .errors
                    .push(format!("startup '{}' failed to launch: {err}", item.name));
            }
        }
    }

    report
}

/// Returns true if startup processing already completed for this Windows logon session LUID.
pub fn is_startup_done_for_session(config_dir: &Path, luid: u64) -> bool {
    let marker = config_dir.join("startup-luid.txt");
    let tag = format!("{luid:016x}");
    std::fs::read_to_string(&marker).is_ok_and(|existing| existing.trim() == tag)
}

/// Records `luid` in `startup-luid.txt` AFTER startup processing has finished (S9).
pub fn mark_startup_done_for_session(config_dir: &Path, luid: u64) {
    let marker = config_dir.join("startup-luid.txt");
    let tag = format!("{luid:016x}");
    let _ = std::fs::create_dir_all(config_dir);
    let _ = std::fs::write(&marker, format!("{tag}\n"));
}

/// Executes startup items for `luid` if not yet completed, marking `startup-luid.txt` ONLY AFTER
/// `execute_startup_items` finishes (S9).
pub fn run_startup_for_session(
    config_dir: &Path,
    luid: u64,
    store: &mut impl StartupStore,
) -> Option<StartupRunReport> {
    if is_startup_done_for_session(config_dir, luid) {
        return None;
    }
    let report = execute_startup_items(store);
    mark_startup_done_for_session(config_dir, luid);
    Some(report)
}

/// Returns true and records `luid` if startup has not yet run for this Windows logon session.
///
/// Stored under `config_dir` (`startup-luid.txt`, keyed by logon session LUID) rather than
/// Windows' `Explorer\SessionInfo\<sid>\RunStuffHasBeenRun` / `StartupHasBeenRun` keys so
/// `kimpor-guard.exe` can pre-create those Explorer keys for `ShellAppRuntime.exe` while
/// `kimpor-shell.exe` still executes startup entries exactly once per sign-in.
#[cfg(test)]
pub fn claim_startup_for_session(config_dir: &Path, luid: u64) -> bool {
    if is_startup_done_for_session(config_dir, luid) {
        return false;
    }
    mark_startup_done_for_session(config_dir, luid);
    true
}

/// Spawns startup entries asynchronously once per sign-in. Must only be called in real shell mode.
/// Does NOT write `startup-luid.txt` until startup execution finishes (S9).
pub fn run_once_per_signin_async(config_dir: PathBuf) {
    let Some(luid) = crate::session::current_logon_session_luid() else {
        return;
    };
    if is_startup_done_for_session(&config_dir, luid) {
        return;
    }
    if STARTUP_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("shell-startup".into())
        .stack_size(256 << 10)
        .spawn(move || {
            let mut store = Win32StartupStore;
            if let Some(report) = run_startup_for_session(&config_dir, luid, &mut store) {
                if !report.errors.is_empty() {
                    let log_path = config_dir.join("startup-errors.log");
                    let _ = std::fs::write(log_path, report.errors.join("\n") + "\n");
                }
            }
        });
}

struct Win32StartupStore;

impl StartupStore for Win32StartupStore {
    fn is_safe_mode(&self) -> bool {
        unsafe { GetSystemMetrics(SM_CLEANBOOT) != 0 }
    }

    fn can_modify_hklm_run_once(&self) -> bool {
        unsafe {
            let mut key = HKEY::default();
            let ok = RegOpenKeyExW(
                HKEY_LOCAL_MACHINE,
                &HSTRING::from(RUNONCE_KEY),
                Some(0),
                KEY_SET_VALUE | KEY_QUERY_VALUE,
                &mut key,
            ) == ERROR_SUCCESS;
            if ok {
                let _ = RegCloseKey(key);
            }
            ok
        }
    }

    fn reg_strings(&self, hklm: bool, subkey: &str) -> Vec<(String, String)> {
        let root = if hklm { HKEY_LOCAL_MACHINE } else { HKEY_CURRENT_USER };
        let sub = HSTRING::from(subkey);
        let mut out = Vec::new();
        unsafe {
            let mut key = HKEY::default();
            if RegOpenKeyExW(root, &sub, Some(0), KEY_QUERY_VALUE, &mut key) != ERROR_SUCCESS {
                return out;
            }
            let mut idx = 0u32;
            let mut name_buf = [0u16; 260];
            let mut data_buf = vec![0u8; 4096];
            loop {
                let mut name_len = name_buf.len() as u32;
                let mut data_len = data_buf.len() as u32;
                let mut kind = 0u32;
                let err = RegEnumValueW(
                    key,
                    idx,
                    Some(windows::core::PWSTR(name_buf.as_mut_ptr())),
                    &mut name_len,
                    None,
                    Some(&mut kind),
                    Some(data_buf.as_mut_ptr()),
                    Some(&mut data_len),
                );
                if err != ERROR_SUCCESS {
                    break;
                }
                idx += 1;
                if kind == REG_SZ.0 || kind == REG_EXPAND_SZ.0 {
                    let name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
                    let wide: Vec<u16> = data_buf[..data_len as usize]
                        .chunks_exact(2)
                        .map(|c| u16::from_le_bytes([c[0], c[1]]))
                        .take_while(|&c| c != 0)
                        .collect();
                    let raw = String::from_utf16_lossy(&wide);
                    let value = if kind == REG_EXPAND_SZ.0 {
                        expand_env_vars(&raw)
                    } else {
                        raw
                    };
                    out.push((name, value));
                }
            }
            let _ = RegCloseKey(key);
        }
        out
    }

    fn reg_binary(&self, hklm: bool, subkey: &str, name: &str) -> Option<Vec<u8>> {
        let root = if hklm { HKEY_LOCAL_MACHINE } else { HKEY_CURRENT_USER };
        let sub = HSTRING::from(subkey);
        let val = HSTRING::from(name);
        unsafe {
            let mut key = HKEY::default();
            if RegOpenKeyExW(root, &sub, Some(0), KEY_QUERY_VALUE, &mut key) != ERROR_SUCCESS {
                return None;
            }
            let mut kind = REG_VALUE_TYPE::default();
            let mut size = 0u32;
            let ok = RegQueryValueExW(key, &val, None, Some(&mut kind), None, Some(&mut size))
                == ERROR_SUCCESS
                && kind == REG_BINARY
                && size > 0
                && size <= 4096;
            if !ok {
                let _ = RegCloseKey(key);
                return None;
            }
            let mut buf = vec![0u8; size as usize];
            let res = RegQueryValueExW(
                key,
                &val,
                None,
                None,
                Some(buf.as_mut_ptr()),
                Some(&mut size),
            );
            let _ = RegCloseKey(key);
            (res == ERROR_SUCCESS).then_some(buf)
        }
    }

    fn reg_delete_value(&mut self, hklm: bool, subkey: &str, name: &str) -> Result<(), String> {
        let root = if hklm { HKEY_LOCAL_MACHINE } else { HKEY_CURRENT_USER };
        let sub = HSTRING::from(subkey);
        let val = HSTRING::from(name);
        unsafe {
            let mut key = HKEY::default();
            let open_err = RegOpenKeyExW(root, &sub, Some(0), KEY_SET_VALUE, &mut key);
            if open_err != ERROR_SUCCESS {
                return Err(format!("RegOpenKeyExW failed: {}", open_err.0));
            }
            let del_err = RegDeleteValueW(key, &val);
            let _ = RegCloseKey(key);
            if del_err == ERROR_SUCCESS {
                Ok(())
            } else {
                Err(format!("RegDeleteValueW failed: {}", del_err.0))
            }
        }
    }

    fn folder_entries(&self, common: bool) -> Vec<(String, PathBuf)> {
        let folder_id = if common {
            &FOLDERID_CommonStartup
        } else {
            &FOLDERID_Startup
        };
        let dir = unsafe {
            SHGetKnownFolderPath(folder_id, KF_FLAG_DEFAULT, None)
                .ok()
                .and_then(|p| {
                    let s = p.to_string().ok();
                    CoTaskMemFree(Some(p.0.cast()));
                    s.map(PathBuf::from)
                })
        };
        let Some(dir) = dir else {
            return Vec::new();
        };
        let mut out = Vec::new();
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_file() {
                    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                        out.push((name.to_string(), path));
                    }
                }
            }
        }
        out
    }

    fn launch_command(&mut self, item: &StartupItem) -> Result<(), String> {
        // For `!`-prefixed RunOnce entries (`delete_after == true`), wait for the launched
        // process to complete before `execute_startup_items` deletes the registry value.
        match item.origin {
            StartupOrigin::CommonStartupFolder | StartupOrigin::UserStartupFolder => {
                shell_execute_checked(&item.command, None, item.delete_after)
            }
            _ => {
                let (file, args) = split_command_line(&item.command);
                shell_execute_checked(&file, args.as_deref(), item.delete_after)
            }
        }
    }
}

fn expand_env_vars(input: &str) -> String {
    use windows::Win32::System::Environment::ExpandEnvironmentStringsW;
    let src = HSTRING::from(input);
    let mut buf = [0u16; 2048];
    let n = unsafe { ExpandEnvironmentStringsW(&src, Some(&mut buf)) } as usize;
    if n > 0 && n <= buf.len() {
        String::from_utf16_lossy(&buf[..n.saturating_sub(1)])
    } else {
        input.to_string()
    }
}

/// Splits a Windows Run/RunOnce command line into `(executable, optional_args)` using ASCII-only
/// case folding so non-ASCII characters whose Unicode lowercasing changes UTF-8 byte length
/// (e.g. `C:\İ.exe`) can NEVER panic (S9).
pub fn split_command_line(cmd: &str) -> (String, Option<String>) {
    let s = cmd.trim();
    if let Some(rest) = s.strip_prefix('"') {
        if let Some(end) = rest.find('"') {
            let file = rest[..end].to_string();
            let args = rest[end + 1..].trim();
            return (file, (!args.is_empty()).then(|| args.to_string()));
        }
    }
    let bytes = s.as_bytes();
    if bytes.len() >= 4 {
        for idx in 0..=(bytes.len() - 4) {
            if bytes[idx..idx + 4].eq_ignore_ascii_case(b".exe") {
                let after = idx + 4;
                if (after == bytes.len() || bytes[after].is_ascii_whitespace())
                    && s.is_char_boundary(idx)
                    && s.is_char_boundary(after)
                {
                    let file = s[..after].trim().to_string();
                    let args = s[after..].trim();
                    return (file, (!args.is_empty()).then(|| args.to_string()));
                }
            }
        }
    }
    match s.split_once(char::is_whitespace) {
        Some((f, a)) => {
            let a = a.trim();
            (f.to_string(), (!a.is_empty()).then(|| a.to_string()))
        }
        None => (s.to_string(), None),
    }
}

fn shell_execute_checked(
    file: &str,
    params: Option<&str>,
    wait_for_exit: bool,
) -> Result<(), String> {
    let file_h = HSTRING::from(file);
    let params_h = params.map(HSTRING::from);
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let mask = if wait_for_exit {
            SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI | SEE_MASK_NOCLOSEPROCESS
        } else {
            SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI
        };
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: mask,
            lpVerb: w!("open"),
            lpFile: PCWSTR(file_h.as_ptr()),
            lpParameters: params_h
                .as_ref()
                .map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr())),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        let res = ShellExecuteExW(&mut info);
        if res.is_ok() && wait_for_exit && !info.hProcess.is_invalid() {
            let _ = WaitForSingleObject(info.hProcess, RUN_ONCE_WAIT_TIMEOUT_MS);
            let _ = CloseHandle(info.hProcess);
        }
        CoUninitialize();
        res.map_err(|e| format!("ShellExecuteExW({file}) failed: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[derive(Default)]
    struct FakeStore {
        safe_mode: bool,
        hklm_runonce_writable: bool,
        strings: HashMap<(bool, String), Vec<(String, String)>>,
        binaries: HashMap<(bool, String, String), Vec<u8>>,
        folders: HashMap<bool, Vec<(String, PathBuf)>>,
        fail_delete_for: HashSet<String>,
        fail_launch_for: HashSet<String>,
        events: Vec<String>,
        /// Optional marker file path checked INSIDE `launch_command` to prove marker wasn't written yet (S9).
        assert_marker_absent_during_launch: Option<PathBuf>,
    }

    impl StartupStore for FakeStore {
        fn is_safe_mode(&self) -> bool {
            self.safe_mode
        }
        fn can_modify_hklm_run_once(&self) -> bool {
            self.hklm_runonce_writable
        }
        fn reg_strings(&self, hklm: bool, subkey: &str) -> Vec<(String, String)> {
            self.strings
                .get(&(hklm, subkey.to_string()))
                .cloned()
                .unwrap_or_default()
        }
        fn reg_binary(&self, hklm: bool, subkey: &str, name: &str) -> Option<Vec<u8>> {
            self.binaries
                .get(&(hklm, subkey.to_string(), name.to_string()))
                .cloned()
        }
        fn reg_delete_value(&mut self, hklm: bool, subkey: &str, name: &str) -> Result<(), String> {
            if self.fail_delete_for.contains(name) {
                return Err("access denied".into());
            }
            self.events.push(format!("delete:{hklm}:{subkey}:{name}"));
            Ok(())
        }
        fn folder_entries(&self, common: bool) -> Vec<(String, PathBuf)> {
            self.folders.get(&common).cloned().unwrap_or_default()
        }
        fn launch_command(&mut self, item: &StartupItem) -> Result<(), String> {
            if let Some(marker) = &self.assert_marker_absent_during_launch {
                assert!(
                    !marker.exists(),
                    "startup-luid.txt MUST NOT be written before startup execution finishes (S9)"
                );
            }
            if self.fail_launch_for.contains(&item.name) {
                return Err("file not found".into());
            }
            let mode = if item.delete_after { "launch_wait" } else { "launch" };
            self.events
                .push(format!("{mode}:{}:{}", item.name, item.command));
            Ok(())
        }
    }

    #[test]
    fn startup_approved_binary_decoding() {
        assert!(is_approved(None));
        assert!(is_approved(Some(&[])));
        assert!(is_approved(Some(&[0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])));
        assert!(is_approved(Some(&[0x06, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])));
        assert!(!is_approved(Some(&[0x03, 0, 0, 0, 0x10, 0x20, 0, 0, 0, 0, 0, 0])));
        assert!(!is_approved(Some(&[0x07, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])));
        assert!(!is_approved(Some(&[0x01, 0, 0, 0])));
    }

    #[test]
    fn run_once_prefixes_are_parsed_from_value_name_not_command_data() {
        let mut store = FakeStore::default();
        store.hklm_runonce_writable = true;
        store.strings.insert(
            (false, RUNONCE_KEY.into()),
            vec![
                ("Before".into(), r"C:\setup1.exe".into()),
                ("!After".into(), r"C:\setup2.exe".into()),
                ("*!SafeAfter".into(), r"C:\!bang-folder\setup3.exe".into()),
            ],
        );

        let report = execute_startup_items(&mut store);
        assert!(report.errors.is_empty());
        assert_eq!(
            store.events,
            vec![
                format!("delete:false:{RUNONCE_KEY}:Before"),
                r"launch:Before:C:\setup1.exe".to_string(),
                r"launch_wait:!After:C:\setup2.exe".to_string(),
                format!("delete:false:{RUNONCE_KEY}:!After"),
                // Command path starting with `!` inside directory name is untouched, and waits for completion before delete!
                r"launch_wait:*!SafeAfter:C:\!bang-folder\setup3.exe".to_string(),
                format!("delete:false:{RUNONCE_KEY}:*!SafeAfter"),
            ]
        );
    }

    #[test]
    fn hklm_run_once_skipped_when_not_writable_and_safe_mode_runs_only_star_entries() {
        let mut store = FakeStore::default();
        store.hklm_runonce_writable = false; // non-elevated user!
        store.strings.insert(
            (true, RUNONCE_KEY.into()),
            vec![("AdminSetup".into(), r"C:\admin.exe".into())],
        );
        store.strings.insert(
            (false, RUNONCE_KEY.into()),
            vec![
                ("NormalOnce".into(), r"C:\normal.exe".into()),
                ("*SafeOnce".into(), r"C:\safe.exe".into()),
            ],
        );

        // Non-elevated normal boot: skips HKLM RunOnce, runs both HKCU RunOnce.
        let names: Vec<String> = collect_startup_items(&store)
            .into_iter()
            .map(|i| i.name)
            .collect();
        assert_eq!(names, vec!["NormalOnce", "*SafeOnce"]);

        // Safe Mode: runs ONLY `*`-prefixed RunOnce entry.
        store.safe_mode = true;
        let safe_names: Vec<String> = collect_startup_items(&store)
            .into_iter()
            .map(|i| i.name)
            .collect();
        assert_eq!(safe_names, vec!["*SafeOnce"]);
    }

    #[test]
    fn run_once_delete_or_launch_errors_are_reported_not_ignored() {
        let mut store = FakeStore::default();
        store.strings.insert(
            (false, RUNONCE_KEY.into()),
            vec![
                ("Locked".into(), r"C:\locked.exe".into()),
                ("!Broken".into(), r"C:\missing.exe".into()),
            ],
        );
        store.fail_delete_for.insert("Locked".into());
        store.fail_launch_for.insert("!Broken".into());

        let report = execute_startup_items(&mut store);
        // Locked could not be deleted before launch -> skipped (never launched!).
        assert_eq!(report.skipped.len(), 1);
        assert!(report.launched.is_empty());
        assert_eq!(report.errors.len(), 2);
        // `!Broken` failed to launch -> NOT deleted!
        assert!(store.events.is_empty());
    }

    #[test]
    fn honours_startup_approved_skips_disabled_desktop_ini_and_kimpor_dock() {
        let mut store = FakeStore::default();
        // HKLM entry enabled in HKLM StartupApproved, but OVERRIDDEN to disabled in HKCU!
        store.strings.insert(
            (true, RUN_KEY.into()),
            vec![
                ("MachineOverridden".into(), r#""C:\Program Files\m.exe""#.into()),
                ("MachineEnabled".into(), r#""C:\Program Files\ok.exe""#.into()),
            ],
        );
        store.binaries.insert(
            (true, APPROVED_RUN.into(), "MachineOverridden".into()),
            vec![0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        );
        store.binaries.insert(
            (false, APPROVED_RUN.into(), "MachineOverridden".into()),
            vec![0x03, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8],
        );
        store.strings.insert(
            (false, RUN_KEY.into()),
            vec![
                ("EnabledApp".into(), r#""C:\Apps\good.exe" --tray"#.into()),
                ("DisabledApp".into(), r#""C:\Apps\off.exe""#.into()),
                ("KimporsDock".into(), r#""C:\Bin\kimpors-dock.exe" --autostart"#.into()),
            ],
        );
        store.binaries.insert(
            (false, APPROVED_RUN.into(), "EnabledApp".into()),
            vec![0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        );
        store.binaries.insert(
            (false, APPROVED_RUN.into(), "DisabledApp".into()),
            vec![0x03, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8],
        );
        store.folders.insert(
            false,
            vec![
                ("desktop.ini".into(), PathBuf::from(r"C:\Startup\desktop.ini")),
                ("Notes.lnk".into(), PathBuf::from(r"C:\Startup\Notes.lnk")),
                ("Disabled.lnk".into(), PathBuf::from(r"C:\Startup\Disabled.lnk")),
            ],
        );
        store.binaries.insert(
            (false, APPROVED_FOLDER.into(), "Disabled.lnk".into()),
            vec![0x03, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
        );
        let names: Vec<String> = collect_startup_items(&store)
            .into_iter()
            .map(|i| i.name)
            .collect();
        assert_eq!(names, vec!["MachineEnabled", "EnabledApp", "Notes.lnk"]);
    }

    #[test]
    fn once_per_logon_session_marker_prevents_reruns_on_crash_restart() {
        let dir = std::env::temp_dir().join(format!("kimpor-startup-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(claim_startup_for_session(&dir, 0x1234_5678));
        assert!(!claim_startup_for_session(&dir, 0x1234_5678));
        assert!(claim_startup_for_session(&dir, 0x9999_0001));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn startup_marker_is_written_only_after_execution_finishes() {
        let dir = std::env::temp_dir().join(format!("kimpor-startup-s9-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut store = FakeStore::default();
        store.strings.insert(
            (false, RUN_KEY.into()),
            vec![("App".into(), r"C:\Apps\app.exe".into())],
        );
        store.assert_marker_absent_during_launch = Some(dir.join("startup-luid.txt"));

        // First call executes items while marker is still absent, then writes marker AFTER finishing.
        let rep1 = run_startup_for_session(&dir, 0xCAFE_BABE, &mut store);
        assert!(rep1.is_some());
        assert_eq!(rep1.unwrap().launched, vec!["App"]);
        assert!(is_startup_done_for_session(&dir, 0xCAFE_BABE));

        // Second call in same logon session is skipped because startup already finished.
        let rep2 = run_startup_for_session(&dir, 0xCAFE_BABE, &mut store);
        assert!(rep2.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn command_line_splitting_handles_quoted_and_unquoted_spaces() {
        assert_eq!(
            split_command_line(r#""C:\Program Files\App\app.exe" --minimized"#),
            (
                r"C:\Program Files\App\app.exe".to_string(),
                Some("--minimized".to_string())
            )
        );
        assert_eq!(
            split_command_line(r"C:\Program Files\App\app.exe /tray"),
            (
                r"C:\Program Files\App\app.exe".to_string(),
                Some("/tray".to_string())
            )
        );
        assert_eq!(
            split_command_line(r"C:\Tools\tool.exe"),
            (r"C:\Tools\tool.exe".to_string(), None)
        );
    }

    #[test]
    fn split_command_line_handles_non_ascii_uppercase_dotted_i_without_panicking() {
        // S9 regression: `İ` (U+0130, 2 UTF-8 bytes) lowercases to `i\u{307}` (3 UTF-8 bytes),
        // shifting byte indices if `.to_lowercase().find(".exe")` is used!
        assert_eq!(
            split_command_line("C:\\\u{0130}.exe"),
            ("C:\\\u{0130}.exe".to_string(), None)
        );
        assert_eq!(
            split_command_line("C:\\Program Files\\\u{0130}\\app.EXE /tray"),
            (
                "C:\\Program Files\\\u{0130}\\app.EXE".to_string(),
                Some("/tray".to_string())
            )
        );
        assert_eq!(
            split_command_line("C:\\dir.exe.bak\\\u{0130}.exe --flag"),
            (
                "C:\\dir.exe.bak\\\u{0130}.exe".to_string(),
                Some("--flag".to_string())
            )
        );
    }
}
