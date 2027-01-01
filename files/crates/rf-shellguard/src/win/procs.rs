//! The process side: start and watch the host, start Explorer, find out whether Explorer's desktop is up.
//! `spawn_host` (a child that is a small windowless program) and the waits are meant to be exercised
//! by a test; `start_explorer` with no replacement program starts the real `explorer.exe` and is NOT RUN
//! by the author of this crate.

use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::System::Threading::{
    CreateEventW, INFINITE, ResetEvent, OpenProcess, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, QueryFullProcessImageNameW, TerminateProcess,
    WaitForMultipleObjects, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetShellWindow, GetWindowThreadProcessId, IsHungAppWindow, IsWindowVisible, SW_HIDE, ShowWindowAsync};
use windows::core::{BOOL, PCWSTR, PWSTR};

use super::wide;
use crate::machine::Millis;
use crate::sys::{HostEnd, HostLaunch, PidWait, Processes, Spawned, Wait};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

pub struct RealProcesses {
    child: Option<Child>,
    ready: Option<isize>,
    ready_seen: bool,
    /// The host sets this event every few seconds while its interface thread and its tray thread both run (`-alive`): a window that is
    /// hidden or a thread without one is not seen by [`hung_cb`]. Nothing is concluded from it before the host has set it once.
    alive: Option<isize>,
    alive_known: bool,
    /// `--test-shell --test-explorer <exe>`: this program stands in for Explorer, and "Explorer is up" means it is running.
    explorer_stand_in: Option<PathBuf>,
    /// The explorer.exe (or stand-in) this process started. Kept so that a second `start_explorer` does not start another
    /// one while the first is still coming up: Explorer that is slow to show its desktop would answer a second start by
    /// opening a stray folder window.
    explorer_child: Option<Child>,
    explorer_starts: u32,
    /// A host this process did not start (see `Processes::adopt_host`).
    adopted: Option<(u32, Option<u64>, PathBuf)>,
    /// Hide the console of children (tests spawn console programs).
    no_window: bool,
}

impl RealProcesses {
    pub fn new(explorer_stand_in: Option<PathBuf>) -> RealProcesses {
        RealProcesses { child: None, ready: None, ready_seen: false, alive: None, alive_known: false, explorer_stand_in, explorer_child: None, explorer_starts: 0, adopted: None, no_window: false }
    }

    /// How many times `start_explorer` really started a program (for tests).
    pub fn explorer_starts(&self) -> u32 {
        self.explorer_starts
    }

    /// For tests: children get `CREATE_NO_WINDOW`.
    pub fn without_windows(mut self) -> RealProcesses {
        self.no_window = true;
        self
    }

    fn close_ready(&mut self) {
        for h in self.ready.take().into_iter().chain(self.alive.take()) {
            // SAFETY: created in `spawn_host`, closed once.
            unsafe {
                let _ = CloseHandle(HANDLE(h as *mut _));
            }
        }
    }
}

fn sleep_ms(ms: Millis) {
    std::thread::sleep(Duration::from_millis(ms));
}

fn explorer_path() -> PathBuf {
    let root = std::env::var_os("SystemRoot").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    root.join("explorer.exe")
}

/// The full path of the executable behind an open process handle (it needs the query right).
fn image_path_of(h: HANDLE) -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: `buf` holds `len` units; `h` is open for the call.
    unsafe { QueryFullProcessImageNameW(h, PROCESS_NAME_FORMAT(0), PWSTR(buf.as_mut_ptr()), &mut len) }.ok()?;
    Some(PathBuf::from(String::from_utf16_lossy(&buf[..len as usize])))
}

/// The file name of the executable behind a process id.
fn image_name(pid: u32) -> Option<String> {
    // SAFETY: opens a query-only handle, reads the name, closes the handle.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let path = image_path_of(h);
        let _ = CloseHandle(h);
        path?.file_name().map(|n| n.to_string_lossy().into_owned())
    }
}

fn is_program(exe: &Path) -> bool {
    use std::io::Read;
    let mut magic = [0u8; 2];
    std::fs::File::open(exe).and_then(|mut f| f.read_exact(&mut magic)).is_ok() && &magic == b"MZ"
}

/// Runs `host --shell-check`, which ends at once with 0 in a Files that can be the shell.
fn host_answers(host: &Path) -> Result<(), String> {
    let mut child = Command::new(host).arg("--shell-check").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().map_err(|e| format!("Files does not start: {e}"))?;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        match child.try_wait() {
            Ok(Some(s)) if s.success() => return Ok(()),
            Ok(Some(s)) => return Err(format!("Files ended with {s}")),
            _ if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("Files did not answer in time".into());
            }
        }
    }
}

/// `--check`, asked before the Shell value is written: everything a sign-in with this guard needs, tried for real.
pub fn check(dir: &Path, host: &Path) -> Result<(), String> {
    let probe = dir.join(format!("shell-check-{}.tmp", std::process::id()));
    let written = std::fs::create_dir_all(dir).and_then(|()| std::fs::write(&probe, b"ok"));
    let _ = std::fs::remove_file(&probe);
    written.map_err(|e| format!("the settings folder cannot be written: {e}"))?;
    if !host.is_absolute() || !is_program(host) {
        return Err(format!("{} is not there", host.display()));
    }
    if !explorer_path().is_file() {
        return Err("explorer.exe is not there to come back to".into());
    }
    host_answers(host)
}

