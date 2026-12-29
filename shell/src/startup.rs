//! Runs Windows startup entries (`Run`, `RunOnce`, and `Startup` folders) once per sign-in,
//! honouring Task Manager / Settings `StartupApproved` disabled flags.
//!
//! All registry/filesystem reads and process execution go through traits so unit tests never
//! touch the live system.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, CoUninitialize, COINIT_APARTMENTTHREADED,
    COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::System::Registry::*;
use windows::Win32::UI::Shell::{
    FOLDERID_CommonStartup, FOLDERID_Startup, SHGetKnownFolderPath, ShellExecuteExW,
    KF_FLAG_DEFAULT, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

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
    pub name: String,
    pub command: String,
    /// For `RunOnce` entries starting with `!`, Windows deletes the value AFTER it finishes.
    pub delete_after: bool,
}

/// Evaluates Windows' `StartupApproved` `REG_BINARY` value.
///
/// Windows stores a 12-byte blob where an even first byte (`0x02`, `0x06`, ...) means enabled
/// and an odd first byte (`0x03`, `0x01`, `0x07`, ...) means disabled. A missing value defaults
/// to enabled.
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

/// Strips Windows `RunOnce` leading flags (`!` = delete after run, `*` = run in Safe Mode).
pub fn parse_run_once_command(raw: &str) -> (String, bool) {
    let mut s = raw.trim();
    let mut delete_after = false;
    loop {
        if let Some(rest) = s.strip_prefix('!') {
            delete_after = true;
            s = rest.trim_start();
        } else if let Some(rest) = s.strip_prefix('*') {
            s = rest.trim_start();
        } else {
            break;
        }
    }
    (s.to_string(), delete_after)
}

/// Abstract read/delete access to startup locations for pure unit testing.
pub trait StartupStore {
    fn reg_strings(&self, hklm: bool, subkey: &str) -> Vec<(String, String)>;
    fn reg_binary(&self, hklm: bool, subkey: &str, name: &str) -> Option<Vec<u8>>;
    fn reg_delete_value(&mut self, hklm: bool, subkey: &str, name: &str);
    fn folder_entries(&self, common: bool) -> Vec<(String, PathBuf)>;
    fn launch_command(&mut self, item: &StartupItem);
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

fn approved_in(store: &impl StartupStore, approved_key: &str, hklm_source: bool, name: &str) -> bool {
    // A per-user StartupApproved override in HKCU takes precedence over HKLM.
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

/// Collects every startup entry that should run for this sign-in (without executing them yet).
pub fn collect_startup_items(store: &impl StartupStore) -> Vec<StartupItem> {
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

    // 1. Run keys (HKLM, HKLM Wow6432, HKCU)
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
                });
            }
        }
    }

    // 2. RunOnce keys (always enabled; deleted before or after execution per `!` prefix)
    for (origin, hklm) in [
        (StartupOrigin::HklmRunOnce, true),
        (StartupOrigin::HkcuRunOnce, false),
    ] {
        for (name, raw_cmd) in store.reg_strings(hklm, RUNONCE_KEY) {
            let (command, delete_after) = parse_run_once_command(&raw_cmd);
            if !command.is_empty() {
                push_unique(StartupItem {
                    origin,
                    name,
                    command,
                    delete_after,
                });
            }
        }
    }

    // 3. Startup folders (Common + User)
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
                });
            }
        }
    }

    out
}

/// Executes collected startup entries, deleting `RunOnce` entries before or after launch.
pub fn execute_startup_items(store: &mut impl StartupStore) -> Vec<StartupItem> {
    let items = collect_startup_items(store);
    for item in &items {
        let run_once_hklm = match item.origin {
            StartupOrigin::HklmRunOnce => Some(true),
            StartupOrigin::HkcuRunOnce => Some(false),
            _ => None,
        };
        if let Some(hklm) = run_once_hklm {
            if !item.delete_after {
                store.reg_delete_value(hklm, RUNONCE_KEY, &item.name);
            }
        }
        store.launch_command(item);
        if let Some(hklm) = run_once_hklm {
            if item.delete_after {
                store.reg_delete_value(hklm, RUNONCE_KEY, &item.name);
            }
        }
    }
    items
}

