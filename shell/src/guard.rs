//! `kimpor-guard.exe` — tiny, dependency-light shell supervisor launched by Winlogon.
//!
//! Responsibilities:
//! - Prepares Windows 11's `ShellAppRuntime.exe` (for Store/UWP apps and `ms-settings:`) with
//!   volatile startup markers (`RunStuffHasBeenRun`, `StartupHasBeenRun`), hides its solid-colour
//!   desktop window, and darkens the bare session background.
//! - Spawns `kimpor-shell.exe` with `KIMPOR_SHELL_READY_EVENT`, enforces a bounded startup
//!   readiness timeout (15s), and continuously monitors responsiveness with bounded waits (2s).
//! - Exposes a named restore IPC event (`Local\KimporGuardRestore`) so `kimpor-guard.exe --restore`
//!   stops the shell & dock cleanly through the running guard without racing restarts.
//! - On ANY fallback or `--restore`, deletes `HKCU\...\Winlogon\Shell`, undoes Kimpor-owned HKCU
//!   folder handlers, ends `ShellAppRuntime.exe`, launches `%SystemRoot%\explorer.exe`, and
//!   VERIFIES all three (with bounded retries); shows a visible recovery window if verification
//!   still fails.
//!
//! CLI:
//!   kimpor-guard.exe              Run as Winlogon shell supervisor
//!   kimpor-guard.exe --restore    Restore Windows Explorer (exits non-zero on failure)
//!   kimpor-guard.exe --status     Print current Winlogon\Shell and Kimpor shell status

#![windows_subsystem = "windows"]

mod guard_core;

use guard_core::{
    is_winlogon_shell_entry, parse_install_state_json, restore_state_entry, run_guard, run_restore,
    startup_marker_path, GuardHost, RegValueData, RegValueKind, RegistryBackend, RestoreIpcResult,
    ShellExit, ShellOwner, StatusSnapshot, READY_EVENT_ENV, RESTORE_DONE_EVENT,
    RESTORE_IN_PROGRESS_MUTEX, RESTORE_IPC_EVENT, STARTUP_MARKERS,
};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows::core::{w, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::{SetSysColors, COLOR_BACKGROUND};
use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::*;
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::SystemInformation::{GetSystemDirectoryW, GetWindowsDirectoryW};
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_LSHIFT, VK_RSHIFT, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const WINLOGON_SUBKEY: PCWSTR = w!(r"Software\Microsoft\Windows NT\CurrentVersion\Winlogon");
const SHELL_VALUE: PCWSTR = w!("Shell");
const RUNTIME_WAIT_MS: u64 = 5_000;
const SHELL_READY_TIMEOUT_MS: u64 = 15_000;
const HEALTH_POLL_MS: u32 = 2_000;
const EXPLORER_VERIFY_MS: u64 = 5_000;
const HUNG_STRIKES_LIMIT: u32 = 3;

static SESSION_ENDING: AtomicBool = AtomicBool::new(false);

fn main() {
    let arg = std::env::args().nth(1).unwrap_or_default();
    match arg.as_str() {
        "--self-test" => {
            // Side-effect-free readiness check for install.ps1 pre-flight validation (S1).
            // Never touches the registry, console, logs, windows, Explorer, or ShellAppRuntime.
            let mut machine = guard_core::GuardMachine::new(Duration::from_secs(60), 3);
            let action = machine.on_shell_exit(ShellExit::Exited(1), Duration::from_secs(1));
            let module_ok = unsafe { GetModuleHandleW(None).is_ok() };
            let ok = module_ok && matches!(action, guard_core::Action::RestartShell { .. });
            std::process::exit(if ok { 0 } else { 1 });
        }
        "--status" => {
            attach_parent_console();
            let snap = collect_status();
            print!("{}", snap.format_report());
            return;
        }
        "--restore" => {
            attach_parent_console();
            let mut host = Win32GuardHost::new(false);
            let report = run_restore(&mut host);
            let msg = format!(
                "Kimpor Shell Restore ({}):\n\
                 - Via running guard  : {}\n\
                 - Winlogon\\Shell ok  : {}\n\
                 - Folder handlers ok : {}\n\
                 - Shell & Dock gone  : {}\n\
                 - Runtime ended      : {}\n\
                 - Explorer verified  : {}\n\
                 - Details            : {}\n",
                if report.ok { "OK" } else { "FAILED" },
                report.via_running_guard,
                report.registry_verified,
                report.folder_handlers_restored,
                report.shell_and_dock_stopped,
                report.runtime_verified_gone,
                report.explorer_verified,
                report.message,
            );
            print!("{msg}");
            if !has_attached_console() {
                let text = HSTRING::from(msg);
                let flags = if report.ok {
                    MB_OK | MB_ICONINFORMATION
                } else {
                    MB_OK | MB_ICONERROR
                };
                unsafe {
                    MessageBoxW(None, &text, w!("Kimpor Shell Guard"), flags);
                }
            }
            if !report.ok {
                std::process::exit(1);
            }
            return;
        }
        "--help" | "-h" => {
            attach_parent_console();
            println!(
                "kimpor-guard.exe [--restore | --status]\n\
                 \n\
                 (no args)   Run as Winlogon shell supervisor for kimpor-shell.exe\n\
                 --restore   Restore Windows Explorer cleanly (exits non-zero on failure)\n\
                 --status    Show current Winlogon Shell and running shell status"
            );
            return;
        }
        _ => {}
    }

    // Never allow a Rust panic inside the guard to leave the user with a black screen.
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let mut emergency = Win32GuardHost::new(false);
        emergency.log(&format!(
            "PANIC in kimpor-guard: {info}; forcing verified Explorer fallback"
        ));
        emergency.stop_shell_and_dock();
        emergency.signal_winlogon_ready();
        let _ = emergency.delete_user_shell_value();
        let _ = emergency.restore_folder_handlers();
        let _ = emergency.end_shell_app_runtime();
        let ok = emergency.launch_and_verify_explorer().unwrap_or(false);
        if !ok {
            emergency.show_recovery_window(&format!(
                "Kimpor Shell Guard panicked ({info}) and could not verify Explorer.\n\n\
                 Press Ctrl+Shift+Esc -> File -> Run new task -> cmd, then run:\n\
                 reg delete \"HKCU\\Software\\Microsoft\\Windows NT\\CurrentVersion\\Winlogon\" /v Shell /f\n\
                 explorer.exe"
            ));
        }
        prev_hook(info);
    }));

    spawn_session_watcher();

    let mut host = Win32GuardHost::new(true);
    let _ = run_guard(&mut host);
}