/// Do two paths name the same file? Case does not matter on Windows; a path that cannot be resolved (the file moved)
/// is compared as written.
fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x.as_os_str().eq_ignore_ascii_case(y.as_os_str()),
        _ => a.as_os_str().eq_ignore_ascii_case(b.as_os_str()),
    }
}

/// Is it certain that `pid` is not `image` any more? Windows gives ids out again: after a restart the id in the state file can belong
/// to a service that may not be opened, and taking that for our host would end every sign-in in Explorer. The list of processes names
/// those as well. False when the list cannot be read.
fn runs_another_program(pid: u32, image: &Path) -> bool {
    use windows::Win32::System::RemoteDesktop::{WTS_CURRENT_SERVER_HANDLE, WTS_PROCESS_INFOW, WTSEnumerateProcessesW, WTSFreeMemory};
    let Some(ours) = image.file_name().and_then(|n| n.to_str()) else { return false };
    let mut list: *mut WTS_PROCESS_INFOW = std::ptr::null_mut();
    let mut count = 0u32;
    // SAFETY: the list is Windows' own, read within `count` entries and freed once.
    unsafe {
        if WTSEnumerateProcessesW(Some(WTS_CURRENT_SERVER_HANDLE), 0, 1, &mut list, &mut count).is_err() || list.is_null() {
            return false;
        }
        let same = std::slice::from_raw_parts(list, count as usize)
            .iter()
            .any(|p| p.ProcessId == pid && (p.pProcessName.is_null() || p.pProcessName.to_string().map_or(true, |n| n.eq_ignore_ascii_case(ours))));
        WTSFreeMemory(list.cast());
        !same
    }
}

/// Ends the process `pid` if, and only if, it runs `image` and started at `expected_start`: the same program can have been given the
/// same id again (an ordinary Files window of the user's).
/// Unknown outcomes (access denied, unreadable image or start time, none recorded) return `HostEnd::StillAlive` (H1/H2).
fn end_process_running_checked(pid: u32, expected_start: Option<u64>, image: &Path) -> HostEnd {
    use windows::Win32::Foundation::ERROR_INVALID_PARAMETER;
    // SAFETY: the handle is opened, used and closed here.
    unsafe {
        let h = match OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE, false, pid) {
            Ok(h) => h,
            Err(e) => {
                // Only ERROR_INVALID_PARAMETER means the process does not exist; denied/other means it may live.
                return if e.code() == ERROR_INVALID_PARAMETER.to_hresult() || runs_another_program(pid, image) {
                    HostEnd::NotRunning
                } else {
                    HostEnd::StillAlive
                };
            }
        };
        let Some(img) = image_path_of(h) else {
            let _ = CloseHandle(h);
            return if runs_another_program(pid, image) { HostEnd::NotRunning } else { HostEnd::StillAlive };
        };
        if !same_file(&img, image) {
            let _ = CloseHandle(h);
            return HostEnd::NotRunning;
        }
        match (expected_start, super::tbwin::start_time_of(h)) {
            (Some(want), Some(got)) if got == want => {}
            (Some(_), Some(_)) => {
                let _ = CloseHandle(h);
                return HostEnd::NotRunning;
            }
            _ => {
                let _ = CloseHandle(h);
                return HostEnd::StillAlive;
            }
        }
        let _ = TerminateProcess(h, 1);
        let ended = WaitForSingleObject(h, 3_000) == WAIT_OBJECT_0;
        let _ = CloseHandle(h);
        if ended { HostEnd::Ended } else { HostEnd::StillAlive }
    }
}

/// The file name of the program that owns `GetShellWindow()`, visible or not; `None` when there is no shell window.
fn shell_window_program() -> Option<String> {
    // SAFETY: plain queries.
    unsafe {
        let hwnd = GetShellWindow();
        if hwnd.0.is_null() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        (pid != 0).then(|| image_name(pid)).flatten()
    }
}

/// Where Explorer notes that this session's start-up programs have run (volatile keys): `RunStuffHasBeenRun` for the Run keys
/// and `StartupHasBeenRun` for the Startup folders.
pub const STARTUP_MARKERS: [&str; 2] = ["RunStuffHasBeenRun", "StartupHasBeenRun"];

/// The full registry path of one of [`STARTUP_MARKERS`] for this session.
pub fn startup_marker_path(session: u32, marker: &str) -> String {
    format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\SessionInfo\{session}\{marker}")
}

