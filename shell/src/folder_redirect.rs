//! Intercepts Microsoft File Explorer folder windows (`CabinetWClass`) in real shell mode and
//! hands supported locations (plus selected item via `--select`) to sibling Kimpor's Explorer.
//!
//! Safety guarantees:
//! - Leaves unsupported namespaces (Control Panel, Printers, Network Connections, etc.) alone in
//!   Microsoft Explorer.
//! - Preserves single-item selection (e.g. "Show in Folder" from browsers) via `--select`.
//! - Confirms Kimpor's Explorer actually opened/accepted the location BEFORE closing the
//!   `CabinetWClass` window.
//! - Never active in `--preview` mode.

use crate::util::{take_pwstr, window_class, window_title};
use std::collections::HashSet;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use windows::core::{BOOL, Interface};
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
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetWindowThreadProcessId, PostMessageW, WM_CLOSE,
};

static HANDLED: Mutex<Option<HashSet<isize>>> = Mutex::new(None);

/// Supported virtual namespace CLSIDs handled by Kimpor's Explorer.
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
/// location and Kimpor's Explorer is present, opens it in Kimpor Explorer and ONLY closes
/// the Explorer window once Kimpor Explorer confirms opening.
pub fn maybe_redirect_window(hwnd: HWND) {
    if hwnd.is_invalid() {
        return;
    }
    let Some(explorer_exe) = kimpor_common::sibling(kimpor_common::DOCK_EXE) else {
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

            let before_windows = snapshot_kimpor_explorer_windows();

            let mut cmd = std::process::Command::new(&explorer_exe);
            cmd.arg(kimpor_common::EXPLORER_ARG);
            if let Some(sel) = &loc.selected_file {
                cmd.arg("--select").arg(sel);
            } else {
                cmd.arg(&loc.folder);
            }
            let Ok(mut child) = cmd.spawn() else {
                return;
            };

            // Require proof for THIS specific request BEFORE closing Microsoft Explorer (S11).
            if confirm_kimpor_explorer_opened(
                &mut child,
                &before_windows,
                &loc.folder,
                Duration::from_millis(2_500),
            ) {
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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KimporWindowInfo {
    pub hwnd: isize,
    pub pid: u32,
    pub title: String,
}

fn snapshot_kimpor_explorer_windows() -> Vec<KimporWindowInfo> {
    let mut out = Vec::new();
    unsafe extern "system" fn cb(hwnd: HWND, lp: LPARAM) -> BOOL {
        if window_class(hwnd) == "KimporExplorerMainWindow" {
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            let title = window_title(hwnd);
            let list = &mut *(lp.0 as *mut Vec<KimporWindowInfo>);
            list.push(KimporWindowInfo {
                hwnd: hwnd.0 as isize,
                pid,
                title,
            });
        }
        BOOL(1)
    }
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut out as *mut _ as isize));
    }
    out
}

