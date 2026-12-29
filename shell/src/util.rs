//! Shared shell utilities: launching programs/folders, extracting BGRA icons,
//! enumerating app windows and installed apps, and reading system indicators off the UI thread.

use std::collections::HashMap;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use windows::core::{w, Interface, BOOL, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Globalization::{GetDateFormatEx, GetTimeFormatEx, DATE_SHORTDATE, TIME_NOSECONDS};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{eMultimedia, eRender, IMMDeviceEnumerator, MMDeviceEnumerator};
use windows::Win32::NetworkManagement::IpHelper::{FreeMibTable, GetIfTable2, MIB_IF_ROW2, MIB_IF_TABLE2};
use windows::Win32::NetworkManagement::Ndis::{IfOperStatusUp, MediaConnectStateConnected};
use windows::Win32::NetworkManagement::WiFi::*;
use windows::Win32::Storage::EnhancedStorage::{PKEY_AppUserModel_ID, PKEY_Link_TargetParsingPath};
use windows::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Com::*;
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const APPS_PREFIX: &str = r"shell:AppsFolder\";

/// Raw premultiplied BGRA bitmap ready to upload to Direct2D.
#[derive(Clone, Debug)]
pub struct RgbaIcon {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// Converts and frees a shell-allocated `PWSTR`.
pub unsafe fn take_pwstr(p: PWSTR) -> Option<String> {
    let s = p.to_string().ok();
    CoTaskMemFree(Some(p.0.cast()));
    s
}

/// Returns `C:\Windows\System32\<name>`.
pub fn system_exe(name: &str) -> PathBuf {
    let mut buf = [0u16; 260];
    let n = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
    let dir = if n > 0 && n <= buf.len() {
        String::from_utf16_lossy(&buf[..n])
    } else {
        r"C:\Windows\System32".to_string()
    };
    PathBuf::from(dir).join(name)
}

/// Launches Kimpor's Explorer with an optional target path/URI; falls back to `ShellExecuteExW`.
pub fn open_folder(target: Option<&str>, new_window: bool) {
    let target = target.map(|s| s.to_string());
    let _ = std::thread::Builder::new()
        .name("open-folder".into())
        .stack_size(128 << 10)
        .spawn(move || {
            if let Some(exe) = kimpor_common::sibling(kimpor_common::DOCK_EXE).filter(|_| kimpor_common::file_manager::is_on()) {
                let mut cmd = std::process::Command::new(&exe);
                cmd.arg(kimpor_common::EXPLORER_ARG);
                if new_window {
                    cmd.arg("--new-window");
                }
                if let Some(t) = &target {
                    if !t.is_empty() {
                        cmd.arg(t);
                    }
                }
                if cmd.spawn().is_ok() {
                    return;
                }
            }
            if let Some(t) = target {
                shell_execute_sync(&t, None, None);
            } else {
                let home = std::env::var("USERPROFILE").unwrap_or_else(|_| r"C:\".into());
                shell_execute_sync(&home, None, None);
            }
        });
}

/// Launches a file, shortcut, executable, `shell:AppsFolder\...`, or URI asynchronously.
pub fn launch_async(target: String, params: Option<String>, verb: Option<String>) {
    let _ = std::thread::Builder::new()
        .name("shell-launch".into())
        .stack_size(256 << 10)
        .spawn(move || {
            if let Some(aumid) = target.strip_prefix(APPS_PREFIX) {
                if activate_aumid(aumid).is_ok() {
                    return;
                }
            }
            shell_execute_sync(&target, params.as_deref(), verb.as_deref());
        });
}

/// Opens Windows Task Manager via `ShellExecuteExW` so UAC elevation works properly.
pub fn launch_task_manager() {
    let path = system_exe("taskmgr.exe").to_string_lossy().into_owned();
    launch_async(path, None, None);
}

/// Opens the native Windows Run dialog (`shell32.dll` ordinal #61) on a background thread.
pub fn open_run_dialog() {
    let _ = std::thread::Builder::new()
        .name("run-dialog".into())
        .stack_size(256 << 10)
        .spawn(|| unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
            use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
            if let Ok(shell32) = LoadLibraryW(w!("shell32.dll")) {
                type RunFileDlgFn = unsafe extern "system" fn(
                    HWND,
                    HICON,
                    PCWSTR,
                    PCWSTR,
                    PCWSTR,
                    u32,
                );
                // Ordinal 61 = RunFileDlg
                let ord = windows::core::PCSTR(61usize as *const u8);
                if let Some(proc) = GetProcAddress(shell32, ord) {
                    let f: RunFileDlgFn = std::mem::transmute(proc);
                    f(
                        HWND::default(),
                        HICON::default(),
                        PCWSTR::null(),
                        PCWSTR::null(),
                        PCWSTR::null(),
                        0,
                    );
                }
            }
            CoUninitialize();
        });
}

fn activate_aumid(aumid: &str) -> windows::core::Result<u32> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let mgr: IApplicationActivationManager =
            CoCreateInstance(&ApplicationActivationManager, None, CLSCTX_LOCAL_SERVER)?;
        let res = mgr.ActivateApplication(&HSTRING::from(aumid), PCWSTR::null(), AO_NONE);
        CoUninitialize();
        res
    }
}