/// Marks this session's start-up programs as run, before [`start_shell_app_runtime`]. True when both keys are there.
///
/// WHY: ShellAppRuntime, started for the Store apps, also runs the Run keys of the session when this mark is missing, as Explorer
/// does, and it does not read Task Manager's Startup apps switches (`StartupApproved`): programs switched off there started at
/// every sign-in in shell mode (Discord, 2026-12-13; on the user's PC two disabled HKLM Run entries came up with
/// ShellAppRuntime as their parent). The host's own start-up run (`rf_win::startup`) starts them, the switches honoured. Explorer
/// writes both markers before its two passes (Run keys and Startup folder), and a Windows component that checks which pass has
/// run may look for either name, so both are written here. The keys are volatile: they go with the session, as Explorer's own do.
/// Bitmask of `STARTUP_MARKERS` that THIS guard process created itself (`REG_CREATED_NEW_KEY`).
static CREATED_MARKERS_MASK: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
static MARKED_AT: std::sync::OnceLock<std::time::SystemTime> = std::sync::OnceLock::new();

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartupFileState {
    /// Confirmed empty or missing (no entry lines in a readable file, or missing in a writable folder).
    Empty,
    /// Host started at least one entry and did not finish (or still owes a pending delete).
    Partial,
    /// Whole list already finished (`DONE` with no open `ENDED`).
    Done,
    /// Unreadable, unwritable, or unknown: markers must NOT be cleared.
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FallbackStartupAction {
    /// Nothing was started: clear only the markers this guard created itself so Explorer runs the lists.
    ClearCreatedMarkers,
    /// Half-done list: keep markers set so Explorer skips both lists and spawn `host --finish-startup` without waiting.
    FinishWithHost,
    /// Nothing to clear and nothing to spawn.
    Nothing,
}

/// Pure classifier for `shell-startup-session.txt`.
pub fn classify_startup_file(contents: &str) -> StartupFileState {
    let mut lines = contents.lines().map(str::trim).filter(|l| !l.is_empty());
    let Some(_key) = lines.next() else {
        return StartupFileState::Empty;
    };
    let rest: Vec<&str> = lines.collect();
    if rest.is_empty() {
        // Legacy single-line marker means the whole session already ran.
        return StartupFileState::Done;
    }
    let has_done = rest.iter().any(|l| *l == "DONE");
    let has_ended = rest.iter().any(|l| l.starts_with("ENDED "));
    let has_progress = rest.iter().any(|l| {
        l.starts_with("STARTED ") || l.starts_with("ABOUT ") || l.starts_with("ENDED ") || l.starts_with("ENTRY ")
    });
    if has_ended || (has_progress && !has_done) {
        StartupFileState::Partial
    } else if has_done {
        StartupFileState::Done
    } else {
        StartupFileState::Empty
    }
}

/// Pure decision on Explorer fallback: only clear markers this guard created when nothing started and the file state is known.
pub fn fallback_startup_action(file_state: StartupFileState, created_mask: u8) -> FallbackStartupAction {
    match file_state {
        StartupFileState::Empty if created_mask != 0 => FallbackStartupAction::ClearCreatedMarkers,
        StartupFileState::Partial => FallbackStartupAction::FinishWithHost,
        StartupFileState::Empty | StartupFileState::Done | StartupFileState::Unknown => FallbackStartupAction::Nothing,
    }
}

/// Inspects `shell-startup-session.txt` in `state_dir`. Treats unreadable files or missing/unwritable directories as `Unknown`.
fn inspect_startup_file(state_dir: &Path) -> StartupFileState {
    let marker_file = state_dir.join("shell-startup-session.txt");
    match std::fs::read_to_string(&marker_file) {
        Ok(text) => {
            // Confirm modification time is not from an earlier sign-in if we know when we marked.
            if let Ok(meta) = std::fs::metadata(&marker_file)
                && let (Ok(m), Some(started)) = (meta.modified(), MARKED_AT.get())
                && m < *started
            {
                return StartupFileState::Empty;
            }
            classify_startup_file(&text)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // Only treat a missing file as "nothing started" when the directory exists and is writable.
            let probe = state_dir.join(format!(".startup-probe-{}", std::process::id()));
            match std::fs::OpenOptions::new().create_new(true).write(true).open(&probe) {
                Ok(_) => {
                    let _ = std::fs::remove_file(&probe);
                    StartupFileState::Empty
                }
                Err(_) => StartupFileState::Unknown,
            }
        }
        Err(_) => StartupFileState::Unknown,
    }
}

/// Creates volatile `STARTUP_MARKERS` under `parent` and returns `(all_ok, created_mask)` where bit `i` is set only for keys
/// newly created by this call (`REG_CREATED_NEW_KEY`).
fn create_markers_under(parent: &str) -> (bool, u8) {
    use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, KEY_WRITE, REG_CREATED_NEW_KEY, REG_OPTION_VOLATILE, RegCloseKey, RegCreateKeyExW};
    let mut all = true;
    let mut created_mask = 0u8;
    unsafe {
        for (i, marker) in STARTUP_MARKERS.iter().enumerate() {
            let path = wide(&format!(r"{parent}\{marker}"));
            let mut key = HKEY::default();
            let mut disp = windows::Win32::System::Registry::REG_CREATE_KEY_DISPOSITION::default();
            if RegCreateKeyExW(
                HKEY_CURRENT_USER,
                PCWSTR(path.as_ptr()),
                None,
                PCWSTR::null(),
                REG_OPTION_VOLATILE,
                KEY_WRITE,
                None,
                &mut key,
                Some(&mut disp),
            )
            .is_err()
            {
                all = false;
                continue;
            }
            if disp == REG_CREATED_NEW_KEY {
                created_mask |= 1 << i;
            }
            let _ = RegCloseKey(key);
        }
    }
    (all, created_mask)
}