/// Hidden top-level window that listens for `WM_ENDSESSION` so normal logoff/shutdown never gets
/// mistaken for a shell crash loop.
fn spawn_session_watcher() {
    let _ = std::thread::Builder::new()
        .name("guard-session".into())
        .stack_size(64 << 10)
        .spawn(|| unsafe {
            let Ok(hinst) = GetModuleHandleW(None) else {
                return;
            };
            let class = WNDCLASSW {
                lpfnWndProc: Some(session_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: w!("KimporGuardSession"),
                ..Default::default()
            };
            RegisterClassW(&class);
            let _ = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("KimporGuardSession"),
                w!("KimporGuardSession"),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinst.into()),
                None,
            );
            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                DispatchMessageW(&msg);
            }
        });
}

unsafe extern "system" fn session_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    match msg {
        WM_QUERYENDSESSION => LRESULT(1),
        WM_ENDSESSION => {
            if wp.0 != 0 {
                SESSION_ENDING.store(true, Ordering::SeqCst);
            }
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

static CONSOLE_ATTACHED: AtomicBool = AtomicBool::new(false);

fn attach_parent_console() {
    unsafe {
        if AttachConsole(ATTACH_PARENT_PROCESS).is_ok() {
            CONSOLE_ATTACHED.store(true, Ordering::Relaxed);
        }
    }
}

fn has_attached_console() -> bool {
    CONSOLE_ATTACHED.load(Ordering::Relaxed)
}

struct Win32GuardHost {
    started: Instant,
    config_dir: PathBuf,
    log_path: PathBuf,
    spawned_runtime_pid: Option<u32>,
    restore_event: Option<HANDLE>,
    restore_done_event: Option<HANDLE>,
    restore_mutex: Option<HANDLE>,
}

impl Win32GuardHost {
    fn new(create_ipc: bool) -> Self {
        let dir = kimpor_common::config_dir();
        let _ = std::fs::create_dir_all(&dir);
        let (restore_event, restore_done_event) = if create_ipc {
            unsafe {
                let r = CreateEventW(None, true, false, &HSTRING::from(RESTORE_IPC_EVENT)).ok();
                let d = CreateEventW(None, true, false, &HSTRING::from(RESTORE_DONE_EVENT)).ok();
                if let Some(ev) = r {
                    let _ = ResetEvent(ev);
                }
                if let Some(ev) = d {
                    let _ = ResetEvent(ev);
                }
                (r, d)
            }
        } else {
            (None, None)
        };
        Self {
            started: Instant::now(),
            log_path: dir.join("guard.log"),
            config_dir: dir,
            spawned_runtime_pid: None,
            restore_event,
            restore_done_event,
            restore_mutex: None,
        }
    }
}

impl Drop for Win32GuardHost {
    fn drop(&mut self) {
        self.release_restore_lock();
        unsafe {
            if let Some(h) = self.restore_event.take() {
                let _ = CloseHandle(h);
            }
            if let Some(h) = self.restore_done_event.take() {
                let _ = CloseHandle(h);
            }
        }
    }
}

impl GuardHost for Win32GuardHost {
    fn now(&self) -> Duration {
        self.started.elapsed()
    }

    fn is_shift_held(&self) -> bool {
        unsafe {
            GetAsyncKeyState(VK_SHIFT.0 as i32) < 0
                || GetAsyncKeyState(VK_LSHIFT.0 as i32) < 0
                || GetAsyncKeyState(VK_RSHIFT.0 as i32) < 0
        }
    }

    fn is_session_ending(&self) -> bool {
        SESSION_ENDING.load(Ordering::Relaxed)
    }

    fn shell_exists(&self) -> bool {
        kimpor_common::sibling(kimpor_common::SHELL_EXE).is_some()
    }

    fn shell_window_owner(&self) -> ShellOwner {
        query_shell_window_owner()
    }

    fn shell_app_runtime_exists(&self) -> bool {
        shell_app_runtime_path().is_file()
    }

    fn darken_desktop_colour(&mut self) -> bool {
        set_session_desktop_colour(&self.config_dir)
    }

    fn mark_session_startup_run(&mut self) -> bool {
        write_volatile_startup_markers()
    }

    fn start_shell_app_runtime(&mut self) -> Result<bool, String> {
        if matches!(
            query_shell_window_owner(),
            ShellOwner::Explorer | ShellOwner::ShellAppRuntime
        ) {
            return Ok(false);
        }
        let path = shell_app_runtime_path();
        if !path.is_file() {
            return Ok(false);
        }
        let pid = spawn_detached_process(&path)?;
        self.spawned_runtime_pid = Some(pid);

        let deadline = Instant::now() + Duration::from_millis(RUNTIME_WAIT_MS);
        while Instant::now() < deadline {
            if query_shell_window_owner() == ShellOwner::ShellAppRuntime {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        Ok(true)
    }

    fn hide_shell_app_runtime_desktop(&mut self) -> bool {
        hide_runtime_shell_window()
    }

    fn end_shell_app_runtime(&mut self) -> bool {
        let mut ended = terminate_shell_app_runtime_owner();
        if let Some(pid) = self.spawned_runtime_pid.take() {
            if terminate_if_shell_app_runtime_pid(pid) {
                ended = true;
            }
        }
        ended
    }

    fn stop_shell_and_dock(&mut self) -> bool {
        // Ask running Kimpor's Dock to quit cleanly first.
        if let Some(dock) = kimpor_common::sibling(kimpor_common::DOCK_EXE) {
            let _ = std::process::Command::new(dock).arg("--quit").spawn();
        }
        let targets = find_shell_and_dock_windows();
        for &(hwnd, _) in &targets {
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        let mut pids: Vec<u32> = targets.into_iter().map(|(_, pid)| pid).collect();
        pids.sort_unstable();
        pids.dedup();
        for pid in pids {
            if pid == 0 || pid == std::process::id() {
                continue;
            }
            unsafe {
                if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, false, pid) {
                    if WaitForSingleObject(h, 2_500) != WAIT_OBJECT_0 {
                        let _ = TerminateProcess(h, 1);
                        let _ = WaitForSingleObject(h, 2_000);
                    }
                    let _ = CloseHandle(h);
                }
            }
        }
        // Verify neither kimpor-shell.exe nor kimpors-dock.exe still owns any window (S7).
        let deadline = Instant::now() + Duration::from_millis(1_000);
        while !self.shell_and_dock_stopped() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
        self.shell_and_dock_stopped()
    }

    fn shell_and_dock_stopped(&self) -> bool {
        find_shell_and_dock_windows().is_empty()
    }

    fn spawn_and_supervise_shell(&mut self) -> ShellExit {
        let Some(shell_path) = kimpor_common::sibling(kimpor_common::SHELL_EXE) else {
            return ShellExit::SpawnFailed;
        };

        let ready_name = format!("Local\\KimporShellReady-{}", std::process::id());
        let ready_event = unsafe {
            let Ok(h) = CreateEventW(None, true, false, &HSTRING::from(&ready_name)) else {
                return ShellExit::WaitFailed;
            };
            let _ = ResetEvent(h);
            h
        };

        // Pass ready event name via child process environment.
        let mut child = match std::process::Command::new(&shell_path)
            .env(READY_EVENT_ENV, &ready_name)
            .spawn()
        {
            Ok(c) => c,
            Err(_) => {
                unsafe {
                    let _ = CloseHandle(ready_event);
                }
                return ShellExit::SpawnFailed;
            }
        };

        let child_pid = child.id();
        let proc_handle = unsafe {
            let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_TERMINATE, false, child_pid)
            else {
                let _ = child.kill();
                let _ = child.wait();
                let _ = CloseHandle(ready_event);
                return ShellExit::WaitFailed;
            };
            h
        };

        // Phase 1: bounded startup readiness wait (max 15s).
        let ready_deadline = Instant::now() + Duration::from_millis(SHELL_READY_TIMEOUT_MS);
        let mut is_ready = false;
        while !is_ready {
            if SESSION_ENDING.load(Ordering::Relaxed) {
                unsafe {
                    let _ = CloseHandle(proc_handle);
                    let _ = CloseHandle(ready_event);
                }
                return ShellExit::SessionEnding;
            }
            let rem = ready_deadline
                .saturating_duration_since(Instant::now())
                .as_millis()
                .min(500) as u32;
            if rem == 0 {
                // Startup timed out: kill hung/blank shell and count as crash!
                let _ = child.kill();
                let _ = child.wait();
                unsafe {
                    let _ = CloseHandle(proc_handle);
                    let _ = CloseHandle(ready_event);
                }
                return ShellExit::StartupTimeout;
            }

            let mut handles = vec![proc_handle, ready_event];
            let restore_idx = self.restore_event.map(|h| {
                handles.push(h);
                handles.len() - 1
            });
            let w = unsafe { WaitForMultipleObjects(&handles, false, rem) };
            if w == WAIT_OBJECT_0 {
                let code = child.wait().ok().and_then(|s| s.code()).unwrap_or(1) as u32;
                unsafe {
                    let _ = CloseHandle(proc_handle);
                    let _ = CloseHandle(ready_event);
                }
                return if SESSION_ENDING.load(Ordering::Relaxed) {
                    ShellExit::SessionEnding
                } else {
                    ShellExit::Exited(code)
                };
            } else if w == WAIT_EVENT(WAIT_OBJECT_0.0 + 1) {
                is_ready = true;
            } else if restore_idx.is_some_and(|i| w == WAIT_EVENT(WAIT_OBJECT_0.0 + i as u32)) {
                let _ = child.kill();
                let _ = child.wait();
                unsafe {
                    let _ = CloseHandle(proc_handle);
                    let _ = CloseHandle(ready_event);
                }
                return ShellExit::RestoreRequested;
            } else if w == WAIT_FAILED {
                let _ = child.kill();
                let _ = child.wait();
                unsafe {
                    let _ = CloseHandle(proc_handle);
                    let _ = CloseHandle(ready_event);
                }
                return ShellExit::WaitFailed;
            }
        }

        unsafe {
            let _ = CloseHandle(ready_event);
        }

        // Phase 2: bounded health/responsiveness loop watching process exit, restore IPC, and hangs.
        let mut hung_strikes = 0u32;
        loop {
            if SESSION_ENDING.load(Ordering::Relaxed) {
                unsafe {
                    let _ = CloseHandle(proc_handle);
                }
                return ShellExit::SessionEnding;
            }
            let mut handles = vec![proc_handle];
            let restore_idx = self.restore_event.map(|h| {
                handles.push(h);
                handles.len() - 1
            });
            let w = unsafe { WaitForMultipleObjects(&handles, false, HEALTH_POLL_MS) };
            if w == WAIT_OBJECT_0 {
                let code = child.wait().ok().and_then(|s| s.code()).unwrap_or(1) as u32;
                unsafe {
                    let _ = CloseHandle(proc_handle);
                }
                return if SESSION_ENDING.load(Ordering::Relaxed) {
                    ShellExit::SessionEnding
                } else {
                    ShellExit::Exited(code)
                };
            } else if restore_idx.is_some_and(|i| w == WAIT_EVENT(WAIT_OBJECT_0.0 + i as u32)) {
                let _ = child.kill();
                let _ = child.wait();
                unsafe {
                    let _ = CloseHandle(proc_handle);
                }
                return ShellExit::RestoreRequested;
            } else if w == WAIT_TIMEOUT {
                if !is_shell_responsive(child_pid) {
                    hung_strikes += 1;
                    if hung_strikes >= HUNG_STRIKES_LIMIT {
                        let _ = child.kill();
                        let _ = child.wait();
                        unsafe {
                            let _ = CloseHandle(proc_handle);
                        }
                        return ShellExit::Hung;
                    }
                } else {
                    hung_strikes = 0;
                }
            } else {
                let _ = child.kill();
                let _ = child.wait();
                unsafe {
                    let _ = CloseHandle(proc_handle);
                }
                return ShellExit::WaitFailed;
            }
        }
    }

    fn signal_winlogon_ready(&mut self) {
        signal_winlogon_events();
    }

    fn delete_user_shell_value(&mut self) -> Result<bool, String> {
        // Prefer restoring exact saved Original from install-state.json (S2); keep backup intact!
        if let Some(state) = load_install_state(&self.config_dir) {
            if let Some(entry) = state
                .registry_entries
                .iter()
                .find(|e| is_winlogon_shell_entry(e))
            {
                let mut backend = Win32HkcuBackend;
                return restore_state_entry(&mut backend, entry);
            }
        }
        delete_hkcu_shell_value_if_kimpor()
    }

    fn user_shell_value_points_to_kimpor(&self) -> bool {
        read_reg_shell(HKEY_CURRENT_USER)
            .is_some_and(|v| v.to_ascii_lowercase().contains("kimpor-guard.exe"))
    }

    fn restore_folder_handlers(&mut self) -> Result<(), String> {
        // Prefer restoring exact saved Originals from install-state.json (S2); keep backup intact!
        if let Some(state) = load_install_state(&self.config_dir) {
            let mut backend = Win32HkcuBackend;
            let mut errors = Vec::new();
            for entry in state
                .registry_entries
                .iter()
                .filter(|e| !is_winlogon_shell_entry(e))
            {
                if let Err(e) = restore_state_entry(&mut backend, entry) {
                    errors.push(e);
                }
            }
            if !errors.is_empty() {
                return Err(errors.join("; "));
            }
            return Ok(());
        }
        restore_kimpor_folder_handlers()
    }

    fn folder_handlers_point_to_kimpor(&self) -> bool {
        for cmd_key in [
            r"Software\Classes\Folder\shell\open\command",
            r"Software\Classes\Directory\shell\open\command",
            r"Software\Classes\Drive\shell\open\command",
        ] {
            if read_hkcu_string(cmd_key, "")
                .as_deref()
                .is_some_and(|v| v.to_ascii_lowercase().contains("kimpors-dock.exe\" --explorer"))
            {
                return true;
            }
        }
        false
    }

    fn acquire_restore_lock(&mut self) -> bool {
        if self.restore_mutex.is_some() {
            return true;
        }
        unsafe {
            let Ok(m) = CreateMutexW(
                None,
                false,
                &HSTRING::from(RESTORE_IN_PROGRESS_MUTEX),
            ) else {
                return true;
            };
            let w = WaitForSingleObject(m, 0);
            if w == WAIT_OBJECT_0 || w == WAIT_ABANDONED {
                self.restore_mutex = Some(m);
                true
            } else {
                let _ = CloseHandle(m);
                false
            }
        }
    }

    fn release_restore_lock(&mut self) {
        if let Some(m) = self.restore_mutex.take() {
            unsafe {
                let _ = ReleaseMutex(m);
                let _ = CloseHandle(m);
            }
        }
    }

    fn launch_and_verify_explorer(&mut self) -> Result<bool, String> {
        if query_shell_window_owner() == ShellOwner::Explorer {
            return Ok(true);
        }
        let _ = spawn_detached_process(&explorer_exe_path())?;
        let deadline = Instant::now() + Duration::from_millis(EXPLORER_VERIFY_MS);
        while Instant::now() < deadline {
            if query_shell_window_owner() == ShellOwner::Explorer {
                return Ok(true);
            }
            std::thread::sleep(Duration::from_millis(150));
        }
        Ok(query_shell_window_owner() == ShellOwner::Explorer)
    }

    fn signal_restore_done(&mut self) {
        if let Some(ev) = self.restore_done_event {
            unsafe {
                let _ = SetEvent(ev);
            }
        }
    }

    fn request_running_guard_restore(&mut self) -> RestoreIpcResult {
        unsafe {
            let Ok(req) = OpenEventW(
                EVENT_MODIFY_STATE,
                false,
                &HSTRING::from(RESTORE_IPC_EVENT),
            ) else {
                return RestoreIpcResult::NoRunningGuard;
            };
            let done = OpenEventW(
                SYNCHRONIZATION_SYNCHRONIZE | EVENT_MODIFY_STATE,
                false,
                &HSTRING::from(RESTORE_DONE_EVENT),
            )
            .ok();
            // Do not reset DONE if a recovery is already actively holding the mutex (S7).
            if !is_restore_mutex_held() {
                if let Some(d) = done {
                    let _ = ResetEvent(d);
                }
            }
            let set_res = SetEvent(req);
            let _ = CloseHandle(req);
            if set_res.is_err() {
                if let Some(d) = done {
                    let _ = CloseHandle(d);
                }
                return RestoreIpcResult::Failed(
                    "failed to signal running guard restore event".into(),
                );
            }
            if let Some(d) = done {
                let waited = WaitForSingleObject(d, 15_000);
                if waited == WAIT_OBJECT_0 {
                    let _ = CloseHandle(d);
                    return RestoreIpcResult::Completed;
                }
                // Check if the running guard is actively executing recovery (mutex held - S7).
                if is_restore_mutex_held() {
                    let extra = WaitForSingleObject(d, 20_000);
                    let _ = CloseHandle(d);
                    if extra == WAIT_OBJECT_0 {
                        return RestoreIpcResult::Completed;
                    }
                    return RestoreIpcResult::InProgressTimedOut;
                }
                let _ = CloseHandle(d);
                return RestoreIpcResult::Failed(
                    "timed out waiting for running guard to complete restore".into(),
                );
            }
            std::thread::sleep(Duration::from_secs(2));
            RestoreIpcResult::Completed
        }
    }

    fn show_recovery_window(&mut self, details: &str) {
        let text = HSTRING::from(details);
        unsafe {
            MessageBoxW(
                None,
                &text,
                w!("Kimpor Shell Recovery"),
                MB_OK | MB_ICONERROR | MB_SYSTEMMODAL,
            );
        }
    }

    fn sleep(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }

    fn log(&mut self, msg: &str) {
        if let Ok(mut f) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.log_path)
        {
            let secs = self.started.elapsed().as_secs_f64();
            let _ = writeln!(f, "[+{secs:8.3}s] {msg}");
        }
    }
}

/// Checks whether the running shell's `KimporShellHost` window responds to `WM_NULL` within 1.5s
/// and is not flagged hung by DWM/User32.
fn is_shell_responsive(shell_pid: u32) -> bool {
    unsafe {
        let Ok(hwnd) = FindWindowW(kimpor_common::SHELL_WINDOW_CLASS, PCWSTR::null()) else {
            return false;
        };
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid != shell_pid {
            return false;
        }
        if IsHungAppWindow(hwnd).as_bool() {
            return false;
        }
        let mut res = 0usize;
        SendMessageTimeoutW(
            hwnd,
            WM_NULL,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            1_500,
            Some(&mut res),
        )
        .0 != 0
    }
}

fn process_image_name(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            h,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(h);
        if !ok {
            return None;
        }
        let path = PathBuf::from(String::from_utf16_lossy(&buf[..len as usize]));
        path.file_name().map(|n| n.to_string_lossy().into_owned())
    }
}

fn query_shell_window_owner() -> ShellOwner {
    unsafe {
        let hwnd = GetShellWindow();
        if hwnd.is_invalid() {
            return ShellOwner::None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let name = process_image_name(pid);
        ShellOwner::from_image_name(name.as_deref())
    }
}

fn set_session_desktop_colour(config_dir: &Path) -> bool {
    let saved = std::fs::read_to_string(config_dir.join("desktop-colour.txt"))
        .ok()
        .and_then(|s| {
            let parts: Vec<u32> = s
                .split_whitespace()
                .filter_map(|p| p.parse::<u8>().ok().map(u32::from))
                .collect();
            (parts.len() == 3).then(|| parts[0] | (parts[1] << 8) | (parts[2] << 16))
        });
    let elem = [COLOR_BACKGROUND.0];
    let col = [COLORREF(saved.unwrap_or(0))];
    unsafe { SetSysColors(1, elem.as_ptr(), col.as_ptr()).is_ok() }
}

fn write_volatile_startup_markers() -> bool {
    let mut session_id = 0u32;
    unsafe {
        if ProcessIdToSessionId(std::process::id(), &mut session_id).is_err() {
            return false;
        }
        let mut ok = true;
        for marker in STARTUP_MARKERS {
            let subkey = HSTRING::from(startup_marker_path(session_id, marker));
            let mut key = HKEY::default();
            if RegCreateKeyExW(
                HKEY_CURRENT_USER,
                &subkey,
                None,
                PCWSTR::null(),
                REG_OPTION_VOLATILE,
                KEY_WRITE,
                None,
                &mut key,
                None,
            ) == ERROR_SUCCESS
            {
                let _ = RegCloseKey(key);
            } else {
                ok = false;
            }
        }
        ok
    }
}

fn hide_runtime_shell_window() -> bool {
    unsafe {
        let hwnd = GetShellWindow();
        if hwnd.is_invalid() || !IsWindowVisible(hwnd).as_bool() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let is_runtime = process_image_name(pid)
            .is_some_and(|n| n.eq_ignore_ascii_case("ShellAppRuntime.exe"));
        if !is_runtime {
            return false;
        }
        ShowWindowAsync(hwnd, SW_HIDE).as_bool()
    }
}

fn terminate_shell_app_runtime_owner() -> bool {
    unsafe {
        let hwnd = GetShellWindow();
        if hwnd.is_invalid() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        terminate_if_shell_app_runtime_pid(pid)
    }
}

fn terminate_if_shell_app_runtime_pid(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let is_runtime = process_image_name(pid)
        .is_some_and(|n| n.eq_ignore_ascii_case("ShellAppRuntime.exe"));
    if !is_runtime {
        return false;
    }
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, false, pid) else {
            return false;
        };
        let ended = TerminateProcess(h, 1).is_ok();
        if ended {
            let _ = WaitForSingleObject(h, 2_000);
        }
        let _ = CloseHandle(h);
        ended
    }
}

