//! Which apps are running, which window belongs to which app, and how to start or raise them.

use crate::tiles::{self, Seen};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use windows::core::{Interface, Result, BOOL, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
use windows::Win32::Storage::FileSystem::*;
use windows::Win32::System::Com::StructuredStorage::PropVariantToStringAlloc;
use windows::Win32::System::Com::*;
use windows::Win32::System::Threading::*;
use windows::Win32::UI::Shell::PropertiesSystem::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// How an app is recognised. Either side may be empty.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Identity {
    pub aumid: String,
    pub exe: String,
}

impl Identity {
    /// Installed web apps share the browser's executable but deserve their own tile.
    fn is_web_app(&self) -> bool {
        self.aumid.contains("_crx_") || self.aumid.contains("-pwa-")
    }

    fn is_packaged(&self) -> bool {
        self.aumid.contains('!')
    }

    pub fn matches(&self, other: &Identity) -> bool {
        if !self.aumid.is_empty() && self.aumid.eq_ignore_ascii_case(&other.aumid) {
            return true;
        }
        if self.is_web_app() || other.is_web_app() || self.is_packaged() != other.is_packaged() && self.exe.ends_with("applicationframehost.exe") {
            return false;
        }
        !self.exe.is_empty() && self.exe == other.exe && !self.exe.ends_with("applicationframehost.exe")
    }
}

#[derive(Clone)]
pub struct AppWindow {
    pub hwnd: HWND,
    pub id: Identity,
}

/// An app tile's static description.
#[derive(Clone, Debug, PartialEq)]
pub struct AppInfo {
    pub id: Identity,
    pub name: String,
    /// What to hand to the shell to start it, and where its icon comes from.
    pub path: String,
}

#[derive(Default)]
pub struct Tracker {
    known: HashMap<isize, Identity>,
}

impl Tracker {
    /// Every window that would have had a taskbar button, front to back.
    pub fn windows(&mut self) -> Vec<AppWindow> {
        let mut handles: Vec<HWND> = Vec::with_capacity(64);
        unsafe {
            let _ = EnumWindows(Some(collect), LPARAM(&mut handles as *mut _ as isize));
        }
        self.known.retain(|h, _| handles.iter().any(|w| w.0 as isize == *h));
        handles
            .into_iter()
            .map(|hwnd| AppWindow { hwnd, id: self.known.entry(hwnd.0 as isize).or_insert_with(|| identify(hwnd)).clone() })
            .collect()
    }
}

unsafe extern "system" fn collect(hwnd: HWND, out: LPARAM) -> BOOL {
    if is_app_window(hwnd) {
        (*(out.0 as *mut Vec<HWND>)).push(hwnd);
    }
    true.into()
}

/// Whether a window belongs to the desktop shell (Explorer or Kimpor shell) and should never be
/// treated as an ordinary app window or a fullscreen game.
pub fn is_shell_desktop_window(is_shell_window: bool, same_pid_as_shell_host: bool, has_caption: bool, class: &str) -> bool {
    is_shell_window
        || matches!(
            class,
            "Progman"
                | "WorkerW"
                | "XamlExplorerHostIslandWindow"
                | "Windows.UI.Core.CoreWindow"
                | "ForegroundStaging"
                | "MultitaskingViewFrame"
                | "KimporShellHost"
        )
        || (same_pid_as_shell_host && !has_caption)
}

pub fn is_shell_window(hwnd: HWND) -> bool {
    unsafe {
        let shell_hwnd = GetShellWindow();
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let same_pid = crate::taskbar::shell_host_pid().is_some_and(|spid| spid == pid);
        let has_caption = WINDOW_STYLE(GetWindowLongPtrW(hwnd, GWL_STYLE) as u32).contains(WS_CAPTION);
        let cls = crate::taskbar::class(hwnd);
        is_shell_desktop_window(!shell_hwnd.is_invalid() && hwnd == shell_hwnd, same_pid, has_caption, &cls)
    }
}