/// Removes only the volatile start-up marker keys selected by `mask` under `parent`. Returns true if no delete failed.
fn delete_markers_under(parent: &str, mask: u8) -> bool {
    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
    use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RegDeleteKeyW};
    let mut ok = true;
    for (i, marker) in STARTUP_MARKERS.iter().enumerate() {
        if mask & (1 << i) == 0 {
            continue;
        }
        let path = wide(&format!(r"{parent}\{marker}"));
        let rc = unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(path.as_ptr())) };
        if rc != ERROR_SUCCESS && rc != ERROR_FILE_NOT_FOUND {
            ok = false;
        }
    }
    ok
}

/// Handles start-up programs when falling back to Explorer:
/// - Nothing started and state known: clears only markers this guard created itself so Explorer runs the lists.
/// - Half-done list: keeps markers set (Explorer skips both lists) and starts `host_exe --finish-startup` without waiting.
/// - Done or unknown: leaves markers alone.
pub fn handle_startup_on_explorer_fallback(state_dir: &Path, host_exe: &Path) -> Result<FallbackStartupAction, String> {
    use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    let file_state = inspect_startup_file(state_dir);
    let mask = CREATED_MARKERS_MASK.load(std::sync::atomic::Ordering::Acquire);
    let action = fallback_startup_action(file_state, mask);
    match action {
        FallbackStartupAction::ClearCreatedMarkers => {
            let mut session = 0u32;
            if unsafe { ProcessIdToSessionId(std::process::id(), &mut session) }.is_err() {
                return Ok(FallbackStartupAction::Nothing);
            }
            let parent = format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\SessionInfo\{session}");
            if delete_markers_under(&parent, mask) {
                CREATED_MARKERS_MASK.store(0, std::sync::atomic::Ordering::Release);
            }
        }
        FallbackStartupAction::FinishWithHost => {
            finish_command(state_dir, host_exe).spawn().map_err(|e| e.to_string())?;
        }
        FallbackStartupAction::Nothing => {}
    }
    Ok(action)
}

/// Files, started only to finish the start-up list of the session in `state_dir`.
fn finish_command(state_dir: &Path, host_exe: &Path) -> Command {
    let mut cmd = Command::new(host_exe);
    cmd.arg("--finish-startup").arg("--state-dir").arg(state_dir);
    cmd
}

pub fn mark_startup_run() -> bool {
    use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    let mut session = 0u32;
    if unsafe { ProcessIdToSessionId(std::process::id(), &mut session) }.is_err() {
        return false;
    }
    let parent = format!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\SessionInfo\{session}");
    let (all, created_mask) = create_markers_under(&parent);
    if created_mask != 0 {
        CREATED_MARKERS_MASK.fetch_or(created_mask, std::sync::atomic::Ordering::AcqRel);
    }
    if all {
        let _ = MARKED_AT.set(std::time::SystemTime::now());
    }
    all
}

/// Starts Windows' `ShellAppRuntime.exe`, the host Store apps need to finish starting, which Explorer starts at sign-in.
///
/// WHY (issue 771): with rustyfiles as the shell, Settings, the Store and Calculator came up as white splash screens (TWinUI
/// `0x80040900`): their process starts in its AppContainer, but the activation is finished by the shell side that ShellAppRuntime
/// provides. It must come BEFORE the host: started after it, the frames stayed on the splash screen. `Ok(false)`: not needed
/// (Explorer or ShellAppRuntime already own the shell window) or not there (Windows 10, older builds). It waits at most 5 s for
/// the shell window, so a broken component never holds the sign-in up.
pub fn start_shell_app_runtime() -> Result<bool, String> {
    if shell_window_program().is_some_and(|n| n.eq_ignore_ascii_case("explorer.exe") || n.eq_ignore_ascii_case("ShellAppRuntime.exe")) {
        return Ok(false);
    }
    let root = std::env::var_os("SystemRoot").filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| PathBuf::from(r"C:\Windows"));
    let path = root.join("System32").join("ShellAppRuntime.exe");
    if !path.is_file() {
        return Ok(false);
    }
    Command::new(&path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        if shell_window_program().is_some_and(|n| n.eq_ignore_ascii_case("ShellAppRuntime.exe")) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(true)
}

/// The colour of the session's bare desktop, for this session only: the wallpaper's colour the shell kept (`desktop-colour.txt` in
/// `dir`, see rf-win's `desktop_colour`), else black. True when Windows took it.
///
/// WHY (the user's PC, 2026-12-11): at sign-in the screen flashed pink twice before rustyfiles' desktop came up. Whatever shows
/// before it is painted with Control Panel's solid "Background" colour: Windows' bare desktop, and ShellAppRuntime's desktop window
/// in the moment before it is hidden. That colour was 195 0 82 on that PC, a value Explorer covers with the wallpaper at once, so
/// the user had never seen it. `SetSysColors` changes the colour for the running session only and writes nothing to the registry
/// (Windows reads the user's own value again at the next sign-in). Called before anything else starts.
pub fn darken_desktop_colour(dir: &Path) -> bool {
    use windows::Win32::Foundation::COLORREF;
    use windows::Win32::Graphics::Gdi::{COLOR_BACKGROUND, SetSysColors};
    let kept = std::fs::read_to_string(dir.join("desktop-colour.txt")).ok().and_then(|s| {
        let v: Vec<u32> = s.split_whitespace().filter_map(|p| p.parse::<u8>().ok().map(u32::from)).collect();
        (v.len() == 3).then(|| v[0] | v[1] << 8 | v[2] << 16)
    });
    let index = [COLOR_BACKGROUND.0];
    let colour = [COLORREF(kept.unwrap_or(0))];
    // SAFETY: one element in each array, as the count says.
    unsafe { SetSysColors(1, index.as_ptr(), colour.as_ptr()) }.is_ok()
}