pub fn shell_execute_sync(file: &str, params: Option<&str>, verb: Option<&str>) {
    let file_h = HSTRING::from(file);
    let params_h = params.map(HSTRING::from);
    let verb_h = verb.map(HSTRING::from);
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI | SEE_MASK_INVOKEIDLIST,
            lpVerb: verb_h
                .as_ref()
                .map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr())),
            lpFile: PCWSTR(file_h.as_ptr()),
            lpParameters: params_h
                .as_ref()
                .map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr())),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        let _ = ShellExecuteExW(&mut info);
        CoUninitialize();
    }
}

/// Extracts a square premultiplied BGRA icon from a file, folder, shortcut, or `shell:AppsFolder\...`.
pub fn extract_shell_icon(path: &str, size: i32) -> Option<RgbaIcon> {
    unsafe {
        // The dock's program stands for the file manager here, whose icon is the second one in it.
        if kimpor_common::is_explorer(path) {
            let mut icon = HICON::default();
            windows::Win32::UI::Shell::SHDefExtractIconW(&HSTRING::from(path), 1, 0, Some(&mut icon), None, size as u32)
                .ok()
                .ok()?;
            let out = hicon_to_bgra(icon, size);
            let _ = windows::Win32::UI::WindowsAndMessaging::DestroyIcon(icon);
            return out;
        }
        let item: IShellItem =
            SHCreateItemFromParsingName(&HSTRING::from(path), None).ok()?;
        let factory: IShellItemImageFactory = item.cast().ok()?;
        let bmp = factory
            .GetImage(
                SIZE { cx: size, cy: size },
                SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK,
            )
            .ok()?;
        let icon = hbitmap_to_bgra(bmp);
        let _ = DeleteObject(bmp.into());
        icon
    }
}

/// Extracts premultiplied BGRA pixels from an `HICON` (handles both alpha and 1-bit mask icons).
pub fn hicon_to_bgra(icon: HICON, size: i32) -> Option<RgbaIcon> {
    if icon.is_invalid() || size <= 0 || size > 256 {
        return None;
    }
    unsafe {
        let head = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size,
            biHeight: -size,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        };
        let render_on = |bg: u8| -> Option<Vec<u8>> {
            let mut bits = std::ptr::null_mut();
            let bmp = CreateDIBSection(
                None,
                &BITMAPINFO {
                    bmiHeader: head,
                    ..Default::default()
                },
                DIB_RGB_COLORS,
                &mut bits,
                None,
                0,
            )
            .ok()?;
            let len = (size * size * 4) as usize;
            let slice = std::slice::from_raw_parts_mut(bits.cast::<u8>(), len);
            slice.fill(bg);
            let dc = CreateCompatibleDC(None);
            let old = SelectObject(dc, bmp.into());
            let ok = DrawIconEx(dc, 0, 0, icon, size, size, 0, None, DI_NORMAL).is_ok()
                && GdiFlush().as_bool();
            let out = ok.then(|| slice.to_vec());
            SelectObject(dc, old);
            let _ = DeleteDC(dc);
            let _ = DeleteObject(bmp.into());
            out
        };
        let mut black = render_on(0)?;
        let white = render_on(255)?;
        for (b, w) in black.chunks_exact_mut(4).zip(white.chunks_exact(4)) {
            let min_diff = (0..3)
                .map(|c| w[c].saturating_sub(b[c]))
                .min()
                .unwrap_or(0);
            let alpha = 255u8.saturating_sub(min_diff);
            b[3] = alpha;
            for c in 0..3 {
                b[c] = b[c].min(alpha);
            }
        }
        Some(RgbaIcon {
            width: size as u32,
            height: size as u32,
            bgra: black,
        })
    }
}