fn signal_winlogon_events() {
    for name in [
        w!("ShellReadyEvent"),
        w!("ShellDesktopSwitchEvent"),
        w!("msgina: ShellReadyEvent"),
    ] {
        unsafe {
            if let Ok(h) = OpenEventW(EVENT_MODIFY_STATE, false, name) {
                let _ = SetEvent(h);
                let _ = CloseHandle(h);
            }
        }
    }
}

/// Deletes `HKCU\...\Winlogon\Shell` ONLY if it still points to `kimpor-guard.exe` (never deletes
/// a third-party shell the user switched to later).
fn delete_hkcu_shell_value_if_kimpor() -> Result<bool, String> {
    let Some(cur) = read_reg_shell(HKEY_CURRENT_USER) else {
        return Ok(false);
    };
    if !cur.to_lowercase().contains("kimpor-guard.exe") {
        return Ok(false);
    }
    unsafe {
        let mut key = HKEY::default();
        let open_err = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            WINLOGON_SUBKEY,
            Some(0),
            KEY_SET_VALUE | KEY_QUERY_VALUE,
            &mut key,
        );
        if open_err == ERROR_FILE_NOT_FOUND {
            return Ok(false);
        }
        if open_err != ERROR_SUCCESS {
            return Err(format!("RegOpenKeyExW failed: {}", open_err.0));
        }
        let del_err = RegDeleteValueW(key, SHELL_VALUE);
        let _ = RegCloseKey(key);
        if del_err == ERROR_SUCCESS {
            Ok(true)
        } else if del_err == ERROR_FILE_NOT_FOUND {
            Ok(false)
        } else {
            Err(format!("RegDeleteValueW failed: {}", del_err.0))
        }
    }
}