/// Hides the desktop window (`Progman`) of the `ShellAppRuntime.exe` that owns the shell window, if it is shown. True when it hid it.
///
/// WHY (the user's PC, 2026-12-11): that window covers every monitor and draws no wallpaper, only Control Panel's solid "Background"
/// colour (195 0 82 there): the screen was that pink from the sign-in until the host's desktop windows were up, and the pixel row the
/// desktop windows leave out stayed pink along every bottom edge. Hidden, the bare background is under them (dark grey). Store apps
/// still finish starting (tried live: Calculator opened anew and Settings came up with the window hidden); the window keeps being the
/// shell window, so nothing that asks `GetShellWindow()` changes. Only a VISIBLE window of ShellAppRuntime's is touched, never
/// Explorer's; `ShowWindowAsync` so a busy ShellAppRuntime cannot hold the guard.
pub fn hide_shell_app_runtime_desktop() -> bool {
    // SAFETY: plain queries, and an asynchronous hide of that one window.
    unsafe {
        let hwnd = GetShellWindow();
        if hwnd.0.is_null() || !IsWindowVisible(hwnd).as_bool() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || !image_name(pid).is_some_and(|n| n.eq_ignore_ascii_case("ShellAppRuntime.exe")) {
            return false;
        }
        ShowWindowAsync(hwnd, SW_HIDE).as_bool()
    }
}

/// Ends the `ShellAppRuntime.exe` that owns the shell window, if one does. Explorer does not take the desktop over while it runs:
/// a fall-back to Explorer then started a process that ended at once, and the session stayed on a black desktop (issue 812: the
/// guard had started ShellAppRuntime at sign-in, and the host could not start). Explorer starts its own one. Returns whether one
/// was ended.
pub fn end_shell_app_runtime() -> bool {
    // SAFETY: the shell window's process is looked up, opened for ending only, ended and the handle closed.
    unsafe {
        let hwnd = GetShellWindow();
        if hwnd.0.is_null() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || !image_name(pid).is_some_and(|n| n.eq_ignore_ascii_case("ShellAppRuntime.exe")) {
            return false;
        }
        let Ok(h) = OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, false, pid) else { return false };
        let ended = TerminateProcess(h, 1).is_ok();
        if ended {
            // (the shell window goes with the process: Explorer started right after must not find it still there)
            let _ = WaitForSingleObject(h, 2000);
        }
        let _ = CloseHandle(h);
        ended
    }
}

/// Is `GetShellWindow()` a visible window of explorer.exe?
fn explorer_owns_shell_window() -> bool {
    // SAFETY: plain queries.
    unsafe {
        let hwnd = GetShellWindow();
        if hwnd.0.is_null() || !IsWindowVisible(hwnd).as_bool() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        pid != 0 && image_name(pid).is_some_and(|n| n.eq_ignore_ascii_case("explorer.exe"))
    }
}

struct HungSearch {
    pid: u32,
    hung: bool,
}

unsafe extern "system" fn hung_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: lparam is the address of the `HungSearch` on the caller's stack, alive during EnumWindows.
    let s = unsafe { &mut *(lparam.0 as *mut HungSearch) };
    let mut pid = 0u32;
    // SAFETY: plain queries.
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == s.pid && IsWindowVisible(hwnd).as_bool() && IsHungAppWindow(hwnd).as_bool() {
            s.hung = true;
            return BOOL(0);
        }
    }
    BOOL(1)
}

/// Waits on up to three handles and returns the index that fired (`None`: timeout or failure).
fn wait_handles(handles: &[HANDLE], timeout_ms: Option<Millis>) -> Option<usize> {
    if handles.is_empty() {
        sleep_ms(timeout_ms.unwrap_or(1_000).min(60_000));
        return None;
    }
    let ms = timeout_ms.map(|m| m.min(u64::from(u32::MAX - 1)) as u32).unwrap_or(INFINITE);
    // SAFETY: the handles are open for the call.
    let r = unsafe { WaitForMultipleObjects(handles, false, ms) };
    if r == WAIT_TIMEOUT {
        return None;
    }
    if r == WAIT_FAILED {
        // Do not spin if a handle went bad.
        sleep_ms(100);
        return None;
    }
    let idx = r.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
    (idx < handles.len()).then_some(idx)
}