/// Extracts premultiplied BGRA pixels from a top-level window's `WM_GETICON` / class icon.
pub fn window_icon_bgra(hwnd: HWND, size: i32) -> Option<RgbaIcon> {
    unsafe {
        let mut res = 0usize;
        let _ = SendMessageTimeoutW(
            hwnd,
            WM_GETICON,
            WPARAM(ICON_BIG as usize),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            80,
            Some(&mut res),
        );
        if res == 0 {
            let _ = SendMessageTimeoutW(
                hwnd,
                WM_GETICON,
                WPARAM(ICON_SMALL2 as usize),
                LPARAM(0),
                SMTO_ABORTIFHUNG,
                80,
                Some(&mut res),
            );
        }
        if res == 0 {
            res = GetClassLongPtrW(hwnd, GCLP_HICON);
        }
        if res == 0 {
            res = GetClassLongPtrW(hwnd, GCLP_HICONSM);
        }
        if res == 0 {
            return None;
        }
        hicon_to_bgra(HICON(res as *mut c_void), size)
    }
}

fn hbitmap_to_bgra(bmp: HBITMAP) -> Option<RgbaIcon> {
    unsafe {
        let mut b = BITMAP::default();
        if GetObjectW(
            bmp.into(),
            std::mem::size_of::<BITMAP>() as i32,
            Some((&mut b as *mut BITMAP).cast()),
        ) == 0
        {
            return None;
        }
        let (w, h) = (b.bmWidth, b.bmHeight.abs());
        if w <= 0 || h <= 0 || w > 1024 || h > 1024 {
            return None;
        }
        let mut bi = BITMAPINFO::default();
        bi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            ..Default::default()
        };
        let mut px = vec![0u8; (w * h * 4) as usize];
        let dc = GetDC(None);
        let ok = GetDIBits(
            dc,
            bmp,
            0,
            h as u32,
            Some(px.as_mut_ptr().cast()),
            &mut bi,
            DIB_RGB_COLORS,
        );
        ReleaseDC(None, dc);
        if ok == 0 {
            return None;
        }
        if px.chunks_exact(4).all(|p| p[3] == 0) {
            for p in px.chunks_exact_mut(4) {
                p[3] = 255;
            }
        } else {
            // Ensure premultiplied alpha for Direct2D.
            for p in px.chunks_exact_mut(4) {
                let a = p[3] as u32;
                for c in &mut p[..3] {
                    *c = ((*c as u32 * a + 127) / 255) as u8;
                }
            }
        }
        Some(RgbaIcon {
            width: w as u32,
            height: h as u32,
            bgra: px,
        })
    }
}

/// Identity of a running or pinned application.
#[derive(Clone, Default, Debug, PartialEq, Eq, Hash)]
pub struct AppId {
    pub aumid: String,
    pub exe: String,
}

impl AppId {
    pub fn matches(&self, other: &AppId) -> bool {
        if !self.aumid.is_empty() && self.aumid.eq_ignore_ascii_case(&other.aumid) {
            return true;
        }
        if !self.exe.is_empty()
            && self.exe.eq_ignore_ascii_case(&other.exe)
            && !self.exe.ends_with("applicationframehost.exe")
        {
            return true;
        }
        false
    }

    pub fn key(&self) -> String {
        if !self.aumid.is_empty() {
            format!("aumid:{}", self.aumid.to_lowercase())
        } else {
            format!("exe:{}", self.exe.to_lowercase())
        }
    }
}

/// Snapshot of a running taskbar-eligible window.
#[derive(Clone, Debug)]
pub struct TrackedWindow {
    pub hwnd: isize,
    pub title: String,
    pub id: AppId,
    pub minimized: bool,
    pub active: bool,
    pub flashing: bool,
}

pub fn hwnd_from_isize(v: isize) -> HWND {
    HWND(v as *mut c_void)
}

