//! Intercepts Microsoft File Explorer folder windows (`CabinetWClass`) in real shell mode and
//! hands supported locations (plus selected item via `--select`) to sibling `kimpor-explorer.exe`.
//!
//! Safety guarantees:
//! - Leaves unsupported namespaces (Control Panel, Printers, Network Connections, etc.) alone in
//!   Microsoft Explorer.
//! - Preserves single-item selection (e.g. "Show in Folder" from browsers) via `--select`.
//! - Confirms `kimpor-explorer.exe` actually opened/accepted the location BEFORE closing the
//!   `CabinetWClass` window.
//! - Never active in `--preview` mode.

use crate::util::{take_pwstr, window_class};
use std::collections::HashSet;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::core::{w, Interface, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IServiceProvider,
    CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Shell::{
    IFolderView, IPersistFolder2, IShellBrowser, IShellItemArray, IShellWindows, IWebBrowserApp,
    SHGetNameFromIDList, ShellWindows, SID_STopLevelBrowser, SIGDN_DESKTOPABSOLUTEPARSING,
    SIGDN_FILESYSPATH, SVGIO_SELECTION,
};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW, WM_CLOSE};

static HANDLED: Mutex<Option<HashSet<isize>>> = Mutex::new(None);

/// Supported virtual namespace CLSIDs handled by `kimpor-explorer.exe`.
const SUPPORTED_CLSIDS: [&str; 3] = [
    "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}", // This PC
    "::{645FF040-5081-101B-9F08-00AA002F954E}", // Recycle Bin
    "::{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}", // Network
];

/// Returns true ONLY if `location` is a filesystem path, drive, or supported Kimpor Explorer
/// namespace. Control Panel, Printers, Administrative Tools, etc. return `false` and stay in
/// Microsoft Explorer.
pub fn is_supported_location(location: &str) -> bool {
    let s = location.trim();
    if s.is_empty() {
        return false;
    }
    // Unsupported Control Panel / special CLSID namespaces begin with `::{` unless explicitly supported.
    if s.starts_with("::{") {
        let upper = s.to_uppercase();
        return SUPPORTED_CLSIDS.iter().any(|c| upper == *c);
    }
    if s.to_lowercase().starts_with("shell:") {
        let lower = s.to_lowercase();
        return !lower.contains("controlpanel") && !lower.contains("printers");
    }
    // Real filesystem path (local drive, UNC, or verbatim path).
    Path::new(s).is_absolute()
}

struct ExplorerLocation {
    folder: String,
    selected_file: Option<String>,
}

/// Inspects a newly created/shown window; if it is Microsoft's `CabinetWClass` on a supported
/// location and `kimpor-explorer.exe` is present, opens it in Kimpor Explorer and ONLY closes
/// the Explorer window once Kimpor Explorer confirms opening.
pub fn maybe_redirect_window(hwnd: HWND) {
    if hwnd.is_invalid() {
        return;
    }
    let Some(explorer_exe) = kimpor_common::sibling(kimpor_common::EXPLORER_EXE) else {
        return;
    };
    if window_class(hwnd) != "CabinetWClass" {
        return;
    }
    let key = hwnd.0 as isize;
    {
        let mut guard = HANDLED.lock().unwrap_or_else(|e| e.into_inner());
        let set = guard.get_or_insert_with(HashSet::new);
        if set.len() > 256 {
            set.clear();
        }
        if !set.insert(key) {
            return;
        }
    }

    let _ = std::thread::Builder::new()
        .name("folder-redirect".into())
        .stack_size(256 << 10)
        .spawn(move || {
            let mut found = None;
            for delay in [40u64, 80, 140, 220] {
                std::thread::sleep(Duration::from_millis(delay));
                if let Some(loc) = query_explorer_location(key) {
                    found = Some(loc);
                    break;
                }
            }
            let Some(loc) = found else {
                return;
            };
            if !is_supported_location(&loc.folder) {
                return;
            }

            let mut cmd = std::process::Command::new(&explorer_exe);
            if let Some(sel) = &loc.selected_file {
                cmd.arg("--select").arg(sel);
            } else {
                cmd.arg(&loc.folder);
            }
            let Ok(mut child) = cmd.spawn() else {
                return;
            };

            // Confirm Kimpor Explorer actually opened (or handed off cleanly to an existing
            // KimporExplorerMainWindow with exit code 0) BEFORE closing Microsoft Explorer!
            if confirm_kimpor_explorer_opened(&mut child, Duration::from_millis(2_500)) {
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(key as *mut std::ffi::c_void)),
                        WM_CLOSE,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
        });
}