impl Processes for RealProcesses {
    fn spawn_host(&mut self, launch: &HostLaunch) -> Result<Spawned, String> {
        self.close_ready();
        self.ready_seen = false;
        let name = wide(&launch.ready_event);
        // SAFETY: `name` is NUL-terminated. Manual reset, not signalled; the host opens it by name from the environment.
        let ev = unsafe { CreateEventW(None, true, false, PCWSTR(name.as_ptr())) }.map_err(|e| format!("the ready event: {e}"))?;
        self.ready = Some(ev.0 as isize);
        self.alive_known = false;
        let name = wide(&format!("{}-alive", launch.ready_event));
        // SAFETY: as above. Without it only the host's windows are looked at.
        self.alive = unsafe { CreateEventW(None, true, false, PCWSTR(name.as_ptr())) }.ok().map(|h| h.0 as isize);
        let mut cmd = Command::new(&launch.exe);
        cmd.args(&launch.args).env("RUSTYFILES_SHELL_READY_EVENT", &launch.ready_event).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        if let Some(dir) = &launch.state_dir {
            // M10: pass state dir as an argument so Files never mistakes a real shell start for a test profile.
            cmd.arg("--state-dir").arg(dir);
        }
        if self.no_window {
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let child = cmd.spawn().map_err(|e| format!("{}: {e}", launch.exe.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()))?;
        let spawned = Spawned { pid: child.id(), start: super::tbwin::start_time_of(HANDLE(child.as_raw_handle())) };
        self.child = Some(child);
        Ok(spawned)
    }

    fn wait(&mut self, extra: isize, timeout_ms: Option<Millis>) -> Wait {
        let mut handles: Vec<HANDLE> = Vec::new();
        let mut kinds: Vec<u8> = Vec::new(); // 0 host, 1 ready, 2 extra
        if let Some(c) = &self.child {
            handles.push(HANDLE(c.as_raw_handle()));
            kinds.push(0);
        }
        // The ready event is manual-reset: once seen it stays signalled, so it is left out of later waits.
        if let (Some(h), false) = (self.ready, self.ready_seen)
            && self.child.is_some()
        {
            handles.push(HANDLE(h as *mut _));
            kinds.push(1);
        }
        if extra != 0 {
            handles.push(HANDLE(extra as *mut _));
            kinds.push(2);
        }
        match wait_handles(&handles, timeout_ms).map(|i| kinds[i]) {
            Some(0) => {
                let Some(mut child) = self.child.take() else { return Wait::Timeout };
                let pid = child.id();
                let code = child.wait().ok().and_then(|s| s.code()).unwrap_or(-1);
                Wait::HostExited { pid, code }
            }
            Some(1) => {
                self.ready_seen = true;
                // From ready on, require life signs even if none arrived before ready.
                self.alive_known = true;
                Wait::HostReady
            }
            Some(_) => Wait::Extra,
            None => Wait::Timeout,
        }
    }

    fn wait_pid(&mut self, pid: u32, extra: isize, timeout_ms: Option<Millis>) -> PidWait {
        let mut handles: Vec<HANDLE> = Vec::new();
        let mut proc_handle = None;
        if pid != 0 {
            // SAFETY: opens a handle that can only be waited on.
            match unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) } {
                Ok(h) => {
                    handles.push(h);
                    proc_handle = Some(h);
                }
                // Cannot be opened: it does not exist (or is not ours, which a host of ours never is).
                Err(_) => return PidWait::Gone,
            }
        }
        if extra != 0 {
            handles.push(HANDLE(extra as *mut _));
        }
        let fired = wait_handles(&handles, timeout_ms);
        if let Some(h) = proc_handle {
            // SAFETY: opened above, closed once.
            unsafe {
                let _ = CloseHandle(h);
            }
        }
        match fired {
            Some(0) if proc_handle.is_some() => PidWait::Gone,
            Some(_) => PidWait::Extra,
            None => PidWait::Timeout,
        }
    }

    fn start_time(&mut self, pid: u32) -> Option<u64> {
        super::tbwin::process_start_time(pid)
    }

    fn host_hung(&mut self) -> bool {
        let Some(c) = &self.child else { return false };
        if let Some(h) = self.alive {
            let h = HANDLE(h as *mut _);
            // SAFETY: the event made in `spawn_host`, open until `close_ready`.
            let (said, _) = unsafe { (WaitForSingleObject(h, 0) == WAIT_OBJECT_0, ResetEvent(h)) };
            self.alive_known |= said;
            if self.alive_known && !said {
                return true;
            }
        }
        let mut s = HungSearch { pid: c.id(), hung: false };
        // SAFETY: `s` outlives the call; the callback only reads and writes it.
        unsafe {
            let _ = EnumWindows(Some(hung_cb), LPARAM(&mut s as *mut HungSearch as isize));
        }
        s.hung
    }

    fn kill_host(&mut self) -> bool {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            // H2: bounded wait so a stuck child can never hold up Explorer.
            let ended = unsafe { WaitForSingleObject(HANDLE(c.as_raw_handle()), 3_000) == WAIT_OBJECT_0 };
            if ended {
                let _ = c.wait();
            }
            ended
        } else if let Some((pid, start, image)) = self.adopted.take() {
            end_process_running_checked(pid, start, &image) != HostEnd::StillAlive
        } else {
            true
        }
    }

    fn confirm_host_ended(&mut self, pid: u32, start: Option<u64>, image: &Path) -> HostEnd {
        if pid == 0 || pid == std::process::id() {
            return HostEnd::NotRunning;
        }
        end_process_running_checked(pid, start, image)
    }

    fn hand_over_startup(&mut self, launch: &HostLaunch) -> Result<Option<&'static str>, String> {
        // (with a stand-in for Explorer the real session's start-up list is none of this run's business)
        let (None, Some(dir)) = (&self.explorer_stand_in, &launch.state_dir) else { return Ok(None) };
        Ok(match handle_startup_on_explorer_fallback(dir, &launch.exe)? {
            FallbackStartupAction::ClearCreatedMarkers => Some("cleared created start-up markers so Explorer runs the start-up list"),
            FallbackStartupAction::FinishWithHost => Some("kept start-up markers and started Files to complete the start-up list"),
            FallbackStartupAction::Nothing => None,
        })
    }

    fn adopt_host(&mut self, pid: u32, start: Option<u64>, image: &Path) {
        if pid != 0 && pid != std::process::id() {
            self.adopted = Some((pid, start, image.to_path_buf()));
        }
    }

    fn explorer_owns_shell_window(&mut self) -> bool {
        // With a stand-in (`--test-shell`) the real Explorer is none of this run's business.
        self.explorer_stand_in.is_none() && explorer_owns_shell_window()
    }

    /// The host binary is a file that starts like a program. It is not run here: a version of Files from before [`host_answers`] would
    /// open a window.
    fn host_self_test(&mut self, launch: &HostLaunch) -> bool {
        is_program(&launch.exe)
    }

    fn start_explorer(&mut self) -> Result<(), String> {
        let path = self.explorer_stand_in.clone().unwrap_or_else(explorer_path);
        if !path.is_file() {
            return Err("the program to start was not found".into());
        }
        // The one we started is still running (slow to show its desktop, or the wait ran out too early): a second
        // explorer.exe would hand over to it and open a folder window. Keep waiting on the first instead.
        if self.explorer_child.as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(None))) {
            return Ok(());
        }
        // the Store apps' host the guard started at sign-in holds the shell window, and Explorer would not take the desktop over
        // (issue 812); not for a stand-in, whose runs know nothing of it
        if self.explorer_stand_in.is_none() && end_shell_app_runtime() {
            eprintln!("kimpors-shellguard: ended ShellAppRuntime, which held the shell window, so Explorer can take the desktop");
        }
        let mut cmd = Command::new(&path);
        cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        if self.no_window {
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let child = cmd.spawn().map_err(|e| e.to_string())?;
        self.explorer_starts += 1;
        // Dropping a `Child` does not end the process; the handle is kept only to ask whether it still runs.
        self.explorer_child = Some(child);
        Ok(())
    }

    fn explorer_shell_up(&mut self, wait_ms: Millis) -> bool {
        let started = Instant::now();
        loop {
            let up = match (&self.explorer_stand_in, self.explorer_child.as_mut()) {
                (Some(_), Some(c)) => matches!(c.try_wait(), Ok(None)),
                (Some(_), None) => false,
                (None, _) => explorer_owns_shell_window(),
            };
            if up {
                return true;
            }
            if started.elapsed() >= Duration::from_millis(wait_ms) {
                return false;
            }
            // There is no event for "Explorer's desktop appeared" that works before it exists; this runs only in the fall-back, for at most ten seconds.
            sleep_ms(250);
        }
    }
}

