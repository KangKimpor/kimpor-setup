//! Window creation and the event queue.
//!
//! Window procedures only translate messages into `Event`s; the main loop handles them afterwards.
//! That keeps application state free of re-entrancy, whatever Windows sends us mid-call.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering::Relaxed};
use windows::core::{implement, w, Ref, Result, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::{IDataObject, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::{IDropTarget, IDropTarget_Impl, RegisterDragDrop, ReleaseStgMedium, CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_MOVE, DROPEFFECT_NONE};
use windows::Win32::System::Power::{RegisterPowerSettingNotification, POWERBROADCAST_SETTING};
use windows::Win32::System::RemoteDesktop::{WTSRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION};
use windows::Win32::System::SystemServices::{GUID_CONSOLE_DISPLAY_STATE, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Accessibility::{SetWinEventHook, HWINEVENTHOOK};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(isize)]
pub enum Id {
    /// Hidden top-level window: broadcasts, shell hook, thread wake-ups.
    Main = 1,
    Dock,
    /// Invisible window that takes the dock's mouse input.
    DockInput,
    Bar,
    /// A hair along the top of the screen that notices the pointer while the bar is away.
    Edge,
    Panel,
    Hud,
    Menu,
    Preview,
    /// The launcher.
    Pad,
    /// The app switcher.
    Switch,
    /// The name of a notification icon.
    Tip,
}

impl Id {
    fn from(v: isize) -> Option<Self> {
        use Id::*;
        [Main, Dock, DockInput, Bar, Edge, Panel, Hud, Menu, Preview, Pad, Switch, Tip].into_iter().find(|i| *i as isize == v)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// Screen coordinates throughout.
    Move(Id, f32, f32),
    Leave(Id),
    Down(Id, f32, f32),
    Up(Id, f32, f32),
    RightUp(Id, f32, f32),
    /// Notches, positive away from the user.
    Wheel(Id, f32),
    Key(Id, u16),
    Char(Id, char),
    /// Notification icons came, went or changed.
    Tray,
    Deactivated(Id),
    CaptureLost(Id),
    Drop(Vec<String>),
    /// Live OLE drag-over position on the Dock, or `None` on drag leave.
    DropHover(Option<(f32, f32)>),
    /// Files dropped on the Dock at screen coordinates.
    DropAt(Vec<String>, f32, f32),
    Shell(u32, isize),
    AppBar(Id, u32, isize),
    Hook(HookKey),
    DisplayChanged,
    WallpaperChanged,
    SettingsChanged,
    PowerChanged,
    /// The display was switched on or off.
    Screen(bool),
    /// The session was locked or unlocked.
    Locked(bool),
    ExplorerRestarted,
    /// Something went into or out of the Recycle Bin.
    TrashChanged,
    EndSession,
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum HookKey {
    ControlCenter,
    VolumeUp,
    VolumeDown,
    Mute,
    /// The Windows key by itself.
    Launcher,
    /// It has gone down and may become that.
    GetReady,
    /// But it was part of a shortcut.
    NeverMind,
    /// Alt+Tab: on to the next window, or back.
    Switch(bool),
    /// Alt was released.
    SwitchTo,
    /// Win+E when Kimpor's Files is the default file manager.
    Files,
    SwitchOff,
}

pub const WM_WAKE: u32 = WM_APP;
pub const WM_HOOK: u32 = WM_APP + 1;
pub const WM_APPBAR: u32 = WM_APP + 2;
pub const WM_TRAY: u32 = WM_APP + 9;
pub const WM_TOGGLE: u32 = WM_APP + 3;
const WM_TRASH: u32 = WM_APP + 4;

static MAIN: AtomicIsize = AtomicIsize::new(0);
static SHELL_MSG: AtomicU32 = AtomicU32::new(0);
static TASKBAR_MSG: AtomicU32 = AtomicU32::new(0);
static DOCK_RESIZE_CURSOR: AtomicBool = AtomicBool::new(false);

/// What is being dragged is no list of files.
static DROP_FOREIGN: AtomicBool = AtomicBool::new(false);
/// The place under the pointer does not take the files.
static DROP_REFUSED: AtomicBool = AtomicBool::new(false);

pub fn refuse_drop(on: bool) {
    DROP_REFUSED.store(on, Relaxed);
}

fn drop_effect(good: DROPEFFECT) -> DROPEFFECT {
    if DROP_FOREIGN.load(Relaxed) || DROP_REFUSED.load(Relaxed) { DROPEFFECT_NONE } else { good }
}

pub fn set_dock_resize_cursor(on: bool) {
    DOCK_RESIZE_CURSOR.store(on, Relaxed);
}

static QUEUE: Mutex<VecDeque<Event>> = Mutex::new(VecDeque::new());

thread_local! {
    static TRACKING: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
}

/// Deterministic class name and main window title. Explicit env vars win; otherwise a non-empty
/// `KIMPOR_CONFIG_DIR` gets a hashed test suffix so isolated copies never collide with the user's Dock.
pub fn window_names(
    config_dir: Option<&str>,
    explicit_class: Option<&str>,
    explicit_title: Option<&str>,
) -> (String, String) {
    let class = explicit_class
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let title = explicit_title
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if let (Some(c), Some(t)) = (class.clone(), title.clone()) {
        return (c, t);
    }
    if let Some(dir) = config_dir.filter(|s| !s.is_empty()) {
        let mut h: u32 = 0x811c_9dc5;
        for b in dir.to_ascii_lowercase().bytes() {
            h ^= b as u32;
            h = h.wrapping_mul(0x0100_0193);
        }
        return (
            class.unwrap_or_else(|| format!("KimporsDockTest-{h:08x}")),
            title.unwrap_or_else(|| format!("KimporsDockMainTest-{h:08x}")),
        );
    }
    (
        class.unwrap_or_else(|| "KimporsDock".to_string()),
        title.unwrap_or_else(|| "KimporsDockMain".to_string()),
    )
}

fn names_utf16() -> &'static (Vec<u16>, Vec<u16>) {
    static NAMES: OnceLock<(Vec<u16>, Vec<u16>)> = OnceLock::new();
    NAMES.get_or_init(|| {
        let cfg = std::env::var("KIMPOR_CONFIG_DIR").ok();
        let cls = std::env::var("KIMPOR_WINDOW_CLASS").ok();
        let ttl = std::env::var("KIMPOR_WINDOW_TITLE").ok();
        let (c, t) = window_names(cfg.as_deref(), cls.as_deref(), ttl.as_deref());
        (
            c.encode_utf16().chain(std::iter::once(0)).collect(),
            t.encode_utf16().chain(std::iter::once(0)).collect(),
        )
    })
}

pub fn class() -> PCWSTR {
    PCWSTR(names_utf16().0.as_ptr())
}

pub fn main_title() -> PCWSTR {
    PCWSTR(names_utf16().1.as_ptr())
}

pub fn push(e: Event) {
    let mut q = QUEUE.lock().unwrap_or_else(|e| e.into_inner());
    // Fold bursts of mouse moves into the latest one.
    if let (Event::Move(a, ..), Some(Event::Move(b, ..))) = (&e, q.back()) {
        if a == b {
            q.pop_back();
        }
    }
    q.push_back(e);
}

pub fn pop() -> Option<Event> {
    QUEUE.lock().unwrap_or_else(|e| e.into_inner()).pop_front()
}

/// Wakes the main loop from any thread.
pub fn wake() {
    post(WM_WAKE, 0);
}

pub fn post(msg: u32, w: usize) {
    unsafe {
        let _ = PostMessageW(Some(main_window()), msg, WPARAM(w), LPARAM(0));
    }
}

pub fn main_window() -> HWND {
    HWND(MAIN.load(Relaxed) as *mut _)
}

pub fn register() -> Result<()> {
    unsafe {
        let class = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: GetModuleHandleW(None)?.into(), hCursor: LoadCursorW(None, IDC_ARROW)?, lpszClassName: class(), ..Default::default() };
        if RegisterClassW(&class) == 0 {
            return Err(windows::core::Error::from_thread());
        }
        TASKBAR_MSG.store(RegisterWindowMessageW(w!("TaskbarCreated")), Relaxed);
        SHELL_MSG.store(RegisterWindowMessageW(w!("SHELLHOOK")), Relaxed);
        Ok(())
    }
}

pub fn create(id: Id) -> Result<HWND> {
    let ex = WS_EX_TOOLWINDOW | match id {
        // Painted by hand, see paper.rs.
        Id::Bar | Id::Tip => WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_LAYERED,
        _ => WS_EX_NOREDIRECTIONBITMAP,
    } | match id {
        Id::Main => WINDOW_EX_STYLE(0),
        Id::Panel | Id::Menu | Id::Pad => WS_EX_TOPMOST,
        // Click-through: transparent for hit testing, layered so that applies across processes.
        Id::Dock | Id::Hud | Id::Tip => WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT,
        _ => WS_EX_TOPMOST | WS_EX_NOACTIVATE,
    };
    unsafe {
        let hwnd = CreateWindowExW(ex, class(), if id == Id::Main { main_title() } else { w!("Kimpor's Dock") }, WS_POPUP, 0, 0, 1, 1, None, None, Some(GetModuleHandleW(None)?.into()), Some(id as isize as *const _))?;
        if id == Id::Main {
            MAIN.store(hwnd.0 as isize, Relaxed);
            let _ = RegisterShellHookWindow(hwnd);
            watch_trash(hwnd);
            watch_moves();
            // The offscreen test bench has to draw whether or not anyone is there.
            if !cfg!(feature = "snapshot") {
                let _ = RegisterPowerSettingNotification(HANDLE(hwnd.0), &GUID_CONSOLE_DISPLAY_STATE, DEVICE_NOTIFY_WINDOW_HANDLE);
                let _ = WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION);
            }
        }
        if ex.contains(WS_EX_LAYERED) && !matches!(id, Id::Bar | Id::Tip) {
            SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA)?;
        }
        if id == Id::DockInput {
            let target: IDropTarget = DockDropTarget.into();
            if RegisterDragDrop(hwnd, &target).is_err() {
                DragAcceptFiles(hwnd, true);
            }
        }
        Ok(hwnd)
    }
}

