//! `kimpor-guard.exe` — tiny, dependency-light shell supervisor launched by Winlogon.
//!
//! Launches `kimpor-shell.exe`, restarts it on crash, and guarantees Windows Explorer is
//! restored if Shift is held at sign-in, if the shell is missing or crashes 3 times in 60s,
//! if the shell asks for Explorer back, or on any unexpected error.
//!
//! CLI:
//!   kimpor-guard.exe              Run as Winlogon shell supervisor
//!   kimpor-guard.exe --restore    Delete HKCU Winlogon\Shell (and start Explorer if no shell is active)
//!   kimpor-guard.exe --status     Print current Winlogon\Shell and Kimpor shell status

#![windows_subsystem = "windows"]

mod guard_core;

use guard_core::{run_guard, run_restore, GuardHost, ShellExit, StatusSnapshot};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows::core::{w, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::*;
use windows::Win32::System::SystemInformation::GetWindowsDirectoryW;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_LSHIFT, VK_RSHIFT, VK_SHIFT,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const WINLOGON_SUBKEY: PCWSTR = w!(r"Software\Microsoft\Windows NT\CurrentVersion\Winlogon");
const SHELL_VALUE: PCWSTR = w!("Shell");

static SESSION_ENDING: AtomicBool = AtomicBool::new(false);

fn main() {
    let arg = std::env::args().nth(1).unwrap_or_default();
    match arg.as_str() {
        "--status" => {
            attach_parent_console();
            let snap = collect_status();
            let report = snap.format_report();
            print!("{report}");
            return;
        }
        "--restore" => {
            attach_parent_console();
            let mut host = Win32GuardHost::new();
            let report = run_restore(&mut host);
            let msg = format!(
                "Kimpor Shell Restore:\n\
                 - HKCU Winlogon\\Shell deleted: {}{}\n\
                 - Explorer launched: {}{}\n",
                report.value_deleted,
                report
                    .delete_error
                    .as_deref()
                    .map(|e| format!(" (error: {e})"))
                    .unwrap_or_default(),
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
                    MessageBoxW(None, &text, w!("Kimpor Shell Guard"), MB_OK | MB_ICONINFORMATION);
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
                 --restore   Remove HKCU Winlogon\\Shell and start explorer.exe if needed\n\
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
        emergency.log(&format!("PANIC in kimpor-guard: {info}; forcing Explorer fallback"));
        emergency.signal_winlogon_ready();
        let _ = emergency.delete_user_shell_value();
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
            let Ok(hinst) = GetModuleHandleW(None) else { return };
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
    log_path: PathBuf,
}

impl Win32GuardHost {
    fn new() -> Self {
        let dir = kimpor_common::config_dir();
        let _ = std::fs::create_dir_all(&dir);
        Self {
            started: Instant::now(),
            log_path: dir.join("guard.log"),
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

    fn has_shell_window(&self) -> bool {
        unsafe { !GetShellWindow().is_invalid() }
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
        spawn_windows_explorer()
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

fn spawn_windows_explorer() -> Result<(), String> {
    let path = explorer_exe_path();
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
        let _ = CloseHandle(pi.hThread);
        let _ = CloseHandle(pi.hProcess);
    }
    Ok(())
}

fn collect_status() -> StatusSnapshot {
    let tb = kimpor_common::read_taskbar(&kimpor_common::config_dir());
    StatusSnapshot {
        hkcu_shell: read_reg_shell(HKEY_CURRENT_USER),
        hklm_shell: read_reg_shell(HKEY_LOCAL_MACHINE),
        shell_binary_present: kimpor_common::sibling(kimpor_common::SHELL_EXE).is_some(),
        kimpor_shell_running: kimpor_common::shell_running(),
        any_shell_window_active: unsafe { !GetShellWindow().is_invalid() },
        configured_taskbar: match tb {
            kimpor_common::Taskbar::Windows11 => "windows11",
            kimpor_common::Taskbar::Kimpor => "kimpor",
        },
    }
}
