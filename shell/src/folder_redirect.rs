//! Intercepts Microsoft File Explorer folder windows (`CabinetWClass`) in real shell mode and
//! hands their location to sibling `kimpor-explorer.exe`.
//!
//! Never active in `--preview` mode.

use crate::util::{open_folder, take_pwstr, window_class};
use std::collections::HashSet;
use std::sync::Mutex;
use std::time::Duration;
use windows::core::Interface;
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, IServiceProvider, CLSCTX_LOCAL_SERVER,
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::UI::Shell::{
    IFolderView, IPersistFolder2, IShellBrowser, IShellWindows, IWebBrowserApp,
    SHGetNameFromIDList, ShellWindows, SID_STopLevelBrowser, SIGDN_DESKTOPABSOLUTEPARSING,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};

static HANDLED: Mutex<Option<HashSet<isize>>> = Mutex::new(None);

/// Inspects a newly created/shown window; if it is Microsoft's `CabinetWClass` and
/// `kimpor-explorer.exe` is present, moves it to Kimpor's Explorer on a worker thread.
pub fn maybe_redirect_window(hwnd: HWND) {
    if hwnd.is_invalid() || kimpor_common::sibling(kimpor_common::EXPLORER_EXE).is_none() {
        return;
    }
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
            // Give Explorer a brief moment to register the new window with IShellWindows.
            let mut path = None;
            for delay in [40u64, 80, 140, 220] {
                std::thread::sleep(Duration::from_millis(delay));
                if let Some(p) = query_explorer_window_path(key) {
                    path = Some(p);
                    break;
                }
            }
            if let Some(location) = path {
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(key as *mut std::ffi::c_void)),
                        WM_CLOSE,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
                open_folder(Some(&location), false);
            }
        });
}

fn query_explorer_window_path(target_hwnd: isize) -> Option<String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let result = (|| -> Option<String> {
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
                let name = SHGetNameFromIDList(pidl, SIGDN_DESKTOPABSOLUTEPARSING)
                    .ok()
                    .and_then(|p| take_pwstr(p));
                windows::Win32::System::Com::CoTaskMemFree(Some(pidl.cast()));
                return name;
            }
            None
        })();
        CoUninitialize();
        result
    }
}