fn is_app_window(hwnd: HWND) -> bool {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return false;
        }
        let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32);
        let app = ex.contains(WS_EX_APPWINDOW);
        if ex.contains(WS_EX_TOOLWINDOW) && !app || ex.contains(WS_EX_NOACTIVATE) && !app {
            return false;
        }
        if !app && GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid()) {
            return false;
        }
        if GetWindowTextLengthW(hwnd) == 0 {
            return false;
        }
        // Suspended store apps and windows on other virtual desktops are "cloaked".
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&mut cloaked as *mut u32).cast(), 4);
        if cloaked != 0 {
            return false;
        }
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        pid != GetCurrentProcessId() && !is_shell_window(hwnd)
    }
}

fn identify(hwnd: HWND) -> Identity {
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let aumid = SHGetPropertyStoreForWindow::<IPropertyStore>(hwnd).ok().and_then(|s| store_aumid(&s)).unwrap_or_default();
        Identity { aumid, exe: exe_of(pid).unwrap_or_default().to_lowercase() }
    }
}

unsafe fn store_aumid(s: &IPropertyStore) -> Option<String> {
    let v = s.GetValue(&PKEY_AppUserModel_ID).ok()?;
    let p = PropVariantToStringAlloc(&v).ok()?;
    // Any program can put anything here, and it ends up in line based files.
    take(p).filter(|s| !s.is_empty() && !s.contains(char::is_control))
}

/// Converts and frees a shell-allocated string.
pub unsafe fn take(p: PWSTR) -> Option<String> {
    let s = p.to_string().ok();
    CoTaskMemFree(Some(p.0.cast()));
    s
}

fn exe_of(pid: u32) -> Option<String> {
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n);
        let _ = CloseHandle(h);
        r.ok()?;
        Some(String::from_utf16_lossy(&buf[..n as usize]))
    }
}

/// Describes the app behind a window that is not pinned, from what is already known. The tile that
/// gets requested for `path` settles whether that was right.
pub fn describe(id: &Identity, clear: bool) -> AppInfo {
    if !id.aumid.is_empty() {
        let path = format!("shell:AppsFolder\\{}", id.aumid);
        match tiles::find(&path, clear) {
            Some(Seen { info: Some(i), .. }) => return AppInfo { id: id.clone(), ..i },
            // Asked before: this id is not something the shell can start.
            Some(_) if !id.exe.is_empty() => {}
            _ => return AppInfo { id: id.clone(), name: if id.exe.is_empty() { id.aumid.clone() } else { stem(&id.exe) }, path },
        }
    }
    by_exe(id, clear)
}

/// The same, going by the executable alone.
pub fn by_exe(id: &Identity, clear: bool) -> AppInfo {
    let info = tiles::find(&id.exe, clear).and_then(|s| s.info).unwrap_or_else(|| unnamed(&id.exe));
    AppInfo { id: id.clone(), ..info }
}

/// An executable or shortcut nobody has looked at closely.
pub fn unnamed(path: &str) -> AppInfo {
    AppInfo { id: Identity { aumid: String::new(), exe: path.to_lowercase() }, name: stem(path), path: path.into() }
}

/// A pin at startup. `None` if it no longer exists.
pub fn pinned(path: &str, clear: bool) -> Option<AppInfo> {
    let shell = path.strip_prefix(APPS);
    if shell.is_none() && !Path::new(path).exists() {
        return None;
    }
    if let Some(i) = tiles::find(path, clear).and_then(|s| s.info) {
        return Some(i);
    }
    match shell {
        // Looking it up is slow; the tile will bring its name.
        Some(aumid) => Some(AppInfo { id: Identity { aumid: aumid.into(), exe: String::new() }, name: String::new(), path: path.into() }),
        None => resolve(path),
    }
}

pub const APPS: &str = "shell:AppsFolder\\";

pub fn trash_full() -> bool {
    let mut info = SHQUERYRBINFO { cbSize: size_of::<SHQUERYRBINFO>() as u32, ..Default::default() };
    unsafe { SHQueryRecycleBinW(None, &mut info).is_ok() && info.i64NumItems > 0 }
}

fn stem(path: &str) -> String {
    Path::new(path).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default()
}

fn display_name(path: &str) -> Option<String> {
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path), None).ok()?;
        take(item.GetDisplayName(SIGDN_NORMALDISPLAY).ok()?)
    }
}