/// Removes Kimpor-owned HKCU folder/directory/drive open command & DelegateExecute overrides
/// during automatic fallback or `--restore`, touching ONLY keys currently pointing to
/// Kimpor's Explorer.
fn restore_kimpor_folder_handlers() -> Result<(), String> {
    for (verb_key, cmd_key) in [
        (None, r"Software\Classes\Folder\shell\open\command"),
        (
            Some(r"Software\Classes\Directory\shell"),
            r"Software\Classes\Directory\shell\open\command",
        ),
        (
            Some(r"Software\Classes\Drive\shell"),
            r"Software\Classes\Drive\shell\open\command",
        ),
    ] {
        let cmd_val = read_hkcu_string(cmd_key, "");
        if cmd_val
            .as_deref()
            .is_some_and(|v| v.to_lowercase().contains("kimpors-dock.exe\" --explorer"))
        {
            delete_hkcu_value(cmd_key, "")?;
            // Only remove DelegateExecute if it is the empty string override we wrote.
            if read_hkcu_string(cmd_key, "DelegateExecute").as_deref() == Some("") {
                delete_hkcu_value(cmd_key, "DelegateExecute")?;
            }
            if let Some(vk) = verb_key {
                if read_hkcu_string(vk, "").as_deref() == Some("open") {
                    delete_hkcu_value(vk, "")?;
                }
            }
        }
    }
    Ok(())
}