pub fn window_title(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

pub fn window_class(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

pub fn process_exe_path(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
    }
}

pub fn identify_window(hwnd: HWND) -> AppId {
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let aumid = SHGetPropertyStoreForWindow::<IPropertyStore>(hwnd)
            .ok()
            .and_then(|s| store_aumid(&s))
            .unwrap_or_default();
        let exe = process_exe_path(pid).unwrap_or_default().to_lowercase();
        AppId { aumid, exe }
    }
}

unsafe fn store_aumid(store: &IPropertyStore) -> Option<String> {
    let v = store.GetValue(&PKEY_AppUserModel_ID).ok()?;
    let p = PropVariantToStringAlloc(&v).ok()?;
    take_pwstr(p).filter(|s| !s.is_empty() && !s.contains(char::is_control))
}

pub fn is_taskbar_window(hwnd: HWND) -> bool {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return false;
        }
        let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32);
        let app = ex.contains(WS_EX_APPWINDOW);
        if (ex.contains(WS_EX_TOOLWINDOW) || ex.contains(WS_EX_NOACTIVATE)) && !app {
            return false;
        }
        if !app && GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid()) {
            return false;
        }
        if GetWindowTextLengthW(hwnd) == 0 {
            return false;
        }
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );
        if cloaked != 0 {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == GetCurrentProcessId() {
            return false;
        }
        let cls = window_class(hwnd);
        !matches!(
            cls.as_str(),
            "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "Windows.UI.Core.CoreWindow"
        )
    }
}

/// Enumerates taskbar-eligible windows with a cache of `HWND -> AppId`.
pub fn enumerate_app_windows(
    cache: &mut HashMap<isize, AppId>,
    flashing: &std::collections::HashSet<isize>,
) -> Vec<TrackedWindow> {
    let mut handles: Vec<HWND> = Vec::with_capacity(48);
    unsafe extern "system" fn enum_proc(hwnd: HWND, lp: LPARAM) -> BOOL {
        if is_taskbar_window(hwnd) {
            (*(lp.0 as *mut Vec<HWND>)).push(hwnd);
        }
        BOOL(1)
    }
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut handles as *mut _ as isize));
    }
    let fg = unsafe { GetForegroundWindow() };
    cache.retain(|h, _| handles.iter().any(|w| w.0 as isize == *h));
    handles
        .into_iter()
        .map(|hwnd| {
            let key = hwnd.0 as isize;
            let id = cache
                .entry(key)
                .or_insert_with(|| identify_window(hwnd))
                .clone();
            TrackedWindow {
                hwnd: key,
                title: window_title(hwnd),
                id,
                minimized: unsafe { IsIconic(hwnd).as_bool() },
                active: hwnd == fg,
                flashing: flashing.contains(&key),
            }
        })
        .collect()
}

pub fn activate_window(hwnd: HWND) {
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindowAsync(hwnd, SW_RESTORE);
        }
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let _ = SetForegroundWindow(hwnd);
    }
}

/// Installed application entry for Start menu & search.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppEntry {
    pub name: String,
    pub target: String,
    pub key_lower: String,
}

/// Enumerates installed apps from `shell:AppsFolder` (must run on a background thread!).
pub fn enumerate_installed_apps() -> Vec<AppEntry> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let mut out = Vec::new();
        if let Ok(folder) =
            SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from("shell:AppsFolder"), None)
        {
            if let Ok(all) = folder.BindToHandler::<_, IEnumShellItems>(None, &BHID_EnumItems) {
                loop {
                    let mut one = [None];
                    if all.Next(&mut one, None).is_err() {
                        break;
                    }
                    let [Some(item)] = one else { break };
                    let name = item
                        .GetDisplayName(SIGDN_NORMALDISPLAY)
                        .ok()
                        .and_then(|p| take_pwstr(p));
                    let id = item
                        .GetDisplayName(SIGDN_PARENTRELATIVEPARSING)
                        .ok()
                        .and_then(|p| take_pwstr(p));
                    let (Some(name), Some(id)) = (name, id) else {
                        continue;
                    };
                    let target_path = item
                        .cast::<IShellItem2>()
                        .ok()
                        .and_then(|i| i.GetString(&PKEY_Link_TargetParsingPath).ok())
                        .and_then(|p| take_pwstr(p))
                        .unwrap_or_default();
                    if is_wanted_app(&name, &id, &target_path) {
                        out.push(AppEntry {
                            key_lower: name.to_lowercase(),
                            name,
                            target: format!("{APPS_PREFIX}{id}"),
                        });
                    }
                }
            }
        }
        CoUninitialize();
        if let Some(exp) = kimpor_common::sibling(kimpor_common::DOCK_EXE) {
            out.push(AppEntry {
                name: "Kimpor Explorer".into(),
                target: exp.to_string_lossy().into_owned(),
                key_lower: "kimpor explorer".into(),
            });
        }
        out.sort_by(|a, b| a.key_lower.cmp(&b.key_lower));
        out.dedup_by(|a, b| a.target.eq_ignore_ascii_case(&b.target));
        out
    }
}

