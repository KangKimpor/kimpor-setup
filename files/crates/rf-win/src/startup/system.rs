//! The real machine behind the traits.
//!
//! READ-ONLY and safe to call: [`SystemRegistry`] (opens keys with `KEY_QUERY_VALUE` only), [`SystemFolders`] (lists the Startup
//! folders), [`SystemShortcuts`] (reads a `.lnk` on the shell thread), [`SystemProcesses`], [`SystemFiles`], [`SystemEnv`],
//! [`is_safe_mode`].
//!
//! COMPILED AND NEVER RUN (nothing in this increment starts a start-up program or deletes a value): [`ShellLauncher`] starts a
//! program, [`RegistryRunOnce`] deletes one RunOnce value, [`ThreadPacer`] waits, [`FileSessionMarker`] remembers that a sign-in
//! ran. The first two cannot be built without a [`ShellModeToken`] (see `gate.rs`).
//!
//! Every function here may block (disk, network paths in a Run value, the shell thread); none belongs on the UI thread. Two bounds
//! keep a slow machine from holding the caller for long: after the shell thread fails to answer once in time, the remaining
//! shortcuts are not asked (they count as unreadable); and a file probe on a network path runs on a thread of its own with a limit,
//! after which every other network path counts as absent.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError, TryRecvError};
use std::time::Duration;

use windows::Win32::Foundation::{CloseHandle, ERROR_ELEVATION_REQUIRED, ERROR_MORE_DATA, ERROR_NO_MORE_ITEMS, ERROR_SUCCESS, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Security::{GetTokenInformation, TOKEN_ELEVATION_TYPE, TOKEN_QUERY, TOKEN_STATISTICS, TokenElevationType, TokenElevationTypeLimited, TokenStatistics};
use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLongPathNameW};
use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_SET_VALUE, KEY_WOW64_32KEY, KEY_WOW64_64KEY, REG_BINARY, REG_DWORD,
    REG_EXPAND_SZ, REG_SZ, RegCloseKey, RegDeleteValueW, RegEnumValueW, RegOpenKeyExW, RegQueryInfoKeyW,
};
use windows::Win32::System::SystemInformation::{GetSystemDirectoryW, GetWindowsDirectoryW};
use windows::Win32::System::Threading::{
    CreateProcessW, GetCurrentProcess, GetCurrentProcessId, GetExitCodeProcess, OpenProcessToken, PROCESS_INFORMATION, STARTF_USESHOWWINDOW, STARTUPINFOW, WaitForSingleObject,
};
use windows::Win32::UI::Shell::{
    FOLDERID_CommonStartup, FOLDERID_Startup, KF_FLAG_DEFAULT, SEE_MASK_DOENVSUBST, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS,
    SHELLEXECUTEINFOW, SHGetKnownFolderPath, ShellExecuteExW,
};
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CLEANBOOT, SW_SHOWNORMAL};
use windows::core::{GUID, PCWSTR, PWSTR};

use super::collect::{FolderFile, Machine, ProcessSnapshot, RegistryRead, RunningImages, RunningSet, ShortcutData, Shortcuts, StartupFolders, collect};
use super::command::{Environment, Files, expand_with};
use super::gate::ShellModeToken;
use super::model::{Hive, Presence, RegData, RegValue, Source, SourceKind, StartupEntry, View};
use super::plan::PlanOptions;
use super::run::{LaunchError, LaunchOutcome, LaunchRequest, Launcher, Pacer, RunOnceStore, SessionMarker};
use crate::wide::{from_wide, wide};

/// The longest the shell thread is waited for when reading one shortcut.
const SHELL_LIMIT: Duration = Duration::from_secs(5);
/// The longest the shell thread is waited for to start one program.
const LAUNCH_LIMIT: Duration = Duration::from_secs(15);
/// The longest a file probe on a network path is waited for.
const NETWORK_PROBE_LIMIT: Duration = Duration::from_secs(3);
/// How often a wait for a launched command looks for a stop request.
const STOP_POLL_MS: u32 = 250;
/// A registry value longer than this is read as a value of an unknown kind (nothing that starts at sign-in is this big).
const MAX_VALUE_BYTES: u32 = 4 * 1024 * 1024;

/// Whether the session is a Safe Mode session (`SM_CLEANBOOT` is not zero).
pub fn is_safe_mode() -> bool {
    // SAFETY: a plain query.
    unsafe { GetSystemMetrics(SM_CLEANBOOT) != 0 }
}

/// The plan options for this session: the defaults, with Safe Mode read from the system.
pub fn session_options() -> PlanOptions {
    PlanOptions { safe_mode: is_safe_mode(), ..PlanOptions::default() }
}

/// Every entry Windows would start at sign-in for this user, read from the real machine. Read-only. May block.
pub fn list() -> Vec<StartupEntry> {
    collect(&Machine {
        registry: &SystemRegistry,
        folders: &SystemFolders,
        shortcuts: &SystemShortcuts::default(),
        processes: &SystemProcesses,
        files: &SystemFiles::default(),
        env: &SystemEnv,
    })
}

// ------------------------------------------------------------------------------------------------ registry (read)

fn root_of(hive: Hive) -> HKEY {
    match hive {
        Hive::CurrentUser => HKEY_CURRENT_USER,
        Hive::LocalMachine => HKEY_LOCAL_MACHINE,
    }
}

fn view_flag(view: View) -> windows::Win32::System::Registry::REG_SAM_FLAGS {
    match view {
        View::Native => KEY_WOW64_64KEY,
        View::Wow32 => KEY_WOW64_32KEY,
    }
}