fn read_hkcu_string(subkey: &str, value: &str) -> Option<String> {
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            &HSTRING::from(subkey),
            Some(0),
            KEY_QUERY_VALUE,
            &mut key,
        ) != ERROR_SUCCESS
        {
            return None;
        }
        let val_h = HSTRING::from(value);
        let val_ptr = if value.is_empty() {
            PCWSTR::null()
        } else {
            PCWSTR(val_h.as_ptr())
        };
        let mut kind = REG_VALUE_TYPE::default();
        let mut bytes = 0u32;
        let ok = RegQueryValueExW(key, val_ptr, None, Some(&mut kind), None, Some(&mut bytes))
            == ERROR_SUCCESS
            && (kind == REG_SZ || kind == REG_EXPAND_SZ);
        if !ok {
            let _ = RegCloseKey(key);
            return None;
        }
        if bytes < 2 {
            let _ = RegCloseKey(key);
            return Some(String::new());
        }
        let mut buf = vec![0u16; (bytes as usize + 1) / 2];
        let mut size = (buf.len() * 2) as u32;
        let res = RegQueryValueExW(
            key,
            val_ptr,
            None,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        );
        let _ = RegCloseKey(key);
        if res != ERROR_SUCCESS {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]))
    }
}

fn delete_hkcu_value(subkey: &str, value: &str) -> Result<(), String> {
    unsafe {
        let mut key = HKEY::default();
        let err = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            &HSTRING::from(subkey),
            Some(0),
            KEY_SET_VALUE,
            &mut key,
        );
        if err == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        if err != ERROR_SUCCESS {
            return Err(format!("RegOpenKeyExW({subkey}) failed: {}", err.0));
        }
        let val_h = HSTRING::from(value);
        let val_ptr = if value.is_empty() {
            PCWSTR::null()
        } else {
            PCWSTR(val_h.as_ptr())
        };
        let del = RegDeleteValueW(key, val_ptr);
        let _ = RegCloseKey(key);
        if del == ERROR_SUCCESS || del == ERROR_FILE_NOT_FOUND {
            Ok(())
        } else {
            Err(format!("RegDeleteValueW({subkey}\\{value}) failed: {}", del.0))
        }
    }
}

