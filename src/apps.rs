//! Which apps are running, which window belongs to which app, and how to start or raise them.

use crate::tiles::{self, Seen};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};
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

#[path = "files_support.rs"]
pub(crate) mod files_support;
use files_support::{command_program, folder_title, pinned_folders, refresh_due, search_uri, NEW_WINDOW, WIN_SETTINGS};
pub use files_support::{escape, THIS_PC};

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
        if crate::managed::active() {
            if let Some(list) = crate::managed::current_windows() {
                self.known.clear();
                return list
                    .into_iter()
                    .map(|w| {
                        let hwnd = HWND(w.hwnd as isize as *mut _);
                        let id = Identity { aumid: w.aumid, exe: w.exe.to_lowercase() };
                        self.known.insert(hwnd.0 as isize, id.clone());
                        AppWindow { hwnd, id }
                    })
                    .collect();
            }
        }
        let handles = app_windows();
        self.known.retain(|h, _| handles.iter().any(|w| w.0 as isize == *h));
        handles
            .into_iter()
            .map(|hwnd| AppWindow { hwnd, id: self.known.entry(hwnd.0 as isize).or_insert_with(|| identify(hwnd)).clone() })
            .collect()
    }
}

fn app_windows() -> Vec<HWND> {
    let mut handles: Vec<HWND> = Vec::with_capacity(64);
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&mut handles as *mut _ as isize));
    }
    handles
}

unsafe extern "system" fn collect(hwnd: HWND, out: LPARAM) -> BOOL {
    if is_app_window(hwnd) {
        (*(out.0 as *mut Vec<HWND>)).push(hwnd);
    }
    true.into()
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
        pid != GetCurrentProcessId()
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

/// True only when Windows' own `explorer.exe` owns the visible shell window.
pub fn explorer_is_shell() -> bool {
    unsafe {
        let hwnd = GetShellWindow();
        if hwnd.0.is_null() || !IsWindowVisible(hwnd).as_bool() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return false;
        }
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(process);
        if !ok {
            return false;
        }
        let img = String::from_utf16_lossy(&buf[..len as usize]).to_lowercase();
        img == explorer()
    }
}

fn is_explorer_pin(path: &Path, target: Option<&str>, windows_dir: &str) -> bool {
    let want = format!("{}\\explorer.exe", windows_dir.trim_end_matches(['\\', '/'])).to_lowercase();
    if let Some(t) = target.map(str::trim).filter(|s| !s.is_empty()) {
        return t.replace('/', "\\").to_lowercase() == want;
    }
    // Only check the link's own file name, never its parent folder ("...\Internet Explorer\Quick Launch\...").
    path.file_stem()
        .and_then(|s| s.to_str())
        .is_some_and(|s| s.eq_ignore_ascii_case("File Explorer") || s.eq_ignore_ascii_case("Windows Explorer") || s.eq_ignore_ascii_case("explorer"))
}

fn build_default_pins(mut entries: Vec<(PathBuf, Option<String>)>, companion: Option<&str>, windows_dir: &str) -> Vec<String> {
    entries.sort_by_key(|(p, t)| !is_explorer_pin(p, t.as_deref(), windows_dir));
    let mut out: Vec<String> = Vec::new();
    let mut has_explorer = false;
    for (p, t) in entries {
        let is_exp = is_explorer_pin(&p, t.as_deref(), windows_dir);
        if is_exp {
            has_explorer = true;
            if companion.is_some() {
                continue;
            }
        }
        out.push(p.to_string_lossy().into_owned());
    }
    if let Some(files_exe) = companion {
        out.insert(0, files_exe.to_string());
    } else if !has_explorer {
        out.insert(0, format!("{}\\explorer.exe", windows_dir.trim_end_matches(['\\', '/'])).to_lowercase());
    }
    out.push("shell:AppsFolder\\windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel".into());
    out
}

/// First-run pins: Kimpor's Files when available (otherwise File Explorer), plus whatever is pinned to the Windows taskbar.
pub fn default_pins() -> Vec<String> {
    let companion = files();
    let windows_dir = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    let mut entries = Vec::new();
    if let Ok(appdata) = std::env::var("APPDATA") {
        let dir = Path::new(&appdata).join("Microsoft\\Internet Explorer\\Quick Launch\\User Pinned\\TaskBar");
        entries = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e.eq_ignore_ascii_case("lnk")))
            .map(|p| {
                let target = shortcut(&p.to_string_lossy()).ok().map(|id| id.exe).filter(|s| !s.is_empty());
                (p, target)
            })
            .collect();
    }
    build_default_pins(entries, companion.as_deref(), &windows_dir)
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