fn decode_value(ty: u32, bytes: &[u8]) -> RegData {
    let text = |b: &[u8]| {
        let units: Vec<u16> = b.as_chunks::<2>().0.iter().map(|c| u16::from_le_bytes(*c)).collect();
        from_wide(&units)
    };
    if ty == REG_SZ.0 {
        RegData::Sz(text(bytes))
    } else if ty == REG_EXPAND_SZ.0 {
        RegData::ExpandSz(text(bytes))
    } else if ty == REG_BINARY.0 {
        RegData::Binary(bytes.to_vec())
    } else if ty == REG_DWORD.0 && bytes.len() == 4 {
        RegData::Dword(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    } else {
        RegData::Other(ty)
    }
}

/// The real registry, through `KEY_QUERY_VALUE` only: no write right is ever asked for.
pub struct SystemRegistry;

impl RegistryRead for SystemRegistry {
    fn values(&self, hive: Hive, view: View, key: &str) -> Option<Vec<RegValue>> {
        let sub = wide(key);
        let mut h = HKEY::default();
        // SAFETY: `sub` is NUL-terminated and outlives the call; `h` is a valid out-pointer; the key is closed below.
        unsafe {
            if RegOpenKeyExW(root_of(hive), PCWSTR(sub.as_ptr()), None, KEY_QUERY_VALUE | view_flag(view), &mut h) != ERROR_SUCCESS {
                return None;
            }
            let out = enum_values(h);
            let _ = RegCloseKey(h);
            Some(out)
        }
    }
}

/// SAFETY: `h` is an open key with the query-value right.
unsafe fn enum_values(h: HKEY) -> Vec<RegValue> {
    let (mut count, mut max_name, mut max_data) = (0u32, 0u32, 0u32);
    // SAFETY: the out-pointers are valid for the call.
    let info = unsafe { RegQueryInfoKeyW(h, None, None, None, None, None, None, Some(&mut count), Some(&mut max_name), Some(&mut max_data), None, None) };
    if info != ERROR_SUCCESS {
        return Vec::new();
    }
    let max_data = max_data.min(MAX_VALUE_BYTES);
    let mut name_buf = vec![0u16; max_name as usize + 2];
    let mut data_buf = vec![0u8; max_data as usize + 2];
    let mut out = Vec::new();
    for i in 0..count {
        let mut name_len = name_buf.len() as u32;
        let mut data_len = data_buf.len() as u32;
        let mut ty = 0u32;
        // SAFETY: the buffers are as long as the lengths say.
        let r = unsafe { RegEnumValueW(h, i, Some(PWSTR(name_buf.as_mut_ptr())), &mut name_len, None, Some(&mut ty), Some(data_buf.as_mut_ptr()), Some(&mut data_len)) };
        if r == ERROR_NO_MORE_ITEMS {
            break;
        }
        if r == ERROR_MORE_DATA {
            // grew since the size was asked for: not a start-up command, and not worth a second try
            if let Some(name) = name_buf.get(..name_len as usize) {
                out.push(RegValue { name: String::from_utf16_lossy(name), data: RegData::Other(ty) });
            }
            continue;
        }
        if r != ERROR_SUCCESS {
            continue;
        }
        let name = String::from_utf16_lossy(&name_buf[..(name_len as usize).min(name_buf.len())]);
        if name.is_empty() {
            // the key's (Default) value: not a named entry
            continue;
        }
        out.push(RegValue { name, data: decode_value(ty, &data_buf[..(data_len as usize).min(data_buf.len())]) });
    }
    out
}

// ------------------------------------------------------------------------------------------------ folders, shortcuts

fn known_folder(id: GUID) -> Option<PathBuf> {
    crate::sta::call(SHELL_LIMIT, move || unsafe {
        let p = SHGetKnownFolderPath(&id, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        windows::Win32::System::Com::CoTaskMemFree(Some(p.0 as *const _));
        s.map(PathBuf::from)
    })
    .flatten()
}

/// The two Startup folders, listed (never changed).
pub struct SystemFolders;

impl StartupFolders for SystemFolders {
    fn files(&self, source: Source) -> Option<Vec<FolderFile>> {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
        let id = match source {
            Source::StartupFolderUser => FOLDERID_Startup,
            Source::StartupFolderCommon => FOLDERID_CommonStartup,
            _ => return None,
        };
        let dir = known_folder(id)?;
        let mut out = Vec::new();
        for entry in std::fs::read_dir(&dir).ok()?.flatten() {
            let Ok(meta) = entry.metadata() else { continue };
            if meta.is_dir() {
                continue;
            }
            out.push(FolderFile {
                name: entry.file_name().to_string_lossy().into_owned(),
                path: entry.path().to_string_lossy().into_owned(),
                hidden: meta.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0,
            });
        }
        Some(out)
    }
}

/// Stops asking once one answer did not come in time. A shell thread that is busy (the dock extracting icons at sign-in) would
/// otherwise make N shortcuts wait N times the limit.
#[derive(Default)]
pub(crate) struct GiveUp(Cell<bool>);

impl GiveUp {
    /// Runs `ask` unless an earlier ask gave no answer. `ask` returns `None` for "no answer in time".
    pub(crate) fn through<T>(&self, ask: impl FnOnce() -> Option<T>) -> Option<T> {
        if self.0.get() {
            return None;
        }
        let answer = ask();
        if answer.is_none() {
            self.0.set(true);
        }
        answer
    }
}

/// Shortcuts, read on the shell thread (`sta::call`: a worker that calls the shell itself hangs it).
#[derive(Default)]
pub struct SystemShortcuts {
    gave_up: GiveUp,
}

impl Shortcuts for SystemShortcuts {
    fn read(&self, path: &str) -> Option<ShortcutData> {
        let p = PathBuf::from(path);
        let d = self.gave_up.through(|| crate::sta::call(SHELL_LIMIT, move || crate::shortcut::details(&p).ok()))??;
        Some(ShortcutData { target: d.target, args: d.args, working_dir: d.working_dir, show: d.show, run_as_admin: d.run_as_admin })
    }
}

// ------------------------------------------------------------------------------------------------ processes, disk, environment

// `ProcessIdToSessionId` is in a windows-crate feature this workspace does not switch on; it is one kernel32 function.
#[link(name = "kernel32")]
unsafe extern "system" {
    fn ProcessIdToSessionId(process_id: u32, session_id: *mut u32) -> i32;
}

fn session_of(pid: u32) -> Option<u32> {
    let mut s = 0u32;
    // SAFETY: `s` is a valid out-pointer.
    (unsafe { ProcessIdToSessionId(pid, &mut s) } != 0).then_some(s)
}

/// The image paths of the processes of THIS session that can be asked. A process the user's token may not open (an elevated one, a
/// protected one) has no readable path; its file name is kept in the snapshot's second list instead.
pub struct SystemProcesses;

impl RunningImages for SystemProcesses {
    fn images(&self) -> Vec<String> {
        self.snapshot().images
    }

    fn snapshot(&self) -> ProcessSnapshot {
        let mut out = ProcessSnapshot::default();
        // SAFETY: the snapshot handle is used and closed here; `e.dwSize` is set as the API asks.
        unsafe {
            let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return out };
            let ours = session_of(GetCurrentProcessId());
            let mut e = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
            let mut more = Process32FirstW(snap, &mut e).is_ok();
            while more {
                let pid = e.th32ProcessID;
                if pid != 0 && ours.is_some() && session_of(pid) == ours {
                    match crate::tasklist::exe_of(pid) {
                        Some(p) => out.images.push(p.to_string_lossy().into_owned()),
                        None => out.unreadable_names.push(from_wide(&e.szExeFile)),
                    }
                }
                more = Process32NextW(snap, &mut e).is_ok();
            }
            let _ = CloseHandle(snap);
        }
        out
    }
}

/// A path on another machine: a UNC path (not the `\\?\` form of a local one), or a drive letter that maps to one.
pub(crate) fn is_network_path(path: &str, drive_is_remote: impl Fn(char) -> bool) -> bool {
    let p = path.trim_start();
    if let Some(rest) = p.strip_prefix(r"\\?\") {
        // `\\?\UNC\server\share` is a network path; `\\?\C:\x` is a local one that is only spelled long
        return rest.get(..4).is_some_and(|u| u.eq_ignore_ascii_case(r"UNC\"));
    }
    if p.starts_with(r"\\") || p.starts_with("//") {
        return true;
    }
    let b = p.as_bytes();
    b.len() >= 2 && b[1] == b':' && b[0].is_ascii_alphabetic() && drive_is_remote(b[0] as char)
}

/// `GetDriveTypeW`'s answer for a network drive (`DRIVE_REMOTE`).
const DRIVE_REMOTE: u32 = 4;

fn drive_is_remote(letter: char) -> bool {
    let root = wide(format!("{letter}:\\"));
    // SAFETY: `root` is NUL-terminated. This asks the system for the drive's type; it does not touch the network.
    unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) == DRIVE_REMOTE }
}

/// The disk. A probe of a path on another machine runs on a thread of its own with a limit: an offline server must not hold the
/// list for the length of the network's own time-out, once per entry. After the first probe that runs out of time, every other
/// network path counts as absent without being asked.
#[derive(Default)]
pub struct SystemFiles {
    network_down: GiveUp,
}

impl SystemFiles {
    fn probe(&self, path: &str, want: impl Fn(&std::fs::Metadata) -> bool + Send + 'static) -> bool {
        if path.contains('\0') {
            return false;
        }
        if !is_network_path(path, drive_is_remote) {
            return std::fs::metadata(path).is_ok_and(|m| want(&m));
        }
        let p = path.to_string();
        let answer = self.network_down.through(|| {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _ = tx.send(std::fs::metadata(&p).is_ok_and(|m| want(&m)));
            });
            rx.recv_timeout(NETWORK_PROBE_LIMIT).ok()
        });
        answer.unwrap_or(false)
    }
}

impl Files for SystemFiles {
    fn is_file(&self, path: &str) -> bool {
        self.probe(path, |m| m.is_file())
    }
    fn exists(&self, path: &str) -> bool {
        self.probe(path, |_| true)
    }
    fn long_path(&self, path: &str) -> String {
        if is_network_path(path, drive_is_remote) {
            // GetLongPathName would ask the server again
            return path.to_string();
        }
        let w = wide(path);
        let mut buf = vec![0u16; 1024];
        // SAFETY: `w` is NUL-terminated; the buffer is as long as it is said to be.
        let n = unsafe { GetLongPathNameW(PCWSTR(w.as_ptr()), Some(&mut buf)) } as usize;
        if n == 0 || n > buf.len() {
            return path.to_string();
        }
        String::from_utf16_lossy(&buf[..n])
    }
}