fn read_reg_shell(root: HKEY) -> Option<String> {
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(root, WINLOGON_SUBKEY, Some(0), KEY_QUERY_VALUE, &mut key) != ERROR_SUCCESS
        {
            return None;
        }
        let mut kind = REG_VALUE_TYPE::default();
        let mut bytes = 0u32;
        let ok = RegQueryValueExW(key, SHELL_VALUE, None, Some(&mut kind), None, Some(&mut bytes))
            == ERROR_SUCCESS
            && (kind == REG_SZ || kind == REG_EXPAND_SZ)
            && bytes >= 2;
        if !ok {
            let _ = RegCloseKey(key);
            return None;
        }
        let mut buf = vec![0u16; (bytes as usize + 1) / 2];
        let mut size = (buf.len() * 2) as u32;
        let res = RegQueryValueExW(
            key,
            SHELL_VALUE,
            None,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        );
        let _ = RegCloseKey(key);
        if res != ERROR_SUCCESS {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]))
    }
}

fn explorer_exe_path() -> PathBuf {
    let mut buf = [0u16; 512];
    let n = unsafe { GetWindowsDirectoryW(Some(&mut buf)) } as usize;
    let win_dir = if n > 0 && n <= buf.len() {
        String::from_utf16_lossy(&buf[..n])
    } else {
        std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string())
    };
    PathBuf::from(win_dir).join("explorer.exe")
}