#[implement(IDropTarget)]
struct DockDropTarget;

fn file_list() -> FORMATETC {
    FORMATETC { cfFormat: CF_HDROP.0, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 }
}

fn drop_files(data: Ref<IDataObject>) -> Vec<String> {
    let Some(obj) = data.as_ref() else { return vec![] };
    let fmt = file_list();
    unsafe {
        let Ok(mut med) = obj.GetData(&fmt) else { return vec![] };
        let drop = HDROP(med.u.hGlobal.0);
        let n = DragQueryFileW(drop, u32::MAX, None);
        let files = (0..n)
            .map(|i| {
                let mut buf = vec![0u16; DragQueryFileW(drop, i, None) as usize + 1];
                DragQueryFileW(drop, i, Some(&mut buf));
                String::from_utf16_lossy(&buf[..buf.len().saturating_sub(1)])
            })
            .collect();
        ReleaseStgMedium(&mut med);
        files
    }
}

#[allow(non_snake_case)]
impl IDropTarget_Impl for DockDropTarget_Impl {
    fn DragEnter(&self, data: Ref<IDataObject>, _: MODIFIERKEYS_FLAGS, pt: &POINTL, pdweffect: *mut DROPEFFECT) -> Result<()> {
        let files = data.as_ref().is_some_and(|d| unsafe { d.QueryGetData(&file_list()) } == S_OK);
        DROP_FOREIGN.store(!files, Relaxed);
        DROP_REFUSED.store(false, Relaxed);
        if files {
            push(Event::DropHover(Some((pt.x as f32, pt.y as f32))));
        }
        unsafe { *pdweffect = drop_effect(DROPEFFECT_COPY | DROPEFFECT_MOVE) };
        Ok(())
    }
    fn DragOver(&self, _: MODIFIERKEYS_FLAGS, pt: &POINTL, pdweffect: *mut DROPEFFECT) -> Result<()> {
        if !DROP_FOREIGN.load(Relaxed) {
            push(Event::DropHover(Some((pt.x as f32, pt.y as f32))));
        }
        unsafe { *pdweffect = drop_effect(DROPEFFECT_COPY | DROPEFFECT_MOVE) };
        Ok(())
    }
    fn DragLeave(&self) -> Result<()> {
        push(Event::DropHover(None));
        Ok(())
    }
    fn Drop(&self, data: Ref<IDataObject>, _: MODIFIERKEYS_FLAGS, pt: &POINTL, pdweffect: *mut DROPEFFECT) -> Result<()> {
        let files = drop_files(data);
        push(Event::DropHover(None));
        if !files.is_empty() {
            push(Event::DropAt(files, pt.x as f32, pt.y as f32));
        }
        // Never "moved": a program that hears that deletes its own copy.
        unsafe { *pdweffect = drop_effect(DROPEFFECT_COPY) };
        Ok(())
    }
}