/// Returns true and records `luid` if startup has not yet run for this Windows logon session.
///
/// Deliberately stored under `config_dir` (`startup-luid.txt`, keyed by logon session LUID) rather
/// than Windows' `Explorer\SessionInfo\<sid>\RunStuffHasBeenRun` / `StartupHasBeenRun` keys:
/// `kimpor-guard.exe` pre-creates those Explorer keys before starting `ShellAppRuntime.exe` so
/// `ShellAppRuntime` skips startup apps, while `kimpor-shell.exe` still runs them exactly once
/// per sign-in (honouring `StartupApproved`).
pub fn claim_startup_for_session(config_dir: &Path, luid: u64) -> bool {
    let marker = config_dir.join("startup-luid.txt");
    let tag = format!("{luid:016x}");
    if let Ok(existing) = std::fs::read_to_string(&marker) {
        if existing.trim() == tag {
            return false;
        }
    }
    let _ = std::fs::create_dir_all(config_dir);
    let _ = std::fs::write(&marker, format!("{tag}\n"));
    true
}

/// Spawns startup entries asynchronously once per sign-in. Must only be called in real shell mode.
pub fn run_once_per_signin_async(config_dir: PathBuf) {
    let Some(luid) = crate::session::current_logon_session_luid() else {
        return;
    };
    if !claim_startup_for_session(&config_dir, luid) {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("shell-startup".into())
        .stack_size(256 << 10)
        .spawn(|| {
            let mut store = Win32StartupStore;
            let _ = execute_startup_items(&mut store);
        });
}

struct Win32StartupStore;

impl StartupStore for Win32StartupStore {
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

    fn reg_delete_value(&mut self, hklm: bool, subkey: &str, name: &str) {
        let root = if hklm { HKEY_LOCAL_MACHINE } else { HKEY_CURRENT_USER };
        let sub = HSTRING::from(subkey);
        let val = HSTRING::from(name);
        unsafe {
            let mut key = HKEY::default();
            if RegOpenKeyExW(root, &sub, Some(0), KEY_SET_VALUE, &mut key) == ERROR_SUCCESS {
                let _ = RegDeleteValueW(key, &val);
                let _ = RegCloseKey(key);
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

    fn launch_command(&mut self, item: &StartupItem) {
        match item.origin {
            StartupOrigin::CommonStartupFolder | StartupOrigin::UserStartupFolder => {
                shell_execute_path(&item.command, None);
            }
            _ => {
                let (file, args) = split_command_line(&item.command);
                shell_execute_path(&file, args.as_deref());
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

/// Splits `"C:\Path With Spaces\app.exe" --flag` or `C:\app.exe /min` into `(exe, Option<args>)`.
pub fn split_command_line(cmd: &str) -> (String, Option<String>) {
    let s = cmd.trim();
    if let Some(rest) = s.strip_prefix('"') {
        if let Some(end) = rest.find('"') {
            let file = rest[..end].to_string();
            let args = rest[end + 1..].trim();
            return (file, (!args.is_empty()).then(|| args.to_string()));
        }
    }
    // Unquoted path: try splitting on first whitespace, or handle paths with spaces if `.exe` present.
    if let Some(idx) = s.to_lowercase().find(".exe") {
        let after = idx + 4;
        if after == s.len() || s.as_bytes()[after].is_ascii_whitespace() {
            let file = s[..after].trim().to_string();
            let args = s[after..].trim();
            return (file, (!args.is_empty()).then(|| args.to_string()));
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

fn shell_execute_path(file: &str, params: Option<&str>) {
    let file_h = HSTRING::from(file);
    let params_h = params.map(HSTRING::from);
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
            lpVerb: w!("open"),
            lpFile: PCWSTR(file_h.as_ptr()),
            lpParameters: params_h
                .as_ref()
                .map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr())),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        let _ = ShellExecuteExW(&mut info);
        CoUninitialize();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[derive(Default)]
    struct FakeStore {
        strings: HashMap<(bool, String), Vec<(String, String)>>,
        binaries: HashMap<(bool, String, String), Vec<u8>>,
        folders: HashMap<bool, Vec<(String, PathBuf)>>,
        events: Vec<String>,
    }

    impl StartupStore for FakeStore {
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
        fn reg_delete_value(&mut self, hklm: bool, subkey: &str, name: &str) {
            self.events.push(format!("delete:{hklm}:{subkey}:{name}"));
        }
        fn folder_entries(&self, common: bool) -> Vec<(String, PathBuf)> {
            self.folders.get(&common).cloned().unwrap_or_default()
        }
        fn launch_command(&mut self, item: &StartupItem) {
            self.events.push(format!("launch:{}:{}", item.name, item.command));
        }
    }

    #[test]
    fn startup_approved_binary_decoding() {
        assert!(is_approved(None));
        assert!(is_approved(Some(&[])));
        assert!(is_approved(Some(&[0x02, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])));
        assert!(is_approved(Some(&[0x06, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0])));
        assert!(!is_approved(Some(&[0x03, 0, 0, 0, 0x10, 0x20, 0, 0, 0, 0, 0, 0])));
        assert!(!is_approved(Some(&[0x01, 0, 0, 0])));
        assert!(!is_approved(Some(&[0x07, 0, 0, 0])));
    }

    #[test]
    fn honours_startup_approved_skips_disabled_desktop_ini_and_kimpor_dock() {
        let mut store = FakeStore::default();
        store.strings.insert(
            (false, RUN_KEY.into()),
            vec![
                ("EnabledApp".into(), r#""C:\Apps\good.exe" --tray"#.into()),
                ("DisabledApp".into(), r#""C:\Apps\off.exe""#.into()),
                ("KimporsDock".into(), r#""C:\Bin\kimpors-dock.exe" --autostart"#.into()),
            ],
        );
        store.strings.insert(
            (true, RUN_KEY.into()),
            vec![
                ("MachineEnabled".into(), r"C:\Machine\ok.exe".into()),
                ("MachineUserDisabled".into(), r"C:\Machine\muted.exe".into()),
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
        // Machine says enabled, but HKCU overrides to disabled!
        store.binaries.insert(
            (true, APPROVED_RUN.into(), "MachineUserDisabled".into()),
            vec![0x02, 0, 0, 0],
        );
        store.binaries.insert(
            (false, APPROVED_RUN.into(), "MachineUserDisabled".into()),
            vec![0x03, 0, 0, 0],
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
            vec![0x03, 0, 0, 0],
        );

        let items = collect_startup_items(&store);
        let names: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, vec!["MachineEnabled", "EnabledApp", "Notes.lnk"]);
    }

    #[test]
    fn run_once_deletion_order_respects_bang_prefix() {
        let mut store = FakeStore::default();
        store.strings.insert(
            (false, RUNONCE_KEY.into()),
            vec![
                ("Before".into(), r"C:\setup1.exe".into()),
                ("After".into(), r"!C:\setup2.exe".into()),
                ("Safe".into(), r"*!C:\setup3.exe".into()),
            ],
        );

        execute_startup_items(&mut store);
        assert_eq!(
            store.events,
            vec![
                format!("delete:false:{RUNONCE_KEY}:Before"),
                "launch:Before:C:\\setup1.exe".to_string(),
                "launch:After:C:\\setup2.exe".to_string(),
                format!("delete:false:{RUNONCE_KEY}:After"),
                "launch:Safe:C:\\setup3.exe".to_string(),
                format!("delete:false:{RUNONCE_KEY}:Safe"),
            ]
        );
    }

    #[test]
    fn once_per_logon_session_marker_prevents_reruns_on_crash_restart() {
        let dir = std::env::temp_dir().join(format!("kimpor-startup-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(claim_startup_for_session(&dir, 0x1234_5678));
        assert!(!claim_startup_for_session(&dir, 0x1234_5678));
        // New logon session LUID runs again.
        assert!(claim_startup_for_session(&dir, 0x9999_0001));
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
}