/// This process's environment, which at sign-in is the user's.
pub struct SystemEnv;

impl Environment for SystemEnv {
    fn expand(&self, s: &str) -> String {
        expand_with(s, &|name| std::env::var_os(name).map(|v| v.to_string_lossy().into_owned()))
    }

    /// The system folder, the Windows folder, then `PATH`. The application's folder and the current folder, which come first in a
    /// real `CreateProcess` search, mean nothing for a line read at sign-in.
    fn search_dirs(&self) -> Vec<String> {
        let mut dirs = Vec::new();
        let mut buf = vec![0u16; 1024];
        // SAFETY: the buffer is as long as it is said to be.
        unsafe {
            let n = GetSystemDirectoryW(Some(&mut buf)) as usize;
            if n > 0 && n <= buf.len() {
                dirs.push(String::from_utf16_lossy(&buf[..n]));
            }
            let n = GetWindowsDirectoryW(Some(&mut buf)) as usize;
            if n > 0 && n <= buf.len() {
                dirs.push(String::from_utf16_lossy(&buf[..n]));
            }
        }
        if let Some(path) = std::env::var_os("PATH") {
            for d in std::env::split_paths(&path) {
                let d = d.to_string_lossy().trim().trim_matches('"').to_string();
                if !d.is_empty() {
                    dirs.push(self.expand(&d));
                }
            }
        }
        dirs
    }
}

// ------------------------------------------------------------------------------------------------ the parts that act (never run here)

/// The Windows folder (`C:\Windows`), or "" when the system does not say.
pub(crate) fn windows_dir() -> String {
    let mut buf = vec![0u16; 512];
    // SAFETY: the buffer is as long as it is said to be.
    let n = unsafe { GetWindowsDirectoryW(Some(&mut buf)) } as usize;
    if n == 0 || n > buf.len() { String::new() } else { String::from_utf16_lossy(&buf[..n]) }
}

/// Starts programs.
///
/// * A program that is an `.exe` (a registry command, a plain file in a Startup folder, a shortcut's target) is started with
///   `CreateProcess` on the program's exact path, with the shortcut's arguments, working folder and show command. `CreateProcess` does
///   NOT raise a UAC prompt: a program whose manifest asks for administrator rights fails with `ERROR_ELEVATION_REQUIRED` and is
///   reported as not started. `ShellExecuteEx` shows the consent dialog for such a program (`SEE_MASK_FLAG_NO_UI` only hides error
///   boxes), so it is never used for an `.exe`. (A shortcut that itself asks to run as administrator is skipped by the plan before it
///   gets here.)
/// * Anything else (a `.bat`, a document run through its association, a shortcut to a non-file target) goes through `ShellExecuteEx`
///   on the shell thread, as the file itself. That path cannot be shown to be free of a prompt: an association whose handler elevates
///   would show one. It is what Explorer does for such files.
///
/// Built only with a [`ShellModeToken`]. COMPILED, NEVER RUN.
pub struct ShellLauncher(());

impl ShellLauncher {
    pub fn new(_token: &ShellModeToken) -> ShellLauncher {
        ShellLauncher(())
    }
}

fn shell_execute(file: &str, params: &str, dir: &str, show: i32, keep_process: bool) -> Result<Option<isize>, LaunchError> {
    let (file, params, dir) = (wide(file), wide(params), wide(dir));
    let mut mask = SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI | SEE_MASK_DOENVSUBST;
    if keep_process {
        mask |= SEE_MASK_NOCLOSEPROCESS;
    }
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: mask,
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: if params.len() > 1 { PCWSTR(params.as_ptr()) } else { PCWSTR::null() },
        lpDirectory: if dir.len() > 1 { PCWSTR(dir.as_ptr()) } else { PCWSTR::null() },
        nShow: show,
        ..Default::default()
    };
    crate::shell::ensure_com();
    // SAFETY: the strings outlive the call; `info` is initialised as the API asks.
    unsafe { ShellExecuteExW(&mut info) }.map_err(|e| LaunchError::Failed(e.to_string()))?;
    Ok((keep_process && !info.hProcess.is_invalid()).then_some(info.hProcess.0 as isize))
}

/// What [`create_process`] says of a program that asks for administrator rights.
const NEEDS_ADMIN: &str = "the program asks for administrator rights; not started";

/// Whether a program that asks for administrator rights may be started as Explorer starts it, through the shell: only when Windows
/// would raise it with no question, so that a sign-in never shows a UAC prompt. That is an administrator's limited token
/// (`limited_admin`) with "Elevate without prompting" (`ConsentPromptBehaviorAdmin` = 0). Explorer starts such a program silently
/// there, and rustyfiles as the shell skipped it (Discord 2026-12-20: SteelSeries GG did not start at sign-in in shell mode). Pure.
fn elevates_silently(consent_admin: Option<u32>, limited_admin: bool) -> bool {
    limited_admin && consent_admin == Some(0)
}

/// [`elevates_silently`] for this sign-in: the token's elevation type and the UAC policy value, both read only.
fn this_session_elevates_silently() -> bool {
    let consent = windows_registry::LOCAL_MACHINE
        .open(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System")
        .and_then(|k| k.get_u32("ConsentPromptBehaviorAdmin"))
        .ok();
    let mut limited = false;
    let mut token = HANDLE::default();
    // SAFETY: the out-pointers are valid; the token is closed below.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_ok() {
            let mut kind = TOKEN_ELEVATION_TYPE::default();
            let mut returned = 0u32;
            let got = GetTokenInformation(token, TokenElevationType, Some(&mut kind as *mut _ as *mut _), std::mem::size_of::<TOKEN_ELEVATION_TYPE>() as u32, &mut returned);
            limited = got.is_ok() && kind == TokenElevationTypeLimited;
            let _ = CloseHandle(token);
        }
    }
    elevates_silently(consent, limited)
}

/// `CreateProcess` on `program` (an absolute path), the command line `"program" args`. The process handle comes back when `keep_process`.
fn create_process(program: &str, args: &str, dir: &str, show: i32, keep_process: bool) -> Result<Option<isize>, LaunchError> {
    let app = wide(program);
    // CreateProcessW may write into the command line buffer, so it is a buffer of our own
    let mut cmd = wide(if args.is_empty() { format!("\"{program}\"") } else { format!("\"{program}\" {args}") });
    let dir_w = wide(dir);
    let si = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        dwFlags: STARTF_USESHOWWINDOW,
        wShowWindow: u16::try_from(show).unwrap_or(1),
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();
    // SAFETY: every string outlives the call and is NUL-terminated; `cmd` is writable; `si` and `pi` are valid.
    let created = unsafe {
        CreateProcessW(
            PCWSTR(app.as_ptr()),
            Some(PWSTR(cmd.as_mut_ptr())),
            None,
            None,
            false,
            Default::default(),
            None,
            if dir.is_empty() { PCWSTR::null() } else { PCWSTR(dir_w.as_ptr()) },
            &si,
            &mut pi,
        )
    };
    if let Err(e) = created {
        return Err(LaunchError::Failed(if e.code() == windows::core::HRESULT::from_win32(ERROR_ELEVATION_REQUIRED.0) {
            NEEDS_ADMIN.to_string()
        } else {
            e.to_string()
        }));
    }
    // SAFETY: handles CreateProcess just gave us.
    unsafe {
        let _ = CloseHandle(pi.hThread);
        if keep_process {
            Ok(Some(pi.hProcess.0 as isize))
        } else {
            let _ = CloseHandle(pi.hProcess);
            Ok(None)
        }
    }
}

fn is_exe(program: &str) -> bool {
    program.rsplit(['\\', '/']).next().is_some_and(|n| n.to_lowercase().ends_with(".exe"))
}

/// What one slice of waiting for a process found.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum Slice {
    Ended(u32),
    NotYet,
    Broken,
}