const FILES_EXES: [&str; 2] = ["kimporfiles.exe", "kimpors-files.exe"];

pub fn is_files(path: &str) -> bool {
    Path::new(path).file_name().is_some_and(|n| FILES_EXES.iter().any(|name| n.eq_ignore_ascii_case(name)))
}

#[derive(Default)]
pub struct FilesState {
    pub exe: Option<String>,
    pub is_default: bool,
    pub destinations: Vec<(String, String)>,
}

#[derive(Default)]
pub struct FilesCache {
    pub state: FilesState,
    last_checked: Option<Instant>,
    pending: Option<Receiver<FilesState>>,
}

impl FilesCache {
    /// Scheduled by the Dock's housekeeping timer and Windows settings notifications.
    pub fn refresh(&mut self) {
        let now = Instant::now();
        if self.pending.is_some() || !refresh_due(self.last_checked, now) {
            return;
        }
        let (tx, rx) = mpsc::channel();
        if std::thread::Builder::new().name("files-state".into()).spawn(move || {
            let exe = files();
            let is_default = exe.as_deref().is_some_and(files_is_default);
            let destinations = if exe.is_some() { quick_access() } else { Vec::new() };
            let _ = tx.send(FilesState { exe, is_default, destinations });
            crate::wnd::wake();
        }).is_ok() {
            self.pending = Some(rx);
            self.last_checked = Some(now);
        }
    }

    pub fn invalidate(&mut self) {
        self.last_checked = None;
        self.refresh();
    }

    pub fn receive(&mut self) -> bool {
        let Some(rx) = &self.pending else { return false };
        match rx.try_recv() {
            Ok(state) => {
                self.state = state;
                self.pending = None;
                true
            }
            Err(TryRecvError::Disconnected) => {
                self.pending = None;
                false
            }
            Err(TryRecvError::Empty) => false,
        }
    }
}

/// True when the user's HKCU Folder open verb points at this Dock's adjacent Kimpor's Files binary.
fn files_is_default(ours: &str) -> bool {
    crate::reg::string(r"Software\Classes\Folder\shell\open\command", "")
        .as_deref()
        .and_then(command_program)
        .is_some_and(|p| p.eq_ignore_ascii_case(ours))
}

/// Find the Files copy that started this Dock, or an adjacent installation.
pub fn files() -> Option<String> {
    let dock_exe = std::env::current_exe().ok()?;
    let explicit = std::env::var("KIMPORS_FILES_EXE").ok();
    if let Some(path) = explicit.filter(|p| is_files(p) && Path::new(p).is_absolute() && Path::new(p).is_file()) {
        return Some(path);
    }
    for name in FILES_EXES {
        let path = dock_exe.with_file_name(name);
        if path.is_file() {
            return path.into_os_string().into_string().ok();
        }
    }
    // An embedded Dock launched at Windows login has no environment from Files.
    dock_exe.ancestors().nth(2).filter(|p| p.ends_with("BundledDock"))?;
    crate::config::Config::load().paired_files()
        .filter(|p| is_files(p) && Path::new(p).is_absolute() && Path::new(p).is_file())
}

