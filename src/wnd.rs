//! Window creation and the event queue.
//!
//! Window procedures only translate messages into `Event`s; the main loop handles them afterwards.
//! That keeps application state free of re-entrancy, whatever Windows sends us mid-call.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering::Relaxed};
use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{RegisterPowerSettingNotification, POWERBROADCAST_SETTING};
use windows::Win32::System::RemoteDesktop::{WTSRegisterSessionNotification, NOTIFY_FOR_THIS_SESSION};
use windows::Win32::System::SystemServices::GUID_CONSOLE_DISPLAY_STATE;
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
}

impl Id {
    fn from(v: isize) -> Option<Self> {
        use Id::*;
        [Main, Dock, DockInput, Bar, Edge, Panel, Hud, Menu, Preview].into_iter().find(|i| *i as isize == v)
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
    Deactivated(Id),
    CaptureLost(Id),
    Drop(Vec<String>),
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
}

pub const WM_WAKE: u32 = WM_APP;
pub const WM_HOOK: u32 = WM_APP + 1;
pub const WM_APPBAR: u32 = WM_APP + 2;
pub const WM_TOGGLE: u32 = WM_APP + 3;
const WM_TRASH: u32 = WM_APP + 4;

static MAIN: AtomicIsize = AtomicIsize::new(0);
static SHELL_MSG: AtomicU32 = AtomicU32::new(0);
static TASKBAR_MSG: AtomicU32 = AtomicU32::new(0);

thread_local! {
    static QUEUE: RefCell<VecDeque<Event>> = const { RefCell::new(VecDeque::new()) };
    static TRACKING: RefCell<Vec<isize>> = const { RefCell::new(Vec::new()) };
}

pub const CLASS: PCWSTR = w!("KimporsDock");
pub const MAIN_TITLE: PCWSTR = w!("KimporsDockMain");

pub fn push(e: Event) {
    QUEUE.with_borrow_mut(|q| {
        // Fold bursts of mouse moves into the latest one.
        if let (Event::Move(a, ..), Some(Event::Move(b, ..))) = (&e, q.back()) {
            if a == b {
                q.pop_back();
            }
        }
        q.push_back(e);
    });
}

pub fn pop() -> Option<Event> {
    QUEUE.with_borrow_mut(|q| q.pop_front())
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
        let class = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: GetModuleHandleW(None)?.into(), hCursor: LoadCursorW(None, IDC_ARROW)?, lpszClassName: CLASS, ..Default::default() };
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
        Id::Bar => WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_LAYERED,
        _ => WS_EX_NOREDIRECTIONBITMAP,
    } | match id {
        Id::Main => WINDOW_EX_STYLE(0),
        Id::Panel | Id::Menu => WS_EX_TOPMOST,
        // Click-through: transparent for hit testing, layered so that applies across processes.
        Id::Dock | Id::Hud => WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_LAYERED | WS_EX_TRANSPARENT,
        _ => WS_EX_TOPMOST | WS_EX_NOACTIVATE,
    };
    unsafe {
        let hwnd = CreateWindowExW(ex, CLASS, if id == Id::Main { MAIN_TITLE } else { w!("Kimpor's Dock") }, WS_POPUP, 0, 0, 1, 1, None, None, Some(GetModuleHandleW(None)?.into()), Some(id as isize as *const _))?;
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
        if ex.contains(WS_EX_LAYERED) && id != Id::Bar {
            SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA)?;
        }
        if id == Id::DockInput {
            DragAcceptFiles(hwnd, true);
        }
        Ok(hwnd)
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

/// Takes the keyboard focus, which is also how popups learn that the user clicked elsewhere.
pub fn focus(hwnd: HWND) {
    unsafe {
        if SetForegroundWindow(hwnd).as_bool() && GetForegroundWindow() == hwnd {
            return;
        }
        // Opened by keyboard: borrow the foreground thread's input state.
        use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
        let (me, other) = (GetCurrentThreadId(), GetWindowThreadProcessId(GetForegroundWindow(), None));
        if other != 0 && other != me && AttachThreadInput(me, other, true).as_bool() {
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
            let _ = AttachThreadInput(me, other, false);
        }
    }
}