/// The name of the program that a window belongs to.
pub fn program(h: HWND) -> Option<String> {
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    let exe = exe_of(pid)?;
    Some(file_description(&exe).unwrap_or_else(|| stem(&exe)))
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
        // The length counts bytes for the root and VarFileInfo blocks but characters for strings.
        let query = |q: &str| -> Option<(*const u16, usize)> {
            let (mut p, mut len) = (std::ptr::null_mut(), 0u32);
            VerQueryValueW(data.as_ptr().cast(), &HSTRING::from(q), &mut p, &mut len).ok().ok()?;
            (len > 0 && !p.is_null()).then_some((p as *const u16, len as usize))
        };
        let (lang, _) = query("\\VarFileInfo\\Translation").filter(|l| l.1 >= 4)?;
        let (a, b) = (*lang, *lang.add(1));
        let (s, n) = query(&format!("\\StringFileInfo\\{a:04x}{b:04x}\\FileDescription"))?;
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(s, n));
        let s = s.trim_end_matches('\0').trim();
        (!s.is_empty()).then(|| s.to_string())
    }
}

/// Resolves a pin (shortcut, executable or AppsFolder item). `None` if it no longer exists.
pub fn resolve(path: &str) -> Option<AppInfo> {
    if let Some(aumid) = path.strip_prefix(APPS) {
        let name = display_name(path)?;
        return Some(AppInfo { id: Identity { aumid: aumid.into(), exe: String::new() }, name, path: path.into() });
    }
    if !Path::new(path).exists() {
        return None;
    }
    if path.to_lowercase().ends_with(".lnk") {
        let id = shortcut(path).unwrap_or_default();
        return Some(AppInfo { id, name: stem(path), path: path.into() });
    }
    let name = file_description(path).unwrap_or_else(|| stem(path));
    Some(AppInfo { id: Identity { aumid: String::new(), exe: path.to_lowercase() }, name, path: path.into() })
}

fn shortcut(path: &str) -> Result<Identity> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.cast::<IPersistFile>()?.Load(&HSTRING::from(path), STGM_READ)?;
        let mut buf = [0u16; 1024];
        link.GetPath(&mut buf, std::ptr::null_mut(), 0)?;
        let mut exe = PCWSTR(buf.as_ptr()).to_string().unwrap_or_default().to_lowercase();
        let aumid = link.cast::<IPropertyStore>().ok().and_then(|s| store_aumid(&s)).unwrap_or_default();
        if exe.is_empty() && aumid.eq_ignore_ascii_case("Microsoft.Windows.Explorer") {
            exe = explorer();
        }
        Ok(Identity { aumid, exe })
    }
}

pub fn explorer() -> String {
    format!("{}\\explorer.exe", std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into())).to_lowercase()
}

/// First-run pins: File Explorer plus whatever is pinned to the Windows taskbar.
pub fn default_pins() -> Vec<String> {
    let opener = current_folder_opener();
    let mut out = vec![];
    if let Ok(appdata) = std::env::var("APPDATA") {
        let dir = Path::new(&appdata).join("Microsoft\\Internet Explorer\\Quick Launch\\User Pinned\\TaskBar");
        let mut files: Vec<_> = std::fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk"))).collect();
        files.sort_by_key(|p| !p.to_string_lossy().contains("Explorer"));
        out.extend(files.iter().map(|p| p.to_string_lossy().into_owned()));
    }
    if matches!(opener, FolderOpener::KimporExplorer(_)) {
        out.retain(|p| !p.contains("Explorer"));
    }
    if !out.iter().any(|p| p.contains("Explorer")) {
        out.insert(0, choose_default_explorer_pin(&opener, explorer()));
    }
    out.push("shell:AppsFolder\\windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel".into());
    out
}

pub fn title(hwnd: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    String::from_utf16_lossy(&buf[..n as usize])
}

pub fn activate(hwnd: HWND) {
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindowAsync(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(entrance(hwnd));
    }
}

/// Where the keyboard belongs when a window comes to the front: in the dialog it is waiting for, if
/// there is one.
pub fn entrance(hwnd: HWND) -> HWND {
    unsafe {
        let popup = GetLastActivePopup(hwnd);
        if IsWindowVisible(popup).as_bool() && windows::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled(popup).as_bool() { popup } else { hwnd }
    }
}