/// Waits for a process to end, in slices, looking for a stop request before each. `wait_slice(ms)` waits that long at most. The time
/// that passed is counted from the slices, not read from a clock, so that the loop is the same on a fake.
pub(crate) fn wait_in_slices(total_ms: u32, stop: &dyn Fn() -> bool, mut wait_slice: impl FnMut(u32) -> Slice) -> Result<LaunchOutcome, LaunchError> {
    let mut waited = 0u32;
    loop {
        if stop() {
            return Err(LaunchError::Interrupted);
        }
        if waited >= total_ms {
            return Err(LaunchError::TimedOut);
        }
        let slice = STOP_POLL_MS.min(total_ms - waited);
        match wait_slice(slice) {
            Slice::Ended(code) => return Ok(LaunchOutcome::Exited(code)),
            Slice::NotYet => waited += slice,
            Slice::Broken => return Err(LaunchError::Failed("waiting for the process failed".into())),
        }
    }
}

fn wait_for_handle(h: HANDLE, total_ms: u32, stop: &dyn Fn() -> bool) -> Result<LaunchOutcome, LaunchError> {
    // SAFETY: `h` is a process handle the caller owns for the length of the wait.
    wait_in_slices(total_ms, stop, |ms| unsafe {
        let r = WaitForSingleObject(h, ms);
        if r == WAIT_OBJECT_0 {
            let mut code = 0u32;
            match GetExitCodeProcess(h, &mut code) {
                Ok(()) => Slice::Ended(code),
                // it ended, but its code is unknown: the command ran, which is what the caller needs to know
                Err(_) => Slice::Ended(0),
            }
        } else if r == WAIT_TIMEOUT {
            Slice::NotYet
        } else {
            Slice::Broken
        }
    })
}

impl Launcher for ShellLauncher {
    fn already_running(&mut self, entry: &StartupEntry) -> bool {
        // a fresh look: the list was read some time ago
        let now = RunningSet::new(&SystemProcesses.snapshot());
        matches!(now.state_of(&entry.program, &entry.args, entry.presence == Presence::Found), super::model::Running::Yes | super::model::Running::Maybe)
    }

    fn launch(&mut self, req: &LaunchRequest) -> Result<LaunchOutcome, LaunchError> {
        let e = req.entry;
        let wait = req.wait_exit_ms;
        let show = e.show.unwrap_or(SW_SHOWNORMAL.0);
        let handle = if !e.program.is_empty() && is_exe(&e.program) {
            match create_process(&e.program, &e.args, &e.working_dir, show, wait.is_some()) {
                // a program that asks for administrator rights: through the shell as Explorer does, only where Windows raises it with
                // no question (`elevates_silently`); otherwise it stays not started, and no sign-in shows a UAC prompt
                Err(LaunchError::Failed(m)) if m == NEEDS_ADMIN && this_session_elevates_silently() => {
                    let (file, params, dir) = (e.program.clone(), e.args.clone(), e.working_dir.clone());
                    crate::sta::call(LAUNCH_LIMIT, move || shell_execute(&file, &params, &dir, show, wait.is_some()))
                        .ok_or_else(|| LaunchError::Failed("the shell thread did not answer in time; the program may still start".into()))??
                }
                other => other?,
            }
        } else {
            let (file, params, dir) = match &e.file_path {
                Some(p) => (p.clone(), String::new(), String::new()),
                None if e.program.is_empty() => return Err(LaunchError::Failed("the command names no program".into())),
                None => (e.program.clone(), e.args.clone(), e.working_dir.clone()),
            };
            // When the shell thread does not answer in time, the job stays queued there and may still start the program later: the
            // answer is "unknown", and it is said so.
            crate::sta::call(LAUNCH_LIMIT, move || shell_execute(&file, &params, &dir, show, wait.is_some()))
                .ok_or_else(|| LaunchError::Failed("the shell thread did not answer in time; the program may still start".into()))??
        };
        let (Some(h), Some(ms)) = (handle, wait) else {
            if let Some(h) = handle {
                // SAFETY: a process handle this call opened.
                unsafe {
                    let _ = CloseHandle(HANDLE(h as *mut _));
                }
            }
            return Ok(LaunchOutcome::Started);
        };
        let h = HANDLE(h as *mut _);
        let r = wait_for_handle(h, ms, req.stop);
        // SAFETY: the process handle this call opened.
        unsafe {
            let _ = CloseHandle(h);
        }
        r
    }
}

/// Deletes one RunOnce value. The only registry write of this module, refused for anything that is not a RunOnce source.
///
/// Built only with a [`ShellModeToken`]. COMPILED, NEVER RUN.
pub struct RegistryRunOnce(());

impl RegistryRunOnce {
    pub fn new(_token: &ShellModeToken) -> RegistryRunOnce {
        RegistryRunOnce(())
    }
}

impl RunOnceStore for RegistryRunOnce {
    fn delete(&mut self, source: Source, name: &str) -> Result<(), String> {
        if source.kind() != SourceKind::RunOnce {
            return Err("not a RunOnce source".into());
        }
        if name.is_empty() || name.contains('\0') {
            return Err("no valid value name".into());
        }
        let Some((hive, view, key)) = source.registry_key() else { return Err("no registry key".into()) };
        let (sub, value) = (wide(key), wide(name));
        let mut h = HKEY::default();
        // SAFETY: the strings are NUL-terminated and outlive the calls; the key is closed below.
        unsafe {
            let opened = RegOpenKeyExW(root_of(hive), PCWSTR(sub.as_ptr()), None, KEY_SET_VALUE | view_flag(view), &mut h);
            if opened != ERROR_SUCCESS {
                return Err(format!("opening the RunOnce key failed ({})", opened.0));
            }
            let deleted = RegDeleteValueW(h, PCWSTR(value.as_ptr()));
            let _ = RegCloseKey(h);
            if deleted == ERROR_SUCCESS { Ok(()) } else { Err(format!("deleting the value failed ({})", deleted.0)) }
        }
    }

    fn delete_if_matches(&mut self, source: Source, name: &str, expected_command: &str) -> Result<bool, String> {
        if source.kind() != SourceKind::RunOnce {
            return Err("not a RunOnce source".into());
        }
        if name.is_empty() || name.contains('\0') {
            return Err("no valid value name".into());
        }
        let Some((hive, view, key)) = source.registry_key() else { return Err("no registry key".into()) };
        let (sub, value) = (wide(key), wide(name));
        let mut h = HKEY::default();
        unsafe {
            let opened = RegOpenKeyExW(
                root_of(hive),
                PCWSTR(sub.as_ptr()),
                None,
                KEY_QUERY_VALUE | KEY_SET_VALUE | view_flag(view),
                &mut h,
            );
            if opened != ERROR_SUCCESS {
                return Err(format!("opening the RunOnce key failed ({})", opened.0));
            }
            let mut ty = windows::Win32::System::Registry::REG_VALUE_TYPE::default();
            let mut size = 0u32;
            let rc = windows::Win32::System::Registry::RegQueryValueExW(h, PCWSTR(value.as_ptr()), None, Some(&mut ty), None, Some(&mut size));
            if rc != ERROR_SUCCESS || size == 0 || size > MAX_VALUE_BYTES {
                let _ = RegCloseKey(h);
                return Ok(false);
            }
            let mut buf = vec![0u8; size as usize];
            let rc2 = windows::Win32::System::Registry::RegQueryValueExW(
                h,
                PCWSTR(value.as_ptr()),
                None,
                Some(&mut ty),
                Some(buf.as_mut_ptr()),
                Some(&mut size),
            );
            if rc2 != ERROR_SUCCESS {
                let _ = RegCloseKey(h);
                return Ok(false);
            }
            let current = match decode_value(ty.0, &buf[..size as usize]) {
                RegData::Sz(s) | RegData::ExpandSz(s) => s,
                _ => {
                    let _ = RegCloseKey(h);
                    return Ok(false);
                }
            };
            if current != expected_command {
                let _ = RegCloseKey(h);
                return Ok(false);
            }
            let deleted = RegDeleteValueW(h, PCWSTR(value.as_ptr()));
            let _ = RegCloseKey(h);
            if deleted == ERROR_SUCCESS { Ok(true) } else { Err(format!("deleting the value failed ({})", deleted.0)) }
        }
    }
}

