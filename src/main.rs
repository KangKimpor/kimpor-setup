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
mod menu;
mod panel;
mod pad;
mod paper;
mod preview;
mod reg;
#[cfg(feature = "snapshot")]
mod snapshot;
mod strip;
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
use windows::Win32::System::Com::*;
use windows::Win32::System::Diagnostics::Debug::*;
use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

fn running_instance() -> Option<HWND> {
    unsafe { FindWindowW(wnd::CLASS, wnd::MAIN_TITLE).ok().filter(|h| !h.is_invalid()) }
}

unsafe extern "system" fn on_crash(_: *const EXCEPTION_POINTERS) -> i32 {
    taskbar::rescue(false);
    EXCEPTION_CONTINUE_SEARCH
}

const EXCEPTION_CONTINUE_SEARCH: i32 = 0;

/// What a launch says to the dock that is already running.
fn message_for(arg: &str) -> u32 {
    match arg {
        "--quit" => WM_CLOSE,
        kimpor_common::SETTINGS_ARG => wnd::WM_SHOW_SETTINGS,
        _ => wnd::WM_TOGGLE,
    }
}

fn is_self_test(arg: &str) -> bool {
    arg == "--self-test"
}

fn main() {
    #[cfg(feature = "snapshot")]
    let started = Instant::now();
    let arg = std::env::args().nth(1).unwrap_or_default();
    if is_self_test(&arg) {
        // Staged-binary health check for the installer: exit 0 before any window, registry,
        // config, taskbar or single-instance work.
        return;
    }
    if arg == kimpor_common::EXPLORER_ARG {
        // The file manager is its own process of this program and shares nothing with the dock.
        let args = std::env::args().take(1).chain(std::env::args().skip(2)).collect();
        return kimpor_explorer::run(args);
    }
    if arg == "--files" {
        // The same switch as in the menu, for when the dock is not running.
        let done = match std::env::args().nth(2).as_deref() {
            Some("kimpor") => set_file_manager(true).is_ok(),
            Some("windows") => set_file_manager(false).is_ok(),
            _ => false,
        };
        std::process::exit(if done { 0 } else { 1 });
    }
    if arg == "--restore" {
        // Escape hatch: brings the Windows taskbar back whatever state things are in.
        return taskbar::rescue(true);
    }
    if arg == "--apps" {
        return catalog::make(std::env::args().nth(2).as_deref() == Some("1"));
    }
    if arg == "--tiles" {
        return tiles::make(std::env::args().skip(2));
    }
    // The test bench keeps to itself.
    if let Some(h) = running_instance().filter(|_| !cfg!(feature = "snapshot")) {
        if arg == "--autostart" {
            return;
        }
        unsafe {
            // Whoever launched us has the foreground; hand it on so the menu can take the keyboard.
            let mut dock = 0;
            GetWindowThreadProcessId(h, Some(&mut dock));
            let _ = AllowSetForegroundWindow(dock);
            let _ = PostMessageW(Some(h), message_for(&arg), WPARAM(0), LPARAM(0));
        }
        return;
    }
    if arg == "--quit" {
        return;
    }
    let settings = arg == kimpor_common::SETTINGS_ARG;
    // Kimpor's shell has its own taskbar; asking for settings must not start a dock over it.
    if settings && kimpor_common::shell_running() {
        return;
    }
    let autostart = arg == "--autostart";
    if !cfg!(feature = "snapshot") && autostart && login::autostart_blocked_by_kimpor_shell() {
        return;
    }

    if let Some(program) = std::env::current_exe().ok().filter(|p| !cfg!(feature = "snapshot") && kimpor_common::is_explorer(&p.to_string_lossy())) {
        kimpor_common::file_manager::repair(&program);
    }

    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if !cfg!(feature = "snapshot") {
            taskbar::rescue(false);
        }
        default_hook(info);
    }));
    unsafe {
        if !cfg!(feature = "snapshot") {
            SetUnhandledExceptionFilter(Some(on_crash));
        }
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
    }
    if let Err(e) = run(autostart, settings, #[cfg(feature = "snapshot")] started) {
        #[cfg(feature = "snapshot")]
        {
            eprintln!("Offscreen benchmark failed: {e}");
            std::process::exit(1);
        }
        #[cfg(not(feature = "snapshot"))]
        {
            taskbar::rescue(false);
            let text = windows::core::HSTRING::from(format!("Kimpor's Dock could not start.\n\n{e}"));
            unsafe { MessageBoxW(None, &text, windows::core::w!("Kimpor's Dock"), MB_ICONERROR) };
        }
    }
    // Everything is put away by now. Leaving the ordinary way runs the unload code of every DLL,
    // and Intel's shader compiler sometimes spins in there forever on a core of its own.
    let _ = unsafe { TerminateProcess(GetCurrentProcess(), 0) };
}

/// The switch between Kimpor's Explorer and Windows File Explorer.
fn set_file_manager(kimpor: bool) -> std::io::Result<()> {
    if kimpor {
        kimpor_common::file_manager::switch_on(&std::env::current_exe()?)
    } else {
        kimpor_common::file_manager::switch_off()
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

fn run(autostart: bool, settings: bool, #[cfg(feature = "snapshot")] started: Instant) -> windows::core::Result<()> {
    wnd::register()?;
    #[cfg(feature = "snapshot")]
    {
        let _ = (autostart, settings);
        return snapshot::run(started);
    }
    #[cfg(not(feature = "snapshot"))]
    main_loop(autostart, settings)
}

#[cfg_attr(feature = "snapshot", allow(dead_code))]
fn main_loop(autostart: bool, settings: bool) -> windows::core::Result<()> {
    let mut app = app::App::new(autostart)?;
    if settings {
        app.handle(wnd::Event::ShowSettings);
    }
    let mut last = Instant::now();
    let mut animating = false;
    while app.running {
        unsafe {
            if animating {
                // Paced by the compositor, so motion runs at the display's own refresh rate.
                next_refresh();
            } else {
                MsgWaitForMultipleObjectsEx(None, app.timeout(), QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                last = Instant::now();
            }
            let mut m = MSG::default();
            while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        }
        while let Some(e) = wnd::pop() {
            app.handle(e);
            if !app.running {
                break;
            }
        }
        if !app.running {
            break;
        }
        let now = Instant::now();
        // After a pause, start with one nominal frame rather than a leap.
        let dt = if animating { (now - last).as_secs_f32().min(0.05) } else { 1.0 / 120.0 };
        last = now;
        animating = app.frame(dt);
    }
    app.shutdown();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_launch_tells_the_running_dock_what_was_asked() {
        assert_eq!(message_for("--quit"), WM_CLOSE);
        assert_eq!(message_for(kimpor_common::SETTINGS_ARG), wnd::WM_SHOW_SETTINGS);
        assert_eq!(message_for(""), wnd::WM_TOGGLE);
    }

    #[test]
    fn self_test_flag_matches_exactly() {
        assert!(is_self_test("--self-test"));
        assert!(!is_self_test(""));
        assert!(!is_self_test("--autostart"));
        assert!(!is_self_test("--quit"));
        assert!(!is_self_test("--restore"));
    }
}