/// The window in `list` that a dialog belongs to, or that it is.
pub fn main_window(h: HWND, list: &[AppWindow]) -> HWND {
    std::iter::successors(Some(h), |h| unsafe { GetWindow(*h, GW_OWNER) }.ok().filter(|o| !o.is_invalid())).take(8).find(|h| list.iter().any(|w| w.hwnd == *h)).unwrap_or(h)
}

/// Whether shutting down may leave part of Windows on disk to start faster. Asked to regardless,
/// `shutdown.exe` may not do anything.
pub fn fast_start() -> bool {
    use windows::Win32::System::Power::{GetPwrCapabilities, SYSTEM_POWER_CAPABILITIES};
    let mut c = SYSTEM_POWER_CAPABILITIES::default();
    unsafe { GetPwrCapabilities(&mut c) && c.HiberFilePresent && crate::reg::machine("SYSTEM\\CurrentControlSet\\Control\\Session Manager\\Power", "HiberbootEnabled") == Some(1) }
}

/// Where a window is seen to be: without the invisible resize border, which on dense displays
/// reaches far. `None` if it is minimised or lets everything through.
#[cfg_attr(feature = "snapshot", allow(dead_code))]
pub fn bounds(hwnd: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    unsafe {
        let seen = DwmGetWindowAttribute(hwnd, DWMWA_EXTENDED_FRAME_BOUNDS, (&mut r as *mut RECT).cast(), size_of::<RECT>() as u32).is_ok() || GetWindowRect(hwnd, &mut r).is_ok();
        let ghost = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TRANSPARENT.0 != 0;
        (seen && !ghost && !IsIconic(hwnd).as_bool()).then_some(r)
    }
}

/// Whether a window is one to maximise: made for it, not yet, and not put next to another one.
pub fn can_fill(hwnd: HWND) -> bool {
    unsafe {
        let style = WINDOW_STYLE(GetWindowLongPtrW(hwnd, GWL_STYLE) as u32);
        let ex = WINDOW_EX_STYLE(GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32);
        let owned = GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid());
        style.contains(WS_MAXIMIZEBOX | WS_THICKFRAME) && !ex.contains(WS_EX_TOPMOST) && !owned && !IsZoomed(hwnd).as_bool() && !IsWindowArranged(hwnd).as_bool()
    }
}

pub fn maximize(hwnd: HWND) {
    unsafe {
        let _ = ShowWindowAsync(hwnd, SW_MAXIMIZE);
    }
}

pub fn minimize(hwnd: HWND) {
    unsafe {
        let _ = ShowWindowAsync(hwnd, SW_MINIMIZE);
    }
}

pub fn close(hwnd: HWND) {
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
}

/// How a folder (or File Explorer itself) is opened.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FolderOpener {
    /// Launch `kimpor-explorer.exe` next to the dock.
    KimporExplorer(PathBuf),
    /// Hand the target to Windows (`ShellExecuteExW`).
    Windows,
}

/// Chooses the program that opens a folder: `kimpor-explorer.exe` only when it sits beside the dock
/// and the Kimpor shell is running, and Windows otherwise.
pub fn folder_opener(shell_running: bool, companion: Option<PathBuf>) -> FolderOpener {
    if shell_running {
        if let Some(exe) = companion {
            return FolderOpener::KimporExplorer(exe);
        }
    }
    FolderOpener::Windows
}

pub fn current_folder_opener() -> FolderOpener {
    folder_opener(kimpor_common::shell_running(), kimpor_common::sibling(kimpor_common::EXPLORER_EXE))
}

/// Whether `path` names `kimpor-explorer.exe`.
pub fn is_kimpor_explorer(path: &str) -> bool {
    Path::new(path).file_name().is_some_and(|n| n.eq_ignore_ascii_case(kimpor_common::EXPLORER_EXE))
}