fn shell_app_runtime_path() -> PathBuf {
    let mut buf = [0u16; 512];
    let n = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
    let sys_dir = if n > 0 && n <= buf.len() {
        String::from_utf16_lossy(&buf[..n])
    } else {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
        format!(r"{root}\System32")
    };
    PathBuf::from(sys_dir).join("ShellAppRuntime.exe")
}

fn spawn_detached_process(path: &Path) -> Result<u32, String> {
    let app = HSTRING::from(path.as_os_str());
    let mut cmd: Vec<u16> = format!("\"{}\"", path.display())
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let si = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();
    unsafe {
        CreateProcessW(
            PCWSTR(app.as_ptr()),
            Some(PWSTR(cmd.as_mut_ptr())),
            None,
            None,
            false,
            PROCESS_CREATION_FLAGS(0),
            None,
            None,
            &si,
            &mut pi,
        )
        .map_err(|e| format!("CreateProcessW({}) failed: {e}", path.display()))?;
        let pid = pi.dwProcessId;
        let _ = CloseHandle(pi.hThread);
        let _ = CloseHandle(pi.hProcess);
        Ok(pid)
    }
}

fn collect_status() -> StatusSnapshot {
    let tb = kimpor_common::read_taskbar(&kimpor_common::config_dir());
    StatusSnapshot {
        hkcu_shell: read_reg_shell(HKEY_CURRENT_USER),
        hklm_shell: read_reg_shell(HKEY_LOCAL_MACHINE),
        shell_binary_present: kimpor_common::sibling(kimpor_common::SHELL_EXE).is_some(),
        kimpor_shell_running: kimpor_common::shell_running(),
        shell_window_owner: query_shell_window_owner(),
        configured_taskbar: match tb {
            kimpor_common::Taskbar::Windows11 => "windows11",
            kimpor_common::Taskbar::Kimpor => "kimpor",
        },
    }
}

/// Checks if another recovery/restore currently holds `RESTORE_IN_PROGRESS_MUTEX` (S7).
fn is_restore_mutex_held() -> bool {
    unsafe {
        let Ok(m) = OpenMutexW(
            SYNCHRONIZATION_SYNCHRONIZE,
            false,
            &HSTRING::from(RESTORE_IN_PROGRESS_MUTEX),
        ) else {
            return false;
        };
        let w = WaitForSingleObject(m, 0);
        if w == WAIT_OBJECT_0 || w == WAIT_ABANDONED {
            let _ = ReleaseMutex(m);
            let _ = CloseHandle(m);
            false
        } else {
            let _ = CloseHandle(m);
            true
        }
    }
}

/// Enumerates all windows owned by `kimpor-shell.exe` or the dock (including hidden
/// host/message windows) so `stop_shell_and_dock` can verify both actually exited (S7).
/// The file manager runs from the dock's program too and must be left running: a restore must
/// never cut off a copy or move that is in progress.
fn find_shell_and_dock_windows() -> Vec<(HWND, u32)> {
    let mut found: Vec<(HWND, u32)> = Vec::new();
    unsafe {
        if let Ok(h) = FindWindowW(kimpor_common::SHELL_WINDOW_CLASS, PCWSTR::null()) {
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid != 0 && pid != std::process::id() {
                found.push((h, pid));
            }
        }
        if let Ok(h) = FindWindowW(w!("KimporsDock"), w!("KimporsDockMain")) {
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid != 0 && pid != std::process::id() {
                found.push((h, pid));
            }
        }
        unsafe extern "system" fn enum_cb(hwnd: HWND, lp: LPARAM) -> windows::core::BOOL {
            let list = &mut *(lp.0 as *mut Vec<(HWND, u32)>);
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid != 0 && pid != std::process::id() {
                if let Some(name) = process_image_name(pid) {
                    if name.eq_ignore_ascii_case(kimpor_common::SHELL_EXE)
                        || name.eq_ignore_ascii_case(kimpor_common::DOCK_EXE)
                    {
                        if !list.iter().any(|&(h, _)| h == hwnd) {
                            list.push((hwnd, pid));
                        }
                    }
                }
            }
            windows::core::BOOL(1)
        }
        let _ = EnumWindows(Some(enum_cb), LPARAM(&mut found as *mut _ as isize));
    }
    let file_managers = file_manager_pids();
    found.retain(|(_, pid)| !file_managers.contains(pid));
    found
}

/// Processes that own a Kimpor's Explorer window.
fn file_manager_pids() -> Vec<u32> {
    let mut pids = Vec::new();
    let mut after = None;
    unsafe {
        while let Ok(h) = FindWindowExW(None, after, w!("KimporExplorerMainWindow"), PCWSTR::null()) {
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            pids.push(pid);
            after = Some(h);
        }
    }
    pids
}

fn load_install_state(config_dir: &Path) -> Option<guard_core::InstallStateRecord> {
    let text = std::fs::read_to_string(config_dir.join("install-state.json")).ok()?;
    parse_install_state_json(&text).ok()
}

struct Win32HkcuBackend;

