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
mod render;
mod selection;
mod sort;
mod tab;
mod theme;
mod watcher;
mod window;

use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};

/// Runs the file manager until its window closes. `args` is a command line without
/// `--explorer`: the program name first, then what to open.
pub fn run(args: Vec<String>) {
    // Installer staging check: return before any DPI, OLE, config, registry,
    // window creation, or single-instance IPC handoff.
    if cli::is_self_test(&args) {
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