/// An identifier of this sign-in: the logon session's LUID plus its sign-in time (LUIDs can repeat after a reboot). Read-only.
pub fn logon_session_key() -> Option<String> {
    logon_session_keys().into_iter().min()
}

/// The kernel's exact boot time (FILETIME, 100 ns intervals since 1601) via `SystemTimeOfDayInformation`.
fn boot_time_filetime() -> Option<i64> {
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtQuerySystemInformation(class: u32, info: *mut std::ffi::c_void, len: u32, returned: *mut u32) -> i32;
    }
    const SYSTEM_TIME_OF_DAY_INFORMATION: u32 = 3;
    let mut buf = [0u64; 6];
    let mut returned = 0u32;
    let status = unsafe { NtQuerySystemInformation(SYSTEM_TIME_OF_DAY_INFORMATION, buf.as_mut_ptr().cast(), std::mem::size_of_val(&buf) as u32, &mut returned) };
    (status >= 0 && returned >= 8).then_some(buf[0] as i64)
}

/// The LUIDs (paired with logon time, or boot time as fallback) of this sign-in's logon sessions: the process token's, and its
/// linked token's when there is one. With UAC on, one sign-in of an administrator is two logon sessions. A key without any time
/// is never used (LUIDs repeat after a reboot).
pub fn logon_session_keys() -> Vec<String> {
    use windows::Win32::Security::Authentication::Identity::{LsaFreeReturnBuffer, LsaGetLogonSessionData};
    use windows::Win32::Security::{TOKEN_LINKED_TOKEN, TokenLinkedToken};
    fn luid_of(token: HANDLE) -> Option<String> {
        let mut stats = TOKEN_STATISTICS::default();
        let mut returned = 0u32;
        // SAFETY: the out-pointer is valid for the size given.
        unsafe { GetTokenInformation(token, TokenStatistics, Some(&mut stats as *mut _ as *mut _), std::mem::size_of::<TOKEN_STATISTICS>() as u32, &mut returned) }.ok()?;
        let luid = stats.AuthenticationId;
        let mut data = std::ptr::null_mut();
        let time = unsafe {
            if LsaGetLogonSessionData(&luid, &mut data).is_ok() && !data.is_null() {
                let t = (*data).LogonTime;
                let _ = LsaFreeReturnBuffer(data.cast());
                Some(t)
            } else {
                None
            }
        }
        .or_else(boot_time_filetime)?;
        Some(format!("{:x}-{:x}@{time}", luid.HighPart, luid.LowPart))
    }
    let mut token = HANDLE::default();
    let mut keys = Vec::new();
    // SAFETY: the out-pointers are valid; both tokens are closed below.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return keys;
        }
        keys.extend(luid_of(token));
        let mut linked = TOKEN_LINKED_TOKEN::default();
        let mut returned = 0u32;
        if GetTokenInformation(token, TokenLinkedToken, Some(&mut linked as *mut _ as *mut _), std::mem::size_of::<TOKEN_LINKED_TOKEN>() as u32, &mut returned).is_ok()
            && !linked.LinkedToken.is_invalid()
        {
            keys.extend(luid_of(linked.LinkedToken));
            let _ = CloseHandle(linked.LinkedToken);
        }
        let _ = CloseHandle(token);
    }
    keys.dedup();
    keys
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

fn hex_decode(s: &str) -> Option<String> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len() / 2);
    for pair in b.chunks_exact(2) {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    String::from_utf8(out).ok()
}

fn source_code(s: Source) -> u8 {
    Source::ALL.iter().position(|&x| x == s).unwrap_or(0) as u8
}

fn source_from_code(c: u8) -> Option<Source> {
    Source::ALL.get(c as usize).copied()
}

/// Remembers, in a small file, which sign-in ran the start-up list and each entry's state (`AboutToStart`, `Started`,
/// `EndedPendingDelete`). If the file cannot be written, it logs once and keeps state in memory so start-up is never halted.
pub struct FileSessionMarker {
    path: PathBuf,
    key: String,
    /// The other keys of this same sign-in (the linked token's): a file that holds one of them was written by this sign-in too.
    also: Vec<String>,
    /// Per-entry progress during an in-progress run of this sign-in session.
    states: std::collections::HashMap<String, rf_startup::run::EntryState>,
    /// True once the entire start-up run finished without stopping early.
    done: bool,
    /// Ensures a write failure is logged only once.
    write_warned: bool,
}

impl FileSessionMarker {
    pub const FILE_NAME: &'static str = "shell-startup-session.txt";

    pub fn new(dir: &Path, key: &str) -> FileSessionMarker {
        let mut m = FileSessionMarker {
            path: dir.join(Self::FILE_NAME),
            key: key.trim().to_string(),
            also: Vec::new(),
            states: std::collections::HashMap::new(),
            done: false,
            write_warned: false,
        };
        m.load();
        m
    }

    /// The marker with every key of one sign-in: it writes the first (the smallest, the same from either side of the UAC pair) and
    /// takes a file holding any of them as written by this sign-in.
    pub fn with_keys(dir: &Path, keys: &[String]) -> FileSessionMarker {
        let mut keys: Vec<String> = keys.iter().map(|k| k.trim().to_string()).filter(|k| !k.is_empty()).collect();
        keys.sort();
        keys.dedup();
        let key = keys.first().cloned().unwrap_or_default();
        let mut m = FileSessionMarker {
            path: dir.join(Self::FILE_NAME),
            key,
            also: keys,
            states: std::collections::HashMap::new(),
            done: false,
            write_warned: false,
        };
        m.load();
        m
    }

    fn key_matches(&self, first_line: &str) -> bool {
        !self.key.is_empty() && (first_line == self.key || self.also.iter().any(|k| k == first_line))
    }

    fn load(&mut self) {
        self.states.clear();
        self.done = false;
        let Ok(text) = std::fs::read_to_string(&self.path) else { return };
        let mut lines = text.lines();
        let Some(first) = lines.next().map(str::trim) else { return };
        if !self.key_matches(first) {
            return;
        }
        let rest: Vec<&str> = lines.map(str::trim).filter(|l| !l.is_empty()).collect();
        if rest.is_empty() {
            // Legacy single-line marker written by an older version means the whole sign-in already ran.
            self.done = true;
            return;
        }
        for line in rest {
            if line == "DONE" {
                self.done = true;
            } else if let Some(entry) = line.strip_prefix("STARTED ") {
                self.states.insert(entry.to_string(), rf_startup::run::EntryState::Started);
            } else if let Some(entry) = line.strip_prefix("ENTRY ") {
                // Legacy format written before two-state tracking.
                self.states.insert(entry.to_string(), rf_startup::run::EntryState::Started);
            } else if let Some(payload) = line.strip_prefix("ABOUT ") {
                let mut parts = payload.split_whitespace();
                let Some(k) = parts.next() else { continue };
                let Some(second) = parts.next() else { continue };
                // New format: ABOUT <key> <del:0|1> <found:0|1> <src> <name> <cmd> <prog> <args>
                // Old format: ABOUT <key> <src> <name> <cmd> <prog> <args> (treated as deleted_before_launch: false, found: true)
                let (deleted_before_launch, found, src_tok) = if let Some(flag_found) = parts.clone().next().filter(|s| (*s == "0" || *s == "1") && (second == "0" || second == "1")) {
                    let _ = parts.next();
                    (second == "1", flag_found == "1", parts.next())
                } else {
                    (false, true, Some(second))
                };
                let src = src_tok.and_then(|s| s.parse::<u8>().ok()).and_then(source_from_code);
                let name = parts.next().filter(|s| *s != "-").and_then(hex_decode);
                let cmd = parts.next().filter(|s| *s != "-").and_then(hex_decode);
                let prog = parts.next().filter(|s| *s != "-").and_then(hex_decode);
                let args = parts.next().filter(|s| *s != "-").and_then(hex_decode);
                self.states.insert(
                    k.to_string(),
                    rf_startup::run::EntryState::AboutToStart {
                        deleted_before_launch,
                        command: cmd,
                        source: src,
                        name,
                        program: prog,
                        args,
                        found,
                    },
                );
            } else if let Some(payload) = line.strip_prefix("ENDED ") {
                if let Some((k, cmd_hex)) = payload.split_once(' ')
                    && let Some(command) = hex_decode(cmd_hex)
                {
                    self.states.insert(k.to_string(), rf_startup::run::EntryState::EndedPendingDelete { command });
                }
            }
        }
    }