/// Whether `id` identifies Microsoft's File Explorer.
pub fn is_windows_explorer_id(id: &Identity) -> bool {
    id.aumid.eq_ignore_ascii_case("Microsoft.Windows.Explorer")
        || Path::new(&id.exe).file_name().is_some_and(|n| n.eq_ignore_ascii_case("explorer.exe"))
}

/// What kind of folder/Explorer target a launch path represents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FolderTarget<'a> {
    NotFolder,
    Home,
    Location(&'a str),
}

pub fn classify_folder_target(path: &str, is_dir: bool) -> FolderTarget<'_> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return FolderTarget::NotFolder;
    }
    if let Some(aumid) = trimmed.strip_prefix(APPS) {
        return if aumid.eq_ignore_ascii_case("Microsoft.Windows.Explorer") {
            FolderTarget::Home
        } else {
            FolderTarget::NotFolder
        };
    }
    if trimmed.as_bytes().get(..6).is_some_and(|p| p.eq_ignore_ascii_case(b"shell:")) {
        return FolderTarget::Location(trimmed);
    }
    if trimmed.starts_with("::{") {
        return FolderTarget::Location(trimmed);
    }
    if Path::new(trimmed).file_name().is_some_and(|n| n.eq_ignore_ascii_case("explorer.exe")) {
        return FolderTarget::Home;
    }
    if is_dir {
        return FolderTarget::Location(trimmed);
    }
    FolderTarget::NotFolder
}

/// Builds the command line to open `target` in `kimpor-explorer.exe`, or `None` to let Windows
/// handle it.
pub fn folder_command(opener: &FolderOpener, target: FolderTarget<'_>, new_window: bool) -> Option<(PathBuf, Vec<String>)> {
    let FolderOpener::KimporExplorer(exe) = opener else { return None };
    let mut args = Vec::new();
    if new_window {
        args.push("--new-window".into());
    }
    match target {
        FolderTarget::NotFolder => return None,
        FolderTarget::Home => {}
        FolderTarget::Location(loc) => args.push(loc.into()),
    }
    Some((exe.clone(), args))
}

pub fn choose_default_explorer_pin(opener: &FolderOpener, windows_explorer: String) -> String {
    match opener {
        FolderOpener::KimporExplorer(exe) => exe.to_string_lossy().into_owned(),
        FolderOpener::Windows => windows_explorer,
    }
}

/// Open a folder (`shell:` name, `::{CLSID}`, or path) in `kimpor-explorer.exe` when active,
/// falling back to Windows otherwise.
pub fn open_folder(target: &str) {
    let target = target.to_owned();
    let _ = std::thread::Builder::new().stack_size(256 << 10).spawn(move || {
        let opener = current_folder_opener();
        let kind = classify_folder_target(&target, true);
        if let Some((exe, args)) = folder_command(&opener, kind, false) {
            if std::process::Command::new(exe).args(args).spawn().is_ok() {
                return;
            }
        }
        launch_sync(&target);
    });
}

/// Open `kimpor-explorer.exe` at Home (used for Win+E when Kimpor's shell is running).
pub fn open_explorer_home() {
    let _ = std::thread::Builder::new().stack_size(256 << 10).spawn(|| {
        if let Some((exe, args)) = folder_command(&current_folder_opener(), FolderTarget::Home, false) {
            let _ = std::process::Command::new(exe).args(args).spawn();
        }
    });
}

/// Open an app or folder from the dock or launcher, routing folders and File Explorer to
/// `kimpor-explorer.exe` when it is beside the dock and the shell is running.
pub fn open_app(path: &str, id: Option<Identity>) {
    open_with_mode(path, id, false);
}

pub fn new_window(path: &str, id: Option<Identity>) {
    open_with_mode(path, id, true);
}

