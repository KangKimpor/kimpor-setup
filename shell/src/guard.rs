//! `kimpor-guard.exe` — tiny, dependency-light shell supervisor launched by Winlogon.
//!
//! Prepares Windows 11's `ShellAppRuntime.exe` (for Store/UWP apps and `ms-settings:`) with
//! volatile startup markers so it leaves Run/Startup execution to `kimpor-shell.exe`, hides its
//! solid-colour desktop window, launches and supervises `kimpor-shell.exe`, and guarantees
//! `ShellAppRuntime.exe` is ended and `HKCU\...\Winlogon\Shell` is deleted BEFORE launching
//! `explorer.exe` on every fallback or `--restore` path.
//!
//! CLI:
//!   kimpor-guard.exe              Run as Winlogon shell supervisor
//!   kimpor-guard.exe --restore    Delete HKCU Winlogon\Shell, end ShellAppRuntime if owning the
//!                                 shell window, and start explorer.exe if Explorer isn't active
//!   kimpor-guard.exe --status     Print current Winlogon\Shell and Kimpor shell status

#![windows_subsystem = "windows"]

mod guard_core;

use guard_core::{
    run_guard, run_restore, startup_marker_path, GuardHost, ShellExit, ShellOwner, StatusSnapshot,
    STARTUP_MARKERS,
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

static SESSION_ENDING: AtomicBool = AtomicBool::new(false);

fn main() {
    let arg = std::env::args().nth(1).unwrap_or_default();
    match arg.as_str() {
        "--status" => {
            attach_parent_console();
            let snap = collect_status();
            print!("{}", snap.format_report());
            return;
        }
        "--restore" => {
            attach_parent_console();
            let mut host = Win32GuardHost::new();
            let report = run_restore(&mut host);
            let msg = format!(
                "Kimpor Shell Restore:\n\
                 - HKCU Winlogon\\Shell deleted: {}{}\n\
                 - ShellAppRuntime ended: {}\n\
                 - Explorer launched: {}{}\n",
                report.value_deleted,
                report
                    .delete_error
                    .as_deref()
                    .map(|e| format!(" (error: {e})"))
                    .unwrap_or_default(),
                report.shell_app_runtime_ended,
                report.explorer_launched,
                report
                    .launch_error
                    .as_deref()
                    .map(|e| format!(" (error: {e})"))
                    .unwrap_or_default(),
            );
            print!("{msg}");
            if !has_attached_console() {
                let text = HSTRING::from(msg);
                unsafe {
                    MessageBoxW(
                        None,
                        &text,
                        w!("Kimpor Shell Guard"),
                        MB_OK | MB_ICONINFORMATION,
                    );
                }
            }
            return;
        }
        "--help" | "-h" => {
            attach_parent_console();
            println!(
                "kimpor-guard.exe [--restore | --status]\n\
                 \n\
                 (no args)   Run as Winlogon shell supervisor for kimpor-shell.exe\n\
                 --restore   Remove HKCU Winlogon\\Shell, end ShellAppRuntime, and start explorer.exe\n\
                 --status    Show current Winlogon Shell and running shell status"
            );
            return;
        }
        _ => {}
    }

    // Never allow a Rust panic inside the guard to leave the user with a black screen.
    let prev_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let mut emergency = Win32GuardHost::new();
        emergency.log(&format!(
            "PANIC in kimpor-guard: {info}; forcing Explorer fallback"
        ));
        emergency.signal_winlogon_ready();
        let _ = emergency.delete_user_shell_value();
        let _ = emergency.end_shell_app_runtime();
        let _ = emergency.launch_explorer();
        prev_hook(info);
    }));

    spawn_session_watcher();

    let mut host = Win32GuardHost::new();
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
}

impl Win32GuardHost {
    fn new() -> Self {
        let dir = kimpor_common::config_dir();
        let _ = std::fs::create_dir_all(&dir);
        Self {
            started: Instant::now(),
            log_path: dir.join("guard.log"),
            config_dir: dir,
            spawned_runtime_pid: None,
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

    fn spawn_and_wait_shell(&mut self) -> ShellExit {
        let Some(shell_path) = kimpor_common::sibling(kimpor_common::SHELL_EXE) else {
            return ShellExit::SpawnFailed;
        };
        let app = HSTRING::from(shell_path.as_os_str());
        let mut cmdline: Vec<u16> = format!("\"{}\"", shell_path.display())
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let si = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();
        let created = unsafe {
            CreateProcessW(
                PCWSTR(app.as_ptr()),
                Some(PWSTR(cmdline.as_mut_ptr())),
                None,
                None,
                false,
                PROCESS_CREATION_FLAGS(0),
                None,
                None,
                &si,
                &mut pi,
            )
        };
        if created.is_err() {
            return ShellExit::SpawnFailed;
        }
        unsafe {
            let _ = CloseHandle(pi.hThread);
            let wait = WaitForSingleObject(pi.hProcess, INFINITE);
            let result = if SESSION_ENDING.load(Ordering::Relaxed) {
                ShellExit::SessionEnding
            } else if wait == WAIT_OBJECT_0 {
                let mut code = 0u32;
                if GetExitCodeProcess(pi.hProcess, &mut code).is_ok() {
                    ShellExit::Exited(code)
                } else {
                    ShellExit::WaitFailed
                }
            } else {
                ShellExit::WaitFailed
            };
            let _ = CloseHandle(pi.hProcess);
            result
        }
    }

    fn signal_winlogon_ready(&mut self) {
        signal_winlogon_events();
    }

    fn delete_user_shell_value(&mut self) -> Result<bool, String> {
        delete_hkcu_shell_value()
    }

    fn launch_explorer(&mut self) -> Result<(), String> {
        let _ = spawn_detached_process(&explorer_exe_path())?;
        Ok(())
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

/// Sets this session's bare desktop colour (in memory only, no registry writes) to the saved
/// wallpaper average colour (`desktop-colour.txt`) or black, preventing bright flashes before
/// `kimpor-shell`'s desktop window appears.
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

/// Creates volatile `Explorer\SessionInfo\<session>\RunStuffHasBeenRun` and `StartupHasBeenRun`
/// keys so `ShellAppRuntime.exe` leaves startup entries to `kimpor-shell.exe`.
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

/// Hides the visible shell desktop window ONLY if it belongs to `ShellAppRuntime.exe` (never Explorer).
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

/// Terminates `ShellAppRuntime.exe` if it owns `GetShellWindow()` and waits up to 2s for exit.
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

fn delete_hkcu_shell_value() -> Result<bool, String> {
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