/// Computes the expected tab title prefix that Kimpor's Explorer puts in its window title
/// (`"<tab title> - Kimpor's Explorer"`) for `target_folder`.
pub fn expected_title_candidates(target_folder: &str) -> Vec<String> {
    let s = target_folder.trim();
    if s.is_empty() {
        return Vec::new();
    }
    let upper = s.to_ascii_uppercase();
    if upper == "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}" {
        return vec!["This PC".to_string()];
    }
    if upper == "::{645FF040-5081-101B-9F08-00AA002F954E}" {
        return vec!["Recycle Bin".to_string()];
    }
    if upper == "::{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}" {
        return vec!["Network".to_string()];
    }
    let clean = s.strip_prefix(r"\\?\").unwrap_or(s);
    let trimmed = clean.trim_end_matches(['\\', '/']);
    if let Some(name) = Path::new(trimmed).file_name().and_then(|n| n.to_str()) {
        if !name.is_empty() {
            return vec![name.to_string()];
        }
    }
    // Drive root like `C:\` -> `Local Disk (C:)` or `C:\`
    if clean.len() >= 2 && clean.as_bytes()[1] == b':' {
        let drive = &clean[..2];
        return vec![format!("Local Disk ({drive})"), format!("{drive}\\"), drive.to_string()];
    }
    vec![clean.to_string()]
}

pub fn title_matches_target(window_title: &str, target_folder: &str) -> bool {
    let suffix = " - Kimpor's Explorer";
    let Some(tab_title) = window_title.strip_suffix(suffix) else {
        return false;
    };
    if target_folder.trim().to_ascii_lowercase().starts_with("shell:") {
        return !tab_title.is_empty();
    }
    let candidates = expected_title_candidates(target_folder);
    candidates
        .iter()
        .any(|c| tab_title.eq_ignore_ascii_case(c))
}

/// Pure proof check for S11: decides whether Kimpor Explorer provably opened THIS specific request
/// (either a brand-new window owned by `spawned_pid` showing the target location, or a clean exit-0
/// single-instance IPC handoff to an existing window that now displays the target location).
///
/// Any pre-existing unrelated `KimporExplorerMainWindow` is IGNORED so Microsoft Explorer is left
/// open on failure or mismatch.
pub fn verify_redirect_proof(
    before: &[KimporWindowInfo],
    now: &[KimporWindowInfo],
    spawned_pid: u32,
    child_exit_ok: Option<bool>,
    target_folder: &str,
    foreground_hwnd: isize,
) -> bool {
    if child_exit_ok == Some(false) {
        return false;
    }

    // Proof 1: A brand-new KimporExplorerMainWindow owned by THIS spawned child process showing target.
    for w in now {
        let existed_before = before.iter().any(|b| b.hwnd == w.hwnd);
        if !existed_before
            && w.pid == spawned_pid
            && title_matches_target(&w.title, target_folder)
        {
            return true;
        }
    }

    // Proof 2: Single-instance IPC handoff — child exited 0 after handing off to an existing window,
    // AND an existing KimporExplorerMainWindow now displays our target folder (having either changed
    // its title to match our target or already displaying it and brought to foreground).
    if child_exit_ok == Some(true) {
        for w in now {
            if !title_matches_target(&w.title, target_folder) {
                continue;
            }
            let prev_title = before
                .iter()
                .find(|b| b.hwnd == w.hwnd)
                .map(|b| b.title.as_str());
            let title_changed = prev_title.is_none_or(|t| !t.eq_ignore_ascii_case(&w.title));
            if title_changed || w.hwnd == foreground_hwnd {
                return true;
            }
        }
    }

    false
}

fn confirm_kimpor_explorer_opened(
    child: &mut std::process::Child,
    before: &[KimporWindowInfo],
    target_folder: &str,
    timeout: Duration,
) -> bool {
    let spawned_pid = child.id();
    let deadline = Instant::now() + timeout;
    let mut child_exit_ok: Option<bool> = None;

    while Instant::now() < deadline {
        if child_exit_ok.is_none() {
            match child.try_wait() {
                Ok(Some(status)) => {
                    child_exit_ok = Some(status.success());
                    if !status.success() {
                        return false;
                    }
                }
                Ok(None) => {}
                Err(_) => return false,
            }
        }
        let now = snapshot_kimpor_explorer_windows();
        let fg = unsafe { GetForegroundWindow().0 as isize };
        if verify_redirect_proof(before, &now, spawned_pid, child_exit_ok, target_folder, fg) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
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
                    .Items::<IShellItemArray>(SVGIO_SELECTION)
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

    #[test]
    fn redirect_proof_ignores_unrelated_existing_window_and_requires_request_specific_proof() {
        let existing = vec![KimporWindowInfo {
            hwnd: 100,
            pid: 1111,
            title: "Documents - Kimpor's Explorer".into(),
        }];

        // 1. Pre-existing unrelated Kimpor Explorer window while child is still starting -> NOT proof (S11)!
        assert!(!verify_redirect_proof(
            &existing,
            &existing,
            2222,
            None,
            r"C:\Users\Por\Downloads",
            100,
        ));

        // 2. Child exits 0, but existing window STILL shows Documents (didn't open Downloads) -> NOT proof!
        assert!(!verify_redirect_proof(
            &existing,
            &existing,
            2222,
            Some(true),
            r"C:\Users\Por\Downloads",
            100,
        ));

        // 3. Child exits non-zero -> NEVER proof even if window title matches!
        let matched = vec![KimporWindowInfo {
            hwnd: 100,
            pid: 1111,
            title: "Downloads - Kimpor's Explorer".into(),
        }];
        assert!(!verify_redirect_proof(
            &existing,
            &matched,
            2222,
            Some(false),
            r"C:\Users\Por\Downloads",
            100,
        ));

        // 4. Child exits 0 AND existing window navigated/opened a Downloads tab -> PROOF!
        assert!(verify_redirect_proof(
            &existing,
            &matched,
            2222,
            Some(true),
            r"C:\Users\Por\Downloads",
            0,
        ));

        // 5. Brand-new window owned by spawned_pid showing Local Disk (C:) -> PROOF!
        let mut with_new = existing.clone();
        with_new.push(KimporWindowInfo {
            hwnd: 200,
            pid: 2222,
            title: "Local Disk (C:) - Kimpor's Explorer".into(),
        });
        assert!(verify_redirect_proof(
            &existing,
            &with_new,
            2222,
            None,
            r"C:\",
            200,
        ));

        // 6. Brand-new window owned by spawned_pid that fell back to Home instead of Recycle Bin -> NOT proof!
        let mut wrong_new = existing.clone();
        wrong_new.push(KimporWindowInfo {
            hwnd: 201,
            pid: 2222,
            title: "Home - Kimpor's Explorer".into(),
        });
        assert!(!verify_redirect_proof(
            &existing,
            &wrong_new,
            2222,
            None,
            "::{645FF040-5081-101B-9F08-00AA002F954E}",
            201,
        ));
    }
}