fn open_with_mode(path: &str, id: Option<Identity>, new_window: bool) {
    let path = path.to_owned();
    let _ = std::thread::Builder::new().stack_size(256 << 10).spawn(move || {
        if new_window && is_kimpor_explorer(&path) {
            if std::process::Command::new(&path).arg("--new-window").spawn().is_ok() {
                return;
            }
            launch_sync(&path);
            return;
        }
        let opener = current_folder_opener();
        if matches!(opener, FolderOpener::KimporExplorer(_)) {
            let explorer_shortcut = || {
                path.to_lowercase().ends_with(".lnk") && unsafe {
                    let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
                    let yes = shortcut(&path).is_ok_and(|s| is_windows_explorer_id(&s));
                    CoUninitialize();
                    yes
                }
            };
            let target = if id.as_ref().is_some_and(is_windows_explorer_id) || explorer_shortcut() {
                FolderTarget::Home
            } else {
                classify_folder_target(&path, Path::new(&path).is_dir())
            };
            if let Some((exe, args)) = folder_command(&opener, target, new_window) {
                if std::process::Command::new(exe).args(args).spawn().is_ok() {
                    return;
                }
            }
        }
        launch_sync(&path);
    });
}

fn launch_sync(path: &str) {
    let path = HSTRING::from(path);
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
            lpFile: PCWSTR(path.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        let _ = ShellExecuteExW(&mut info);
        CoUninitialize();
    }
}

/// Starts something through the shell on a throwaway thread, because the shell may block.
pub fn launch(path: &str) {
    let path = path.to_owned();
    let _ = std::thread::Builder::new().stack_size(256 << 10).spawn(move || launch_sync(&path));
}

/// Where Windows keeps a program of its own. By name alone, one next to ours would come first.
pub fn system(name: &str) -> std::path::PathBuf {
    let mut buf = [0u16; 260];
    let n = unsafe { windows::Win32::System::SystemInformation::GetSystemDirectoryW(Some(&mut buf)) } as usize;
    std::path::PathBuf::from(String::from_utf16_lossy(&buf[..n.min(buf.len())])).join(name)
}

/// Everybody has the privilege to turn off the PC, but has to say so before using it.
pub fn may_shut_down() {
    use windows::Win32::Security::*;
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ADJUST_PRIVILEGES | TOKEN_QUERY, &mut token).is_err() {
            return;
        }
        let mut p = TOKEN_PRIVILEGES { PrivilegeCount: 1, ..Default::default() };
        p.Privileges[0].Attributes = SE_PRIVILEGE_ENABLED;
        if LookupPrivilegeValueW(None, SE_SHUTDOWN_NAME, &mut p.Privileges[0].Luid).is_ok() {
            let _ = AdjustTokenPrivileges(token, false, Some(&p), 0, None, None);
        }
        let _ = CloseHandle(token);
    }
}

/// For putting text into an address.
pub fn escape(s: &str) -> String {
    s.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect()
}

