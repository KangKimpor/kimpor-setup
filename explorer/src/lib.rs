//! Kimpor's Explorer. It runs inside `kimpors-dock.exe --explorer`.

mod address;
mod cli;
mod clipboard;
mod config;
mod context_menu;
mod dnd;
mod file_ops;
mod fs_enum;
mod history;
mod icons;
mod layout;
mod model;
mod paint;
mod pins;
mod render;
mod selection;
mod sort;
mod tab;
mod theme;
mod watcher;
mod window;

use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};

/// Whether `target` was handed to Windows a moment ago, which means Windows sent it straight back.
/// Showing it here then is better than starting each other for ever.
fn just_handed_back(target: &str) -> bool {
    let note = std::env::temp_dir().join("kimpor-handed-back");
    let age = std::fs::metadata(&note).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok());
    if age.is_some_and(|a| a.as_secs() < 3) && std::fs::read_to_string(&note).is_ok_and(|t| t == target) {
        return true;
    }
    // No note, no hand back: without one a loop could not be noticed.
    std::fs::write(&note, target).is_err()
}

/// Runs the file manager until its window closes. `args` is a command line without
/// `--explorer`: the program name first, then what to open.
pub fn run(args: Vec<String>) {
    // Installer staging check: return before any DPI, OLE, config, registry,
    // window creation, or single-instance IPC handoff.
    if cli::is_self_test(&args) {
        return;
    }

    // As the folder handler this is asked for Control Panel and the like too.
    let windows_own = args.iter().skip(1).find(|a| kimpor_common::belongs_to_windows(a));
    if let Some(target) = windows_own.filter(|t| !just_handed_back(t)) {
        let windows = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
        let _ = std::process::Command::new(std::path::Path::new(&windows).join("explorer.exe")).arg(target.trim_matches('"')).spawn();
        return;
    }

    // Manifest already sets PerMonitorV2, and we reinforce it here for dev/test invocations.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = OleInitialize(None);
    }

    let req = cli::parse_args(&args);

    // Single-instance handoff: unless `--new-window` is specified, open in the existing window.
    if !window::try_hand_off_to_existing(&req) {
        window::run_app(req);
    }

    unsafe {
        OleUninitialize();
    }
}