    fn save(&mut self) {
        if self.key.is_empty() {
            return;
        }
        let mut buf = format!("{}\n{}\n", self.key, if self.done { "DONE" } else { "PARTIAL" });
        let mut keys: Vec<&String> = self.states.keys().collect();
        keys.sort();
        for k in keys {
            match &self.states[k] {
                rf_startup::run::EntryState::Started => {
                    buf.push_str("STARTED ");
                    buf.push_str(k);
                    buf.push('\n');
                }
                rf_startup::run::EntryState::AboutToStart { deleted_before_launch, command, source, name, program, args, found } => {
                    let del = if *deleted_before_launch { '1' } else { '0' };
                    let f = if *found { '1' } else { '0' };
                    let src = source.map(|s| source_code(s).to_string()).unwrap_or_else(|| "-".into());
                    let n = name.as_deref().map(|s| hex_encode(s.as_bytes())).unwrap_or_else(|| "-".into());
                    let c = command.as_deref().map(|s| hex_encode(s.as_bytes())).unwrap_or_else(|| "-".into());
                    let p = program.as_deref().map(|s| hex_encode(s.as_bytes())).unwrap_or_else(|| "-".into());
                    let a = args.as_deref().map(|s| hex_encode(s.as_bytes())).unwrap_or_else(|| "-".into());
                    buf.push_str(&format!("ABOUT {k} {del} {f} {src} {n} {c} {p} {a}\n"));
                }
                rf_startup::run::EntryState::EndedPendingDelete { command } => {
                    buf.push_str(&format!("ENDED {k} {}\n", hex_encode(command.as_bytes())));
                }
            }
        }
        let write_result = (|| -> std::io::Result<()> {
            if let Some(dir) = self.path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let tmp = self.path.with_extension("tmp");
            std::fs::write(&tmp, buf.as_bytes())?;
            if let Err(e) = std::fs::rename(&tmp, &self.path) {
                let _ = std::fs::remove_file(&tmp);
                return Err(e);
            }
            Ok(())
        })();
        if let Err(e) = write_result && !self.write_warned {
            self.write_warned = true;
            log::warn!("shell: start-up session file {} could not be written ({e}); continuing in memory", self.path.display());
        }
    }

    /// For this sign-in; `None` when the logon session cannot be read (the caller then decides what to do without a memory).
    pub fn for_this_sign_in(dir: &Path) -> Option<FileSessionMarker> {
        let keys = logon_session_keys();
        (!keys.is_empty()).then(|| FileSessionMarker::with_keys(dir, &keys))
    }

    /// True when the session file for this sign-in holds an in-progress (not finished) run.
    pub fn has_partial_session(&self) -> bool {
        !self.key.is_empty() && !self.states.is_empty() && (!self.done || self.states.values().any(|s| matches!(s, rf_startup::run::EntryState::EndedPendingDelete { .. })))
    }
}

impl SessionMarker for FileSessionMarker {
    fn already_ran(&self) -> bool {
        if self.key.is_empty() {
            return false;
        }
        if self.states.values().any(|s| matches!(s, rf_startup::run::EntryState::EndedPendingDelete { .. })) {
            return false;
        }
        if self.write_warned && self.done {
            return true;
        }
        let Ok(text) = std::fs::read_to_string(&self.path) else {
            return self.write_warned && self.done;
        };
        let mut lines = text.lines();
        let Some(first) = lines.next().map(str::trim) else {
            return false;
        };
        if !self.key_matches(first) {
            return false;
        }
        let rest: Vec<&str> = lines.map(str::trim).filter(|l| !l.is_empty()).collect();
        if rest.iter().any(|l| l.starts_with("ENDED ")) {
            return false;
        }
        rest.is_empty() || rest.iter().any(|l| *l == "DONE")
    }

    fn mark_ran(&mut self) {
        self.done = true;
        self.save();
    }

    fn entry_state(&self, key: &str) -> Option<rf_startup::run::EntryState> {
        self.states.get(key).cloned()
    }

    fn set_entry_state(&mut self, key: &str, state: rf_startup::run::EntryState) {
        self.states.insert(key.to_string(), state);
        self.save();
    }

    fn pending_deleted_runonce(&self) -> Vec<(String, rf_startup::run::EntryState)> {
        self.states
            .iter()
            .filter(|(_, s)| {
                matches!(
                    s,
                    rf_startup::run::EntryState::AboutToStart { deleted_before_launch: true, command: Some(_), source: Some(_), name: Some(_), .. }
                )
            })
            .map(|(k, s)| (k.clone(), s.clone()))
            .collect()
    }

    fn has_pending_delete(&self) -> bool {
        self.states.values().any(|s| matches!(s, rf_startup::run::EntryState::EndedPendingDelete { .. }))
    }
}

/// Subkey names under `RunOnceEx` that are metadata rather than runnable sections.
pub fn runonceex_has_work(subkeys: &[String]) -> bool {
    subkeys.iter().any(|k| {
        let t = k.trim();
        !t.is_empty() && !t.eq_ignore_ascii_case("Flags") && !t.eq_ignore_ascii_case("Title")
    })
}

/// Windows' own processor for `HKLM\...\RunOnceEx` entries (requires elevation, same as `HKLM RunOnce`).
pub fn runonceex_command(windows_dir: &str) -> (String, String) {
    let exe = format!("{}\\System32\\rundll32.exe", windows_dir.trim_end_matches(['\\', '/']));
    (exe, "iernonce.dll,RunOnceExProcess".to_string())
}

/// Read-only check for pending `RunOnceEx` subkeys in HKLM (native and 32-bit views).
pub fn pending_runonceex() -> Vec<String> {
    let sub = wide(r"SOFTWARE\Microsoft\Windows\CurrentVersion\RunOnceEx");
    let mut out = Vec::new();
    for view in [View::Native, View::Wow32] {
        let mut key = HKEY::default();
        let opened = unsafe {
            RegOpenKeyExW(
                root_of(Hive::LocalMachine),
                PCWSTR(sub.as_ptr()),
                None,
                windows::Win32::System::Registry::KEY_READ | view_flag(view),
                &mut key,
            )
        };
        if opened != ERROR_SUCCESS {
            continue;
        }
        let mut idx = 0u32;
        loop {
            let mut buf = [0u16; 256];
            let mut len = buf.len() as u32;
            let rc = unsafe {
                windows::Win32::System::Registry::RegEnumKeyExW(key, idx, Some(PWSTR(buf.as_mut_ptr())), &mut len, None, None, None, None)
            };
            if rc != ERROR_SUCCESS {
                break;
            }
            out.push(String::from_utf16_lossy(&buf[..len as usize]));
            idx += 1;
        }
        unsafe {
            let _ = RegCloseKey(key);
        }
    }
    out
}

/// Waits with the thread: a plain sleep, or, when a stop channel is given, a wait that ends as soon as the host says stop.
/// `ready` carries the host's "the shell is ready" (one message); with none, the shell counts as ready at once.
///
/// COMPILED, NEVER RUN.
#[derive(Default)]
pub struct ThreadPacer {
    ready: Option<Receiver<()>>,
    ready_seen: bool,
    stop: Option<Receiver<()>>,
    stopped: bool,
}

impl ThreadPacer {
    pub fn new(ready: Option<Receiver<()>>, stop: Option<Receiver<()>>) -> ThreadPacer {
        ThreadPacer { ready, ready_seen: false, stop, stopped: false }
    }
}