impl Drop for RealProcesses {
    fn drop(&mut self) {
        self.close_ready();
    }
}

#[cfg(test)]
mod startup_mark_tests {
    #[test]
    fn an_id_windows_gave_to_something_else_is_not_our_host() {
        use super::*;
        let host = Path::new(r"C:\x\kimporfiles.exe");
        assert!(runs_another_program(4, host), "the System process");
        assert!(runs_another_program(0xFFFF_FFF0, host), "nobody");
        let own = std::env::current_exe().unwrap();
        assert!(!runs_another_program(std::process::id(), &own));
        // id 4 may not be opened with the rights to end it: that alone must not read as "our host still runs"
        assert_eq!(end_process_running_checked(4, None, host), HostEnd::NotRunning);
    }

    #[test]
    fn a_process_is_only_ended_with_the_start_time_it_was_recorded_with() {
        use super::*;
        let ping = PathBuf::from(r"C:\Windows\System32\PING.EXE");
        let mut child = Command::new(&ping).args(["-n", "30", "127.0.0.1"]).creation_flags(CREATE_NO_WINDOW).stdout(Stdio::null()).spawn().unwrap();
        let start = crate::win::tbwin::start_time_of(HANDLE(child.as_raw_handle())).unwrap();
        assert_eq!(end_process_running_checked(child.id(), None, &ping), HostEnd::StillAlive, "no start time: it may be another copy");
        assert_eq!(end_process_running_checked(child.id(), Some(start + 1), &ping), HostEnd::NotRunning, "the host was an earlier process");
        assert!(child.try_wait().unwrap().is_none(), "left alone both times");
        assert_eq!(end_process_running_checked(child.id(), Some(start), &ping), HostEnd::Ended);
        let _ = child.wait();
    }

    #[test]
    fn the_rest_of_the_start_up_list_is_finished_in_the_same_settings_folder() {
        use super::*;
        let c = finish_command(Path::new(r"C:\my files\cfg"), Path::new(r"C:\x\kimporfiles.exe"));
        assert_eq!(c.get_args().collect::<Vec<_>>(), ["--finish-startup", "--state-dir", r"C:\my files\cfg"]);
    }

    #[test]
    fn startup_file_fallback_handles_partial_empty_unknown_and_preexisting_markers() {
        use super::{FallbackStartupAction, StartupFileState, classify_startup_file, create_markers_under, delete_markers_under, fallback_startup_action};
        use windows::Win32::Foundation::ERROR_SUCCESS;
        use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, KEY_READ, KEY_WRITE, REG_OPTION_VOLATILE, RegCloseKey, RegCreateKeyExW, RegDeleteKeyW, RegOpenKeyExW};
        use windows::core::PCWSTR;