impl RegistryBackend for Win32HkcuBackend {
    fn read_value(&self, subkey: &str, value_name: &str) -> Option<(RegValueKind, RegValueData)> {
        unsafe {
            let mut key = HKEY::default();
            if RegOpenKeyExW(
                HKEY_CURRENT_USER,
                &HSTRING::from(subkey),
                Some(0),
                KEY_QUERY_VALUE,
                &mut key,
            ) != ERROR_SUCCESS
            {
                return None;
            }
            let val_h = HSTRING::from(value_name);
            let val_ptr = if value_name.is_empty() {
                PCWSTR::null()
            } else {
                PCWSTR(val_h.as_ptr())
            };
            let mut kind = REG_VALUE_TYPE::default();
            let mut bytes = 0u32;
            if RegQueryValueExW(key, val_ptr, None, Some(&mut kind), None, Some(&mut bytes))
                != ERROR_SUCCESS
            {
                let _ = RegCloseKey(key);
                return None;
            }
            let mut raw = vec![0u8; bytes as usize];
            let mut size = bytes;
            let res = RegQueryValueExW(
                key,
                val_ptr,
                None,
                Some(&mut kind),
                if bytes > 0 { Some(raw.as_mut_ptr()) } else { None },
                Some(&mut size),
            );
            let _ = RegCloseKey(key);
            if res != ERROR_SUCCESS {
                return None;
            }
            raw.truncate(size as usize);
            match kind {
                REG_SZ | REG_EXPAND_SZ => {
                    let u16s: Vec<u16> = raw
                        .chunks_exact(2)
                        .map(|c| u16::from_le_bytes([c[0], c[1]]))
                        .collect();
                    let len = u16s.iter().position(|&c| c == 0).unwrap_or(u16s.len());
                    let s = String::from_utf16_lossy(&u16s[..len]);
                    let k = if kind == REG_EXPAND_SZ {
                        RegValueKind::ExpandString
                    } else {
                        RegValueKind::String
                    };
                    Some((k, RegValueData::String(s)))
                }
                REG_DWORD if raw.len() >= 4 => {
                    let n = u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]);
                    Some((RegValueKind::DWord, RegValueData::DWord(n)))
                }
                REG_BINARY => Some((RegValueKind::Binary, RegValueData::BinaryBase64(b64_encode(&raw)))),
                _ => None,
            }
        }
    }

    fn write_value(
        &mut self,
        subkey: &str,
        value_name: &str,
        kind: &RegValueKind,
        value: &RegValueData,
    ) -> Result<(), String> {
        unsafe {
            let mut key = HKEY::default();
            let err = RegCreateKeyExW(
                HKEY_CURRENT_USER,
                &HSTRING::from(subkey),
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut key,
                None,
            );
            if err != ERROR_SUCCESS {
                return Err(format!("RegCreateKeyExW({subkey}) failed: {}", err.0));
            }
            let val_h = HSTRING::from(value_name);
            let val_ptr = if value_name.is_empty() {
                PCWSTR::null()
            } else {
                PCWSTR(val_h.as_ptr())
            };
            let set_res = match (kind, value) {
                (RegValueKind::String | RegValueKind::ExpandString, RegValueData::String(s)) => {
                    let wide: Vec<u16> = s.encode_utf16().chain(std::iter::once(0)).collect();
                    let bytes: Vec<u8> = wide.iter().flat_map(|w| w.to_le_bytes()).collect();
                    let rk = if *kind == RegValueKind::ExpandString {
                        REG_EXPAND_SZ
                    } else {
                        REG_SZ
                    };
                    RegSetValueExW(key, val_ptr, Some(0), rk, Some(&bytes))
                }
                (RegValueKind::DWord, RegValueData::DWord(n)) => {
                    let bytes = n.to_le_bytes();
                    RegSetValueExW(key, val_ptr, Some(0), REG_DWORD, Some(&bytes))
                }
                (RegValueKind::Binary, RegValueData::BinaryBase64(b64)) => {
                    let bytes = b64_decode(b64).ok_or_else(|| "invalid base64 in install-state".to_string())?;
                    RegSetValueExW(key, val_ptr, Some(0), REG_BINARY, Some(&bytes))
                }
                _ => {
                    let _ = RegCloseKey(key);
                    return Err("mismatched registry value kind and data".into());
                }
            };
            let _ = RegCloseKey(key);
            if set_res == ERROR_SUCCESS {
                Ok(())
            } else {
                Err(format!("RegSetValueExW({subkey}\\{value_name}) failed: {}", set_res.0))
            }
        }
    }

    fn delete_value(&mut self, subkey: &str, value_name: &str) -> Result<(), String> {
        delete_hkcu_value(subkey, value_name)
    }
}

fn b64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = if chunk.len() > 1 { chunk[1] as u32 } else { 0 };
        let b2 = if chunk.len() > 2 { chunk[2] as u32 } else { 0 };
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 { TABLE[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(n & 63) as usize] as char } else { '=' });
    }
    out
}

fn b64_decode(s: &str) -> Option<Vec<u8>> {
    fn val(b: u8) -> Option<u32> {
        match b {
            b'A'..=b'Z' => Some((b - b'A') as u32),
            b'a'..=b'z' => Some((b - b'a' + 26) as u32),
            b'0'..=b'9' => Some((b - b'0' + 52) as u32),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let clean: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if clean.len() % 4 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(clean.len() / 4 * 3);
    for chunk in clean.chunks_exact(4) {
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        let c = if chunk[2] == b'=' { 0 } else { val(chunk[2])? };
        let d = if chunk[3] == b'=' { 0 } else { val(chunk[3])? };
        let n = (a << 18) | (b << 12) | (c << 6) | d;
        out.push(((n >> 16) & 0xFF) as u8);
        if chunk[2] != b'=' {
            out.push(((n >> 8) & 0xFF) as u8);
        }
        if chunk[3] != b'=' {
            out.push((n & 0xFF) as u8);
        }
    }
    Some(out)
}