fn confirm_kimpor_explorer_opened(
    child: &mut std::process::Child,
    timeout: Duration,
) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let has_window =
            unsafe { FindWindowW(w!("KimporExplorerMainWindow"), PCWSTR::null()).is_ok() };
        match child.try_wait() {
            Ok(Some(status)) => {
                // Single-instance handoff exits with code 0 when an existing window accepted it.
                return status.success() && has_window;
            }
            Ok(None) => {
                if has_window {
                    return true;
                }
            }
            Err(_) => return false,
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    unsafe { FindWindowW(w!("KimporExplorerMainWindow"), PCWSTR::null()).is_ok() }
}

fn query_explorer_location(target_hwnd: isize) -> Option<ExplorerLocation> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let result = (|| -> Option<ExplorerLocation> {
            let windows: IShellWindows =
                CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER).ok()?;
            let count = windows.Count().ok()?;
            for i in 0..count {
                let idx = VARIANT::from(i);
                let Ok(disp) = windows.Item(&idx) else {
                    continue;
                };
                let Ok(browser_app) = disp.cast::<IWebBrowserApp>() else {
                    continue;
                };
                let Ok(h) = browser_app.HWND() else {
                    continue;
                };
                if h.0 != target_hwnd {
                    continue;
                }
                let sp: IServiceProvider = browser_app.cast().ok()?;
                let browser: IShellBrowser = sp.QueryService(&SID_STopLevelBrowser).ok()?;
                let view = browser.QueryActiveShellView().ok()?;
                let fv: IFolderView = view.cast().ok()?;
                let pf: IPersistFolder2 = fv.GetFolder().ok()?;
                let pidl = pf.GetCurFolder().ok()?;
                let folder = SHGetNameFromIDList(pidl, SIGDN_DESKTOPABSOLUTEPARSING)
                    .ok()
                    .and_then(|p| take_pwstr(p));
                CoTaskMemFree(Some(pidl.cast()));
                let folder = folder?;

                // Preserve single-item selection (e.g. "Show in Folder") when present.
                let selected_file = fv
                    .Items::<IShellItemArray>(SVGIO_SELECTION.0 as u32)
                    .ok()
                    .and_then(|arr| {
                        let n = arr.GetCount().ok()?;
                        if n != 1 {
                            return None;
                        }
                        let item = arr.GetItemAt(0).ok()?;
                        item.GetDisplayName(SIGDN_FILESYSPATH)
                            .ok()
                            .and_then(|p| take_pwstr(p))
                    });

                return Some(ExplorerLocation {
                    folder,
                    selected_file,
                });
            }
            None
        })();
        CoUninitialize();
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_unsupported_namespaces_and_accepts_folders_and_supported_clsids() {
        assert!(is_supported_location(r"C:\Users\Por\Downloads"));
        assert!(is_supported_location(r"\\server\share\docs"));
        assert!(is_supported_location("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}")); // This PC
        assert!(is_supported_location("::{645FF040-5081-101B-9F08-00AA002F954E}")); // Recycle Bin
        // Control Panel & Printers must be left alone in Microsoft Explorer!
        assert!(!is_supported_location(
            "::{26EE0668-A00A-44D7-9371-BEB064C98683}"
        ));
        assert!(!is_supported_location(
            "::{21EC2020-3AEA-1069-A2DD-08002B30309D}\\::{2227A280-3AEA-1069-A2DE-08002B30309D}"
        ));
        assert!(!is_supported_location("shell:ControlPanelFolder"));
        assert!(!is_supported_location(""));
    }
}