/// Asks the shell to report Recycle Bin changes, so nothing has to poll for them.
unsafe fn watch_trash(hwnd: HWND) {
    if let Ok(bin) = SHGetKnownFolderIDList(&FOLDERID_RecycleBinFolder, 0, None) {
        let entry = SHChangeNotifyEntry { pidl: bin, fRecursive: true.into() };
        SHChangeNotifyRegister(hwnd, SHCNRF_ShellLevel | SHCNRF_NewDelivery, SHCNE_ALLEVENTS.0 as i32, WM_TRASH, 1, &entry);
        windows::Win32::System::Com::CoTaskMemFree(Some(bin.cast()));
    }
}

/// The shell hook says nothing when a window has been moved, sized or minimised by hand.
unsafe fn watch_moves() {
    for (from, to) in [(EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZEEND), (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND)] {
        // Lives as long as the process does.
        let _ = SetWinEventHook(from, to, None, Some(on_moved), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS);
    }
}

unsafe extern "system" fn on_moved(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
    push(Event::Shell(0, 0));
}

pub fn place(hwnd: HWND, r: RECT) {
    unsafe {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOACTIVATE | SWP_NOOWNERZORDER);
    }
}

/// Moves a window and leaves everything else about it alone.
pub fn shift(hwnd: HWND, x: i32, y: i32) {
    unsafe {
        let _ = SetWindowPos(hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOREDRAW);
    }
}