/// Gives what was just pressed or scrolled on the edge window to whatever is under it: tabs and close
/// buttons reach up to the first row of pixels, and have to keep working there.
unsafe fn pass_on(hwnd: HWND, msg: u32, wp: WPARAM) {
    show(hwnd, false);
    // Input is injected as the physical button, which Windows may then swap.
    let swapped = GetSystemMetrics(SM_SWAPBUTTON) != 0;
    let left = (MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, VK_LBUTTON);
    let right = (MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, VK_RBUTTON);
    let high = (wp.0 >> 16) as u16;
    let (down, up, key) = match msg {
        WM_LBUTTONDOWN => if swapped { right } else { left },
        WM_RBUTTONDOWN => if swapped { left } else { right },
        WM_MBUTTONDOWN => (MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP, VK_MBUTTON),
        WM_XBUTTONDOWN => (MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, if high == 1 { VK_XBUTTON1 } else { VK_XBUTTON2 }),
        WM_MOUSEWHEEL => (MOUSEEVENTF_WHEEL, MOUSE_EVENT_FLAGS(0), VIRTUAL_KEY(0)),
        _ => (MOUSEEVENTF_HWHEEL, MOUSE_EVENT_FLAGS(0), VIRTUAL_KEY(0)),
    };
    let data = match msg {
        WM_XBUTTONDOWN => high as u32,
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => high as i16 as i32 as u32,
        _ => 0,
    };
    let input = |flags| INPUT { r#type: INPUT_MOUSE, Anonymous: INPUT_0 { mi: MOUSEINPUT { mouseData: data, dwFlags: flags, ..Default::default() } } };
    let all = match up.0 != 0 {
        false => vec![input(down)],
        // We were too slow and it is over already.
        true if GetAsyncKeyState(key.0 as i32) >= 0 => vec![input(down), input(up)],
        // Until the button is released everything goes to the window it was pressed on, which is
        // this one. So release it here and press it there; the real release then follows by itself.
        true => vec![input(up), input(down)],
    };
    SendInput(&all, size_of::<INPUT>() as i32);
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
    if id == Id::Edge && matches!(msg, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN | WM_MOUSEWHEEL | WM_MOUSEHWHEEL) {
        pass_on(hwnd, msg, wp);
        push(Event::Down(id, 0.0, 0.0));
        return LRESULT(0);
    }
    match msg {
        WM_MOUSEMOVE => {
            let key = hwnd.0 as isize;
            if TRACKING.with_borrow_mut(|t| !t.contains(&key) && { t.push(key); true }) {
                let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                let _ = TrackMouseEvent(&mut t);
            }
            let (x, y) = xy();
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
        WM_RBUTTONUP => {
            let (x, y) = xy();
            push(Event::RightUp(id, x, y));
        }
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => push(Event::Wheel(id, (wp.0 >> 16) as i16 as f32 / 120.0)),
        WM_KEYDOWN => push(Event::Key(id, wp.0 as u16)),
        WM_MOUSEACTIVATE if !matches!(id, Id::Panel | Id::Menu) => return LRESULT(MA_NOACTIVATE as isize),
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
        WM_APPBAR => push(Event::AppBar(id, wp.0 as u32, lp.0)),
        WM_HOOK => push(Event::Hook(match wp.0 {
            0 => HookKey::ControlCenter,
            1 => HookKey::VolumeUp,
            2 => HookKey::VolumeDown,
            _ => HookKey::Mute,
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
            if !crate::login::enabled() {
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
        m if m == TASKBAR_MSG.load(Relaxed) && id == Id::Main => push(Event::ExplorerRestarted),
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    match msg {
        WM_MOUSEMOVE | WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONUP | WM_KEYDOWN | WM_APPBAR | WM_HOOK | WM_TOGGLE | WM_TRASH => LRESULT(0),
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
