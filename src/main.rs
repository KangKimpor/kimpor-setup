//! Kimpor's Dock: a Liquid Glass dock, menu bar and Control Center for Windows 11.
#![windows_subsystem = "windows"]

mod anim;
mod app;
mod apps;
mod bar;
mod capture;
mod catalog;
mod config;
mod ctx;
mod dock;
mod gfx;
mod hooks;
mod icons;
mod login;
mod managed;
mod menu;
mod panel;
mod pad;
mod paper;
mod preview;
mod reg;
#[cfg(feature = "snapshot")]
mod snapshot;
mod switch;
mod sys;
mod taskbar;
mod text;
mod tiles;
mod tip;
mod tray;
mod wnd;

use std::time::Instant;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::DirectComposition::DCompositionWaitForCompositorClock;
use windows::Win32::Graphics::Dwm::{DwmGetCompositionTimingInfo, DWM_TIMING_INFO};
use windows::Win32::System::Diagnostics::Debug::*;
use windows::Win32::System::Ole::OleInitialize;
use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

fn running_instance() -> Option<HWND> {
    unsafe { FindWindowW(wnd::class(), wnd::main_title()).ok().filter(|h| !h.is_invalid()) }
}

unsafe extern "system" fn on_crash(_: *const EXCEPTION_POINTERS) -> i32 {
    if !managed::active() {
        taskbar::rescue(false);
    }
    EXCEPTION_CONTINUE_SEARCH
}

const EXCEPTION_CONTINUE_SEARCH: i32 = 0;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arg = args.get(1).map(String::as_str).unwrap_or_default();
    if arg == "--restore" {
        // Escape hatch: brings the Windows taskbar back whatever state things are in.
        return taskbar::rescue(true);
    }
    if arg == "--apps" {
        return catalog::make(args.get(2).map(String::as_str) == Some("1"));
    }
    if arg == "--tiles" {
        return tiles::make(args.into_iter().skip(2));
    }
    let managed_pipe = managed::parse_arg(&args);
    if managed_pipe.is_none() && arg == "--autostart" && check_autostart_handoff() {
        return;
    }
    // The test bench and managed mode keep to themselves.
    if managed_pipe.is_none() {
        if let Some(h) = running_instance().filter(|_| !cfg!(feature = "snapshot")) {
            if arg == "--autostart" {
                return;
            }
            let msg = if arg == "--quit" { WM_CLOSE } else { wnd::WM_TOGGLE };
            unsafe {
                let _ = PostMessageW(Some(h), msg, WPARAM(0), LPARAM(0));
            }
            return;
        }
    }
    if arg == "--quit" {
        return;
    }

    if let Some(pipe) = managed_pipe {
        managed::start(pipe);
    }

    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if !managed::active() {
            taskbar::rescue(false);
        }
        default_hook(info);
    }));
    unsafe {
        SetUnhandledExceptionFilter(Some(on_crash));
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = OleInitialize(None);
    }
    if let Err(e) = run() {
        if !managed::active() {
            taskbar::rescue(false);
            let text = windows::core::HSTRING::from(format!("Kimpor's Dock could not start.\n\n{e}"));
            unsafe { MessageBoxW(None, &text, windows::core::w!("Kimpor's Dock"), MB_ICONERROR) };
        }
    }
    // Everything is put away by now. Leaving the ordinary way runs the unload code of every DLL,
    // and Intel's shader compiler sometimes spins in there forever on a core of its own.
    let _ = unsafe { TerminateProcess(GetCurrentProcess(), 0) };
}