pub fn raise_topmost(hwnd: HWND) {
    unsafe {
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER);
    }
}

pub fn show(hwnd: HWND, on: bool) {
    unsafe {
        let _ = ShowWindow(hwnd, if on { SW_SHOWNA } else { SW_HIDE });
        if !on {
            // A hidden window may never hear that the mouse left it.
            TRACKING.with_borrow_mut(|t| t.retain(|h| *h != hwnd.0 as isize));
        }
    }
}

/// Hides or reveals a window to screen capture (including our own).
pub fn exclude_from_capture(hwnd: HWND, on: bool) {
    unsafe {
        let _ = SetWindowDisplayAffinity(hwnd, if on { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE });
    }
}

/// The text on the clipboard.
pub fn pasted() -> String {
    use windows::Win32::System::{DataExchange::*, Memory::*, Ole::CF_UNICODETEXT};
    unsafe {
        if OpenClipboard(None).is_err() {
            return String::new();
        }
        let mut text = String::new();
        if let Ok(h) = GetClipboardData(CF_UNICODETEXT.0 as u32) {
            let h = HGLOBAL(h.0);
            let p = GlobalLock(h).cast::<u16>();
            if !p.is_null() {
                let all = std::slice::from_raw_parts(p, (GlobalSize(h) / 2).min(400));
                text = String::from_utf16_lossy(all.split(|c| *c == 0).next().unwrap_or_default());
                let _ = GlobalUnlock(h);
            }
        }
        let _ = CloseClipboard();
        text
    }
}