pub fn is_wanted_app(name: &str, id: &str, target: &str) -> bool {
    if name.is_empty()
        || id.is_empty()
        || name.contains(char::is_control)
        || id.contains(char::is_control)
    {
        return false;
    }
    let n = name.to_lowercase();
    let t = target.to_lowercase();
    let id_l = id.to_lowercase();
    let doc_exts = [".url", ".htm", ".html", ".chm", ".txt", ".pdf", ".rtf", ".md", ".hlp"];
    if doc_exts.iter().any(|e| t.ends_with(e) || id_l.ends_with(e)) {
        return false;
    }
    !n.starts_with("uninstall")
        && !n.ends_with("uninstall")
        && !t.contains("://")
        && !id.contains("://")
}

/// Fuzzy-searches `apps` by prefix, word-start, acronym, or substring (Unicode-aware).
pub fn search_apps(apps: &[AppEntry], query: &str) -> Vec<usize> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return (0..apps.len()).collect();
    }
    let q_chars = q.chars().count();
    let mut hits: Vec<(u8, usize)> = apps
        .iter()
        .enumerate()
        .filter_map(|(i, e)| {
            let name = &e.key_lower;
            if name.starts_with(&q) {
                Some((0, i))
            } else if name
                .match_indices(&q)
                .any(|(pos, _)| name[..pos].chars().next_back().is_some_and(|c| !c.is_alphanumeric()))
            {
                Some((1, i))
            } else if q_chars >= 2
                && name
                    .split(|c: char| !c.is_alphanumeric())
                    .filter_map(|w| w.chars().next())
                    .collect::<String>()
                    .starts_with(&q)
            {
                Some((2, i))
            } else if name.contains(&q) {
                Some((3, i))
            } else {
                None
            }
        })
        .collect();
    hits.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| apps[a.1].key_lower.cmp(&apps[b.1].key_lower)));
    hits.into_iter().map(|(_, i)| i).collect()
}

/// Reads the executable's `FileDescription` or falls back to its file stem.
pub fn file_display_name(path: &str) -> String {
    if let Some(desc) = file_description(path) {
        return desc;
    }
    Path::new(path)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string())
}

fn file_description(exe: &str) -> Option<String> {
    unsafe {
        let path = HSTRING::from(exe);
        let n = GetFileVersionInfoSizeW(&path, None);
        if n == 0 {
            return None;
        }
        let mut data = vec![0u8; n as usize];
        GetFileVersionInfoW(&path, None, n, data.as_mut_ptr().cast()).ok()?;
        let query = |q: &str| -> Option<(*const u16, usize)> {
            let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
            VerQueryValueW(data.as_ptr().cast(), &HSTRING::from(q), &mut p, &mut len)
                .ok()
                .ok()?;
            (len > 0 && !p.is_null()).then_some((p as *const u16, len as usize))
        };
        let (lang, _) = query(r"\VarFileInfo\Translation").filter(|l| l.1 >= 4)?;
        let (a, b) = (*lang, *lang.add(1));
        let (s, len) = query(&format!(r"\StringFileInfo\{a:04x}{b:04x}\FileDescription"))?;
        let text = String::from_utf16_lossy(std::slice::from_raw_parts(s, len));
        let trimmed = text.trim_end_matches('\0').trim();
        (!trimmed.is_empty()).then(|| trimmed.to_string())
    }
}