fn quick_access() -> Vec<(String, String)> {
    let settings = std::env::var_os("KIMPORS_FILES_CONFIG_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("LOCALAPPDATA").map(|p| PathBuf::from(p).join(r"KimporsDock\Files")));
    let mut pins: Vec<(String, String)> = Vec::new();
    if let Some(pinned) = settings.and_then(|dir| std::fs::read_to_string(dir.join("settings.toml")).ok()).as_deref().and_then(pinned_folders) {
        for path in pinned {
            let Some(title) = folder_title(&path) else { continue };
            if !pins.iter().any(|(_, p)| p.eq_ignore_ascii_case(&path)) {
                pins.push((title.to_owned(), path));
            }
        }
    }
    if !pins.is_empty() {
        return pins;
    }
    [
        ("Desktop", FOLDERID_Desktop),
        ("Downloads", FOLDERID_Downloads),
        ("Documents", FOLDERID_Documents),
        ("Pictures", FOLDERID_Pictures),
    ].into_iter().filter_map(|(name, id)| unsafe {
        let path = SHGetKnownFolderPath(&id, KF_FLAG_DONT_VERIFY, None).ok()?;
        Some((name.to_owned(), take(path)?))
    }).collect()
}

fn spawn_files(exe: &str, arg: &str) -> std::io::Result<()> {
    let process = std::process::Command::new(exe).arg(arg).spawn()?;
    // Files can pass this permission on to its running instance, which makes the new window.
    let _ = unsafe { AllowSetForegroundWindow(process.id()) };
    Ok(())
}

/// Open a folder or a scoped search in the companion. Windows handles the same URI if it is gone.
pub fn open_files(uri: String) {
    if crate::managed::active() {
        crate::managed::send_open_files(uri);
        return;
    }
    let _ = std::thread::Builder::new().spawn(move || {
        if files().is_none_or(|exe| spawn_files(&exe, &uri).is_err()) {
            launch(&uri);
        }
    });
}

pub fn search_files(query: &str) {
    match std::env::var("USERPROFILE") {
        Ok(home) if Path::new(&home).is_absolute() => open_files(search_uri(query, Some(&home))),
        _ => launch(&search_uri(query, None)),
    }
}

pub fn new_window(path: &str) {
    if !is_files(path) {
        return launch(path);
    }
    let path = path.to_owned();
    let _ = std::thread::Builder::new().spawn(move || {
        if spawn_files(&path, NEW_WINDOW).is_err() {
            launch(&path);
        }
    });
}

pub fn files_settings(path: String) {
    let _ = std::thread::Builder::new().spawn(move || {
        let _ = spawn_files(&path, WIN_SETTINGS);
    });
}

pub fn win_e(exe: Option<String>) {
    let _ = std::thread::Builder::new().spawn(move || {
        if let Some(exe) = exe {
            let previous = unsafe { GetForegroundWindow() };
            let known = app_windows();
            if spawn_files(&exe, NEW_WINDOW).is_ok() {
                focus_new_files_window(&exe, &known, previous);
                return;
            }
        }
        // Win+E already went to the Dock. Bring up Explorer if the cached exe disappeared.
        let _ = std::process::Command::new(explorer()).spawn();
    });
}

fn focus_new_files_window(exe: &str, known: &[HWND], previous: HWND) {
    // If the Files processes could not hand off foreground permission, raise the new window
    // ourselves. A different foreground window means Windows or the user already moved focus.
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline && unsafe { GetForegroundWindow() } == previous {
        let new = app_windows().into_iter().filter(|h| !known.contains(h)).find(|h| {
            let mut pid = 0;
            unsafe { GetWindowThreadProcessId(*h, Some(&mut pid)) };
            exe_of(pid).is_some_and(|p| p.eq_ignore_ascii_case(exe))
        });
        if let Some(window) = new {
            if unsafe { GetForegroundWindow() } == previous {
                crate::wnd::focus(window);
            }
            return;
        }
        std::thread::sleep(Duration::from_millis(75));
    }
}

/// Starts something through the shell on a throwaway thread, because the shell may block.
pub fn launch(path: &str) {
    let path = HSTRING::from(path);
    let _ = std::thread::Builder::new().stack_size(256 << 10).spawn(move || unsafe {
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
    });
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

pub fn empty_trash() {
    let _ = std::thread::Builder::new().stack_size(256 << 10).spawn(|| unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let _ = SHEmptyRecycleBinW(None, None, 0); // Windows shows its own confirmation.
        CoUninitialize();
    });
}

/// Moves dropped files to the Recycle Bin on a background thread. Windows asks first about anything it cannot keep there (too
/// big, or on a drive without a bin): nothing is ever deleted for good without a word.
///
/// Not without Explorer: Windows' own delete may then pass the bin by, and only Files knows how to fill it itself.
pub fn move_to_trash(paths: Vec<String>) {
    if paths.is_empty() || crate::managed::active() {
        return;
    }
    let _ = std::thread::Builder::new().name("trash-drop".into()).stack_size(256 << 10).spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let _ = recycle(&paths);
        CoUninitialize();
    });
}