/// Brings a window to the front, ours or another app's. Whoever sent the last input may do that, so
/// where it was a key that asked and not a click on us, we send some. (Borrowing the input queue of
/// the app in front would work too, but if that app hangs, so do we.)
pub fn focus(hwnd: HWND) {
    use windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY;
    for _ in 0..3 {
        unsafe {
            if SetForegroundWindow(hwnd).as_bool() && GetForegroundWindow() == hwnd {
                return;
            }
        }
        crate::hooks::tap(&[VIRTUAL_KEY(0xE8)]); // a key that means nothing
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lp.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
    }
    let Some(id) = Id::from(GetWindowLongPtrW(hwnd, GWLP_USERDATA)) else {
        return DefWindowProcW(hwnd, msg, wp, lp);
    };
    let xy = || {
        let mut p = POINT { x: lp.0 as i16 as i32, y: (lp.0 >> 16) as i16 as i32 };
        let _ = windows::Win32::Graphics::Gdi::ClientToScreen(hwnd, &mut p);
        (p.x as f32, p.y as f32)
    };
    match msg {
        WM_MOUSEMOVE => {
            let key = hwnd.0 as isize;
            if TRACKING.with_borrow_mut(|t| !t.contains(&key) && { t.push(key); true }) {
                let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                let _ = TrackMouseEvent(&mut t);
            }
            let (x, y) = xy();
            if id == Id::Edge {
                show(hwnd, false); // at once: a click may follow, and that is for the app below
            }
            push(Event::Move(id, x, y));
        }
        WM_MOUSELEAVE => {
            TRACKING.with_borrow_mut(|t| t.retain(|h| *h != hwnd.0 as isize));
            push(Event::Leave(id));
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            SetCapture(hwnd);
            let (x, y) = xy();
            push(Event::Down(id, x, y));
        }
        WM_LBUTTONUP => {
            let (x, y) = xy();
            push(Event::Up(id, x, y));
            let _ = ReleaseCapture();
        }
        WM_CAPTURECHANGED => push(Event::CaptureLost(id)),
        WM_SETCURSOR if id == Id::DockInput => {
            let cur = if DOCK_RESIZE_CURSOR.load(Relaxed) { IDC_SIZENS } else { IDC_ARROW };
            if let Ok(c) = LoadCursorW(None, cur) {
                SetCursor(Some(c));
                return LRESULT(1);
            }
        }
        WM_RBUTTONUP => {
            let (x, y) = xy();
            push(Event::RightUp(id, x, y));
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => push(Event::Wheel(id, (wp.0 >> 16) as i16 as f32 / 120.0)),
        WM_KEYDOWN => push(Event::Key(id, wp.0 as u16)),
        WM_SYSKEYDOWN if id == Id::Bar && wp.0 as u16 == VK_F10.0 => {
            push(Event::Key(id, wp.0 as u16));
            return LRESULT(0);
        }
        // Characters outside the basic plane come in halves.
        WM_CHAR => {
            static HIGH: AtomicU32 = AtomicU32::new(0);
            let (unit, high) = (wp.0 as u16, HIGH.swap(0, Relaxed) as u16);
            if (0xD800..0xDC00).contains(&unit) {
                HIGH.store(unit as u32, Relaxed);
            } else {
                let pair = [high, unit];
                char::decode_utf16(pair[(high == 0) as usize..].iter().copied()).flatten().for_each(|c| push(Event::Char(id, c)));
            }
        }
        WM_MOUSEACTIVATE if !matches!(id, Id::Panel | Id::Menu | Id::Pad) => return LRESULT(MA_NOACTIVATE as isize),
        WM_ACTIVATE if wp.0 & 0xffff == 0 => push(Event::Deactivated(id)),
        WM_DROPFILES => {
            let drop = HDROP(wp.0 as *mut _);
            let n = DragQueryFileW(drop, u32::MAX, None);
            let files = (0..n)
                .map(|i| {
                    let mut buf = vec![0u16; DragQueryFileW(drop, i, None) as usize + 1];
                    DragQueryFileW(drop, i, Some(&mut buf));
                    String::from_utf16_lossy(&buf[..buf.len() - 1])
                })
                .collect();
            DragFinish(drop);
            push(Event::Drop(files));
        }
        WM_TRAY if wp.0 != 0 => {} // only a name; waking up for it is enough
        WM_TRAY => push(Event::Tray),
        WM_APPBAR => push(Event::AppBar(id, wp.0 as u32, lp.0)),
        WM_HOOK => push(Event::Hook(match wp.0 {
            0 => HookKey::ControlCenter,
            1 => HookKey::VolumeUp,
            2 => HookKey::VolumeDown,
            3 => HookKey::Mute,
            4 => HookKey::Launcher,
            5 => HookKey::GetReady,
            6 => HookKey::Switch(false),
            7 => HookKey::Switch(true),
            8 => HookKey::SwitchTo,
            10 => HookKey::NeverMind,
            11 => HookKey::Files,
            _ => HookKey::SwitchOff,
        })),
        WM_TRASH => {
            // The details arrive in shared memory that has to be released.
            let h = SHChangeNotification_Lock(HANDLE(wp.0 as *mut _), lp.0 as u32, None, None);
            if !h.is_invalid() {
                let _ = SHChangeNotification_Unlock(HANDLE(h.0));
            }
            push(Event::TrashChanged);
        }
        WM_TOGGLE => push(Event::Hook(HookKey::ControlCenter)),
        WM_DISPLAYCHANGE | WM_DPICHANGED if id == Id::Main => push(Event::DisplayChanged),
        WM_SETTINGCHANGE if id == Id::Main => push(if wp.0 as u32 == SPI_SETDESKWALLPAPER.0 { Event::WallpaperChanged } else { Event::SettingsChanged }),
        // Every window hears about power, one is enough.
        WM_POWERBROADCAST if id == Id::Main && wp.0 as u32 == PBT_POWERSETTINGCHANGE => {
            let s = lp.0 as *const POWERBROADCAST_SETTING;
            if !s.is_null() && (*s).PowerSetting == GUID_CONSOLE_DISPLAY_STATE && (*s).DataLength >= 1 {
                push(Event::Screen((*s).Data[0] != 0)); // 0 is off, 1 on, 2 dimmed
            }
        }
        WM_POWERBROADCAST if id == Id::Main => push(Event::PowerChanged),
        WM_WTSSESSION_CHANGE if id == Id::Main && wp.0 as u32 == WTS_SESSION_LOCK => push(Event::Locked(true)),
        WM_WTSSESSION_CHANGE if id == Id::Main && wp.0 as u32 == WTS_SESSION_UNLOCK => push(Event::Locked(false)),
        WM_ENDSESSION if id == Id::Main && wp.0 != 0 => {
            // Windows may end the process as soon as this returns, so there is no later.
            // If Open at Login is enabled, leave auto-hide intact across reboot so Explorer
            // doesn't flash the original taskbar before we launch on next sign-in.
            if !crate::managed::active() && !crate::login::enabled() {
                crate::taskbar::rescue(false);
            }
            push(Event::EndSession);
        }
        WM_CLOSE if id == Id::Main => {
            push(Event::Quit);
            return LRESULT(0);
        }
        WM_CLOSE => return LRESULT(0),
        // The dock's input window has no surface; claiming the erase avoids needless work.
        WM_ERASEBKGND => return LRESULT(1),
        m if m == SHELL_MSG.load(Relaxed) && id == Id::Main => push(Event::Shell(wp.0 as u32, lp.0)),
        m if m == TASKBAR_MSG.load(Relaxed) && id == Id::Main && !crate::managed::active() && !crate::tray::asked() => push(Event::ExplorerRestarted),
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    match msg {
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONUP | WM_KEYDOWN | WM_APPBAR | WM_TRAY | WM_HOOK | WM_TOGGLE | WM_TRASH => LRESULT(0),
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_names_isolate_config_dir_and_honor_explicit_env() {
        assert_eq!(window_names(None, None, None), ("KimporsDock".into(), "KimporsDockMain".into()));
        let (c, t) = window_names(Some(r"C:\tmp\test-dock"), None, None);
        assert!(c.starts_with("KimporsDockTest-") && c != "KimporsDock");
        assert!(t.starts_with("KimporsDockMainTest-") && t != "KimporsDockMain");
        assert_eq!(
            window_names(Some(r"C:\tmp\test-dock"), Some("CustomClass"), Some("CustomTitle")),
            ("CustomClass".into(), "CustomTitle".into())
        );
    }

    #[test]
    fn events_pushed_from_another_thread_reach_the_main_loop() {
        while pop().is_some() {}
        std::thread::spawn(|| {
            push(Event::SettingsChanged);
        })
        .join()
        .unwrap();
        assert_eq!(pop(), Some(Event::SettingsChanged));
    }
}