/// System status indicators polled off the UI thread.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SystemStatus {
    pub volume: f32,
    pub muted: bool,
    pub has_audio: bool,
    pub network: NetworkKind,
    pub plugged: bool,
    pub battery_percent: Option<u8>,
    pub time_str: String,
    pub date_str: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NetworkKind {
    #[default]
    Offline,
    Wifi,
    Ethernet,
}

pub fn poll_system_status() -> SystemStatus {
    let (volume, muted, has_audio) = poll_audio();
    let network = poll_network();
    let (plugged, battery_percent) = poll_power();
    let (time_str, date_str) = format_clock_now();
    SystemStatus {
        volume,
        muted,
        has_audio,
        network,
        plugged,
        battery_percent,
        time_str,
        date_str,
    }
}

fn poll_audio() -> (f32, bool, bool) {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let res = (|| -> windows::core::Result<(f32, bool)> {
            let en: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let dev = en.GetDefaultAudioEndpoint(eRender, eMultimedia)?;
            let vol: IAudioEndpointVolume = dev.Activate(CLSCTX_ALL, None)?;
            Ok((vol.GetMasterVolumeLevelScalar()?, vol.GetMute()?.as_bool()))
        })();
        CoUninitialize();
        match res {
            Ok((v, m)) => (v.clamp(0.0, 1.0), m, true),
            Err(_) => (0.0, true, false),
        }
    }
}

pub fn adjust_volume(delta: f32, toggle_mute: bool) {
    let _ = std::thread::Builder::new()
        .name("audio-adjust".into())
        .stack_size(128 << 10)
        .spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            if let Ok(en) = CoCreateInstance::<_, IMMDeviceEnumerator>(
                &MMDeviceEnumerator,
                None,
                CLSCTX_ALL,
            ) {
                if let Ok(dev) = en.GetDefaultAudioEndpoint(eRender, eMultimedia) {
                    if let Ok(vol) = dev.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None) {
                        if toggle_mute {
                            if let Ok(m) = vol.GetMute() {
                                let _ = vol.SetMute(!m.as_bool(), std::ptr::null());
                            }
                        } else if let Ok(cur) = vol.GetMasterVolumeLevelScalar() {
                            let next = (cur + delta).clamp(0.0, 1.0);
                            let _ = vol.SetMasterVolumeLevelScalar(next, std::ptr::null());
                            if next > 0.0 {
                                let _ = vol.SetMute(false, std::ptr::null());
                            }
                        }
                    }
                }
            }
            CoUninitialize();
        });
}

fn poll_power() -> (bool, Option<u8>) {
    let mut s = SYSTEM_POWER_STATUS::default();
    if unsafe { GetSystemPowerStatus(&mut s) }.is_err() {
        return (true, None);
    }
    let has_battery = (s.BatteryFlag & 128) == 0 && s.BatteryLifePercent <= 100;
    (s.ACLineStatus != 0, has_battery.then_some(s.BatteryLifePercent))
}

fn poll_network() -> NetworkKind {
    // Check Wi-Fi connection first via WlanApi, then fall back to checking active Ethernet via GetIfTable2.
    unsafe {
        let (mut version, mut h) = (0u32, HANDLE::default());
        if WlanOpenHandle(2, None, &mut version, &mut h) == 0 {
            let mut list: *mut WLAN_INTERFACE_INFO_LIST = std::ptr::null_mut();
            let mut wifi_connected = false;
            if WlanEnumInterfaces(h, None, &mut list) == 0 && !list.is_null() {
                let count = (*list).dwNumberOfItems as usize;
                let base = std::ptr::addr_of!((*list).InterfaceInfo).cast::<WLAN_INTERFACE_INFO>();
                for i in 0..count {
                    let info = &*base.add(i);
                    if info.isState == wlan_interface_state_connected {
                        wifi_connected = true;
                        break;
                    }
                }
                WlanFreeMemory(list.cast());
            }
            WlanCloseHandle(h, None);
            if wifi_connected {
                return NetworkKind::Wifi;
            }
        }

        let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
        if GetIfTable2(&mut table).is_ok() && !table.is_null() {
            let count = (*table).NumEntries as usize;
            let base = std::ptr::addr_of!((*table).Table).cast::<MIB_IF_ROW2>();
            let mut eth = false;
            let mut wifi = false;
            for i in 0..count {
                let row = &*base.add(i);
                let hw = row.InterfaceAndOperStatusFlags._bitfield & 1 != 0;
                if hw
                    && row.OperStatus == IfOperStatusUp
                    && row.MediaConnectState == MediaConnectStateConnected
                {
                    if row.Type == 71 {
                        wifi = true;
                    } else if row.Type == 6 {
                        eth = true;
                    }
                }
            }
            FreeMibTable(table.cast());
            if eth {
                return NetworkKind::Ethernet;
            }
            if wifi {
                return NetworkKind::Wifi;
            }
        }
    }
    NetworkKind::Offline
}