/// Checks whether `--autostart` without `KIMPORS_FILES_EXE` should exit (shellguard is the shell)
/// or hand off to `<files exe> --dock` (Files is set to the Windows 11 look). Returns true when handled.
fn check_autostart_handoff() -> bool {
    let has_files_env = std::env::var_os("KIMPORS_FILES_EXE").is_some_and(|v| !v.is_empty());
    if has_files_env {
        return false;
    }
    let shell = reg::string(r"Software\Microsoft\Windows NT\CurrentVersion\Winlogon", "Shell");
    let config_dir = std::env::var_os("KIMPORS_FILES_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(|d| std::path::PathBuf::from(d).join("KimporsDock").join("Files")));
    let settings = config_dir.and_then(|d| std::fs::read_to_string(d.join("settings.toml")).ok());
    match apps::files_support::autostart_decision(false, shell.as_deref(), settings.as_deref()) {
        apps::files_support::AutostartAction::Continue => false,
        apps::files_support::AutostartAction::Exit => true,
        apps::files_support::AutostartAction::StartFilesDock => {
            if let Some(files_exe) = apps::files() {
                match std::process::Command::new(&files_exe)
                    .arg("--dock")
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                {
                    Ok(_) => true,
                    Err(e) => {
                        log_autostart_fallback(&format!(
                            "could not start Kimpor's Files ({files_exe}): {e}; starting macOS Dock instead",
                        ));
                        false
                    }
                }
            } else {
                log_autostart_fallback("Kimpor's Files executable not found; starting macOS Dock instead");
                false
            }
        }
    }
}

fn log_autostart_fallback(msg: &str) {
    let dir = std::env::var_os("KIMPOR_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("APPDATA").map(|d| std::path::PathBuf::from(d).join("KimporsDock")));
    if let Some(dir) = dir {
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("autostart.log")) {
            use std::io::Write;
            let _ = writeln!(f, "{msg}");
        }
    }
}

/// Sleeps until the compositor starts its next frame.
fn next_refresh() {
    unsafe {
        // With the display off there is no clock and the wait fails at once, which must not turn
        // an unfinished animation into a busy loop.
        if DCompositionWaitForCompositorClock(None, 50) > WAIT_TIMEOUT.0 {
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
    }
}

fn run() -> windows::core::Result<()> {
    wnd::register()?;
    #[cfg(feature = "snapshot")]
    return snapshot::run();
    #[cfg(not(feature = "snapshot"))]
    main_loop()
}

/// Nominal frame period of the compositor, used for the first frame after idle.
fn first_dt() -> f32 {
    unsafe {
        let mut info = DWM_TIMING_INFO { cbSize: size_of::<DWM_TIMING_INFO>() as u32, ..Default::default() };
        if DwmGetCompositionTimingInfo(HWND::default(), &mut info).is_ok()
            && info.rateRefresh.uiNumerator > 0
            && info.rateRefresh.uiDenominator > 0
        {
            let hz = (info.rateRefresh.uiNumerator as f32 / info.rateRefresh.uiDenominator as f32).clamp(30.0, 480.0);
            return 1.0 / hz;
        }
    }
    1.0 / 60.0
}

#[cfg_attr(feature = "snapshot", allow(dead_code))]
fn main_loop() -> windows::core::Result<()> {
    let mut app = app::App::new()?;
    let mut last = Instant::now();
    let mut animating = false;
    let mut nominal_dt = first_dt();
    while app.running {
        unsafe {
            if animating {
                // Paced by the compositor, so motion runs at the display's own refresh rate.
                next_refresh();
            } else {
                MsgWaitForMultipleObjectsEx(None, app.timeout(), QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                last = Instant::now();
                nominal_dt = first_dt();
            }
            let mut m = MSG::default();
            while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        }
        while let Some(e) = wnd::pop() {
            app.handle(e);
        }
        for action in managed::pop_key_actions() {
            app.handle_managed_key(action);
        }
        managed::beat();
        let now = Instant::now();
        // After a pause, start with one nominal frame for this display rather than a leap.
        let dt = if animating { (now - last).as_secs_f32().min(0.05) } else { nominal_dt };
        last = now;
        animating = app.frame(dt);
    }
    app.shutdown();
    Ok(())
}