pub fn empty_trash() {
    let _ = std::thread::Builder::new().stack_size(256 << 10).spawn(|| unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let _ = SHEmptyRecycleBinW(None, None, 0); // Windows shows its own confirmation.
        CoUninitialize();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(aumid: &str, exe: &str) -> Identity {
        Identity { aumid: aumid.into(), exe: exe.into() }
    }

    #[test]
    fn handles_khmer_and_non_ascii_paths_without_panicking() {
        assert_eq!(classify_folder_target(r"C:\Aកក", false), FolderTarget::NotFolder);
        assert_eq!(classify_folder_target(r"C:\Aកក", true), FolderTarget::Location(r"C:\Aកក"));
        assert_eq!(classify_folder_target(r"C:\Users\ក\ឯកសារ", true), FolderTarget::Location(r"C:\Users\ក\ឯកសារ"));
        assert_eq!(classify_folder_target("កកកក", false), FolderTarget::NotFolder);
        assert_eq!(classify_folder_target("shell:កក", false), FolderTarget::Location("shell:កក"));
        assert_eq!(classify_folder_target("SHELL:កក", false), FolderTarget::Location("SHELL:កក"));
    }

    #[test]
    fn chooses_program_that_opens_a_folder() {
        let companion = PathBuf::from(r"C:\Bin\kimpor-explorer.exe");
        assert_eq!(folder_opener(true, Some(companion.clone())), FolderOpener::KimporExplorer(companion.clone()));
        assert_eq!(folder_opener(false, Some(companion.clone())), FolderOpener::Windows);
        assert_eq!(folder_opener(true, None), FolderOpener::Windows);
        assert_eq!(folder_opener(false, None), FolderOpener::Windows);

        assert_eq!(classify_folder_target("shell:RecycleBinFolder", false), FolderTarget::Location("shell:RecycleBinFolder"));
        assert_eq!(classify_folder_target("SHELL:Downloads", false), FolderTarget::Location("SHELL:Downloads"));
        assert_eq!(classify_folder_target("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}", false), FolderTarget::Location("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"));
        assert_eq!(classify_folder_target(r"C:\Windows\explorer.exe", false), FolderTarget::Home);
        assert_eq!(classify_folder_target("shell:AppsFolder\\Microsoft.Windows.Explorer", false), FolderTarget::Home);
        assert_eq!(classify_folder_target("shell:AppsFolder\\Microsoft.Paint!App", false), FolderTarget::NotFolder);
        assert_eq!(classify_folder_target(r"C:\Users\Kim\Docs", true), FolderTarget::Location(r"C:\Users\Kim\Docs"));
        assert_eq!(classify_folder_target(r"C:\Apps\code.exe", false), FolderTarget::NotFolder);
        assert_eq!(classify_folder_target("https://example.com", false), FolderTarget::NotFolder);

        let kimpor = FolderOpener::KimporExplorer(companion.clone());
        assert_eq!(folder_command(&kimpor, FolderTarget::Home, false), Some((companion.clone(), vec![])));
        assert_eq!(folder_command(&kimpor, FolderTarget::Home, true), Some((companion.clone(), vec!["--new-window".into()])));
        assert_eq!(folder_command(&kimpor, FolderTarget::Location("shell:RecycleBinFolder"), false), Some((companion.clone(), vec!["shell:RecycleBinFolder".into()])));
        assert_eq!(folder_command(&kimpor, FolderTarget::Location(r"C:\Docs"), true), Some((companion.clone(), vec!["--new-window".into(), r"C:\Docs".into()])));
        assert_eq!(folder_command(&kimpor, FolderTarget::NotFolder, false), None);
        assert_eq!(folder_command(&FolderOpener::Windows, FolderTarget::Location(r"C:\Docs"), false), None);

        assert!(is_kimpor_explorer(r"C:\Bin\KIMPOR-EXPLORER.EXE"));
        assert!(!is_kimpor_explorer(r"C:\Windows\explorer.exe"));
        assert!(is_windows_explorer_id(&id("Microsoft.Windows.Explorer", "")));
        assert!(is_windows_explorer_id(&id("", r"c:\windows\explorer.exe")));
        assert!(!is_windows_explorer_id(&id("", r"c:\bin\kimpor-explorer.exe")));
        assert_eq!(choose_default_explorer_pin(&kimpor, r"c:\windows\explorer.exe".into()), r"C:\Bin\kimpor-explorer.exe");
        assert_eq!(choose_default_explorer_pin(&FolderOpener::Windows, r"c:\windows\explorer.exe".into()), r"c:\windows\explorer.exe");
    }

    #[test]
    fn recognises_shell_desktop_windows() {
        assert!(is_shell_desktop_window(true, false, false, "CustomDesktop"));
        assert!(is_shell_desktop_window(false, false, false, "Progman"));
        assert!(is_shell_desktop_window(false, false, false, "KimporShellHost"));
        assert!(is_shell_desktop_window(false, true, false, "KimporDesktop"));
        assert!(!is_shell_desktop_window(false, true, true, "RunDialog"));
        assert!(!is_shell_desktop_window(false, false, false, "SDL_app"));
    }

    #[test]
    fn escapes_everything_special() {
        assert_eq!(escape("a b&c=\u{e9}/1"), "a%20b%26c%3D%C3%A9%2F1");
    }

    #[test]
    fn matching_rules() {
        assert!(id("Chrome", "c:\\chrome.exe").matches(&id("", "c:\\chrome.exe")));
        assert!(id("X!App", "").matches(&id("x!app", "c:\\applicationframehost.exe")));
        assert!(!id("Chrome._crx_abc", "c:\\chrome.exe").matches(&id("Chrome", "c:\\chrome.exe")));
        assert!(!id("A!App", "c:\\applicationframehost.exe").matches(&id("B!App", "c:\\applicationframehost.exe")));
        assert!(!id("", "").matches(&id("", "")));
    }
}