pub fn format_clock_now() -> (String, String) {
    let mut tbuf = [0u16; 64];
    let mut dbuf = [0u16; 64];
    let time = unsafe {
        let n = GetTimeFormatEx(
            PCWSTR::null(),
            TIME_NOSECONDS,
            None,
            PCWSTR::null(),
            Some(&mut tbuf),
        ) as usize;
        if n > 1 {
            String::from_utf16_lossy(&tbuf[..n - 1])
        } else {
            String::new()
        }
    };
    let date = unsafe {
        let n = GetDateFormatEx(
            PCWSTR::null(),
            DATE_SHORTDATE,
            None,
            PCWSTR::null(),
            Some(&mut dbuf),
            PCWSTR::null(),
        ) as usize;
        if n > 1 {
            String::from_utf16_lossy(&dbuf[..n - 1])
        } else {
            String::new()
        }
    };
    (time, date)
}

/// Segoe Fluent Icons glyph for the current volume level.
pub fn volume_glyph(volume: f32, muted: bool) -> &'static str {
    if muted || volume <= 0.001 {
        "\u{E74F}" // Mute
    } else if volume < 0.33 {
        "\u{E993}" // Volume1
    } else if volume < 0.66 {
        "\u{E994}" // Volume2
    } else {
        "\u{E767}" // Volume3
    }
}

/// Segoe Fluent Icons glyph for battery charge level and charging state.
pub fn battery_glyph(pct: u8, plugged: bool) -> &'static str {
    let idx = ((pct as usize).min(100) + 5) / 10; // 0..=10
    if plugged {
        const CHARGING: [&str; 11] = [
            "\u{EBAB}", "\u{EBAC}", "\u{EBAD}", "\u{EBAE}", "\u{EBAF}", "\u{EBB0}", "\u{EBB1}",
            "\u{EBB2}", "\u{EBB3}", "\u{EBB4}", "\u{EBB5}",
        ];
        CHARGING[idx]
    } else {
        const DISCHARGING: [&str; 11] = [
            "\u{EBA0}", "\u{EBA1}", "\u{EBA2}", "\u{EBA3}", "\u{EBA4}", "\u{EBA5}", "\u{EBA6}",
            "\u{EBA7}", "\u{EBA8}", "\u{EBA9}", "\u{EBAA}",
        ];
        DISCHARGING[idx]
    }
}

pub fn network_glyph(kind: NetworkKind) -> &'static str {
    match kind {
        NetworkKind::Wifi => "\u{E701}",     // Wifi
        NetworkKind::Ethernet => "\u{E839}", // Ethernet
        NetworkKind::Offline => "\u{F384}",  // Globe / disconnected
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_search_matches_prefix_word_acronym_and_unicode() {
        let apps = vec![
            AppEntry {
                name: "Visual Studio Code".into(),
                target: "vsc".into(),
                key_lower: "visual studio code".into(),
            },
            AppEntry {
                name: "Notepad".into(),
                target: "np".into(),
                key_lower: "notepad".into(),
            },
            AppEntry {
                name: "កម្មវិធីកំណត់ចំណាំ".into(),
                target: "kh".into(),
                key_lower: "កម្មវិធីកំណត់ចំណាំ".into(),
            },
        ];
        assert_eq!(search_apps(&apps, "vsc"), vec![0]);
        assert_eq!(search_apps(&apps, "code"), vec![0]);
        assert_eq!(search_apps(&apps, "note"), vec![1]);
        assert_eq!(search_apps(&apps, "កម្ម"), vec![2]);
        assert_eq!(search_apps(&apps, "zzzz"), Vec::<usize>::new());
    }
}