        assert_eq!(classify_startup_file(""), StartupFileState::Empty);
        assert_eq!(classify_startup_file("1a-2b@99\nPARTIAL\n"), StartupFileState::Empty);
        assert_eq!(classify_startup_file("1a-2b@99\n"), StartupFileState::Done);
        assert_eq!(classify_startup_file("1a-2b@99\nPARTIAL\nABOUT k 1 1 0 - - - -\n"), StartupFileState::Partial);
        assert_eq!(classify_startup_file("1a-2b@99\nPARTIAL\nSTARTED k\n"), StartupFileState::Partial);
        assert_eq!(classify_startup_file("1a-2b@99\nDONE\nENDED k 41\n"), StartupFileState::Partial);
        assert_eq!(classify_startup_file("1a-2b@99\nDONE\n"), StartupFileState::Done);

        // S4 decision table: half a list, nothing started, unknown/unwritable, pre-existing marker.
        assert_eq!(fallback_startup_action(StartupFileState::Partial, 0b11), FallbackStartupAction::FinishWithHost);
        assert_eq!(fallback_startup_action(StartupFileState::Partial, 0), FallbackStartupAction::FinishWithHost);
        assert_eq!(fallback_startup_action(StartupFileState::Empty, 0b10), FallbackStartupAction::ClearCreatedMarkers);
        assert_eq!(fallback_startup_action(StartupFileState::Empty, 0), FallbackStartupAction::Nothing);
        assert_eq!(fallback_startup_action(StartupFileState::Unknown, 0b11), FallbackStartupAction::Nothing);
        assert_eq!(fallback_startup_action(StartupFileState::Done, 0b11), FallbackStartupAction::Nothing);

        // Unwritable path is classified as Unknown (must not clear markers).
        let bad_dir = std::env::temp_dir().join(format!("rf-guard-bad-{}", std::process::id()));
        let _ = std::fs::write(&bad_dir, b"not-a-dir");
        assert_eq!(super::inspect_startup_file(&bad_dir), StartupFileState::Unknown);
        let _ = std::fs::remove_file(&bad_dir);

        // Scratch registry key: pre-create marker 0, let create_markers_under create marker 1,
        // and verify delete_markers_under removes ONLY marker 1 and leaves pre-existing marker 0.
        let parent = format!(r"Software\KimporsDock\TestScratch-{}", std::process::id());
        let pre = super::wide(&format!(r"{parent}\{}", super::STARTUP_MARKERS[0]));
        let mut key = HKEY::default();
        assert_eq!(unsafe { RegCreateKeyExW(HKEY_CURRENT_USER, PCWSTR(pre.as_ptr()), None, PCWSTR::null(), REG_OPTION_VOLATILE, KEY_WRITE, None, &mut key, None) }, ERROR_SUCCESS);
        unsafe { let _ = RegCloseKey(key); }

        let (all, mask) = create_markers_under(&parent);
        assert!(all);
        assert_eq!(mask, 0b10, "only marker 1 was newly created");
        assert!(delete_markers_under(&parent, mask));

        let mut check0 = HKEY::default();
        assert_eq!(unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(pre.as_ptr()), None, KEY_READ, &mut check0) }, ERROR_SUCCESS, "pre-existing marker 0 must stay");
        unsafe { let _ = RegCloseKey(check0); }
        let m1 = super::wide(&format!(r"{parent}\{}", super::STARTUP_MARKERS[1]));
        let mut check1 = HKEY::default();
        assert_ne!(unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, PCWSTR(m1.as_ptr()), None, KEY_READ, &mut check1) }, ERROR_SUCCESS, "created marker 1 must be deleted");

        // Clean up scratch keys completely.
        let _ = unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(pre.as_ptr())) };
        let p_wide = super::wide(&parent);
        let _ = unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, PCWSTR(p_wide.as_ptr())) };
    }

    #[test]
    fn the_mark_is_explorers_key_for_the_session_and_it_is_there_afterwards() {
        assert_eq!(super::startup_marker_path(4, "RunStuffHasBeenRun"), r"Software\Microsoft\Windows\CurrentVersion\Explorer\SessionInfo\4\RunStuffHasBeenRun");
        assert_eq!(super::startup_marker_path(4, "StartupHasBeenRun"), r"Software\Microsoft\Windows\CurrentVersion\Explorer\SessionInfo\4\StartupHasBeenRun");
        // (a signed-in session has them already, from Explorer or ShellAppRuntime: setting them again changes nothing)
        assert!(super::mark_startup_run());
        let mut session = 0u32;
        unsafe { windows::Win32::System::RemoteDesktop::ProcessIdToSessionId(std::process::id(), &mut session) }.unwrap();
        // Explorer writes both before its two passes; a Windows component that checks the pass has run may look for either name
        for marker in ["RunStuffHasBeenRun", "StartupHasBeenRun"] {
            let out = std::process::Command::new("reg").args(["query", &format!(r"HKCU\{}", super::startup_marker_path(session, marker))]).output().unwrap();
            assert!(out.status.success(), "{marker} is there after the call");
        }
    }
}