unsafe fn recycle(paths: &[String]) -> Result<()> {
    let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
    op.SetOperationFlags(FOF_ALLOWUNDO | FOF_WANTNUKEWARNING | FOFX_RECYCLEONDELETE)?;
    for p in paths {
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(p.as_str()), None)?;
        op.DeleteItem(&item, None)?;
    }
    op.PerformOperations()
}

/// Reveals a shortcut or executable's location in Kimpor's Files (or Explorer).
pub fn show_in_files(path: &str) {
    let path = path.to_owned();
    if path.starts_with(APPS) {
        return;
    }
    let _ = std::thread::Builder::new().name("show-in-files".into()).stack_size(256 << 10).spawn(move || {
        if let Some(parent) = Path::new(&path).parent() {
            if let Some(exe) = files() {
                if spawn_files(&exe, &parent.to_string_lossy()).is_ok() {
                    return;
                }
            }
        }
        let arg = format!("/select,\"{path}\"");
        let _ = std::process::Command::new(explorer()).arg(arg).spawn();
    });
}

/// Opens dropped files with the given app path on a background thread.
pub fn open_with(app_path: &str, files: Vec<String>) {
    if files.is_empty() {
        return;
    }
    let app = HSTRING::from(app_path);
    let params = files
        .into_iter()
        .map(|f| format!("\"{}\"", f.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" ");
    let params = HSTRING::from(params);
    let _ = std::thread::Builder::new().name("open-with".into()).stack_size(256 << 10).spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
            lpFile: PCWSTR(app.as_ptr()),
            lpParameters: PCWSTR(params.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        let _ = ShellExecuteExW(&mut info);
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
    fn only_the_companion_is_files() {
        assert!(is_files(r"C:\Kimpor's Dock\KIMPORFILES.EXE"));
        assert!(is_files(r"C:\Kimpor's Dock\KIMPORS-FILES.EXE"));
        assert!(!is_files(r"C:\kimpors-files.exe\other.exe"));
        assert!(!is_files(r"C:\not-kimpors-files.exe"));
        assert_eq!(command_program(r#""C:\App\kimpors-files.exe" "%1""#), Some(r"C:\App\kimpors-files.exe"));
        assert_eq!(command_program(r"C:\App\kimpors-files.exe %1"), Some(r"C:\App\kimpors-files.exe"));
        assert_eq!(command_program(""), None);
    }

    #[test]
    fn escapes_everything_special() {
        assert_eq!(escape("a b&c=\u{e9}/1"), "a%20b%26c%3D%C3%A9%2F1");
    }

    #[test]
    fn default_pins_judge_explorer_by_target_or_filename_not_parent_folder() {
        let base = r"C:\Users\u\AppData\Roaming\Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar";
        let chrome = PathBuf::from(format!(r"{base}\Google Chrome.lnk"));
        let explorer_lnk = PathBuf::from(format!(r"{base}\File Explorer.lnk"));
        let custom_name_exp = PathBuf::from(format!(r"{base}\Browse.lnk"));
        let entries = vec![
            (chrome.clone(), Some(r"c:\program files\google\chrome\chrome.exe".into())),
            (explorer_lnk.clone(), None),
            (custom_name_exp.clone(), Some(r"C:\Windows\explorer.exe".into())),
        ];
        let with_files = build_default_pins(entries.clone(), Some(r"C:\Kimpor\kimpors-files.exe"), r"C:\Windows");
        assert!(with_files.contains(&chrome.to_string_lossy().into_owned()), "Chrome must not be dropped because of 'Internet Explorer' in parent path");
        assert!(!with_files.contains(&explorer_lnk.to_string_lossy().into_owned()));
        assert!(!with_files.contains(&custom_name_exp.to_string_lossy().into_owned()));
        assert_eq!(with_files[0], r"C:\Kimpor\kimpors-files.exe");

        // Without companion Files and with only Chrome pinned, Explorer must still be inserted at 0.
        let no_exp = build_default_pins(
            vec![(chrome.clone(), Some(r"c:\program files\google\chrome\chrome.exe".into()))],
            None,
            r"C:\Windows",
        );
        assert_eq!(no_exp[0], r"c:\windows\explorer.exe");
        assert_eq!(no_exp[1], chrome.to_string_lossy());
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