impl Pacer for ThreadPacer {
    fn wait(&mut self, ms: u32) {
        let d = Duration::from_millis(u64::from(ms));
        match &self.stop {
            None => std::thread::sleep(d),
            Some(rx) => {
                if !matches!(rx.recv_timeout(d), Err(RecvTimeoutError::Timeout)) {
                    self.stopped = true;
                }
            }
        }
    }

    fn wait_shell_ready(&mut self, limit_ms: u32) -> bool {
        if self.ready_seen {
            return true;
        }
        let Some(rx) = &self.ready else { return true };
        self.ready_seen = rx.recv_timeout(Duration::from_millis(u64::from(limit_ms))).is_ok();
        self.ready_seen
    }

    fn stop_requested(&mut self) -> bool {
        if !self.stopped
            && let Some(rx) = &self.stop
        {
            self.stopped = !matches!(rx.try_recv(), Err(TryRecvError::Empty));
        }
        self.stopped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A program that asks for administrator rights is started through the shell only where Windows raises it with no question: an
    /// administrator's limited token and "Elevate without prompting". Never where a UAC prompt would come at sign-in.
    #[test]
    fn a_program_that_asks_for_admin_rights_starts_only_where_no_prompt_would_come() {
        assert!(elevates_silently(Some(0), true));
        for prompting in [1, 2, 3, 4, 5] {
            assert!(!elevates_silently(Some(prompting), true), "{prompting}: Windows would ask");
        }
        assert!(!elevates_silently(None, true), "no policy value: the default, which asks");
        assert!(!elevates_silently(Some(0), false), "a standard user or an elevated token: not this case");
    }

    /// Read-only: lists the machine's own sources. Whatever is there, the list must be consistent.
    #[test]
    fn the_real_list_is_consistent() {
        let list = list();
        for (i, e) in list.iter().enumerate() {
            assert!(e.ordinal >= 1, "entry {i}");
            assert!(!e.name.is_empty());
            // an entry's approval is "not applicable" exactly for the sources without an approval key
            assert_eq!(e.approval == super::super::model::Approval::NotApplicable, e.source.approval_key().is_none(), "{}", e.source.label());
        }
        // ordinals count up from 1 within a source
        for s in Source::ALL {
            let o: Vec<usize> = list.iter().filter(|e| e.source == s).map(|e| e.ordinal).collect();
            assert_eq!(o, (1..=o.len()).collect::<Vec<_>>(), "{}", s.label());
        }
        // sources come in order
        assert!(list.windows(2).all(|p| p[0].source <= p[1].source));
    }

    #[test]
    fn a_key_that_is_not_there_is_none_and_a_key_that_is_there_lists_values() {
        let r = SystemRegistry;
        assert!(r.values(Hive::CurrentUser, View::Native, r"Software\rustyfiles-no-such-key-9f3a").is_none());
        // every Windows has this key; its values (if any) have names
        let v = r.values(Hive::LocalMachine, View::Native, r"SOFTWARE\Microsoft\Windows NT\CurrentVersion").unwrap();
        assert!(v.iter().any(|x| x.name == "ProductName" && matches!(x.data, RegData::Sz(_))));
    }

    #[test]
    fn the_real_environment_expands_and_has_search_folders() {
        let e = SystemEnv;
        let windir = std::env::var("SystemRoot").unwrap();
        assert_eq!(e.expand("%SystemRoot%\\x"), format!("{windir}\\x"));
        assert_eq!(e.expand("%rustyfiles_no_such_var_7%"), "%rustyfiles_no_such_var_7%");
        let dirs = e.search_dirs();
        assert!(dirs.iter().any(|d| d.to_lowercase().ends_with("system32")));
    }

    #[test]
    fn the_real_disk_tells_a_file_from_a_folder() {
        let f = SystemFiles::default();
        let windir = std::env::var("SystemRoot").unwrap();
        assert!(!f.is_file(&windir) && f.exists(&windir));
        assert!(f.is_file(&format!("{windir}\\System32\\cmd.exe")));
        assert!(!f.exists(&format!("{windir}\\no-such-file-9f3a.exe")));
        assert!(!f.is_file("C:\\a\0b"));
        // the long form of a long name is itself
        let cmd = format!("{windir}\\System32\\cmd.exe");
        assert_eq!(f.long_path(&cmd).to_lowercase(), cmd.to_lowercase());
    }

    #[test]
    fn this_process_is_among_the_running_images_of_its_session() {
        let me = std::env::current_exe().unwrap().to_string_lossy().into_owned();
        let images = SystemProcesses.images();
        assert!(images.iter().any(|p| super::super::command::path_key(p) == super::super::command::path_key(&me)), "{} images", images.len());
    }

    #[test]
    fn the_pacer_waits_for_its_events_and_for_nothing_else() {
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<()>();
        let (stop_tx, stop_rx) = std::sync::mpsc::channel::<()>();
        let mut p = ThreadPacer::new(Some(ready_rx), Some(stop_rx));
        assert!(!p.wait_shell_ready(20), "nothing was sent: the limit runs out");
        ready_tx.send(()).unwrap();
        assert!(p.wait_shell_ready(1_000));
        assert!(p.wait_shell_ready(0), "once seen, always ready");
        assert!(!p.stop_requested());
        p.wait(10);
        assert!(!p.stop_requested());
        stop_tx.send(()).unwrap();
        let t = std::time::Instant::now();
        p.wait(5_000);
        assert!(t.elapsed() < Duration::from_secs(2), "a stop ends a wait at once");
        assert!(p.stop_requested());
        // without channels: ready at once, never stopped
        let mut q = ThreadPacer::default();
        assert!(q.wait_shell_ready(0));
        q.wait(1);
        assert!(!q.stop_requested());
    }

    #[test]
    fn the_run_once_store_refuses_everything_that_is_not_a_runonce_source_without_touching_the_registry() {
        let mut s = RegistryRunOnce::new(&ShellModeToken::for_tests());
        for src in [Source::RunUser, Source::RunMachine, Source::PolicyRunUser, Source::StartupFolderUser] {
            assert!(s.delete(src, "x").is_err(), "{}", src.label());
        }
        // an empty or NUL-holding name is refused before any key is opened
        assert!(s.delete(Source::RunOnceUser, "").is_err());
        assert!(s.delete(Source::RunOnceUser, "a\0b").is_err());
    }

    #[test]
    fn after_one_missing_answer_the_rest_are_not_asked() {
        let gate = GiveUp::default();
        let asked = Cell::new(0);
        assert_eq!(gate.through(|| { asked.set(asked.get() + 1); Some(1) }), Some(1));
        assert_eq!(gate.through(|| { asked.set(asked.get() + 1); None::<i32> }), None, "this one gets no answer");
        assert_eq!(gate.through(|| { asked.set(asked.get() + 1); Some(3) }), None, "and the next is not even asked");
        assert_eq!(asked.get(), 2);
    }

    #[test]
    fn network_paths_are_told_from_local_ones() {
        let none = |_: char| false;
        let z = |c: char| c == 'Z';
        assert!(is_network_path(r"\\server\share\x.exe", none));
        assert!(is_network_path("//server/share/x.exe", none));
        assert!(is_network_path(r"\\?\UNC\server\share\x.exe", none));
        assert!(!is_network_path(r"\\?\C:\x.exe", none), "long spelling of a local path");
        assert!(!is_network_path(r"C:\x.exe", none));
        assert!(is_network_path(r"Z:\x.exe", z));
        assert!(!is_network_path(r"Y:\x.exe", z));
        assert!(!is_network_path("x.exe", z) && !is_network_path("", z) && !is_network_path("Z", z));
    }

    #[test]
    fn a_wait_ends_with_the_process_the_stop_request_or_the_time() {
        let never = || false;
        // the process ends in the third slice
        let mut n = 0;
        let r = wait_in_slices(10_000, &never, |ms| { n += 1; assert!(ms <= STOP_POLL_MS); if n == 3 { Slice::Ended(7) } else { Slice::NotYet } });
        assert_eq!(r, Ok(LaunchOutcome::Exited(7)));
        // it never ends: the slices add up to the limit, the last one cut short
        let mut slices = Vec::new();
        let r = wait_in_slices(600, &never, |ms| { slices.push(ms); Slice::NotYet });
        assert_eq!(r, Err(LaunchError::TimedOut));
        assert_eq!(slices, vec![250, 250, 100]);
        // a stop request is looked for before every slice
        let asked = Cell::new(0);
        let stop = || { asked.set(asked.get() + 1); asked.get() > 2 };
        let mut slices = 0;
        let r = wait_in_slices(60_000, &stop, |_| { slices += 1; Slice::NotYet });
        assert_eq!(r, Err(LaunchError::Interrupted));
        assert_eq!(slices, 2, "two slices were waited, the third question was a stop");
        // a stop that is already there waits not at all
        let r = wait_in_slices(60_000, &|| true, |_| panic!("no wait"));
        assert_eq!(r, Err(LaunchError::Interrupted));
        // a broken wait is a failure, and a zero limit is a time-out at once
        assert!(matches!(wait_in_slices(1_000, &never, |_| Slice::Broken), Err(LaunchError::Failed(_))));
        assert_eq!(wait_in_slices(0, &never, |_| panic!("no wait")), Err(LaunchError::TimedOut));
    }

    #[test]
    fn only_exe_files_are_started_without_the_shell() {
        assert!(is_exe(r"C:\a\b.exe") && is_exe(r"C:\a\B.EXE") && is_exe("c:/a/b.exe"));
        assert!(!is_exe(r"C:\a\b.bat") && !is_exe(r"C:\a\b.exe.txt") && !is_exe("") && !is_exe(r"C:\a\.exe\x"));
    }

    #[test]
    fn the_logon_session_key_is_there_and_does_not_change() {
        let a = logon_session_key().expect("a process token can be read");
        assert!(!a.is_empty());
        assert_eq!(logon_session_key().as_deref(), Some(a.as_str()));
    }

    #[test]
    fn the_file_marker_remembers_its_own_sign_in_only() {
        let dir = std::env::temp_dir().join(format!("rf-startup-marker-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let mut first = FileSessionMarker::new(&dir.join("deeper"), "1a-2b");
        assert!(!first.already_ran(), "no file yet");
        first.mark_ran();
        assert!(first.already_ran());
        // a host restarted in the same sign-in sees it; the next sign-in (another key) does not
        assert!(FileSessionMarker::new(&dir.join("deeper"), " 1a-2b\n").already_ran());
        assert!(!FileSessionMarker::new(&dir.join("deeper"), "1a-2c").already_ran());
        // the new sign-in marks over the old key
        // one sign-in seen from either side of the UAC pair (the limited token and the elevated one) is the same sign-in
        assert!(FileSessionMarker::with_keys(&dir.join("deeper"), &["1a-2c".into(), "1a-2b".into()]).already_ran());
        assert!(!FileSessionMarker::with_keys(&dir.join("deeper"), &["1a-2c".into(), "1a-2d".into()]).already_ran());
        let mut second = FileSessionMarker::new(&dir.join("deeper"), "1a-2c");
        second.mark_ran();
        assert!(second.already_ran() && !first.already_ran());
        assert!(!dir.join("deeper").join("shell-startup-session.tmp").exists(), "no half-written file is left");
        // a marker with no key never claims anything and writes nothing
        let mut none = FileSessionMarker::new(&dir.join("other"), "  ");
        none.mark_ran();
        assert!(!none.already_ran() && !dir.join("other").exists());
        // per-entry partial progress survives a simulated host restart in the same sign-in, and finishes cleanly
        let partial_dir = dir.join("partial");
        let mut p1 = FileSessionMarker::new(&partial_dir, "9a-8b@12345");
        p1.set_entry_state("k1", rf_startup::run::EntryState::Started);
        p1.set_entry_state(
            "k2",
            rf_startup::run::EntryState::AboutToStart {
                deleted_before_launch: true,
                command: Some(r#""C:\a b\tool.exe" --flag"#.into()),
                source: Some(Source::RunOnceUser),
                name: Some("job".into()),
                program: Some(r"C:\a b\tool.exe".into()),
                args: Some("--flag".into()),
                found: true,
            },
        );
        p1.set_entry_state("k3", rf_startup::run::EntryState::EndedPendingDelete { command: r"C:\bang.exe".into() });
        assert!(!p1.already_ran());
        let mut p2 = FileSessionMarker::new(&partial_dir, "9a-8b@12345");
        assert!(!p2.already_ran(), "partial run must continue remaining entries after restart");
        assert_eq!(p2.entry_state("k1"), Some(rf_startup::run::EntryState::Started));
        assert_eq!(
            p2.entry_state("k2"),
            Some(rf_startup::run::EntryState::AboutToStart {
                deleted_before_launch: true,
                command: Some(r#""C:\a b\tool.exe" --flag"#.into()),
                source: Some(Source::RunOnceUser),
                name: Some("job".into()),
                program: Some(r"C:\a b\tool.exe".into()),
                args: Some("--flag".into()),
                found: true,
            })
        );
        assert_eq!(p2.entry_state("k3"), Some(rf_startup::run::EntryState::EndedPendingDelete { command: r"C:\bang.exe".into() }));
        assert!(p2.has_pending_delete());
        p2.set_entry_state("k2", rf_startup::run::EntryState::Started);
        p2.set_entry_state("k3", rf_startup::run::EntryState::Started);
        p2.mark_ran();
        let p3 = FileSessionMarker::new(&partial_dir, "9a-8b@12345");
        assert!(p3.already_ran());
        assert_eq!(p3.entry_state("k1"), Some(rf_startup::run::EntryState::Started));
        assert_eq!(p3.entry_state("k2"), Some(rf_startup::run::EntryState::Started));
        // Unwritable path keeps state in memory without panicking or stopping, and answers from memory only after a write failure.
        let bad_dir = dir.join("not-a-dir");
        std::fs::write(&bad_dir, b"blocker").unwrap();
        let mut mem = FileSessionMarker::new(&bad_dir, "1-2@99");
        mem.set_entry_state("x", rf_startup::run::EntryState::Started);
        assert_eq!(mem.entry_state("x"), Some(rf_startup::run::EntryState::Started));
        assert!(mem.write_warned);
        mem.mark_ran();
        assert!(mem.already_ran(), "in-memory done is returned after write failure");
        // Empty key always returns false even if mark_ran was called.
        let mut empty_k = FileSessionMarker::new(&partial_dir, "");
        empty_k.mark_ran();
        assert!(!empty_k.already_ran());
        // A DONE file that still has an ENDED pending delete is not finished yet.
        let pending_dir = dir.join("pending");
        std::fs::create_dir_all(&pending_dir).unwrap();
        std::fs::write(pending_dir.join(FileSessionMarker::FILE_NAME), "5a-6b@10\nDONE\nENDED k1 41\n").unwrap();
        assert!(!FileSessionMarker::new(&pending_dir, "5a-6b@10").already_ran());
        // legacy single-line format still counts as done for the same sign-in
        let legacy_dir = dir.join("legacy");
        std::fs::create_dir_all(&legacy_dir).unwrap();
        std::fs::write(legacy_dir.join(FileSessionMarker::FILE_NAME), "7c-6d\n").unwrap();
        assert!(FileSessionMarker::new(&legacy_dir, "7c-6d").already_ran());
        assert!(!FileSessionMarker::new(&legacy_dir, "7c-6e").already_ran());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn runonceex_filters_metadata_and_builds_rundll32_command() {
        assert!(!runonceex_has_work(&[]));
        assert!(!runonceex_has_work(&["Flags".into(), "title".into(), "  ".into()]));
        assert!(runonceex_has_work(&["Flags".into(), "001".into()]));
        assert_eq!(
            runonceex_command(r"C:\Windows\"),
            (r"C:\Windows\System32\rundll32.exe".into(), "iernonce.dll,RunOnceExProcess".into())
        );
    }

    #[test]
    fn the_snapshot_of_this_session_has_this_process_and_a_file_name_for_every_unreadable_one() {
        let snap = SystemProcesses.snapshot();
        assert!(!snap.images.is_empty());
        assert!(snap.unreadable_names.iter().all(|n| !n.contains('\0')));
    }
}
