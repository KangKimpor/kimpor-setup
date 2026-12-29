//! Main Win32 window for Kimpor's Explorer:
//! - Custom titlebar with Mica Alt & Snap Layouts (`HTMAXBUTTON`).
//! - Safe `Rc<RefCell<ExplorerWindow>>` ownership: RefMut is NEVER held across modal menus,
//!   OLE `DoDragDrop`, or confirmation dialogs (fixes #20).
//! - Native child `EDIT` controls bound to `(tab_id, load_gen, entry_key)` sessions for full
//!   Khmer/Chinese IME support and zero cross-tab rename corruption (fixes #15).
//! - Identity-only refresh selection (#16), clean Home/This PC separation (#17), grouped visual
//!   navigation (#24), eviction-aware thumbnail reload & O(batch) search (#25), proper `Alt+F4`
//!   passthrough (#26), background `IContextMenu` (#35), and `SHChangeNotifyRegister` live virtual refresh.

use crate::address::parse_address;
use crate::cli::{decode_ipc, encode_ipc, LaunchRequest};
use crate::clipboard::{
    format_copy_as_path, get_clipboard_payload, has_clipboard_files, set_clipboard_items,
    set_clipboard_text, ClipboardPayload,
};
use crate::config::ExplorerConfig;
use crate::context_menu::{
    handle_shell_menu_message, show_background_system_context_menu, show_system_context_menu,
    show_win11_menu, MenuActionIcon, MenuEntry, PopupMenuSpec,
};
use crate::dnd::{register_drop_target, revoke_drop_target, start_drag, DropHost};
use crate::file_ops::{
    confirm_permanent_delete, copy_items, create_file, create_folder, delete_items,
    empty_recycle_bin, execute_undo, launch_item, move_items, open_properties, open_with,
    paste_shell_array, query_file_identity, rename_item_verified, restore_from_recycle_bin,
    share_items, FileIdentity, OpOptions, UndoAction, UndoStack,
};
use crate::fs_enum::{
    enumerate_directory, enumerate_drives, enumerate_portable_devices, enumerate_recent,
    enumerate_shell_location, search_recursive, search_shell_location, KnownFolders,
};
use crate::icons::{IconKey, IconRequest, MediaWorker, PreviewContent, PreviewRequest};
use crate::layout::{
    column_header_rects, compute_visible_items, entry_doc_y, grid_params, hit_rect_index,
    home_layout_rects, scrollbar_thumb, show_columns_for, this_pc_drive_rects, CmdId, CmdState,
    WindowLayout, TITLE_BAR_H,
};
use crate::model::{
    strip_verbatim_prefix, DriveInfo, DriveKind, FileEntry, GroupBy, Location, NavItem, RightPane,
    SortColumn, SortOrder, ViewMode,
};
use crate::paint::{paint_window, HoverTarget, PaintContext};
use crate::render::{pt_in_rect, rect, rects_intersect, Renderer, TextWeight};
use crate::pins::{self, Pin};
use crate::sort::DisplayItem;
use crate::tab::{PendingSelect, Tab};
use crate::theme::{apply_window_backdrop, Theme};
use crate::watcher::DirWatcher;
use std::cell::RefCell;
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;
use windows::core::{w, Interface, HSTRING, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, COLORREF, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, ClientToScreen, CreateFontW, CreateSolidBrush, DeleteObject, EndPaint, FillRect,
    GetMonitorInfoW, GetStockObject, InvalidateRect, MonitorFromWindow, ScreenToClient, SetBkColor,
    SetTextColor, BLACK_BRUSH, FONT_CHARSET, FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION,
    FONT_QUALITY, HBRUSH, HDC, HFONT, MONITORINFO, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT,
};
use windows::Win32::System::Com::Marshal::CoMarshalInterThreadInterfaceInStream;
use windows::Win32::System::Com::StructuredStorage::CoGetInterfaceAndReleaseStream;
use windows::Win32::System::Com::{
    CoInitializeEx, CoTaskMemFree, CoUninitialize, IStream, COINIT_APARTMENTTHREADED,
    COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{CreateEventW, SetEvent, INFINITE};
use windows::Win32::UI::Controls::{EM_SETSEL, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, TrackMouseEvent, TRACKMOUSEEVENT, TME_LEAVE,
    VK_APPS, VK_BACK, VK_CONTROL, VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_F10, VK_F2, VK_F4,
    VK_F5, VK_HOME, VK_LEFT, VK_MENU, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_SPACE,
    VK_TAB, VK_UP,
};
use windows::Win32::UI::Shell::{
    DefSubclassProc, IShellItemArray, SHChangeNotifyDeregister, SHChangeNotifyEntry,
    SHChangeNotifyRegister, SHGetKnownFolderIDList, SetWindowSubclass, FOLDERID_Desktop,
    SHCNE_ALLEVENTS, SHCNRF_InterruptLevel, SHCNRF_NewDelivery, SHCNRF_ShellLevel,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowW, GetClientRect,
    GetMessageW, GetSystemMetrics, GetWindowLongPtrW, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, IsZoomed, LoadCursorW, LoadIconW, MoveWindow, MsgWaitForMultipleObjects,
    PeekMessageW, PostMessageW, PostQuitMessage, RegisterClassExW, SendMessageW, SetCursor,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, SetWindowTextW, ShowWindow,
    TranslateMessage, CREATESTRUCTW, WA_INACTIVE, WM_ACTIVATE, CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA, HICON,
    HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTCLIENT, HTLEFT, HTMAXBUTTON, HTRIGHT,
    HTTOP, HTTOPLEFT, HTTOPRIGHT, IDC_ARROW, IDC_SIZEWE, MSG, NCCALCSIZE_PARAMS, PM_REMOVE,
    QS_ALLINPUT, SC_MAXIMIZE, SC_MINIMIZE, SC_RESTORE, SM_CXDRAG, SM_CYDRAG, SWP_FRAMECHANGED,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_HIDE, SW_RESTORE, SW_SHOW,
    SW_SHOWNORMAL, WHEEL_DELTA, WM_APP, WM_CHAR, WM_CLOSE, WM_COPYDATA, WM_CREATE,
    WM_CTLCOLOREDIT, WM_DESTROY, WM_DEVICECHANGE, WM_DPICHANGED, WM_ERASEBKGND, WM_GETMINMAXINFO,
    WM_KEYDOWN, WM_KILLFOCUS, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONUP,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCCALCSIZE, WM_NCHITTEST, WM_NCLBUTTONDOWN, WM_NCLBUTTONUP,
    WM_NCMOUSELEAVE, WM_NCMOUSEMOVE, WM_PAINT, WM_QUIT, WM_RBUTTONUP, WM_SETFONT, WM_SETTINGCHANGE,
    WM_SIZE, WM_SYSCOMMAND, WM_SYSKEYDOWN, WM_XBUTTONUP, WNDCLASSEXW, WS_CHILD, WS_CLIPCHILDREN,
    WS_EX_APPWINDOW, WS_OVERLAPPEDWINDOW,
};

pub const MAIN_WINDOW_CLASS: PCWSTR = w!("KimporExplorerMainWindow");
const IPC_MAGIC: usize = 0x4B49_4D50; // "KIMP"

const WM_APP_BG_EVENT: u32 = WM_APP + 1;
const WM_APP_ICON_READY: u32 = WM_APP + 2;
const WM_APP_PREVIEW_READY: u32 = WM_APP + 3;
const WM_APP_DIR_CHANGED: u32 = WM_APP + 4;
const WM_APP_EDIT_COMMIT: u32 = WM_APP + 5;
const WM_APP_EDIT_CANCEL: u32 = WM_APP + 6;
const WM_APP_SEARCH_CHANGED: u32 = WM_APP + 7;
const WM_APP_SHELL_NOTIFY: u32 = WM_APP + 8;

const EDIT_ES_AUTOHSCROLL: u32 = 0x0080;

// Menu action IDs
const ACT_OPEN: u32 = 100;
const ACT_OPEN_NEW_TAB: u32 = 101;
const ACT_OPEN_WITH: u32 = 102;
const ACT_OPEN_FILE_LOCATION: u32 = 126;
const ACT_CUT: u32 = 103;
const ACT_COPY: u32 = 104;
const ACT_PASTE: u32 = 105;
const ACT_RENAME: u32 = 106;
const ACT_SHARE: u32 = 107;
const ACT_DELETE: u32 = 108;
const ACT_DELETE_PERM: u32 = 109;
const ACT_COPY_PATH: u32 = 110;
const ACT_PIN_TOGGLE: u32 = 111;
const ACT_PROPERTIES: u32 = 112;
const ACT_SHOW_MORE: u32 = 113;
const ACT_SHOW_MORE_BG: u32 = 127;
const ACT_NEW_FOLDER: u32 = 114;
const ACT_NEW_TEXT: u32 = 115;
const ACT_NEW_MD: u32 = 116;
const ACT_REFRESH: u32 = 117;
const ACT_SELECT_ALL: u32 = 118;
const ACT_SELECT_NONE: u32 = 119;
const ACT_INVERT_SEL: u32 = 120;
const ACT_UNDO: u32 = 121;
const ACT_RESTORE_BIN: u32 = 122;
const ACT_EMPTY_BIN: u32 = 123;
const ACT_TOGGLE_HIDDEN: u32 = 124;
const ACT_TOGGLE_EXT: u32 = 125;
const ACT_SORT_BASE: u32 = 200;
const ACT_SORT_ASC: u32 = 210;
const ACT_SORT_DESC: u32 = 211;
const ACT_GROUP_BASE: u32 = 220;
const ACT_VIEW_BASE: u32 = 240;
const ACT_OVERFLOW_NEW: u32 = 260;
const ACT_OVERFLOW_SORT: u32 = 261;
const ACT_OVERFLOW_VIEW: u32 = 262;
const ACT_DOCK_SETTINGS: u32 = 270;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditRole {
    Address = 1,
    Search = 2,
    Rename = 3,
}

/// Strictly binds an active inline rename to a specific tab, load generation, entry key, and
/// real OS `FileIdentity` (fixes #15 and E1).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenameSession {
    pub tab_id: u64,
    pub load_gen: u64,
    pub entry_key: String,
    pub source_path: PathBuf,
    pub original_name: String,
    pub file_identity: Option<FileIdentity>,
}

/// Validates that a queued rename commit still targets the exact same tab, folder load, and entry (fixes #15).
pub fn validate_rename_commit(
    session: &RenameSession,
    active_tab_id: u64,
    active_load_gen: u64,
    entries: &[FileEntry],
) -> bool {
    if session.tab_id != active_tab_id || session.load_gen != active_load_gen {
        return false;
    }
    entries.iter().any(|e| {
        e.key.eq_ignore_ascii_case(&session.entry_key)
            && e.path == session.source_path
            && e.name == session.original_name
    })
}

/// Verifies on-disk `FileIdentity` matches what was captured when rename began (fixes E1).
pub fn verify_rename_identity(session: &RenameSession) -> bool {
    let Some(expected) = session.file_identity else {
        return false;
    };
    query_file_identity(&session.source_path) == Some(expected)
}

/// Pure keyboard shortcut resolver so `Alt+F4` ALWAYS passes through to DefWindowProcW (fixes #26).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shortcut {
    NewTab,
    CloseTab,
    NewFolder,
    NewWindow,
    NextTab,
    PrevTab,
    SwitchTab(usize),
    Back,
    Forward,
    Up,
    Refresh,
    FocusAddress,
    FocusSearch,
    TogglePreview,
    ToggleDetails,
    ViewMode(usize),
    CopyPath,
    Copy,
    Cut,
    Paste,
    Undo,
    SelectAll,
    Rename,
    Delete { permanent: bool },
    Properties,
    ContextMenu,
    Escape,
}

pub fn resolve_shortcut(vk: u16, ctrl: bool, shift: bool, alt: bool) -> Option<Shortcut> {
    // Alt+F4 MUST pass through to DefWindowProcW so the window closes cleanly (fixes #26)!
    if alt && vk == VK_F4.0 {
        return None;
    }
    if ctrl && !alt && vk == b'T' as u16 {
        return Some(Shortcut::NewTab);
    }
    if ctrl && !alt && vk == b'W' as u16 {
        return Some(Shortcut::CloseTab);
    }
    if ctrl && !alt && vk == b'N' as u16 {
        return Some(if shift { Shortcut::NewFolder } else { Shortcut::NewWindow });
    }
    if ctrl && !alt && vk == VK_TAB.0 {
        return Some(if shift { Shortcut::PrevTab } else { Shortcut::NextTab });
    }
    if ctrl && !shift && !alt && (b'1' as u16..=b'9' as u16).contains(&vk) {
        return Some(Shortcut::SwitchTab((vk - b'1' as u16) as usize));
    }
    if alt && !ctrl && vk == VK_LEFT.0 {
        return Some(Shortcut::Back);
    }
    if alt && !ctrl && vk == VK_RIGHT.0 {
        return Some(Shortcut::Forward);
    }
    if (alt && !ctrl && vk == VK_UP.0) || (!ctrl && !shift && !alt && vk == VK_BACK.0) {
        return Some(Shortcut::Up);
    }
    if (!ctrl && !alt && vk == VK_F5.0) || (ctrl && !alt && vk == b'R' as u16) {
        return Some(Shortcut::Refresh);
    }
    if (alt && !ctrl && vk == b'D' as u16)
        || (ctrl && !alt && vk == b'L' as u16)
        || (!ctrl && !shift && !alt && vk == VK_F4.0)
    {
        return Some(Shortcut::FocusAddress);
    }
    if ctrl && !alt && (vk == b'F' as u16 || vk == b'E' as u16) {
        return Some(Shortcut::FocusSearch);
    }
    if alt && !ctrl && vk == b'P' as u16 {
        return Some(if shift { Shortcut::ToggleDetails } else { Shortcut::TogglePreview });
    }
    if ctrl && shift && !alt && (b'1' as u16..=b'8' as u16).contains(&vk) {
        return Some(Shortcut::ViewMode((vk - b'1' as u16) as usize));
    }
    if ctrl && shift && !alt && vk == b'C' as u16 {
        return Some(Shortcut::CopyPath);
    }
    if ctrl && !shift && !alt && vk == b'C' as u16 {
        return Some(Shortcut::Copy);
    }
    if ctrl && !shift && !alt && vk == b'X' as u16 {
        return Some(Shortcut::Cut);
    }
    if ctrl && !shift && !alt && vk == b'V' as u16 {
        return Some(Shortcut::Paste);
    }
    if ctrl && !shift && !alt && vk == b'Z' as u16 {
        return Some(Shortcut::Undo);
    }
    if ctrl && !shift && !alt && vk == b'A' as u16 {
        return Some(Shortcut::SelectAll);
    }
    if !ctrl && !alt && vk == VK_F2.0 {
        return Some(Shortcut::Rename);
    }
    if !ctrl && !alt && vk == VK_DELETE.0 {
        return Some(Shortcut::Delete { permanent: shift });
    }
    if alt && !ctrl && vk == VK_RETURN.0 {
        return Some(Shortcut::Properties);
    }
    if (shift && !ctrl && !alt && vk == VK_F10.0) || vk == VK_APPS.0 {
        return Some(Shortcut::ContextMenu);
    }
    if vk == VK_ESCAPE.0 {
        return Some(Shortcut::Escape);
    }
    None
}

/// Snapshot of selected entries captured BEFORE opening a modal menu so background reloads,
/// watcher events, or IPC handoffs cannot redirect menu actions to different items!
#[derive(Clone, Debug)]
pub struct ItemMenuSnapshot {
    pub tab_id: u64,
    pub load_gen: u64,
    pub location: Location,
    pub entries: Vec<FileEntry>,
}

/// Snapshot of folder context captured BEFORE opening a background modal menu.
#[derive(Clone, Debug)]
struct BgMenuSnapshot {
    tab_id: u64,
    location: Location,
}

/// Resolves the inline-rename index from a pre-modal snapshot ONLY if the active tab,
/// load generation, and entry identity still match!
pub fn resolve_snapshot_rename_index(
    snap: &ItemMenuSnapshot,
    active_tab_id: u64,
    active_load_gen: u64,
    current_entries: &[FileEntry],
) -> Option<usize> {
    if snap.tab_id != active_tab_id || snap.load_gen != active_load_gen {
        return None;
    }
    let first = snap.entries.first()?;
    current_entries.iter().position(|e| e.key == first.key)
}

enum MenuKind {
    Standard,
    ItemContext(ItemMenuSnapshot),
    BackgroundContext(BgMenuSnapshot),
    Location(Location),
    HomeRecent(FileEntry),
}

/// Modal actions executed strictly AFTER dropping `RefMut<ExplorerWindow>` so nested Win32
/// message loops can never create aliased `&mut` borrows or free state mid-handler (fixes #20).
enum PendingModal {
    Win11Menu {
        spec: PopupMenuSpec,
        sx: i32,
        sy: i32,
        kind: MenuKind,
    },
    SystemItemMenu {
        targets: Vec<String>,
        sx: i32,
        sy: i32,
    },
    SystemBackgroundMenu {
        folder: String,
        sx: i32,
        sy: i32,
    },
    StartDrag {
        sources: Vec<String>,
    },
    ConfirmPermanentDelete {
        sources: Vec<String>,
        first_name: String,
    },
    OpenWith {
        path: PathBuf,
    },
    Properties {
        target: String,
    },
}

enum BgEvent {
    /// Windows' Quick access list, or nothing when it could not be read.
    PinsLoaded(Option<Vec<Pin>>),
    /// A pin or unpin finished, with the reason if Windows refused.
    PinChanged(Option<String>),
    DirLoaded {
        tab_id: u64,
        gen: u64,
        entries: Result<Vec<FileEntry>, String>,
    },
    DrivesLoaded {
        tab_id: Option<u64>,
        gen: u64,
        drives: Vec<DriveInfo>,
        portable: Vec<FileEntry>,
    },
    RecentLoaded {
        tab_id: u64,
        gen: u64,
        items: Vec<FileEntry>,
    },
    SearchBatch {
        tab_id: u64,
        gen: u64,
        items: Vec<FileEntry>,
    },
    SearchDone {
        tab_id: u64,
        gen: u64,
    },
    OpDone {
        tab_id: u64,
        op_dir: Option<PathBuf>,
        op_load_gen: Option<u64>,
        pending: Option<PendingSelect>,
        undo: Option<UndoAction>,
        error: Option<String>,
        refresh_all_bins: bool,
        clear_cut: bool,
        aborted: bool,
    },
}

enum DragMode {
    None,
    NavSplitter,
    RightSplitter,
    ColResize { col: usize, start_x: f32, start_w: f32 },
    Scrollbar { grab_offset: f32 },
    RubberBand { start_x: f32, start_y: f32, cur_x: f32, cur_y: f32, additive: bool },
    PotentialItemDrag { start_px: (i32, i32), clicked_idx: usize, collapse_on_up: bool },
    TabReorder { tab_index: usize, start_x: f32 },
}

type SharedWindow = Rc<RefCell<ExplorerWindow>>;

struct ExplorerWindow {
    hwnd: HWND,
    destroyed: bool,
    persist_config: bool,
    theme: Theme,
    config: ExplorerConfig,
    renderer: Option<Renderer>,
    media: Option<MediaWorker>,
    bg_queue: Arc<Mutex<VecDeque<BgEvent>>>,
    shell_notify_id: u32,
    last_shell_notify: Instant,

    tabs: Vec<Tab>,
    active_tab: usize,
    next_tab_id: u64,
    nav_items: Vec<NavItem>,
    nav_drives: Vec<DriveInfo>,
    /// The Quick access folders, and whether they are Windows' list yet or a stand-in.
    pins: Vec<Pin>,
    pins_loaded: bool,
    pins_reading: bool,
    pins_stale: bool,
    this_pc_expanded: bool,
    nav_scroll: f32,

    layout: WindowLayout,
    breadcrumb_rects: Vec<D2D_RECT_F>,
    hover: HoverTarget,
    drag: DragMode,
    cut_paths: HashSet<String>,
    undo: UndoStack,

    // Native child EDIT controls with tab/generation-bound sessions (fixes #15)
    edit_font: HFONT,
    edit_bg_brush: HBRUSH,
    address_edit: HWND,
    search_edit: HWND,
    rename_edit: HWND,
    address_edit_tab: Option<u64>,
    search_edit_tab: Option<u64>,
    rename_session: Option<RenameSession>,

    // Deferred modal action (executed outside RefMut, fixes #20)
    pending_modal: Option<PendingModal>,

    // Preview pane state
    preview_gen: u64,
    preview_key: String,
    preview_content: Option<PreviewContent>,
    preview_scroll: f32,

    // Type-ahead state
    type_ahead: String,
    type_ahead_at: Instant,
    last_click_item: Option<(usize, Instant)>,

    // OLE Drop highlight
    drop_highlight_nav: Option<usize>,
    drop_highlight_item: Option<usize>,
    drop_highlight_content: bool,

    // Eviction-aware icon request dedupe set (fixes #25)
    requested_icons: HashSet<IconKey>,
    last_eviction_epoch: u64,
    dpi: f32,
}

/// If another Kimpor's Explorer window is already running, forwards `req` to it and returns `true`.
pub fn try_hand_off_to_existing(req: &LaunchRequest) -> bool {
    if req.new_window {
        return false;
    }
    unsafe {
        let Ok(existing) = FindWindowW(MAIN_WINDOW_CLASS, PCWSTR::null()) else {
            return false;
        };
        let payload = encode_ipc(req);
        let bytes = payload.as_bytes();
        let cds = COPYDATASTRUCT {
            dwData: IPC_MAGIC,
            cbData: bytes.len() as u32,
            lpData: bytes.as_ptr() as *mut _,
        };
        let res = SendMessageW(existing, WM_COPYDATA, Some(WPARAM(0)), Some(LPARAM(&cds as *const _ as isize)));
        if res.0 != 0 {
            if windows::Win32::UI::WindowsAndMessaging::IsIconic(existing).as_bool() {
                let _ = ShowWindow(existing, SW_RESTORE);
            }
            let _ = SetForegroundWindow(existing);
            return true;
        }
        false
    }
}

pub fn run_app(initial: LaunchRequest) {
    unsafe {
        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let hicon = LoadIconW(Some(hinst.into()), PCWSTR(2 as *const u16)).unwrap_or(HICON::default());
        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
            lpfnWndProc: Some(main_wnd_proc),
            hInstance: hinst.into(),
            hIcon: hicon,
            hIconSm: hicon,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
            lpszClassName: MAIN_WINDOW_CLASS,
            ..Default::default()
        };
        let _ = RegisterClassExW(&wc);

        let init_box = Box::new(initial);
        let init_ptr = Box::into_raw(init_box);

        let Ok(hwnd) = CreateWindowExW(
            WS_EX_APPWINDOW,
            MAIN_WINDOW_CLASS,
            w!("Kimpor's Explorer"),
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            120,
            80,
            1240,
            780,
            None,
            None,
            Some(hinst.into()),
            Some(init_ptr.cast()),
        ) else {
            let _ = Box::from_raw(init_ptr);
            return;
        };

        let _ = ShowWindow(hwnd, SW_SHOWNORMAL);
        let _ = windows::Win32::Graphics::Gdi::UpdateWindow(hwnd);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

struct WindowDropHost {
    state: SharedWindow,
}

impl DropHost for WindowDropHost {
    fn target_dir_at(&mut self, client_x: i32, client_y: i32) -> Option<PathBuf> {
        let win = self.state.try_borrow().ok()?;
        if win.destroyed {
            return None;
        }
        let (x, y) = win.px_to_dip(client_x, client_y);
        win.drop_dir_at(x, y)
    }

    fn set_drop_hover(&mut self, client_pos: Option<(i32, i32)>) {
        if let Ok(mut win) = self.state.try_borrow_mut() {
            if !win.destroyed {
                win.update_drop_hover(client_pos);
            }
        }
    }

    fn handle_drop_paths(&mut self, paths: Vec<PathBuf>, dest_dir: PathBuf, is_move: bool) -> bool {
        let (hwnd_raw, tab_id, op_load_gen, q) = {
            let Ok(win) = self.state.try_borrow() else {
                return false;
            };
            if win.destroyed {
                return false;
            }
            (
                win.hwnd.0 as usize,
                win.tabs[win.active_tab].id,
                Some(win.tabs[win.active_tab].load_gen),
                win.bg_queue.clone(),
            )
        };
        // RefMut is NOT held while running/awaiting the drop operation (fixes E5/E7 & #21)!
        let Ok(done_event) = (unsafe { CreateEventW(None, true, false, None) }) else {
            return false;
        };
        let ev_raw = done_event.0 as usize;
        let completed = Arc::new(Mutex::new(false));
        let completed_bg = completed.clone();
        let sources: Vec<String> = paths.iter().map(|p| p.to_string_lossy().into_owned()).collect();
        let op_dir = Some(dest_dir.clone());

        let spawned = thread::Builder::new().name("explorer-drop-op".into()).spawn(move || {
            let opts = OpOptions { hwnd: Some(HWND(hwnd_raw as *mut _)), silent: false };
            let res = if is_move {
                move_items(&sources, &dest_dir, opts)
            } else {
                copy_items(&sources, &dest_dir, opts)
            };
            let (ok_done, ev) = match res {
                Ok(outcome) => (
                    !outcome.aborted,
                    BgEvent::OpDone {
                        tab_id,
                        op_dir,
                        op_load_gen,
                        pending: None,
                        undo: outcome.undo,
                        error: None,
                        refresh_all_bins: false,
                        clear_cut: false,
                        aborted: outcome.aborted,
                    },
                ),
                Err(e) => (
                    false,
                    BgEvent::OpDone {
                        tab_id,
                        op_dir,
                        op_load_gen,
                        pending: None,
                        undo: None,
                        error: Some(e),
                        refresh_all_bins: false,
                        clear_cut: false,
                        aborted: true,
                    },
                ),
            };
            if let Ok(mut c) = completed_bg.lock() {
                *c = ok_done;
            }
            if let Ok(mut lock) = q.lock() {
                lock.push_back(ev);
            }
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd_raw as *mut _)), WM_APP_BG_EVENT, WPARAM(0), LPARAM(0));
                let _ = SetEvent(HANDLE(ev_raw as *mut _));
            }
        });

        if spawned.is_err() {
            unsafe { let _ = CloseHandle(done_event); }
            return false;
        }
        wait_event_pumping_messages(done_event);
        unsafe { let _ = CloseHandle(done_event); }
        completed.lock().map(|c| *c).unwrap_or(false)
    }

    fn handle_drop_shell(&mut self, array: IShellItemArray, dest_dir: PathBuf, is_move: bool) -> bool {
        let (hwnd_raw, tab_id, op_load_gen, q) = {
            let Ok(win) = self.state.try_borrow() else {
                return false;
            };
            if win.destroyed {
                return false;
            }
            (
                win.hwnd.0 as usize,
                win.tabs[win.active_tab].id,
                Some(win.tabs[win.active_tab].load_gen),
                win.bg_queue.clone(),
            )
        };
        let stream_ptr: usize = unsafe {
            let Ok(stream) = CoMarshalInterThreadInterfaceInStream(&IShellItemArray::IID, &array) else {
                return false;
            };
            stream.into_raw() as usize
        };
        let Ok(done_event) = (unsafe { CreateEventW(None, true, false, None) }) else {
            unsafe {
                let s = IStream::from_raw(stream_ptr as *mut _);
                drop(s);
            }
            return false;
        };
        let ev_raw = done_event.0 as usize;
        let completed = Arc::new(Mutex::new(false));
        let completed_bg = completed.clone();
        let op_dir = Some(dest_dir.clone());

        let spawned = thread::Builder::new().name("explorer-drop-shell".into()).spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                let stream = std::mem::ManuallyDrop::new(IStream::from_raw(stream_ptr as *mut _));
                let opts = OpOptions { hwnd: Some(HWND(hwnd_raw as *mut _)), silent: false };
                let (ok_done, ev) = match CoGetInterfaceAndReleaseStream::<_, IShellItemArray>(&*stream) {
                    Ok(arr) => match paste_shell_array(&arr, &dest_dir, is_move, opts) {
                        Ok(outcome) => (
                            !outcome.aborted,
                            BgEvent::OpDone {
                                tab_id,
                                op_dir,
                                op_load_gen,
                                pending: None,
                                undo: outcome.undo,
                                error: None,
                                refresh_all_bins: false,
                                clear_cut: false,
                                aborted: outcome.aborted,
                            },
                        ),
                        Err(e) => (
                            false,
                            BgEvent::OpDone {
                                tab_id,
                                op_dir,
                                op_load_gen,
                                pending: None,
                                undo: None,
                                error: Some(e),
                                refresh_all_bins: false,
                                clear_cut: false,
                                aborted: true,
                            },
                        ),
                    },
                    Err(e) => (
                        false,
                        BgEvent::OpDone {
                            tab_id,
                            op_dir,
                            op_load_gen,
                            pending: None,
                            undo: None,
                            error: Some(format!("Drop marshal error: {e}")),
                            refresh_all_bins: false,
                            clear_cut: false,
                            aborted: true,
                        },
                    ),
                };
                CoUninitialize();
                if let Ok(mut c) = completed_bg.lock() {
                    *c = ok_done;
                }
                if let Ok(mut lock) = q.lock() {
                    lock.push_back(ev);
                }
                let _ = PostMessageW(Some(HWND(hwnd_raw as *mut _)), WM_APP_BG_EVENT, WPARAM(0), LPARAM(0));
                let _ = SetEvent(HANDLE(ev_raw as *mut _));
            }
        });

        if spawned.is_err() {
            unsafe { let _ = CloseHandle(done_event); }
            return false;
        }
        wait_event_pumping_messages(done_event);
        unsafe { let _ = CloseHandle(done_event); }
        completed.lock().map(|c| *c).unwrap_or(false)
    }
}

/// Waits for `event` to be signaled while pumping Win32 messages safely (no RefMut held),
/// preserving any `WM_QUIT` message for the outer loop.
fn wait_event_pumping_messages(event: HANDLE) {
    unsafe {
        let handles = [event];
        loop {
            let wait = MsgWaitForMultipleObjects(Some(&handles), false, INFINITE, QS_ALLINPUT);
            if wait == WAIT_OBJECT_0 {
                break;
            }
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    PostQuitMessage(msg.wParam.0 as i32);
                    return;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

enum MsgOutcome {
    Handled(LRESULT),
    PassToDef,
    CloseAndDestroy,
    ApplyDpiRect(RECT),
}

unsafe fn borrow_window_rc(hwnd: HWND) -> Option<SharedWindow> {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<ExplorerWindow>;
    if ptr.is_null() {
        return None;
    }
    // Increment strong count cleanly without consuming the GWLP_USERDATA reference.
    Rc::increment_strong_count(ptr);
    Some(Rc::from_raw(ptr))
}

unsafe extern "system" fn main_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if let Some(res) = handle_shell_menu_message(msg, wparam, lparam) {
        return res;
    }

    if msg == WM_CREATE {
        let cs = &*(lparam.0 as *const CREATESTRUCTW);
        let init_req = if !cs.lpCreateParams.is_null() {
            *Box::from_raw(cs.lpCreateParams as *mut LaunchRequest)
        } else {
            LaunchRequest { new_window: false, location: Location::Home, select_item: None }
        };
        let rc: SharedWindow = Rc::new(RefCell::new(ExplorerWindow::new(hwnd, init_req)));
        let raw = Rc::into_raw(rc.clone());
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, raw as isize);
        rc.borrow_mut().after_create(rc.clone());
        // Trigger WM_NCCALCSIZE strictly AFTER dropping RefMut so our custom borderless frame applies!
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_FRAMECHANGED | SWP_NOACTIVATE,
        );
        return LRESULT(0);
    }

    // Handle WM_NCCALCSIZE directly without requiring RefMut so re-entrant SetWindowPos never
    // falls back to DefWindowProcW and restores the default Win32 caption bar.
    if msg == WM_NCCALCSIZE {
        if wparam.0 != 0 {
            let params = &mut *(lparam.0 as *mut NCCALCSIZE_PARAMS);
            if IsZoomed(hwnd).as_bool() {
                let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
                if GetMonitorInfoW(mon, &mut mi).as_bool() {
                    params.rgrc[0] = mi.rcWork;
                }
            } else {
                let dpi = GetDpiForWindow(hwnd).max(96) as f32;
                let border = (dpi / 96.0 * 6.0).round() as i32;
                params.rgrc[0].left += border;
                params.rgrc[0].right -= border;
                params.rgrc[0].bottom -= border;
            }
        }
        return LRESULT(0);
    }

    let Some(rc) = borrow_window_rc(hwnd) else {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    };

    if msg == WM_DESTROY {
        {
            if let Ok(mut win) = rc.try_borrow_mut() {
                win.destroyed = true;
                if win.shell_notify_id != 0 {
                    let _ = SHChangeNotifyDeregister(win.shell_notify_id);
                    win.shell_notify_id = 0;
                }
                win.cleanup_gdi();
                // Something may still hold the window: stop its listings and let go of its folders.
                for tab in &mut win.tabs {
                    tab.cancel_current_load();
                    tab.watcher = None;
                }
                win.renderer = None;
                win.media = None;
            }
        }
        revoke_drop_target(hwnd);
        let raw = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *const RefCell<ExplorerWindow>;
        if !raw.is_null() {
            drop(Rc::from_raw(raw));
        }
        PostQuitMessage(0);
        return LRESULT(0);
    }

    let outcome = {
        let Ok(mut win) = rc.try_borrow_mut() else {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };
        if win.destroyed {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        dispatch_window_msg(&mut win, hwnd, msg, wparam, lparam)
    };

    // Execute DefWindowProcW, DestroyWindow, SetWindowPos, and modal loops strictly OUTSIDE
    // RefMut borrow so re-entrant WM_SIZE / WM_DESTROY / WM_PAINT NEVER get dropped (fixes E5 & #20)!
    let result = match outcome {
        MsgOutcome::Handled(res) => res,
        MsgOutcome::PassToDef => DefWindowProcW(hwnd, msg, wparam, lparam),
        MsgOutcome::CloseAndDestroy => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }
        MsgOutcome::ApplyDpiRect(suggested) => {
            let _ = SetWindowPos(
                hwnd,
                None,
                suggested.left,
                suggested.top,
                suggested.right - suggested.left,
                suggested.bottom - suggested.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            if let Ok(mut win) = rc.try_borrow_mut() {
                if !win.destroyed {
                    win.on_resize();
                }
            }
            LRESULT(0)
        }
    };

    run_pending_modals(&rc, hwnd);

    result
}

fn run_pending_modals(rc: &SharedWindow, hwnd: HWND) {
    loop {
        let next = {
            let Ok(mut win) = rc.try_borrow_mut() else { return };
            if win.destroyed {
                return;
            }
            win.pending_modal.take()
        };
        let Some(modal) = next else { return };

        match modal {
            PendingModal::Win11Menu { spec, sx, sy, kind } => {
                let theme = {
                    let Ok(win) = rc.try_borrow() else { return };
                    if win.destroyed { return; }
                    win.theme
                };
                let chosen = show_win11_menu(hwnd, sx, sy, spec, theme);
                if let Some(id) = chosen {
                    if let Ok(mut win) = rc.try_borrow_mut() {
                        if !win.destroyed {
                            match kind {
                                MenuKind::Standard => win.dispatch_menu_action(id, sx, sy),
                                MenuKind::ItemContext(snap) => win.dispatch_item_menu_action(snap, id, sx, sy),
                                MenuKind::BackgroundContext(snap) => win.dispatch_background_menu_action(snap, id, sx, sy),
                                MenuKind::Location(loc) => win.dispatch_location_menu_action(&loc, id),
                                MenuKind::HomeRecent(entry) => win.dispatch_recent_menu_action(&entry, id, sx, sy),
                            }
                        }
                    }
                }
            }
            PendingModal::SystemItemMenu { targets, sx, sy } => {
                show_system_context_menu(hwnd, &targets, sx, sy);
                if let Ok(mut win) = rc.try_borrow_mut() {
                    if !win.destroyed {
                        let idx = win.active_tab;
                        win.reload_tab(idx, true);
                    }
                }
            }
            PendingModal::SystemBackgroundMenu { folder, sx, sy } => {
                show_background_system_context_menu(hwnd, &folder, sx, sy);
                if let Ok(mut win) = rc.try_borrow_mut() {
                    if !win.destroyed {
                        let idx = win.active_tab;
                        win.reload_tab(idx, true);
                    }
                }
            }
            PendingModal::StartDrag { sources } => {
                let _ = start_drag(&sources);
                if let Ok(mut win) = rc.try_borrow_mut() {
                    if !win.destroyed {
                        let idx = win.active_tab;
                        win.reload_tab(idx, true);
                    }
                }
            }
            PendingModal::ConfirmPermanentDelete { sources, first_name } => {
                if confirm_permanent_delete(hwnd, sources.len(), &first_name) {
                    if let Ok(mut win) = rc.try_borrow_mut() {
                        if !win.destroyed {
                            win.spawn_delete(sources, true);
                        }
                    }
                }
            }
            PendingModal::OpenWith { path } => {
                open_with(hwnd, &path);
            }
            PendingModal::Properties { target } => {
                open_properties(hwnd, &target);
            }
        }
    }
}

unsafe fn dispatch_window_msg(
    win: &mut ExplorerWindow,
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> MsgOutcome {
    match msg {
        WM_NCCALCSIZE => {
            if wparam.0 != 0 {
                let params = &mut *(lparam.0 as *mut NCCALCSIZE_PARAMS);
                if IsZoomed(hwnd).as_bool() {
                    let mon = MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST);
                    let mut mi = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
                    if GetMonitorInfoW(mon, &mut mi).as_bool() {
                        params.rgrc[0] = mi.rcWork;
                    }
                } else {
                    let border = (win.dpi / 96.0 * 6.0).round() as i32;
                    params.rgrc[0].left += border;
                    params.rgrc[0].right -= border;
                    params.rgrc[0].bottom -= border;
                }
            }
            MsgOutcome::Handled(LRESULT(0))
        }
        WM_NCHITTEST => MsgOutcome::Handled(win.on_nchittest(lparam)),
        WM_GETMINMAXINFO => {
            let mmi = &mut *(lparam.0 as *mut windows::Win32::UI::WindowsAndMessaging::MINMAXINFO);
            let s = win.dpi / 96.0;
            mmi.ptMinTrackSize.x = (640.0 * s) as i32;
            mmi.ptMinTrackSize.y = (420.0 * s) as i32;
            MsgOutcome::Handled(LRESULT(0))
        }
        WM_ERASEBKGND => {
            let hdc = HDC(wparam.0 as *mut _);
            let mut rc = RECT::default();
            let _ = GetClientRect(hwnd, &mut rc);
            let _ = FillRect(hdc, &rc, HBRUSH(GetStockObject(BLACK_BRUSH).0));
            MsgOutcome::Handled(LRESULT(1))
        }
        WM_ACTIVATE if (wparam.0 & 0xFFFF) as u32 != WA_INACTIVE => {
            if kimpor_common::read_style(&kimpor_common::config_dir()) != win.theme.style {
                win.refresh_theme();
            }
            win.refresh_pins();
            MsgOutcome::PassToDef
        }
        WM_SIZE => {
            win.on_resize();
            MsgOutcome::Handled(LRESULT(0))
        }
        WM_DPICHANGED => {
            let new_dpi = (wparam.0 & 0xFFFF) as f32;
            let suggested = &*(lparam.0 as *const RECT);
            win.on_dpi_changed_state(new_dpi);
            MsgOutcome::ApplyDpiRect(*suggested)
        }
        WM_SETTINGCHANGE => {
            win.refresh_theme();
            MsgOutcome::Handled(LRESULT(0))
        }
        WM_DEVICECHANGE => {
            win.refresh_drives_async();
            MsgOutcome::Handled(LRESULT(0))
        }
        WM_APP_SHELL_NOTIFY => {
            win.on_shell_notify();
            MsgOutcome::Handled(LRESULT(0))
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _ = BeginPaint(hwnd, &mut ps);
            win.paint();
            let _ = EndPaint(hwnd, &ps);
            MsgOutcome::Handled(LRESULT(0))
        }
        WM_CTLCOLOREDIT => {
            let hdc = HDC(wparam.0 as *mut _);
            SetTextColor(hdc, COLORREF(win.theme.edit_fg_colorref()));
            SetBkColor(hdc, COLORREF(win.theme.edit_bg_colorref()));
            MsgOutcome::Handled(LRESULT(win.edit_bg_brush.0 as isize))
        }
        WM_NCMOUSEMOVE => {
            if wparam.0 as u32 == HTMAXBUTTON {
                win.set_hover(HoverTarget::BtnMax);
            }
            MsgOutcome::PassToDef
        }
        WM_NCMOUSELEAVE => {
            if win.hover == HoverTarget::BtnMax {
                win.set_hover(HoverTarget::None);
            }
            MsgOutcome::Handled(LRESULT(0))
        }
        WM_NCLBUTTONDOWN => {
            if wparam.0 as u32 == HTMAXBUTTON {
                return MsgOutcome::Handled(LRESULT(0));
            }
            MsgOutcome::PassToDef
        }
        WM_NCLBUTTONUP => {
            if wparam.0 as u32 == HTMAXBUTTON {
                win.toggle_maximize();
                return MsgOutcome::Handled(LRESULT(0));
            }
            MsgOutcome::PassToDef
        }
        WM_MOUSEMOVE => {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: hwnd,
                dwHoverTime: 0,
            };
            let _ = TrackMouseEvent(&mut tme);
            let px = (lparam.0 & 0xFFFF) as i16 as i32;
            let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            win.on_mouse_move(px, py);
            MsgOutcome::Handled(LRESULT(0))
        }
        WM_MOUSELEAVE => {
            win.set_hover(HoverTarget::None);
            MsgOutcome::Handled(LRESULT(0))
        }
        WM_LBUTTONDOWN => {
            let px = (lparam.0 & 0xFFFF) as i16 as i32;
            let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            win.on_lbutton_down(px, py);
            MsgOutcome::Handled(LRESULT(0))
        }
        WM_LBUTTONUP => {
            let px = (lparam.0 & 0xFFFF) as i16 as i32;
            let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            win.on_lbutton_up(px, py);
            MsgOutcome::Handled(LRESULT(0))
        }
        WM_LBUTTONDBLCLK => {
            let px = (lparam.0 & 0xFFFF) as i16 as i32;
            let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            win.on_lbutton_dblclk(px, py);
            MsgOutcome::Handled(LRESULT(0))
        }
        WM_MBUTTONUP => {
            let px = (lparam.0 & 0xFFFF) as i16 as i32;
            let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            win.on_mbutton_up(px, py);
            MsgOutcome::Handled(LRESULT(0))
        }
        WM_RBUTTONUP => {
            let px = (lparam.0 & 0xFFFF) as i16 as i32;
            let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            win.on_rbutton_up(px, py);
            MsgOutcome::Handled(LRESULT(0))
        }
        WM_XBUTTONUP => {
            let xbtn = ((wparam.0 >> 16) & 0xFFFF) as u16;
            if xbtn == 1 {
                win.go_back();
            } else if xbtn == 2 {
                win.go_forward();
            }
            MsgOutcome::Handled(LRESULT(1))
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) as i16) as i32;
            let mut pt = POINT {
                x: (lparam.0 & 0xFFFF) as i16 as i32,
                y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
            };
            let _ = ScreenToClient(hwnd, &mut pt);
            win.on_mouse_wheel(pt.x, pt.y, delta);
            MsgOutcome::Handled(LRESULT(0))
        }
        WM_KEYDOWN | WM_SYSKEYDOWN => {
            let vk = wparam.0 as u16;
            if win.on_key_down(vk) {
                MsgOutcome::Handled(LRESULT(0))
            } else {
                MsgOutcome::PassToDef
            }
        }
        WM_CHAR => {
            if let Some(ch) = char::from_u32(wparam.0 as u32) {
                win.on_char(ch);
            }
            MsgOutcome::Handled(LRESULT(0))
        }
        WM_COPYDATA => {
            let cds = &*(lparam.0 as *const COPYDATASTRUCT);
            if cds.dwData == IPC_MAGIC && !cds.lpData.is_null() && cds.cbData > 0 {
                let slice = std::slice::from_raw_parts(cds.lpData.cast::<u8>(), cds.cbData as usize);
                if let Ok(s) = std::str::from_utf8(slice) {
                    if let Some(req) = decode_ipc(s) {
                        win.open_launch_request(req);
                        return MsgOutcome::Handled(LRESULT(1));
                    }
                }
            }
            MsgOutcome::Handled(LRESULT(0))
        }
        WM_APP_BG_EVENT => {
            win.drain_bg_events();
            MsgOutcome::Handled(LRESULT(0))
        }
        WM_APP_ICON_READY => {
            win.drain_icons();
            MsgOutcome::Handled(LRESULT(0))
        }
        WM_APP_PREVIEW_READY => {
            win.drain_preview();
            MsgOutcome::Handled(LRESULT(0))
        }
        WM_APP_DIR_CHANGED => {
            let tab_id = wparam.0 as u64;
            if let Some(idx) = win.tabs.iter().position(|t| t.id == tab_id) {
                if !win.tabs[idx].searching {
                    if win.rename_session.as_ref().map(|s| s.tab_id) == Some(tab_id) {
                        // Defer refresh until inline rename finishes so we never miss external changes (fixes E1).
                        win.tabs[idx].deferred_refresh = true;
                    } else {
                        win.reload_tab(idx, true);
                    }
                }
            }
            MsgOutcome::Handled(LRESULT(0))
        }
        WM_APP_EDIT_COMMIT => {
            win.commit_edit(wparam.0);
            MsgOutcome::Handled(LRESULT(0))
        }
        WM_APP_EDIT_CANCEL => {
            win.cancel_edit(wparam.0);
            MsgOutcome::Handled(LRESULT(0))
        }
        WM_APP_SEARCH_CHANGED => {
            win.on_search_text_live();
            MsgOutcome::Handled(LRESULT(0))
        }
        WM_CLOSE => {
            if win.persist_config {
                win.config.save();
            }
            MsgOutcome::CloseAndDestroy
        }
        _ => MsgOutcome::PassToDef,
    }
}

unsafe extern "system" fn edit_subclass_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    uid: usize,
    ref_data: usize,
) -> LRESULT {
    let parent = HWND(ref_data as *mut _);
    match msg {
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            if vk == VK_RETURN.0 {
                let _ = PostMessageW(Some(parent), WM_APP_EDIT_COMMIT, WPARAM(uid), LPARAM(0));
                return LRESULT(0);
            } else if vk == VK_ESCAPE.0 {
                let _ = PostMessageW(Some(parent), WM_APP_EDIT_CANCEL, WPARAM(uid), LPARAM(0));
                return LRESULT(0);
            }
        }
        WM_CHAR => {
            if wparam.0 == 13 || wparam.0 == 27 {
                return LRESULT(0);
            }
            if uid == EditRole::Search as usize {
                let _ = PostMessageW(Some(parent), WM_APP_SEARCH_CHANGED, WPARAM(0), LPARAM(0));
            }
        }
        WM_KILLFOCUS => {
            if uid == EditRole::Rename as usize {
                let _ = PostMessageW(Some(parent), WM_APP_EDIT_COMMIT, WPARAM(uid), LPARAM(0));
            } else {
                let _ = PostMessageW(Some(parent), WM_APP_EDIT_CANCEL, WPARAM(uid), LPARAM(0));
            }
        }
        _ => {}
    }
    DefSubclassProc(hwnd, msg, wparam, lparam)
}

impl ExplorerWindow {
    fn new(hwnd: HWND, initial: LaunchRequest) -> Self {
        let theme = Theme::current();
        let config = ExplorerConfig::load();
        let known_folders = KnownFolders::resolve();
        let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96) as f32;

        let mut tab = Tab::new(1, initial.location, config.default_view);
        tab.pending_select = initial.select_item.map(PendingSelect::by_name);

        let dummy_cmd = CmdState {
            can_write: false,
            has_selection: false,
            single_selection: false,
            has_clipboard: false,
            is_recycle_bin: false,
            has_items: false,
            right_pane: config.right_pane,
        };
        let layout = WindowLayout::compute(
            1240.0,
            780.0,
            1,
            config.nav_width,
            config.right_pane,
            config.right_pane_width,
            false,
            dummy_cmd,
        );

        let edit_font = create_ui_font(dpi);
        let edit_bg_brush = unsafe { CreateSolidBrush(COLORREF(theme.edit_bg_colorref())) };

        let pins = pins::stand_in(&known_folders);

        Self {
            hwnd,
            destroyed: false,
            persist_config: true,
            theme,
            config,
            renderer: None,
            media: None,
            bg_queue: Arc::new(Mutex::new(VecDeque::new())),
            shell_notify_id: 0,
            last_shell_notify: Instant::now(),
            tabs: vec![tab],
            active_tab: 0,
            next_tab_id: 2,
            nav_items: Vec::new(),
            nav_drives: Vec::new(),
            pins,
            pins_loaded: false,
            pins_reading: false,
            pins_stale: false,
            this_pc_expanded: true,
            nav_scroll: 0.0,
            layout,
            breadcrumb_rects: Vec::new(),
            hover: HoverTarget::None,
            drag: DragMode::None,
            cut_paths: HashSet::new(),
            undo: UndoStack::default(),
            edit_font,
            edit_bg_brush,
            address_edit: HWND::default(),
            search_edit: HWND::default(),
            rename_edit: HWND::default(),
            address_edit_tab: None,
            search_edit_tab: None,
            rename_session: None,
            pending_modal: None,
            preview_gen: 0,
            preview_key: String::new(),
            preview_content: None,
            preview_scroll: 0.0,
            type_ahead: String::new(),
            type_ahead_at: Instant::now(),
            last_click_item: None,
            drop_highlight_nav: None,
            drop_highlight_item: None,
            drop_highlight_content: false,
            requested_icons: HashSet::new(),
            last_eviction_epoch: 0,
            dpi,
        }
    }

    fn after_create(&mut self, self_rc: SharedWindow) {
        let mica_ok = apply_window_backdrop(self.hwnd, self.theme);
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        let w = (rc.right - rc.left).max(1) as u32;
        let h = (rc.bottom - rc.top).max(1) as u32;
        self.renderer = Renderer::new(self.hwnd, w, h, self.dpi, mica_ok).ok();
        self.media = Some(MediaWorker::start(self.hwnd, WM_APP_ICON_READY, WM_APP_PREVIEW_READY));

        self.address_edit = self.create_edit_control(EditRole::Address);
        self.search_edit = self.create_edit_control(EditRole::Search);
        self.rename_edit = self.create_edit_control(EditRole::Rename);

        let _ = register_drop_target(self.hwnd, Box::new(WindowDropHost { state: self_rc }));
        self.register_shell_change_notify();

        self.rebuild_nav_items();
        self.update_window_title();
        self.recompute_layout();
        self.refresh_drives_async();
        self.refresh_pins();
        self.reload_tab(0, false);
    }

    /// Registers `SHChangeNotifyRegister` on the shell namespace root so virtual folders
    /// (Recycle Bin, This PC, Zip, Home) refresh live on external shell changes!
    fn register_shell_change_notify(&mut self) {
        unsafe {
            if let Ok(pidl) = SHGetKnownFolderIDList(&FOLDERID_Desktop, 0, None) {
                let entry = SHChangeNotifyEntry {
                    pidl,
                    fRecursive: true.into(),
                };
                let id = SHChangeNotifyRegister(
                    self.hwnd,
                    SHCNRF_ShellLevel | SHCNRF_InterruptLevel | SHCNRF_NewDelivery,
                    SHCNE_ALLEVENTS.0 as i32,
                    WM_APP_SHELL_NOTIFY,
                    1,
                    &entry,
                );
                self.shell_notify_id = id;
                CoTaskMemFree(Some(pidl.cast()));
            }
        }
    }

    fn on_shell_notify(&mut self) {
        if self.last_shell_notify.elapsed().as_millis() < 350 {
            return;
        }
        self.last_shell_notify = Instant::now();
        let idx = self.active_tab;
        if self.rename_session.is_some() {
            self.tabs[idx].deferred_refresh = true;
            return;
        }
        let is_virtual = !self.tabs[idx].searching
            && matches!(
                self.tabs[idx].location,
                Location::RecycleBin | Location::ThisPc | Location::Home | Location::Shell { .. }
            );
        if is_virtual {
            self.reload_tab(idx, true);
        }
    }

    fn cleanup_gdi(&mut self) {
        unsafe {
            if !self.edit_font.0.is_null() {
                let _ = DeleteObject(self.edit_font.into());
                self.edit_font = HFONT::default();
            }
            if !self.edit_bg_brush.0.is_null() {
                let _ = DeleteObject(self.edit_bg_brush.into());
                self.edit_bg_brush = HBRUSH::default();
            }
        }
    }

    fn create_edit_control(&self, role: EditRole) -> HWND {
        unsafe {
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let style = windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(
                WS_CHILD.0 | EDIT_ES_AUTOHSCROLL,
            );
            let Ok(h) = CreateWindowExW(
                Default::default(),
                w!("EDIT"),
                PCWSTR::null(),
                style,
                0,
                0,
                100,
                24,
                Some(self.hwnd),
                None,
                Some(hinst.into()),
                None,
            ) else {
                return HWND::default();
            };
            SendMessageW(h, WM_SETFONT, Some(WPARAM(self.edit_font.0 as usize)), Some(LPARAM(1)));
            let _ = SetWindowSubclass(h, Some(edit_subclass_proc), role as usize, self.hwnd.0 as usize);
            h
        }
    }

    fn px_to_dip(&self, px: i32, py: i32) -> (f32, f32) {
        let s = 96.0 / self.dpi;
        (px as f32 * s, py as f32 * s)
    }

    fn dip_to_px(&self, v: f32) -> i32 {
        (v * self.dpi / 96.0).round() as i32
    }

    fn invalidate(&self) {
        unsafe {
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn recompute_layout(&mut self) {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        let w_dip = (rc.right - rc.left).max(1) as f32 * 96.0 / self.dpi;
        let h_dip = (rc.bottom - rc.top).max(1) as f32 * 96.0 / self.dpi;
        let tab = &self.tabs[self.active_tab];
        let show_cols = show_columns_for(&tab.location, tab.view_mode, tab.searching);
        let sel_count = tab.selected_entries().len();
        let cmd_state = CmdState {
            can_write: matches!(tab.location, Location::Path(_)),
            has_selection: sel_count > 0,
            single_selection: sel_count == 1,
            has_clipboard: has_clipboard_files(),
            is_recycle_bin: tab.location == Location::RecycleBin,
            has_items: !tab.visible_entries().is_empty(),
            right_pane: self.config.right_pane,
        };
        self.layout = WindowLayout::compute(
            w_dip,
            h_dip,
            self.tabs.len(),
            self.config.nav_width,
            self.config.right_pane,
            self.config.right_pane_width,
            show_cols,
            cmd_state,
        );
        self.recompute_breadcrumbs();
        self.reposition_active_edits();
    }

    fn recompute_breadcrumbs(&mut self) {
        self.breadcrumb_rects.clear();
        let tab = &self.tabs[self.active_tab];
        let bar = self.layout.address_bar;
        let mut x = bar.left + 30.0;
        let max_x = bar.right - 8.0;
        for (i, crumb) in tab.breadcrumbs.iter().enumerate() {
            if i > 0 {
                x += 14.0;
            }
            let tw = self
                .renderer
                .as_ref()
                .map(|r| r.measure_text_width(&crumb.label, 12.5, TextWeight::SemiBold))
                .unwrap_or_else(|| crumb.label.len() as f32 * 7.5);
            let w = (tw + 14.0).min((max_x - x).max(24.0));
            self.breadcrumb_rects.push(rect(x, bar.top + 3.0, w, bar.bottom - bar.top - 6.0));
            x += w;
            if x >= max_x {
                break;
            }
        }
    }

    fn reposition_active_edits(&self) {
        unsafe {
            if self.address_edit_tab.is_some() && !self.address_edit.0.is_null() {
                let r = self.layout.address_bar;
                let _ = MoveWindow(
                    self.address_edit,
                    self.dip_to_px(r.left + 8.0),
                    self.dip_to_px(r.top + 6.0),
                    self.dip_to_px(r.right - r.left - 16.0).max(40),
                    self.dip_to_px(20.0).max(16),
                    true,
                );
            }
            if self.search_edit_tab.is_some() && !self.search_edit.0.is_null() {
                let r = self.layout.search_bar;
                let _ = MoveWindow(
                    self.search_edit,
                    self.dip_to_px(r.left + 28.0),
                    self.dip_to_px(r.top + 6.0),
                    self.dip_to_px(r.right - r.left - 54.0).max(40),
                    self.dip_to_px(20.0).max(16),
                    true,
                );
            }
        }
    }

    fn on_resize(&mut self) {
        let mut rc = RECT::default();
        unsafe {
            let _ = GetClientRect(self.hwnd, &mut rc);
        }
        let w = (rc.right - rc.left).max(1) as u32;
        let h = (rc.bottom - rc.top).max(1) as u32;
        if let Some(r) = self.renderer.as_mut() {
            r.resize(w, h, self.dpi);
        }
        self.recompute_layout();
        self.invalidate();
    }

    fn on_dpi_changed_state(&mut self, new_dpi: f32) {
        self.dpi = new_dpi.max(96.0);
        unsafe {
            let old = self.edit_font;
            self.edit_font = create_ui_font(self.dpi);
            for h in [self.address_edit, self.search_edit, self.rename_edit] {
                if !h.0.is_null() {
                    SendMessageW(h, WM_SETFONT, Some(WPARAM(self.edit_font.0 as usize)), Some(LPARAM(1)));
                }
            }
            if !old.0.is_null() {
                let _ = DeleteObject(old.into());
            }
        }
    }

    fn refresh_theme(&mut self) {
        let old_height = self.theme.nav_row_height();
        self.theme = Theme::current();
        self.nav_scroll *= self.theme.nav_row_height() / old_height;
        let mica = apply_window_backdrop(self.hwnd, self.theme);
        if let Some(r) = self.renderer.as_mut() {
            r.set_backdrop(mica);
        }
        unsafe {
            if !self.edit_bg_brush.0.is_null() {
                let _ = DeleteObject(self.edit_bg_brush.into());
            }
            self.edit_bg_brush = CreateSolidBrush(COLORREF(self.theme.edit_bg_colorref()));
        }
        self.invalidate();
    }

    fn rebuild_nav_items(&mut self) {
        let drives: Vec<(String, PathBuf, char)> = self
            .nav_drives
            .iter()
            .map(|d| {
                let glyph = match d.drive_type {
                    DriveKind::Network => '\u{E8CE}',
                    DriveKind::Removable => '\u{E88E}',
                    DriveKind::CdRom => '\u{E958}',
                    _ => '\u{EDA2}',
                };
                (d.display_name.clone(), d.root.clone(), glyph)
            })
            .collect();
        self.nav_items = pins::nav_items(&self.pins, self.pins_loaded, &drives, self.this_pc_expanded);
    }

    /// Reads Quick access off the UI thread: a pinned network or cloud drive can be slow.
    fn refresh_pins(&mut self) {
        if self.pins_reading {
            self.pins_stale = true;
            return;
        }
        self.pins_reading = true;
        self.run_in_background("explorer-pins", || BgEvent::PinsLoaded(pins::read().ok()));
    }

    fn change_pin(&mut self, parsing_name: String, pinned: bool) {
        self.run_in_background("explorer-pin", move || {
            BgEvent::PinChanged(pins::set(&parsing_name, pinned).err().map(|e| e.message()))
        });
    }

    /// Pins the folder at `loc` if it is not in Quick access, and unpins it if it is.
    fn toggle_pin(&mut self, loc: &Location) {
        match pins::find(&self.pins, loc) {
            Some(pin) => self.change_pin(pin.path.clone(), false),
            None => {
                if let Some(name) = pins::parsing_name(loc) {
                    self.change_pin(name, true);
                }
            }
        }
    }

    fn pin_label(&self, loc: &Location) -> &'static str {
        if pins::find(&self.pins, loc).is_some() {
            "Unpin from Quick access"
        } else {
            "Pin to Quick access"
        }
    }

    fn run_in_background(&self, name: &str, work: impl FnOnce() -> BgEvent + Send + 'static) {
        let q = self.bg_queue.clone();
        let hwnd_raw = self.hwnd.0 as usize;
        let _ = thread::Builder::new().name(name.into()).spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
            }
            let event = work();
            unsafe {
                CoUninitialize();
            }
            if let Ok(mut lock) = q.lock() {
                lock.push_back(event);
            }
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd_raw as *mut _)), WM_APP_BG_EVENT, WPARAM(0), LPARAM(0));
            }
        });
    }

    fn open_dock_settings(&mut self) {
        let opened = std::env::current_exe()
            .and_then(|exe| std::process::Command::new(exe).arg(kimpor_common::SETTINGS_ARG).spawn());
        if opened.is_err() {
            self.tabs[self.active_tab].status_hint = Some("Could not open the dock's settings".into());
            self.invalidate();
        }
    }

    fn refresh_drives_async(&self) {
        let q = self.bg_queue.clone();
        let hwnd_raw = self.hwnd.0 as usize;
        let _ = thread::Builder::new().name("explorer-drives".into()).spawn(move || {
            let drives = enumerate_drives();
            if let Ok(mut lock) = q.lock() {
                lock.push_back(BgEvent::DrivesLoaded {
                    tab_id: None,
                    gen: 0,
                    drives,
                    portable: Vec::new(),
                });
            }
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd_raw as *mut _)), WM_APP_BG_EVENT, WPARAM(0), LPARAM(0));
            }
        });
    }

    fn navigate_active(&mut self, loc: Location, push_history: bool) {
        self.cancel_all_edits();
        let idx = self.active_tab;
        self.tabs[idx].set_location(loc, push_history);
        self.requested_icons.clear();
        if let Some(m) = &self.media {
            m.set_generation(self.tabs[idx].load_gen);
        }
        self.update_window_title();
        self.recompute_layout();
        self.reload_tab(idx, false);
        self.request_preview_for_selection();
        self.invalidate();
    }

    fn reload_tab(&mut self, tab_idx: usize, keep_selection: bool) {
        if tab_idx >= self.tabs.len() {
            return;
        }
        // F5 / Refresh while searching re-runs the active search instead of showing the whole folder (fixes #22)!
        if self.tabs[tab_idx].searching && !self.tabs[tab_idx].search_query.is_empty() {
            let q = self.tabs[tab_idx].search_query.clone();
            self.start_search_in_tab(tab_idx, q);
            return;
        }

        if tab_idx == self.active_tab {
            self.cancel_all_edits();
        }
        let tab = &mut self.tabs[tab_idx];
        if keep_selection {
            tab.snapshot_selection_keys();
        } else {
            tab.clear_preserved_selection();
            tab.selection.clear();
        }

        tab.cancel_current_load();
        tab.loading = true;
        tab.error_message = None;
        let tab_id = tab.id;
        let gen = tab.load_gen;
        let loc = tab.location.clone();
        let cancel = tab.cancel_token.clone();
        let show_hidden = self.config.show_hidden;
        let q = self.bg_queue.clone();
        let hwnd_raw = self.hwnd.0 as usize;

        if let Location::Path(ref p) = loc {
            tab.watcher = DirWatcher::start(p.clone(), self.hwnd, WM_APP_DIR_CHANGED, tab_id);
        } else {
            tab.watcher = None;
        }

        if tab_idx == self.active_tab {
            self.requested_icons.clear();
            if let Some(m) = &self.media {
                m.set_generation(gen);
            }
        }

        let _ = thread::Builder::new().name("explorer-enum".into()).spawn(move || {
            match loc {
                Location::Home => {
                    let recent = enumerate_recent(30, &cancel);
                    if !cancel.load(Ordering::Relaxed) {
                        if let Ok(mut lock) = q.lock() {
                            lock.push_back(BgEvent::RecentLoaded { tab_id, gen, items: recent });
                        }
                    }
                }
                Location::ThisPc => {
                    let drives = enumerate_drives();
                    let portable = enumerate_portable_devices(&cancel);
                    if !cancel.load(Ordering::Relaxed) {
                        if let Ok(mut lock) = q.lock() {
                            lock.push_back(BgEvent::DrivesLoaded {
                                tab_id: Some(tab_id),
                                gen,
                                drives,
                                portable,
                            });
                        }
                    }
                }
                Location::Path(p) => {
                    let res = enumerate_directory(&p, show_hidden, &cancel)
                        .map_err(|e| format!("Cannot open \"{}\": {e}", strip_verbatim_prefix(&p)));
                    if !cancel.load(Ordering::Relaxed) {
                        if let Ok(mut lock) = q.lock() {
                            lock.push_back(BgEvent::DirLoaded { tab_id, gen, entries: res });
                        }
                    }
                }
                shell_loc @ (Location::RecycleBin | Location::Network | Location::Shell { .. }) => {
                    let res = enumerate_shell_location(&shell_loc, show_hidden, &cancel);
                    if !cancel.load(Ordering::Relaxed) {
                        if let Ok(mut lock) = q.lock() {
                            lock.push_back(BgEvent::DirLoaded { tab_id, gen, entries: res });
                        }
                    }
                }
            }
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd_raw as *mut _)), WM_APP_BG_EVENT, WPARAM(0), LPARAM(0));
            }
        });
    }

    fn start_search(&mut self, query: String) {
        let idx = self.active_tab;
        self.start_search_in_tab(idx, query);
    }

    fn start_search_in_tab(&mut self, tab_idx: usize, query: String) {
        let trimmed = query.trim().to_string();
        if trimmed.is_empty() {
            let was_searching = self.tabs[tab_idx].searching;
            self.tabs[tab_idx].searching = false;
            self.tabs[tab_idx].search_query.clear();
            if was_searching {
                self.reload_tab(tab_idx, false);
            }
            self.update_window_title();
            self.recompute_layout();
            self.invalidate();
            return;
        }

        let loc = self.tabs[tab_idx].location.clone();
        let tab = &mut self.tabs[tab_idx];
        tab.cancel_current_load();
        tab.searching = true;
        tab.search_query = trimmed.clone();
        tab.entries.clear();
        tab.display.clear();
        tab.selection.clear();
        tab.clear_preserved_selection();
        tab.scroll_y = 0.0;
        tab.loading = true;
        tab.error_message = None;

        let tab_id = tab.id;
        let gen = tab.load_gen;
        let cancel = tab.cancel_token.clone();
        let show_hidden = self.config.show_hidden;
        let q = self.bg_queue.clone();
        let hwnd_raw = self.hwnd.0 as usize;

        // Sync icon worker generation with the search's new load_gen so search icons aren't dropped!
        if tab_idx == self.active_tab {
            self.requested_icons.clear();
            if let Some(m) = &self.media {
                m.set_generation(gen);
            }
        }

        // Scope search strictly to the current location (fixes #22: never falls back to USERPROFILE!).
        match loc {
            Location::Home => {
                let needle = trimmed.to_lowercase();
                let matches: Vec<FileEntry> = tab
                    .recent_items
                    .iter()
                    .filter(|e| e.name.to_lowercase().contains(&needle))
                    .cloned()
                    .collect();
                tab.loading = false;
                tab.apply_loaded_entries(matches);
                self.update_window_title();
                self.recompute_layout();
                self.invalidate();
                return;
            }
            Location::ThisPc => {
                let needle = trimmed.to_lowercase();
                let matches: Vec<FileEntry> = tab
                    .drives
                    .iter()
                    .filter(|d| d.display_name.to_lowercase().contains(&needle))
                    .map(|d| FileEntry {
                        name: d.display_name.clone(),
                        path: d.root.clone(),
                        parsing_name: d.root.to_string_lossy().into_owned(),
                        key: d.root.to_string_lossy().into_owned(),
                        is_dir: true,
                        is_container: true,
                        is_hidden: false,
                        is_system: false,
                        is_readonly: false,
                        is_reparse_point: false,
                        size: d.total_bytes,
                        modified: 0,
                        created: 0,
                        file_type: "Drive".into(),
                        extension: String::new().into(),
                        original_location: "This PC".into(),
                        date_deleted: 0,
                        is_virtual: false,
                    })
                    .collect();
                tab.loading = false;
                tab.apply_loaded_entries(matches);
                self.update_window_title();
                self.recompute_layout();
                self.invalidate();
                return;
            }
            Location::Path(root) => {
                let _ = thread::Builder::new().name("explorer-search".into()).spawn(move || {
                    search_recursive(&root, &trimmed, show_hidden, &cancel, |batch| {
                        if let Ok(mut lock) = q.lock() {
                            lock.push_back(BgEvent::SearchBatch { tab_id, gen, items: batch });
                        }
                        unsafe {
                            let _ = PostMessageW(Some(HWND(hwnd_raw as *mut _)), WM_APP_BG_EVENT, WPARAM(0), LPARAM(0));
                        }
                    });
                    if !cancel.load(Ordering::Relaxed) {
                        if let Ok(mut lock) = q.lock() {
                            lock.push_back(BgEvent::SearchDone { tab_id, gen });
                        }
                        unsafe {
                            let _ = PostMessageW(Some(HWND(hwnd_raw as *mut _)), WM_APP_BG_EVENT, WPARAM(0), LPARAM(0));
                        }
                    }
                });
            }
            virtual_loc @ (Location::RecycleBin | Location::Network | Location::Shell { .. }) => {
                let _ = thread::Builder::new().name("explorer-vsearch".into()).spawn(move || {
                    search_shell_location(&virtual_loc, &trimmed, show_hidden, &cancel, |batch| {
                        if let Ok(mut lock) = q.lock() {
                            lock.push_back(BgEvent::SearchBatch { tab_id, gen, items: batch });
                        }
                        unsafe {
                            let _ = PostMessageW(Some(HWND(hwnd_raw as *mut _)), WM_APP_BG_EVENT, WPARAM(0), LPARAM(0));
                        }
                    });
                    if !cancel.load(Ordering::Relaxed) {
                        if let Ok(mut lock) = q.lock() {
                            lock.push_back(BgEvent::SearchDone { tab_id, gen });
                        }
                        unsafe {
                            let _ = PostMessageW(Some(HWND(hwnd_raw as *mut _)), WM_APP_BG_EVENT, WPARAM(0), LPARAM(0));
                        }
                    }
                });
            }
        }

        self.update_window_title();
        self.recompute_layout();
        self.invalidate();
    }

    fn drain_bg_events(&mut self) {
        let events: Vec<BgEvent> = {
            let Ok(mut lock) = self.bg_queue.lock() else { return };
            lock.drain(..).collect()
        };
        if events.is_empty() {
            return;
        }
        let mut need_repaint = false;
        let mut rename_target: Option<usize> = None;

        for ev in events {
            match ev {
                BgEvent::DirLoaded { tab_id, gen, entries } => {
                    if let Some(idx) = self.tabs.iter().position(|t| t.id == tab_id && t.load_gen == gen) {
                        let tab = &mut self.tabs[idx];
                        tab.loading = false;
                        match entries {
                            Ok(list) => {
                                tab.error_message = None;
                                // Restores selection strictly by item identity key against LATEST selection (fixes #16 & E2)!
                                tab.apply_loaded_entries(list);
                                if let Some((sel_idx, want_rename)) = tab.apply_pending_selection() {
                                    if idx == self.active_tab {
                                        self.scroll_entry_into_view(sel_idx);
                                        if want_rename {
                                            rename_target = Some(sel_idx);
                                        }
                                    }
                                }
                            }
                            Err(msg) => {
                                tab.entries.clear();
                                tab.display.clear();
                                tab.selection.clear();
                                tab.error_message = Some(msg);
                                tab.pending_select = None;
                            }
                        }
                        if idx == self.active_tab {
                            self.recompute_layout();
                            self.request_preview_for_selection();
                        }
                        need_repaint = true;
                    }
                }
                BgEvent::PinsLoaded(pins) => {
                    self.pins_reading = false;
                    if let Some(pins) = pins {
                        self.pins = pins;
                        self.pins_loaded = true;
                        self.rebuild_nav_items();
                        self.recompute_layout();
                        need_repaint = true;
                    }
                    if std::mem::take(&mut self.pins_stale) {
                        self.refresh_pins();
                    }
                }
                BgEvent::PinChanged(error) => {
                    if let Some(error) = error {
                        self.tabs[self.active_tab].status_hint = Some(format!("Quick access: {error}"));
                        need_repaint = true;
                    }
                    self.refresh_pins();
                }
                BgEvent::DrivesLoaded { tab_id, gen, drives, portable } => {
                    self.nav_drives = drives.clone();
                    self.rebuild_nav_items();
                    if let Some(tid) = tab_id {
                        if let Some(idx) = self.tabs.iter().position(|t| t.id == tid && t.load_gen == gen) {
                            let tab = &mut self.tabs[idx];
                            tab.loading = false;
                            tab.drives = drives;
                            tab.portable_devices = portable;
                        }
                    } else {
                        for tab in &mut self.tabs {
                            if tab.location == Location::ThisPc {
                                tab.drives = drives.clone();
                            }
                        }
                    }
                    need_repaint = true;
                }
                BgEvent::RecentLoaded { tab_id, gen, items } => {
                    if let Some(idx) = self.tabs.iter().position(|t| t.id == tab_id && t.load_gen == gen) {
                        let tab = &mut self.tabs[idx];
                        tab.loading = false;
                        tab.recent_items = items;
                        tab.selection.clear();
                        need_repaint = true;
                    }
                }
                BgEvent::SearchBatch { tab_id, gen, items } => {
                    if let Some(idx) = self.tabs.iter().position(|t| t.id == tab_id && t.load_gen == gen) {
                        // O(batch) append without re-sorting on the UI thread (fixes #25).
                        self.tabs[idx].append_search_batch(items);
                        need_repaint = true;
                    }
                }
                BgEvent::SearchDone { tab_id, gen } => {
                    if let Some(idx) = self.tabs.iter().position(|t| t.id == tab_id && t.load_gen == gen) {
                        self.tabs[idx].loading = false;
                        self.tabs[idx].resort_and_regroup();
                        need_repaint = true;
                    }
                }
                BgEvent::OpDone {
                    tab_id,
                    op_dir,
                    op_load_gen,
                    pending,
                    undo,
                    error,
                    refresh_all_bins,
                    clear_cut,
                    aborted,
                } => {
                    if clear_cut && error.is_none() && !aborted {
                        self.cut_paths.clear();
                    }
                    self.undo.restore_if_aborted(undo);
                    if let Some(idx) = self.tabs.iter().position(|t| t.id == tab_id) {
                        let same_dir = op_dir
                            .as_ref()
                            .map(|d| self.tabs[idx].is_at_dir(d))
                            .unwrap_or(true);
                        let same_gen = op_load_gen
                            .map(|g| self.tabs[idx].load_gen == g)
                            .unwrap_or(true);
                        if same_dir {
                            self.tabs[idx].status_hint = error;
                            let mut keep_sel = true;
                            if let Some(p) = pending {
                                if same_gen {
                                    self.tabs[idx].pending_select = Some(p);
                                    keep_sel = false;
                                }
                            }
                            self.reload_tab(idx, keep_sel);
                        }
                    }
                    if refresh_all_bins {
                        for i in 0..self.tabs.len() {
                            if self.tabs[i].location == Location::RecycleBin {
                                self.reload_tab(i, true);
                            }
                        }
                    }
                    need_repaint = true;
                }
            }
        }

        if let Some(idx) = rename_target {
            self.begin_inline_rename(idx);
        }
        if need_repaint {
            self.invalidate();
        }
    }

    fn drain_icons(&mut self) {
        let results = match &self.media {
            Some(m) => m.drain_icon_results(),
            None => return,
        };
        if results.is_empty() {
            return;
        }
        if let Some(r) = self.renderer.as_mut() {
            for res in results {
                r.upload_bitmap(res.key, res.width, res.height, &res.bgra);
            }
            // If bitmap cache evicted old entries, allow visible thumbnails to re-request (fixes #25).
            if r.eviction_epoch != self.last_eviction_epoch {
                self.last_eviction_epoch = r.eviction_epoch;
                self.requested_icons.clear();
            }
        }
        self.invalidate();
    }

    fn drain_preview(&mut self) {
        let Some(res) = self.media.as_ref().and_then(|m| m.take_preview_result()) else {
            return;
        };
        if res.generation != self.preview_gen {
            return;
        }
        if let PreviewContent::Image { width, height, ref bgra, .. } = res.content {
            if let Some(r) = self.renderer.as_mut() {
                r.set_preview_bitmap(width, height, bgra);
            }
        } else if let Some(r) = self.renderer.as_mut() {
            r.clear_preview_bitmap();
        }
        self.preview_content = Some(res.content);
        self.invalidate();
    }

    fn request_preview_for_selection(&mut self) {
        if self.config.right_pane == RightPane::None {
            return;
        }
        let tab = &self.tabs[self.active_tab];
        let sel = tab.selected_entries();
        if sel.len() != 1 {
            self.preview_key.clear();
            self.preview_content = None;
            if let Some(r) = self.renderer.as_mut() {
                r.clear_preview_bitmap();
            }
            return;
        }
        let entry = sel[0];
        if entry.key == self.preview_key {
            return;
        }
        self.preview_key = entry.key.clone();
        self.preview_content = None;
        self.preview_scroll = 0.0;
        self.preview_gen = self.preview_gen.wrapping_add(1);
        if let Some(m) = &self.media {
            let max_w = self.dip_to_px((self.layout.right_pane.right - self.layout.right_pane.left).max(200.0)) as u32;
            let max_h = self.dip_to_px((self.layout.right_pane.bottom - self.layout.right_pane.top).max(200.0)) as u32;
            m.request_preview(PreviewRequest {
                path: entry.path.clone(),
                parsing_name: if entry.parsing_name.is_empty() {
                    entry.key.clone()
                } else {
                    entry.parsing_name.clone()
                },
                max_w,
                max_h,
                generation: self.preview_gen,
            });
        }
    }

    fn paint(&mut self) {
        let Some(mut renderer) = self.renderer.take() else { return };
        if renderer.eviction_epoch != self.last_eviction_epoch {
            self.last_eviction_epoch = renderer.eviction_epoch;
            self.requested_icons.clear();
        }

        let mut icon_requests: Vec<(IconKey, String, bool)> = Vec::new();
        let maximized = unsafe { IsZoomed(self.hwnd).as_bool() };
        let search_text = self.tabs[self.active_tab].search_query.clone();
        let active_tab_id = self.tabs[self.active_tab].id;
        let renaming_key = self
            .rename_session
            .as_ref()
            .filter(|s| s.tab_id == active_tab_id)
            .map(|s| s.entry_key.as_str());

        {
            let mut ctx = PaintContext {
                theme: self.theme,
                layout: &self.layout,
                tabs: &self.tabs,
                active_tab: self.active_tab,
                maximized,
                hover: &self.hover,
                nav_items: &self.nav_items,
                nav_scroll: self.nav_scroll,
                breadcrumb_rects: &self.breadcrumb_rects,
                address_editing: self.address_edit_tab == Some(active_tab_id),
                search_editing: self.search_edit_tab == Some(active_tab_id),
                search_text: &search_text,
                renaming_key,
                show_extensions: self.config.show_extensions,
                cut_paths: &self.cut_paths,
                rubber_band: self.current_rubber_band_rect(),
                drop_highlight_nav: self.drop_highlight_nav,
                drop_highlight_item: self.drop_highlight_item,
                drop_highlight_content: self.drop_highlight_content,
                pins: &self.pins,
                preview_content: self.preview_content.as_ref(),
                preview_scroll: self.preview_scroll,
                icon_requests: &mut icon_requests,
            };
            paint_window(&mut renderer, &mut ctx);
        }

        let gen = self.tabs[self.active_tab].load_gen;
        if let Some(media) = &self.media {
            for (key, parsing_name, is_dir) in icon_requests {
                // Requests are only queued when `draw_bitmap` missed, so the renderer cannot
                // already hold this bitmap. Skip the clone/hash for icons already in flight.
                if self.requested_icons.contains(&key) {
                    continue;
                }
                self.requested_icons.insert(key.clone());
                if let Some(evicted) = media.request_icon(IconRequest {
                    key,
                    parsing_name,
                    is_dir,
                    generation: gen,
                }) {
                    self.requested_icons.remove(&evicted);
                }
            }
        }
        self.renderer = Some(renderer);
    }

    fn current_rubber_band_rect(&self) -> Option<D2D_RECT_F> {
        if let DragMode::RubberBand { start_x, start_y, cur_x, cur_y, .. } = self.drag {
            Some(D2D_RECT_F {
                left: start_x.min(cur_x),
                top: start_y.min(cur_y),
                right: start_x.max(cur_x),
                bottom: start_y.max(cur_y),
            })
        } else {
            None
        }
    }

    fn on_nchittest(&self, lparam: LPARAM) -> LRESULT {
        let mut pt = POINT {
            x: (lparam.0 & 0xFFFF) as i16 as i32,
            y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
        };
        let mut wr = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.hwnd, &mut wr);
        }
        let maximized = unsafe { IsZoomed(self.hwnd).as_bool() };
        if !maximized {
            let edge = self.dip_to_px(6.0);
            let left = pt.x < wr.left + edge;
            let right = pt.x >= wr.right - edge;
            let top = pt.y < wr.top + edge;
            let bottom = pt.y >= wr.bottom - edge;
            if top && left { return LRESULT(HTTOPLEFT as isize); }
            if top && right { return LRESULT(HTTOPRIGHT as isize); }
            if bottom && left { return LRESULT(HTBOTTOMLEFT as isize); }
            if bottom && right { return LRESULT(HTBOTTOMRIGHT as isize); }
            if left { return LRESULT(HTLEFT as isize); }
            if right { return LRESULT(HTRIGHT as isize); }
            if top { return LRESULT(HTTOP as isize); }
            if bottom { return LRESULT(HTBOTTOM as isize); }
        }

        unsafe {
            let _ = ScreenToClient(self.hwnd, &mut pt);
        }
        let (x, y) = self.px_to_dip(pt.x, pt.y);

        if y < TITLE_BAR_H {
            if pt_in_rect(x, y, self.layout.btn_max) {
                return LRESULT(HTMAXBUTTON as isize);
            }
            if pt_in_rect(x, y, self.layout.btn_min)
                || pt_in_rect(x, y, self.layout.btn_close)
                || pt_in_rect(x, y, self.layout.new_tab_btn)
                || self.layout.tabs.iter().any(|t| pt_in_rect(x, y, t.rect))
            {
                return LRESULT(HTCLIENT as isize);
            }
            return LRESULT(HTCAPTION as isize);
        }
        LRESULT(HTCLIENT as isize)
    }

    fn set_hover(&mut self, next: HoverTarget) {
        if self.hover != next {
            self.hover = next;
            self.invalidate();
        }
    }

    fn hit_test(&self, x: f32, y: f32) -> HoverTarget {
        let l = &self.layout;
        if y < TITLE_BAR_H {
            if pt_in_rect(x, y, l.btn_close) { return HoverTarget::BtnClose; }
            if pt_in_rect(x, y, l.btn_max) { return HoverTarget::BtnMax; }
            if pt_in_rect(x, y, l.btn_min) { return HoverTarget::BtnMin; }
            if pt_in_rect(x, y, l.new_tab_btn) { return HoverTarget::NewTab; }
            for tr in &l.tabs {
                if pt_in_rect(x, y, tr.close_rect) {
                    return HoverTarget::TabClose(tr.index);
                }
                if pt_in_rect(x, y, tr.rect) {
                    return HoverTarget::Tab(tr.index);
                }
            }
            return HoverTarget::None;
        }
        if pt_in_rect(x, y, l.nav_bar) {
            if pt_in_rect(x, y, l.btn_back) { return HoverTarget::NavBack; }
            if pt_in_rect(x, y, l.btn_forward) { return HoverTarget::NavForward; }
            if pt_in_rect(x, y, l.btn_up) { return HoverTarget::NavUp; }
            if pt_in_rect(x, y, l.btn_refresh) { return HoverTarget::NavRefresh; }
            if self.address_edit_tab.is_none() {
                if let Some(i) = hit_rect_index(x, y, &self.breadcrumb_rects) {
                    return HoverTarget::Breadcrumb(i);
                }
            }
            if pt_in_rect(x, y, l.search_clear_btn)
                && (!self.tabs[self.active_tab].search_query.is_empty() || self.tabs[self.active_tab].searching)
            {
                return HoverTarget::SearchClear;
            }
            return HoverTarget::None;
        }
        if pt_in_rect(x, y, l.cmd_bar) {
            for (i, b) in l.cmd_buttons.iter().enumerate() {
                if pt_in_rect(x, y, b.rect) {
                    return HoverTarget::Cmd(i);
                }
            }
            return HoverTarget::None;
        }
        if pt_in_rect(x, y, l.status_bar) {
            if pt_in_rect(x, y, l.status_details_btn) { return HoverTarget::StatusDetails; }
            if pt_in_rect(x, y, l.status_large_btn) { return HoverTarget::StatusLarge; }
            return HoverTarget::None;
        }
        if pt_in_rect(x, y, l.nav_pane) {
            let mut ny = l.nav_pane.top + 8.0 - self.nav_scroll;
            for (i, item) in self.nav_items.iter().enumerate() {
                if item.is_separator {
                    ny += 12.0;
                    continue;
                }
                let inset = self.theme.nav_inset();
                let r = rect(l.nav_pane.left + inset, ny, l.nav_pane.right - l.nav_pane.left - 2.0 * inset, self.theme.nav_row_height() - 2.0);
                if pt_in_rect(x, y, r) {
                    return HoverTarget::NavItem(i);
                }
                ny += self.theme.nav_row_height();
            }
            return HoverTarget::None;
        }
        if l.col_header_bar.bottom > l.col_header_bar.top && pt_in_rect(x, y, l.col_header_bar) {
            let headers = column_header_rects(l.col_header_bar, &self.tabs[self.active_tab].columns);
            for (i, (hr, _)) in headers.iter().enumerate() {
                if pt_in_rect(x, y, *hr) {
                    return HoverTarget::ColHeader(i);
                }
            }
            return HoverTarget::None;
        }
        if pt_in_rect(x, y, l.scrollbar_track) {
            return HoverTarget::Scrollbar;
        }
        if pt_in_rect(x, y, l.content_viewport) {
            let tab = &self.tabs[self.active_tab];
            if !tab.searching && tab.location == Location::Home {
                let (pin_rects, _, recent_rects, _) = home_layout_rects(
                    l.content_viewport,
                    self.pins.len(),
                    tab.recent_items.len(),
                    tab.scroll_y,
                );
                if let Some(i) = hit_rect_index(x, y, &pin_rects) {
                    return HoverTarget::HomePin(i);
                }
                if let Some(i) = hit_rect_index(x, y, &recent_rects) {
                    return HoverTarget::HomeRecent(i);
                }
                return HoverTarget::None;
            }
            if !tab.searching && tab.location == Location::ThisPc {
                let (drive_rects, total_h) = this_pc_drive_rects(l.content_viewport, tab.drives.len(), tab.scroll_y);
                if let Some(i) = hit_rect_index(x, y, &drive_rects) {
                    return HoverTarget::DriveTile(i);
                }
                if !tab.portable_devices.is_empty() {
                    let y0 = l.content_viewport.top + total_h - tab.scroll_y + 34.0;
                    for i in 0..tab.portable_devices.len() {
                        let dr = rect(l.content_viewport.left + 14.0 + i as f32 * 234.0, y0, 224.0, 56.0);
                        if pt_in_rect(x, y, dr) {
                            return HoverTarget::PortableDevice(i);
                        }
                    }
                }
                return HoverTarget::None;
            }
            let grouped = tab.group_by != GroupBy::None;
            let (visible, _) = compute_visible_items(&tab.display, tab.view_mode, l.content_viewport, tab.scroll_y, grouped);
            for pos in visible {
                if let DisplayItem::Entry(idx) = pos.item {
                    if pt_in_rect(x, y, pos.rect) {
                        return HoverTarget::FileItem(idx);
                    }
                }
            }
        }
        HoverTarget::None
    }

    fn on_mouse_move(&mut self, px: i32, py: i32) {
        let (x, y) = self.px_to_dip(px, py);

        let on_splitter = pt_in_rect(x, y, self.layout.nav_splitter)
            || (self.config.right_pane != RightPane::None && pt_in_rect(x, y, self.layout.right_splitter))
            || self.hit_col_divider(x, y).is_some();
        unsafe {
            let cur = LoadCursorW(None, if on_splitter { IDC_SIZEWE } else { IDC_ARROW }).unwrap_or_default();
            SetCursor(Some(cur));
        }

        match &mut self.drag {
            DragMode::None => {
                let hit = self.hit_test(x, y);
                self.set_hover(hit);
            }
            DragMode::NavSplitter => {
                self.config.nav_width = x.clamp(150.0, (self.layout.width * 0.35).max(160.0));
                self.recompute_layout();
                self.invalidate();
            }
            DragMode::RightSplitter => {
                self.config.right_pane_width = (self.layout.width - x).clamp(220.0, (self.layout.width * 0.40).max(220.0));
                self.recompute_layout();
                self.invalidate();
            }
            DragMode::ColResize { col, start_x, start_w } => {
                let c = *col;
                let nw = (*start_w + (x - *start_x)).max(self.tabs[self.active_tab].columns[c].min_width);
                self.tabs[self.active_tab].columns[c].width = nw;
                self.invalidate();
            }
            DragMode::Scrollbar { grab_offset } => {
                let grab = *grab_offset;
                let total_h = self.current_content_height();
                let track = self.layout.scrollbar_track;
                let vh = track.bottom - track.top;
                let max_scroll = (total_h - vh).max(0.0);
                if let Some(thumb) = scrollbar_thumb(track, total_h, self.tabs[self.active_tab].scroll_y) {
                    let thumb_h = thumb.bottom - thumb.top;
                    let avail = (vh - thumb_h).max(1.0);
                    let ratio = ((y - track.top - grab) / avail).clamp(0.0, 1.0);
                    self.tabs[self.active_tab].scroll_y = ratio * max_scroll;
                    self.invalidate();
                }
            }
            DragMode::RubberBand { start_x, start_y, cur_x, cur_y, additive } => {
                *cur_x = x;
                *cur_y = y;
                let rb = D2D_RECT_F {
                    left: start_x.min(*cur_x),
                    top: start_y.min(*cur_y),
                    right: start_x.max(*cur_x),
                    bottom: start_y.max(*cur_y),
                };
                let add = *additive;
                self.update_rubber_band_selection(rb, add);
                self.invalidate();
            }
            DragMode::PotentialItemDrag { start_px, .. } => {
                let (sx, sy) = *start_px;
                let dx = (px - sx).abs();
                let dy = (py - sy).abs();
                let thresh_x = unsafe { GetSystemMetrics(SM_CXDRAG) }.max(4);
                let thresh_y = unsafe { GetSystemMetrics(SM_CYDRAG) }.max(4);
                if dx >= thresh_x || dy >= thresh_y {
                    self.drag = DragMode::None;
                    unsafe {
                        let _ = ReleaseCapture();
                    }
                    let sources: Vec<String> = self.tabs[self.active_tab]
                        .selected_entries()
                        .into_iter()
                        .map(|e| {
                            if !e.parsing_name.is_empty() {
                                e.parsing_name.clone()
                            } else {
                                e.key.clone()
                            }
                        })
                        .filter(|s| !s.is_empty())
                        .collect();
                    if !sources.is_empty() {
                        // Defer DoDragDrop outside RefMut borrow (fixes #20)!
                        self.pending_modal = Some(PendingModal::StartDrag { sources });
                    }
                }
            }
            DragMode::TabReorder { tab_index, start_x } => {
                let ti = *tab_index;
                if (x - *start_x).abs() > 14.0 {
                    if let Some(target) = self.layout.tabs.iter().find(|t| x >= t.rect.left && x <= t.rect.right) {
                        let dest = target.index;
                        if dest != ti && dest < self.tabs.len() {
                            let moved = self.tabs.remove(ti);
                            self.tabs.insert(dest, moved);
                            self.active_tab = dest;
                            *tab_index = dest;
                            *start_x = x;
                            self.recompute_layout();
                            self.invalidate();
                        }
                    }
                }
            }
        }
    }

    fn hit_col_divider(&self, x: f32, y: f32) -> Option<usize> {
        let bar = self.layout.col_header_bar;
        if bar.bottom <= bar.top || !pt_in_rect(x, y, bar) {
            return None;
        }
        let headers = column_header_rects(bar, &self.tabs[self.active_tab].columns);
        headers.iter().position(|&(_, div)| pt_in_rect(x, y, div))
    }

    fn update_rubber_band_selection(&mut self, rb: D2D_RECT_F, additive: bool) {
        let tab = &mut self.tabs[self.active_tab];
        let grouped = tab.group_by != GroupBy::None;
        let (visible, _) = compute_visible_items(&tab.display, tab.view_mode, self.layout.content_viewport, tab.scroll_y, grouped);
        let mut hits = Vec::new();
        for pos in visible {
            if let DisplayItem::Entry(idx) = pos.item {
                if rects_intersect(rb, pos.rect) {
                    hits.push(idx);
                }
            }
        }
        tab.selection.update_rubber_band(&hits, additive);
    }

    fn on_lbutton_down(&mut self, px: i32, py: i32) {
        let (x, y) = self.px_to_dip(px, py);
        unsafe {
            let _ = SetFocus(Some(self.hwnd));
        }

        if pt_in_rect(x, y, self.layout.nav_splitter) {
            self.drag = DragMode::NavSplitter;
            unsafe { SetCapture(self.hwnd); }
            return;
        }
        if self.config.right_pane != RightPane::None && pt_in_rect(x, y, self.layout.right_splitter) {
            self.drag = DragMode::RightSplitter;
            unsafe { SetCapture(self.hwnd); }
            return;
        }
        if let Some(col) = self.hit_col_divider(x, y) {
            let w = self.tabs[self.active_tab].columns[col].width;
            self.drag = DragMode::ColResize { col, start_x: x, start_w: w };
            unsafe { SetCapture(self.hwnd); }
            return;
        }

        if pt_in_rect(x, y, self.layout.scrollbar_track) {
            let total_h = self.current_content_height();
            if let Some(thumb) = scrollbar_thumb(self.layout.scrollbar_track, total_h, self.tabs[self.active_tab].scroll_y) {
                let grab = if y >= thumb.top && y <= thumb.bottom {
                    y - thumb.top
                } else {
                    (thumb.bottom - thumb.top) * 0.5
                };
                self.drag = DragMode::Scrollbar { grab_offset: grab };
                unsafe { SetCapture(self.hwnd); }
                self.on_mouse_move(px, py);
                return;
            }
        }

        if pt_in_rect(x, y, self.layout.address_bar) {
            if let Some(i) = hit_rect_index(x, y, &self.breadcrumb_rects) {
                if let Some(crumb) = self.tabs[self.active_tab].breadcrumbs.get(i).cloned() {
                    self.navigate_active(crumb.location, true);
                }
            } else {
                self.begin_address_edit();
            }
            return;
        }
        if pt_in_rect(x, y, self.layout.search_bar) {
            if pt_in_rect(x, y, self.layout.search_clear_btn)
                && (!self.tabs[self.active_tab].search_query.is_empty() || self.tabs[self.active_tab].searching)
            {
                self.cancel_edit(EditRole::Search as usize);
                self.start_search(String::new());
            } else {
                self.begin_search_edit();
            }
            return;
        }

        let hit = self.hit_test(x, y);
        match hit {
            HoverTarget::Tab(i) => {
                self.switch_tab(i);
                self.drag = DragMode::TabReorder { tab_index: i, start_x: x };
                unsafe { SetCapture(self.hwnd); }
            }
            HoverTarget::TabClose(i) => self.close_tab(i),
            HoverTarget::NewTab => self.add_tab(Location::Home, true),
            HoverTarget::BtnMin => unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_SYSCOMMAND, WPARAM(SC_MINIMIZE as usize), LPARAM(0));
            },
            HoverTarget::BtnMax => self.toggle_maximize(),
            HoverTarget::BtnClose => unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            },
            HoverTarget::NavBack => self.go_back(),
            HoverTarget::NavForward => self.go_forward(),
            HoverTarget::NavUp => self.go_up(),
            HoverTarget::NavRefresh => {
                let idx = self.active_tab;
                self.reload_tab(idx, true);
            }
            HoverTarget::Cmd(i) => {
                if let Some(btn) = self.layout.cmd_buttons.get(i).cloned() {
                    if btn.enabled {
                        self.handle_command_button(&btn);
                    }
                }
            }
            HoverTarget::StatusDetails => self.set_view_mode(ViewMode::Details),
            HoverTarget::StatusLarge => self.set_view_mode(ViewMode::LargeIcons),
            HoverTarget::NavItem(i) => {
                if let Some(item) = self.nav_items.get(i).cloned() {
                    if item.opens_dock_settings {
                        self.open_dock_settings();
                    } else if item.expandable && x < self.layout.nav_pane.left + 26.0 {
                        self.this_pc_expanded = !self.this_pc_expanded;
                        self.rebuild_nav_items();
                        self.invalidate();
                    } else {
                        self.navigate_active(item.location, true);
                    }
                }
            }
            HoverTarget::ColHeader(i) => {
                let tab = &mut self.tabs[self.active_tab];
                if let Some(c) = tab.columns.get(i) {
                    if tab.sort_col == c.kind {
                        tab.sort_order = tab.sort_order.toggle();
                    } else {
                        tab.sort_col = c.kind;
                        tab.sort_order = SortOrder::Ascending;
                    }
                    tab.resort_and_regroup();
                    self.invalidate();
                }
            }
            HoverTarget::HomePin(i) => {
                if let Some(loc) = self.pins.get(i).map(Pin::location) {
                    self.navigate_active(loc, true);
                }
            }
            HoverTarget::HomeRecent(i) => {
                let tab = &mut self.tabs[self.active_tab];
                tab.selection.click(i, is_ctrl(), is_shift(), tab.recent_items.len());
                self.recompute_layout();
                self.request_preview_for_selection();
                self.invalidate();
            }
            HoverTarget::DriveTile(i) => {
                if let Some(d) = self.tabs[self.active_tab].drives.get(i).cloned() {
                    self.navigate_active(Location::Path(d.root), true);
                }
            }
            HoverTarget::PortableDevice(i) => {
                if let Some(dev) = self.tabs[self.active_tab].portable_devices.get(i).cloned() {
                    self.navigate_active(
                        Location::Shell {
                            display_name: dev.name,
                            parsing_name: dev.parsing_name,
                        },
                        true,
                    );
                }
            }
            HoverTarget::FileItem(idx) => {
                let ctrl = is_ctrl();
                let shift = is_shift();
                let was_only_selected = self.tabs[self.active_tab].selection.count() == 1
                    && self.tabs[self.active_tab].selection.is_selected(idx);
                let order = self.tabs[self.active_tab].visual_entry_order();

                let collapse_on_up = if !ctrl && !shift && self.tabs[self.active_tab].selection.is_selected(idx) {
                    self.tabs[self.active_tab].selection.focus = Some(idx);
                    self.tabs[self.active_tab].selection.count() > 1
                } else {
                    // Follows visual display order when grouped (fixes #24)!
                    self.tabs[self.active_tab].selection.click_in_order(idx, &order, ctrl, shift);
                    false
                };

                if !ctrl && !shift && was_only_selected && matches!(self.tabs[self.active_tab].location, Location::Path(_)) {
                    if let Some((last_i, at)) = self.last_click_item {
                        let elapsed = at.elapsed().as_millis();
                        if last_i == idx && (450..=1600).contains(&elapsed) {
                            self.last_click_item = None;
                            self.begin_inline_rename(idx);
                            return;
                        }
                    }
                }
                self.last_click_item = Some((idx, Instant::now()));
                self.drag = DragMode::PotentialItemDrag {
                    start_px: (px, py),
                    clicked_idx: idx,
                    collapse_on_up,
                };
                unsafe { SetCapture(self.hwnd); }
                self.recompute_layout();
                self.request_preview_for_selection();
                self.invalidate();
            }
            _ => {
                if pt_in_rect(x, y, self.layout.content_viewport) {
                    let tab = &mut self.tabs[self.active_tab];
                    if tab.searching || !matches!(tab.location, Location::Home | Location::ThisPc) {
                        let additive = is_ctrl();
                        tab.selection.begin_rubber_band(additive);
                        self.drag = DragMode::RubberBand {
                            start_x: x,
                            start_y: y,
                            cur_x: x,
                            cur_y: y,
                            additive,
                        };
                        unsafe { SetCapture(self.hwnd); }
                        self.recompute_layout();
                        self.request_preview_for_selection();
                        self.invalidate();
                    } else {
                        tab.selection.clear();
                        self.recompute_layout();
                        self.request_preview_for_selection();
                        self.invalidate();
                    }
                }
            }
        }
    }

    fn on_lbutton_up(&mut self, _px: i32, _py: i32) {
        let was = std::mem::replace(&mut self.drag, DragMode::None);
        unsafe {
            let _ = ReleaseCapture();
        }
        match was {
            DragMode::NavSplitter | DragMode::RightSplitter => self.config.save(),
            DragMode::PotentialItemDrag { clicked_idx, collapse_on_up: true, .. } => {
                let order = self.tabs[self.active_tab].visual_entry_order();
                self.tabs[self.active_tab].selection.click_in_order(clicked_idx, &order, false, false);
                self.recompute_layout();
                self.request_preview_for_selection();
                self.invalidate();
            }
            DragMode::RubberBand { .. } => {
                self.recompute_layout();
                self.request_preview_for_selection();
                self.invalidate();
            }
            _ => {}
        }
    }

    fn on_lbutton_dblclk(&mut self, px: i32, py: i32) {
        let (x, y) = self.px_to_dip(px, py);
        if let Some(col) = self.hit_col_divider(x, y) {
            self.autofit_column(col);
            return;
        }
        match self.hit_test(x, y) {
            HoverTarget::FileItem(idx) => {
                self.last_click_item = None;
                self.activate_visible_entry(idx);
            }
            HoverTarget::HomeRecent(idx) => {
                self.activate_visible_entry(idx);
            }
            _ => {}
        }
    }

    fn on_mbutton_up(&mut self, px: i32, py: i32) {
        let (x, y) = self.px_to_dip(px, py);
        match self.hit_test(x, y) {
            HoverTarget::Tab(i) | HoverTarget::TabClose(i) => self.close_tab(i),
            HoverTarget::NavItem(i) => {
                if let Some(item) = self.nav_items.get(i).filter(|n| !n.opens_dock_settings).cloned() {
                    self.add_tab(item.location, true);
                }
            }
            HoverTarget::HomePin(i) => {
                if let Some(loc) = self.pins.get(i).map(Pin::location) {
                    self.add_tab(loc, true);
                }
            }
            HoverTarget::DriveTile(i) => {
                if let Some(d) = self.tabs[self.active_tab].drives.get(i).cloned() {
                    self.add_tab(Location::Path(d.root), true);
                }
            }
            HoverTarget::FileItem(idx) => {
                if let Some(entry) = self.tabs[self.active_tab].entries.get(idx).cloned() {
                    if let Some(loc) = entry_container_location(&entry) {
                        self.add_tab(loc, true);
                    }
                }
            }
            _ => {}
        }
    }

    fn on_rbutton_up(&mut self, px: i32, py: i32) {
        let (x, y) = self.px_to_dip(px, py);
        let mut spt = POINT { x: px, y: py };
        unsafe {
            let _ = ClientToScreen(self.hwnd, &mut spt);
        }
        let hit = self.hit_test(x, y);
        match hit {
            HoverTarget::FileItem(idx) => {
                let total = self.tabs[self.active_tab].entries.len();
                self.tabs[self.active_tab].selection.right_click(idx, total);
                self.recompute_layout();
                self.invalidate();
                self.queue_item_context_menu(spt.x, spt.y);
            }
            HoverTarget::HomeRecent(idx) => {
                // Item context menu on Home's Recent rows (fills own gap + fixes #17)!
                let total = self.tabs[self.active_tab].recent_items.len();
                self.tabs[self.active_tab].selection.right_click(idx, total);
                self.recompute_layout();
                self.invalidate();
                if let Some(entry) = self.tabs[self.active_tab].recent_items.get(idx).cloned() {
                    self.queue_recent_context_menu(entry, spt.x, spt.y);
                }
            }
            HoverTarget::NavItem(i) => {
                if let Some(item) = self.nav_items.get(i).filter(|n| !n.opens_dock_settings).cloned() {
                    self.queue_location_context_menu(item.location, spt.x, spt.y);
                }
            }
            HoverTarget::HomePin(i) => {
                if let Some(loc) = self.pins.get(i).map(Pin::location) {
                    self.queue_location_context_menu(loc, spt.x, spt.y);
                }
            }
            HoverTarget::DriveTile(i) => {
                if let Some(d) = self.tabs[self.active_tab].drives.get(i).cloned() {
                    self.queue_location_context_menu(Location::Path(d.root), spt.x, spt.y);
                }
            }
            _ if pt_in_rect(x, y, self.layout.content_viewport) => {
                self.tabs[self.active_tab].selection.clear();
                self.recompute_layout();
                self.invalidate();
                self.queue_background_context_menu(spt.x, spt.y);
            }
            _ => {}
        }
    }

    fn on_mouse_wheel(&mut self, px: i32, py: i32, delta: i32) {
        let (x, y) = self.px_to_dip(px, py);
        let steps = delta as f32 / WHEEL_DELTA as f32;

        if is_ctrl() && pt_in_rect(x, y, self.layout.content_viewport) {
            let next = self.tabs[self.active_tab].view_mode.step_zoom(if delta > 0 { 1 } else { -1 });
            self.set_view_mode(next);
            return;
        }

        if pt_in_rect(x, y, self.layout.nav_pane) {
            let nav_h = self.nav_items.len() as f32 * self.theme.nav_row_height() + 24.0;
            let vh = self.layout.nav_pane.bottom - self.layout.nav_pane.top;
            let max_s = (nav_h - vh).max(0.0);
            self.nav_scroll = (self.nav_scroll - steps * 48.0).clamp(0.0, max_s);
            self.invalidate();
            return;
        }

        if self.config.right_pane == RightPane::Preview && pt_in_rect(x, y, self.layout.right_pane) {
            self.preview_scroll = (self.preview_scroll - steps * 54.0).max(0.0);
            self.invalidate();
            return;
        }

        let total_h = self.current_content_height();
        let vh = self.layout.content_viewport.bottom - self.layout.content_viewport.top;
        let max_s = (total_h - vh).max(0.0);
        let tab = &mut self.tabs[self.active_tab];
        tab.scroll_y = (tab.scroll_y - steps * 72.0).clamp(0.0, max_s);
        self.invalidate();
    }

    fn current_content_height(&self) -> f32 {
        let tab = &self.tabs[self.active_tab];
        let vp = self.layout.content_viewport;
        if !tab.searching && tab.location == Location::Home {
            home_layout_rects(vp, self.pins.len(), tab.recent_items.len(), tab.scroll_y).3
        } else if !tab.searching && tab.location == Location::ThisPc {
            this_pc_drive_rects(vp, tab.drives.len(), tab.scroll_y).1
        } else {
            let grouped = tab.group_by != GroupBy::None;
            compute_visible_items(&tab.display, tab.view_mode, vp, tab.scroll_y, grouped).1
        }
    }

    fn on_key_down(&mut self, vk: u16) -> bool {
        let ctrl = is_ctrl();
        let shift = is_shift();
        let alt = is_alt();

        if let Some(sc) = resolve_shortcut(vk, ctrl, shift, alt) {
            match sc {
                Shortcut::NewTab => self.add_tab(Location::Home, true),
                Shortcut::CloseTab => self.close_tab(self.active_tab),
                Shortcut::NewFolder => self.action_new_folder(),
                Shortcut::NewWindow => self.spawn_new_window(),
                Shortcut::NextTab | Shortcut::PrevTab => {
                    let n = self.tabs.len();
                    if n > 1 {
                        let next = if sc == Shortcut::PrevTab {
                            (self.active_tab + n - 1) % n
                        } else {
                            (self.active_tab + 1) % n
                        };
                        self.switch_tab(next);
                    }
                }
                Shortcut::SwitchTab(idx) => {
                    if idx < self.tabs.len() {
                        self.switch_tab(idx);
                    }
                }
                Shortcut::Back => self.go_back(),
                Shortcut::Forward => self.go_forward(),
                Shortcut::Up => self.go_up(),
                Shortcut::Refresh => {
                    let idx = self.active_tab;
                    self.reload_tab(idx, true);
                }
                Shortcut::FocusAddress => self.begin_address_edit(),
                Shortcut::FocusSearch => self.begin_search_edit(),
                Shortcut::TogglePreview => self.toggle_right_pane(RightPane::Preview),
                Shortcut::ToggleDetails => self.toggle_right_pane(RightPane::Details),
                Shortcut::ViewMode(idx) => {
                    if let Some(&mode) = ViewMode::ALL.get(idx) {
                        self.set_view_mode(mode);
                    }
                }
                Shortcut::CopyPath => self.action_copy_as_path(),
                Shortcut::Copy => self.action_copy(),
                Shortcut::Cut => self.action_cut(),
                Shortcut::Paste => self.action_paste(),
                Shortcut::Undo => self.action_undo(),
                Shortcut::SelectAll => {
                    let total = self.tabs[self.active_tab].visible_entries().len();
                    self.tabs[self.active_tab].selection.select_all(total);
                    self.recompute_layout();
                    self.request_preview_for_selection();
                    self.invalidate();
                }
                Shortcut::Rename => {
                    if matches!(self.tabs[self.active_tab].location, Location::Path(_)) {
                        if let Some(idx) = self.tabs[self.active_tab].selection.first_selected() {
                            self.begin_inline_rename(idx);
                        }
                    }
                }
                Shortcut::Delete { permanent } => self.action_delete(permanent),
                Shortcut::Properties => self.action_properties(),
                Shortcut::ContextMenu => {
                    let mut pt = POINT { x: 160, y: 180 };
                    unsafe {
                        let _ = ClientToScreen(self.hwnd, &mut pt);
                    }
                    if !self.tabs[self.active_tab].selected_entries().is_empty() {
                        if !self.tabs[self.active_tab].searching
                            && self.tabs[self.active_tab].location == Location::Home
                        {
                            if let Some(entry) = self.tabs[self.active_tab].selected_entries().first().cloned().cloned() {
                                self.queue_recent_context_menu(entry, pt.x, pt.y);
                            }
                        } else {
                            self.queue_item_context_menu(pt.x, pt.y);
                        }
                    } else {
                        self.queue_background_context_menu(pt.x, pt.y);
                    }
                }
                Shortcut::Escape => {
                    if self.tabs[self.active_tab].searching {
                        self.start_search(String::new());
                    } else {
                        self.tabs[self.active_tab].selection.clear();
                        self.recompute_layout();
                        self.invalidate();
                    }
                }
            }
            return true;
        }

        // File list navigation keys strictly over currently visible visual order (fixes #17, #24)
        let order = self.tabs[self.active_tab].visual_entry_order();
        let total = order.len();
        if total == 0 {
            return false;
        }
        let cols = if !self.tabs[self.active_tab].searching && self.tabs[self.active_tab].location == Location::Home {
            1
        } else {
            grid_params(
                self.tabs[self.active_tab].view_mode,
                self.layout.content_viewport.right - self.layout.content_viewport.left,
            )
            .cols
            .max(1)
        };
        let cur_pos = self.tabs[self.active_tab]
            .selection
            .focus
            .and_then(|f| order.iter().position(|&e| e == f));

        match vk {
            v if v == VK_RETURN.0 => {
                if let Some(idx) = self.tabs[self.active_tab]
                    .selection
                    .focus
                    .or_else(|| self.tabs[self.active_tab].selection.first_selected())
                {
                    self.activate_visible_entry(idx);
                }
                true
            }
            v if v == VK_SPACE.0 && ctrl => {
                let len = self.tabs[self.active_tab].visible_entries().len();
                self.tabs[self.active_tab].selection.toggle_focus(len);
                self.recompute_layout();
                self.request_preview_for_selection();
                self.invalidate();
                true
            }
            v if v == VK_DOWN.0 => {
                let next_pos = match cur_pos {
                    None => 0,
                    Some(p) => (p + cols).min(total - 1),
                };
                self.move_selection_in_order(next_pos, &order, ctrl, shift);
                true
            }
            v if v == VK_UP.0 => {
                let next_pos = cur_pos.unwrap_or(0).saturating_sub(cols);
                self.move_selection_in_order(next_pos, &order, ctrl, shift);
                true
            }
            v if v == VK_RIGHT.0 => {
                let next_pos = (cur_pos.unwrap_or(0) + 1).min(total - 1);
                self.move_selection_in_order(next_pos, &order, ctrl, shift);
                true
            }
            v if v == VK_LEFT.0 => {
                let next_pos = cur_pos.unwrap_or(0).saturating_sub(1);
                self.move_selection_in_order(next_pos, &order, ctrl, shift);
                true
            }
            v if v == VK_HOME.0 => {
                self.move_selection_in_order(0, &order, ctrl, shift);
                true
            }
            v if v == VK_END.0 => {
                self.move_selection_in_order(total - 1, &order, ctrl, shift);
                true
            }
            v if v == VK_PRIOR.0 => {
                let next_pos = cur_pos.unwrap_or(0).saturating_sub(cols * 10);
                self.move_selection_in_order(next_pos, &order, ctrl, shift);
                true
            }
            v if v == VK_NEXT.0 => {
                let next_pos = (cur_pos.unwrap_or(0) + cols * 10).min(total - 1);
                self.move_selection_in_order(next_pos, &order, ctrl, shift);
                true
            }
            _ => false,
        }
    }

    fn on_char(&mut self, ch: char) {
        if ch.is_control() || is_ctrl() || is_alt() {
            return;
        }
        let now = Instant::now();
        if now.duration_since(self.type_ahead_at).as_millis() > 800 {
            self.type_ahead.clear();
        }
        self.type_ahead.push(ch);
        self.type_ahead_at = now;

        let hit_pos = {
            let tab = &self.tabs[self.active_tab];
            let vis = tab.visible_entries();
            let focus = tab.selection.focus;
            let needle = self.type_ahead.to_lowercase();
            let single_char = needle.chars().count() == 1;
            let mut total = 0usize;
            let mut cur_pos = None;
            for (pos, entry_idx) in tab.visual_order_iter().enumerate() {
                total += 1;
                if focus == Some(entry_idx) {
                    cur_pos = Some(pos);
                }
            }
            if total == 0 {
                None
            } else {
                let start = match cur_pos {
                    Some(p) if single_char => (p + 1) % total,
                    Some(p) => p,
                    None => 0,
                };
                let matches = |entry_idx: usize| {
                    vis.get(entry_idx)
                        .is_some_and(|e| crate::sort::lowercase_starts_with(&e.name, &needle))
                };
                let mut hit = None;
                let mut pos = start;
                for entry_idx in tab.visual_order_iter().skip(start) {
                    if matches(entry_idx) {
                        hit = Some(pos);
                        break;
                    }
                    pos += 1;
                }
                if hit.is_none() {
                    pos = 0;
                    for entry_idx in tab.visual_order_iter().take(start) {
                        if matches(entry_idx) {
                            hit = Some(pos);
                            break;
                        }
                        pos += 1;
                    }
                }
                hit
            }
        };
        if let Some(pos) = hit_pos {
            let order = self.tabs[self.active_tab].visual_entry_order();
            self.move_selection_in_order(pos, &order, false, false);
        }
    }

    fn move_selection_in_order(&mut self, target_pos: usize, order: &[usize], ctrl: bool, shift: bool) {
        if order.is_empty() {
            return;
        }
        let entry_idx = order[target_pos.min(order.len() - 1)];
        self.tabs[self.active_tab]
            .selection
            .move_in_order(target_pos, order, ctrl, shift);
        if self.tabs[self.active_tab].searching || self.tabs[self.active_tab].location != Location::Home {
            self.scroll_entry_into_view(entry_idx);
        }
        self.recompute_layout();
        self.request_preview_for_selection();
        self.invalidate();
    }

    fn scroll_entry_into_view(&mut self, entry_idx: usize) {
        let tab = &mut self.tabs[self.active_tab];
        let vp = self.layout.content_viewport;
        let vh = vp.bottom - vp.top;
        let grouped = tab.group_by != GroupBy::None;
        let (y_doc, item_h) = entry_doc_y(&tab.display, entry_idx, tab.view_mode, vp.right - vp.left, grouped);
        if y_doc < tab.scroll_y {
            tab.scroll_y = y_doc.max(0.0);
        } else if y_doc + item_h > tab.scroll_y + vh {
            tab.scroll_y = (y_doc + item_h - vh).max(0.0);
        }
    }

    fn activate_visible_entry(&mut self, idx: usize) {
        let Some(entry) = self.tabs[self.active_tab].visible_entries().get(idx).cloned() else {
            return;
        };
        if let Some(loc) = entry_container_location(&entry) {
            self.navigate_active(loc, true);
        } else {
            launch_item(self.hwnd, &entry);
        }
    }

    // --- Tab management (always cancels active edits first, fixes #15!) ---
    fn add_tab(&mut self, loc: Location, activate: bool) {
        if activate {
            self.cancel_all_edits();
        }
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let tab = Tab::new(id, loc, self.config.default_view);
        self.tabs.push(tab);
        let new_idx = self.tabs.len() - 1;
        if activate {
            self.active_tab = new_idx;
            self.requested_icons.clear();
            self.update_window_title();
        }
        self.recompute_layout();
        self.reload_tab(new_idx, false);
        self.invalidate();
    }

    fn switch_tab(&mut self, idx: usize) {
        if idx >= self.tabs.len() || idx == self.active_tab {
            return;
        }
        self.cancel_all_edits();
        self.active_tab = idx;
        self.requested_icons.clear();
        if let Some(m) = &self.media {
            m.set_generation(self.tabs[idx].load_gen);
        }
        self.update_window_title();
        self.recompute_layout();
        self.request_preview_for_selection();
        self.invalidate();
    }

    fn close_tab(&mut self, idx: usize) {
        if idx >= self.tabs.len() {
            return;
        }
        self.cancel_all_edits();
        if self.tabs.len() == 1 {
            unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
            return;
        }
        self.tabs.remove(idx);
        if self.active_tab >= self.tabs.len() {
            self.active_tab = self.tabs.len() - 1;
        }
        self.requested_icons.clear();
        if let Some(m) = &self.media {
            m.set_generation(self.tabs[self.active_tab].load_gen);
        }
        self.update_window_title();
        self.recompute_layout();
        self.request_preview_for_selection();
        self.invalidate();
    }

    fn open_launch_request(&mut self, req: LaunchRequest) {
        // Cancel any active rename/address/search edit BEFORE creating/switching tab (fixes #15)!
        self.cancel_all_edits();
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let mut tab = Tab::new(id, req.location, self.config.default_view);
        tab.pending_select = req.select_item.map(PendingSelect::by_name);
        self.tabs.push(tab);
        self.active_tab = self.tabs.len() - 1;
        self.requested_icons.clear();
        self.update_window_title();
        self.recompute_layout();
        self.reload_tab(self.active_tab, false);
        self.invalidate();
    }

    fn go_back(&mut self) {
        if let Some(loc) = self.tabs[self.active_tab].history.back().cloned() {
            self.navigate_active(loc, false);
        }
    }

    fn go_forward(&mut self) {
        if let Some(loc) = self.tabs[self.active_tab].history.forward().cloned() {
            self.navigate_active(loc, false);
        }
    }

    fn go_up(&mut self) {
        if let Some(parent) = self.tabs[self.active_tab].location.parent() {
            self.navigate_active(parent, true);
        }
    }

    fn toggle_maximize(&self) {
        unsafe {
            let cmd = if IsZoomed(self.hwnd).as_bool() { SC_RESTORE } else { SC_MAXIMIZE };
            let _ = PostMessageW(Some(self.hwnd), WM_SYSCOMMAND, WPARAM(cmd as usize), LPARAM(0));
        }
    }

    fn update_window_title(&self) {
        let title = format!("{} - Kimpor's Explorer", self.tabs[self.active_tab].title());
        unsafe {
            let _ = SetWindowTextW(self.hwnd, &HSTRING::from(title.as_str()));
        }
    }

    fn spawn_new_window(&self) {
        if let Ok(exe) = std::env::current_exe() {
            let addr = self.tabs[self.active_tab].location.address_text();
            let _ = std::process::Command::new(exe)
                .arg(kimpor_common::EXPLORER_ARG)
                .arg("--new-window")
                .arg(addr)
                .spawn();
        }
    }

    // --- Native IME-correct EDIT controls with strict session guards (fixes #15) ---
    fn cancel_all_edits(&mut self) {
        self.cancel_edit(EditRole::Address as usize);
        self.cancel_edit(EditRole::Search as usize);
        self.cancel_edit(EditRole::Rename as usize);
    }

    fn begin_address_edit(&mut self) {
        self.cancel_all_edits();
        let tab = &self.tabs[self.active_tab];
        let text = tab.location.address_text();
        self.address_edit_tab = Some(tab.id);
        self.reposition_active_edits();
        unsafe {
            let _ = SetWindowTextW(self.address_edit, &HSTRING::from(text.as_str()));
            let _ = ShowWindow(self.address_edit, SW_SHOW);
            let _ = SetFocus(Some(self.address_edit));
            SendMessageW(self.address_edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
        }
        self.invalidate();
    }

    fn begin_search_edit(&mut self) {
        self.cancel_all_edits();
        let tab = &self.tabs[self.active_tab];
        let text = tab.search_query.clone();
        self.search_edit_tab = Some(tab.id);
        self.reposition_active_edits();
        unsafe {
            let _ = SetWindowTextW(self.search_edit, &HSTRING::from(text.as_str()));
            let _ = ShowWindow(self.search_edit, SW_SHOW);
            let _ = SetFocus(Some(self.search_edit));
            SendMessageW(self.search_edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(-1)));
        }
        self.invalidate();
    }

    fn begin_inline_rename(&mut self, entry_idx: usize) {
        let tab = &self.tabs[self.active_tab];
        if !matches!(tab.location, Location::Path(_)) || tab.searching {
            return;
        }
        let Some(entry) = tab.entries.get(entry_idx).cloned() else { return };
        if entry.path.as_os_str().is_empty() {
            return;
        }
        self.cancel_all_edits();
        self.scroll_entry_into_view(entry_idx);

        let grouped = self.tabs[self.active_tab].group_by != GroupBy::None;
        let (visible, _) = compute_visible_items(
            &self.tabs[self.active_tab].display,
            self.tabs[self.active_tab].view_mode,
            self.layout.content_viewport,
            self.tabs[self.active_tab].scroll_y,
            grouped,
        );
        let Some(pos) = visible.into_iter().find(|p| p.item == DisplayItem::Entry(entry_idx)) else {
            return;
        };
        let er = pos.rect;
        let edit_r = match self.tabs[self.active_tab].view_mode {
            ViewMode::Details => {
                let name_w = self.tabs[self.active_tab].columns.first().map(|c| c.width).unwrap_or(240.0);
                rect(er.left + 30.0, er.top + 4.0, (name_w - 36.0).max(80.0), 22.0)
            }
            ViewMode::MediumIcons | ViewMode::LargeIcons | ViewMode::ExtraLargeIcons => {
                rect(er.left + 4.0, er.bottom - 36.0, (er.right - er.left - 8.0).max(60.0), 24.0)
            }
            ViewMode::Tiles | ViewMode::Content => {
                rect(er.left + 58.0, er.top + 6.0, (er.right - er.left - 66.0).max(80.0), 22.0)
            }
            ViewMode::List | ViewMode::SmallIcons => {
                rect(er.left + 32.0, er.top + 4.0, (er.right - er.left - 36.0).max(80.0), 22.0)
            }
        };

        let file_identity = query_file_identity(&entry.path);
        if file_identity.is_none() {
            self.tabs[self.active_tab].status_hint = Some("Cannot rename: file identity unavailable.".into());
            self.invalidate();
            return;
        }

        let tab = &self.tabs[self.active_tab];
        self.rename_session = Some(RenameSession {
            tab_id: tab.id,
            load_gen: tab.load_gen,
            entry_key: entry.key.clone(),
            source_path: entry.path.clone(),
            original_name: entry.name.clone(),
            file_identity,
        });

        let stem_len = if !entry.is_dir {
            entry.name.rfind('.').filter(|&d| d > 0).map(|d| entry.name[..d].encode_utf16().count())
        } else {
            None
        };

        unsafe {
            let _ = MoveWindow(
                self.rename_edit,
                self.dip_to_px(edit_r.left),
                self.dip_to_px(edit_r.top),
                self.dip_to_px(edit_r.right - edit_r.left).max(60),
                self.dip_to_px(edit_r.bottom - edit_r.top).max(18),
                true,
            );
            let _ = SetWindowTextW(self.rename_edit, &HSTRING::from(entry.name.as_str()));
            let _ = ShowWindow(self.rename_edit, SW_SHOW);
            let _ = SetFocus(Some(self.rename_edit));
            let end = stem_len.map(|n| n as isize).unwrap_or(-1);
            SendMessageW(self.rename_edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(end)));
        }
        self.invalidate();
    }

    fn commit_edit(&mut self, role: usize) {
        let active = &self.tabs[self.active_tab];
        if role == EditRole::Address as usize {
            let Some(tab_id) = self.address_edit_tab.take() else { return };
            let text = read_hwnd_text(self.address_edit);
            unsafe {
                let _ = ShowWindow(self.address_edit, SW_HIDE);
                let _ = SetFocus(Some(self.hwnd));
            }
            if active.id != tab_id {
                return;
            }
            let cur = active.location.clone();
            let loc = parse_address(&text, Some(&cur));
            self.navigate_active(loc, true);
        } else if role == EditRole::Search as usize {
            let Some(tab_id) = self.search_edit_tab.take() else { return };
            let text = read_hwnd_text(self.search_edit);
            unsafe {
                let _ = ShowWindow(self.search_edit, SW_HIDE);
                let _ = SetFocus(Some(self.hwnd));
            }
            if active.id != tab_id {
                return;
            }
            self.start_search(text);
        } else if role == EditRole::Rename as usize {
            let Some(session) = self.rename_session.take() else { return };
            let new_name = read_hwnd_text(self.rename_edit);
            unsafe {
                let _ = ShowWindow(self.rename_edit, SW_HIDE);
                let _ = SetFocus(Some(self.hwnd));
            }
            let session_tab_idx = self.tabs.iter().position(|t| t.id == session.tab_id);
            let flush_deferred = |win: &mut ExplorerWindow| {
                if let Some(i) = session_tab_idx {
                    if win.tabs.get(i).map(|t| t.deferred_refresh).unwrap_or(false) {
                        win.tabs[i].deferred_refresh = false;
                        win.reload_tab(i, true);
                    }
                }
            };
            // Strictly verify tab_id, load_gen, entry identity, AND live on-disk FileIdentity (fixes #15 & E1)!
            if !validate_rename_commit(&session, active.id, active.load_gen, &active.entries)
                || !verify_rename_identity(&session)
            {
                if let Some(i) = session_tab_idx {
                    self.tabs[i].status_hint = Some("Rename cancelled: file changed externally.".into());
                    self.tabs[i].deferred_refresh = false;
                    self.reload_tab(i, true);
                }
                self.invalidate();
                return;
            }
            if !new_name.trim().is_empty() && new_name.trim() != session.original_name {
                let src = session.source_path;
                let expected_id = session.file_identity;
                let tab_id = session.tab_id;
                let op_dir = src.parent().map(Path::to_path_buf);
                let op_load_gen = Some(session.load_gen);
                let hwnd_raw = self.hwnd.0 as usize;
                let q = self.bg_queue.clone();
                let _ = thread::Builder::new().name("explorer-rename".into()).spawn(move || {
                    let opts = OpOptions { hwnd: Some(HWND(hwnd_raw as *mut _)), silent: false };
                    let ev = match rename_item_verified(&src, expected_id, &new_name, opts) {
                        Ok((new_path, undo)) => {
                            let new_id = query_file_identity(&new_path);
                            let pending = new_path.file_name().map(|n| PendingSelect {
                                name: n.to_string_lossy().into_owned(),
                                expected_dir: op_dir.clone(),
                                expected_identity: new_id,
                                start_rename: false,
                            });
                            BgEvent::OpDone {
                                tab_id,
                                op_dir,
                                op_load_gen,
                                pending,
                                undo,
                                error: None,
                                refresh_all_bins: false,
                                clear_cut: false,
                                aborted: false,
                            }
                        }
                        Err(err) => BgEvent::OpDone {
                            tab_id,
                            op_dir,
                            op_load_gen,
                            pending: None,
                            undo: None,
                            error: Some(err),
                            refresh_all_bins: false,
                            clear_cut: false,
                            aborted: false,
                        },
                    };
                    if let Ok(mut lock) = q.lock() {
                        lock.push_back(ev);
                    }
                    unsafe {
                        let _ = PostMessageW(Some(HWND(hwnd_raw as *mut _)), WM_APP_BG_EVENT, WPARAM(0), LPARAM(0));
                    }
                });
            } else {
                flush_deferred(self);
            }
            self.invalidate();
        }
    }

    fn cancel_edit(&mut self, role: usize) {
        if role == EditRole::Address as usize && self.address_edit_tab.take().is_some() {
            unsafe { let _ = ShowWindow(self.address_edit, SW_HIDE); }
            self.invalidate();
        } else if role == EditRole::Search as usize && self.search_edit_tab.take().is_some() {
            unsafe { let _ = ShowWindow(self.search_edit, SW_HIDE); }
            self.invalidate();
        } else if role == EditRole::Rename as usize {
            if let Some(session) = self.rename_session.take() {
                unsafe { let _ = ShowWindow(self.rename_edit, SW_HIDE); }
                if let Some(idx) = self.tabs.iter().position(|t| t.id == session.tab_id) {
                    if self.tabs[idx].deferred_refresh {
                        self.tabs[idx].deferred_refresh = false;
                        self.reload_tab(idx, true);
                    }
                }
                self.invalidate();
            }
        }
    }

    fn on_search_text_live(&mut self) {
        if self.search_edit_tab == Some(self.tabs[self.active_tab].id) {
            self.tabs[self.active_tab].search_query = read_hwnd_text(self.search_edit);
            self.invalidate();
        }
    }

    // --- Command bar & Deferred Modal Menus (fixes #20, #35) ---
    fn handle_command_button(&mut self, btn: &crate::layout::CmdButton) {
        let mut spt = POINT {
            x: self.dip_to_px(btn.rect.left),
            y: self.dip_to_px(btn.rect.bottom + 2.0),
        };
        unsafe {
            let _ = ClientToScreen(self.hwnd, &mut spt);
        }
        match btn.id {
            CmdId::New => {
                let spec = self.build_new_menu_spec();
                let snap = BgMenuSnapshot {
                    tab_id: self.tabs[self.active_tab].id,
                    location: self.tabs[self.active_tab].location.clone(),
                };
                self.pending_modal = Some(PendingModal::Win11Menu {
                    spec,
                    sx: spt.x,
                    sy: spt.y,
                    kind: MenuKind::BackgroundContext(snap),
                });
            }
            CmdId::Cut => self.action_cut(),
            CmdId::Copy => self.action_copy(),
            CmdId::Paste => self.action_paste(),
            CmdId::Rename => {
                if matches!(self.tabs[self.active_tab].location, Location::Path(_)) {
                    if let Some(idx) = self.tabs[self.active_tab].selection.first_selected() {
                        self.begin_inline_rename(idx);
                    }
                }
            }
            CmdId::Share => self.action_share(),
            CmdId::Delete => self.action_delete(is_shift()),
            CmdId::Restore => self.action_restore_bin(),
            CmdId::EmptyBin => self.action_empty_bin(),
            CmdId::Sort => {
                self.pending_modal = Some(PendingModal::Win11Menu {
                    spec: self.build_sort_menu_spec(),
                    sx: spt.x,
                    sy: spt.y,
                    kind: MenuKind::Standard,
                });
            }
            CmdId::View => {
                self.pending_modal = Some(PendingModal::Win11Menu {
                    spec: self.build_view_menu_spec(),
                    sx: spt.x,
                    sy: spt.y,
                    kind: MenuKind::Standard,
                });
            }
            CmdId::More => {
                let tab = &self.tabs[self.active_tab];
                let snap = ItemMenuSnapshot {
                    tab_id: tab.id,
                    load_gen: tab.load_gen,
                    location: tab.location.clone(),
                    entries: tab.selected_entries().into_iter().cloned().collect(),
                };
                let has_sel = !snap.entries.is_empty();
                let mut entries = Vec::new();
                // Surface any command-bar buttons hidden on narrow windows in the More (...) overflow menu!
                if !self.layout.overflow_buttons.is_empty() {
                    for ob in &self.layout.overflow_buttons {
                        let (id, label, shortcut) = match ob.id {
                            CmdId::New => (ACT_OVERFLOW_NEW, "New...", ""),
                            CmdId::Cut => (ACT_CUT, "Cut", "Ctrl+X"),
                            CmdId::Copy => (ACT_COPY, "Copy", "Ctrl+C"),
                            CmdId::Paste => (ACT_PASTE, "Paste", "Ctrl+V"),
                            CmdId::Rename => (ACT_RENAME, "Rename", "F2"),
                            CmdId::Share => (ACT_SHARE, "Share", ""),
                            CmdId::Delete => (ACT_DELETE, "Delete", "Del"),
                            CmdId::Sort => (ACT_OVERFLOW_SORT, "Sort...", ""),
                            CmdId::View => (ACT_OVERFLOW_VIEW, "View...", ""),
                            CmdId::Restore => (ACT_RESTORE_BIN, "Restore", ""),
                            CmdId::EmptyBin => (ACT_EMPTY_BIN, "Empty Recycle Bin", ""),
                            _ => continue,
                        };
                        entries.push(MenuEntry::Item {
                            id,
                            glyph: Some(ob.glyph),
                            label: label.into(),
                            shortcut,
                            checked: false,
                            enabled: ob.enabled,
                        });
                    }
                    entries.push(MenuEntry::Separator);
                }
                entries.extend([
                    MenuEntry::Item { id: ACT_SELECT_ALL, glyph: Some('\u{E8B3}'), label: "Select all".into(), shortcut: "Ctrl+A", checked: false, enabled: true },
                    MenuEntry::Item { id: ACT_SELECT_NONE, glyph: None, label: "Select none".into(), shortcut: "Esc", checked: false, enabled: has_sel },
                    MenuEntry::Item { id: ACT_INVERT_SEL, glyph: None, label: "Invert selection".into(), shortcut: "", checked: false, enabled: true },
                    MenuEntry::Separator,
                    MenuEntry::Item { id: ACT_UNDO, glyph: Some('\u{E7A7}'), label: "Undo".into(), shortcut: "Ctrl+Z", checked: false, enabled: !self.undo.is_empty() },
                    MenuEntry::Item { id: ACT_COPY_PATH, glyph: Some('\u{E71B}'), label: "Copy as path".into(), shortcut: "Ctrl+Shift+C", checked: false, enabled: has_sel },
                    MenuEntry::Separator,
                    MenuEntry::Item { id: ACT_PROPERTIES, glyph: Some('\u{E946}'), label: "Properties".into(), shortcut: "Alt+Enter", checked: false, enabled: true },
                    MenuEntry::Separator,
                    MenuEntry::Item { id: ACT_DOCK_SETTINGS, glyph: Some('\u{E713}'), label: "Dock settings".into(), shortcut: "", checked: false, enabled: true },
                ]);
                let spec = PopupMenuSpec { top_icons: vec![], entries };
                self.pending_modal = Some(PendingModal::Win11Menu {
                    spec,
                    sx: spt.x,
                    sy: spt.y,
                    kind: MenuKind::ItemContext(snap),
                });
            }
            CmdId::PreviewPane => self.toggle_right_pane(RightPane::Preview),
            CmdId::DetailsPane => self.toggle_right_pane(RightPane::Details),
        }
    }

    fn build_new_menu_spec(&self) -> PopupMenuSpec {
        PopupMenuSpec {
            top_icons: vec![],
            entries: vec![
                MenuEntry::Item { id: ACT_NEW_FOLDER, glyph: Some('\u{E8F4}'), label: "Folder".into(), shortcut: "Ctrl+Shift+N", checked: false, enabled: true },
                MenuEntry::Separator,
                MenuEntry::Item { id: ACT_NEW_TEXT, glyph: Some('\u{E8A5}'), label: "Text Document (.txt)".into(), shortcut: "", checked: false, enabled: true },
                MenuEntry::Item { id: ACT_NEW_MD, glyph: Some('\u{E70B}'), label: "Markdown File (.md)".into(), shortcut: "", checked: false, enabled: true },
            ],
        }
    }

    fn build_sort_menu_spec(&self) -> PopupMenuSpec {
        let tab = &self.tabs[self.active_tab];
        let cols = [SortColumn::Name, SortColumn::DateModified, SortColumn::Type, SortColumn::Size];
        let groups = [GroupBy::None, GroupBy::Name, GroupBy::DateModified, GroupBy::Type, GroupBy::Size];
        let mut entries = Vec::new();
        for (i, c) in cols.iter().enumerate() {
            entries.push(MenuEntry::Item {
                id: ACT_SORT_BASE + i as u32,
                glyph: None,
                label: c.label().into(),
                shortcut: "",
                checked: tab.sort_col == *c,
                enabled: true,
            });
        }
        entries.push(MenuEntry::Separator);
        entries.push(MenuEntry::Item { id: ACT_SORT_ASC, glyph: None, label: "Ascending".into(), shortcut: "", checked: tab.sort_order == SortOrder::Ascending, enabled: true });
        entries.push(MenuEntry::Item { id: ACT_SORT_DESC, glyph: None, label: "Descending".into(), shortcut: "", checked: tab.sort_order == SortOrder::Descending, enabled: true });
        entries.push(MenuEntry::Separator);
        for (i, g) in groups.iter().enumerate() {
            entries.push(MenuEntry::Item {
                id: ACT_GROUP_BASE + i as u32,
                glyph: None,
                label: format!("Group by: {}", g.label()),
                shortcut: "",
                checked: tab.group_by == *g,
                enabled: true,
            });
        }
        PopupMenuSpec { top_icons: vec![], entries }
    }

    fn build_view_menu_spec(&self) -> PopupMenuSpec {
        let cur = self.tabs[self.active_tab].view_mode;
        let mut entries: Vec<MenuEntry> = ViewMode::ALL
            .iter()
            .enumerate()
            .map(|(i, &v)| MenuEntry::Item {
                id: ACT_VIEW_BASE + i as u32,
                glyph: None,
                label: v.label().into(),
                shortcut: "",
                checked: cur == v,
                enabled: true,
            })
            .collect();
        entries.push(MenuEntry::Separator);
        entries.push(MenuEntry::Item { id: ACT_TOGGLE_EXT, glyph: None, label: "File name extensions".into(), shortcut: "", checked: self.config.show_extensions, enabled: true });
        entries.push(MenuEntry::Item { id: ACT_TOGGLE_HIDDEN, glyph: None, label: "Hidden items".into(), shortcut: "", checked: self.config.show_hidden, enabled: true });
        PopupMenuSpec { top_icons: vec![], entries }
    }

    fn queue_item_context_menu(&mut self, sx: i32, sy: i32) {
        let tab = &self.tabs[self.active_tab];
        let sel: Vec<FileEntry> = tab.selected_entries().into_iter().cloned().collect();
        if sel.is_empty() {
            return;
        }
        let is_recycle = tab.location == Location::RecycleBin;
        let can_write = matches!(tab.location, Location::Path(_));
        let single = sel.len() == 1;
        let first = &sel[0];
        let snap = ItemMenuSnapshot {
            tab_id: tab.id,
            load_gen: tab.load_gen,
            location: tab.location.clone(),
            entries: sel.clone(),
        };

        if is_recycle {
            let spec = PopupMenuSpec {
                top_icons: vec![],
                entries: vec![
                    MenuEntry::Item { id: ACT_RESTORE_BIN, glyph: Some('\u{E777}'), label: "Restore".into(), shortcut: "", checked: false, enabled: true },
                    MenuEntry::Item { id: ACT_DELETE_PERM, glyph: Some('\u{E74D}'), label: "Delete permanently".into(), shortcut: "Del", checked: false, enabled: true },
                    MenuEntry::Separator,
                    MenuEntry::Item { id: ACT_PROPERTIES, glyph: Some('\u{E946}'), label: "Properties".into(), shortcut: "Alt+Enter", checked: false, enabled: true },
                    MenuEntry::Item { id: ACT_SHOW_MORE, glyph: Some('\u{E8A7}'), label: "Show more options".into(), shortcut: "Shift+F10", checked: false, enabled: true },
                ],
            };
            self.pending_modal = Some(PendingModal::Win11Menu {
                spec,
                sx,
                sy,
                kind: MenuKind::ItemContext(snap),
            });
            return;
        }

        let top_icons = vec![
            MenuActionIcon { id: ACT_CUT, glyph: '\u{E8C6}', tooltip: "Cut", enabled: can_write },
            MenuActionIcon { id: ACT_COPY, glyph: '\u{E8C8}', tooltip: "Copy", enabled: true },
            MenuActionIcon { id: ACT_RENAME, glyph: '\u{E8AC}', tooltip: "Rename", enabled: can_write && single },
            MenuActionIcon { id: ACT_SHARE, glyph: '\u{E72D}', tooltip: "Share", enabled: !first.is_virtual },
            MenuActionIcon { id: ACT_DELETE, glyph: '\u{E74D}', tooltip: "Delete", enabled: can_write },
        ];

        let mut entries = vec![
            MenuEntry::Item { id: ACT_OPEN, glyph: Some('\u{E8E5}'), label: "Open".into(), shortcut: "Enter", checked: false, enabled: true },
        ];
        if single && first.is_container {
            entries.push(MenuEntry::Item { id: ACT_OPEN_NEW_TAB, glyph: Some('\u{E710}'), label: "Open in new tab".into(), shortcut: "", checked: false, enabled: true });
        }
        if single && !first.is_dir && !first.path.as_os_str().is_empty() {
            entries.push(MenuEntry::Item { id: ACT_OPEN_WITH, glyph: Some('\u{E7AC}'), label: "Open with...".into(), shortcut: "", checked: false, enabled: true });
        }
        if single && first.is_dir && !first.path.as_os_str().is_empty() {
            entries.push(MenuEntry::Item {
                id: ACT_PIN_TOGGLE,
                glyph: Some('\u{E718}'),
                label: self.pin_label(&Location::Path(first.path.clone())).into(),
                shortcut: "",
                checked: false,
                enabled: self.pins_loaded,
            });
        }
        entries.push(MenuEntry::Separator);
        entries.push(MenuEntry::Item { id: ACT_COPY_PATH, glyph: Some('\u{E71B}'), label: "Copy as path".into(), shortcut: "Ctrl+Shift+C", checked: false, enabled: true });
        entries.push(MenuEntry::Item { id: ACT_PROPERTIES, glyph: Some('\u{E946}'), label: "Properties".into(), shortcut: "Alt+Enter", checked: false, enabled: true });
        entries.push(MenuEntry::Separator);
        entries.push(MenuEntry::Item { id: ACT_SHOW_MORE, glyph: Some('\u{E8A7}'), label: "Show more options".into(), shortcut: "Shift+F10", checked: false, enabled: true });

        self.pending_modal = Some(PendingModal::Win11Menu {
            spec: PopupMenuSpec { top_icons, entries },
            sx,
            sy,
            kind: MenuKind::ItemContext(snap),
        });
    }

    fn queue_recent_context_menu(&mut self, entry: FileEntry, sx: i32, sy: i32) {
        let top_icons = vec![
            MenuActionIcon { id: ACT_COPY, glyph: '\u{E8C8}', tooltip: "Copy", enabled: true },
            MenuActionIcon { id: ACT_SHARE, glyph: '\u{E72D}', tooltip: "Share", enabled: !entry.path.as_os_str().is_empty() },
        ];
        let mut entries = vec![
            MenuEntry::Item { id: ACT_OPEN, glyph: Some('\u{E8E5}'), label: "Open".into(), shortcut: "Enter", checked: false, enabled: true },
            MenuEntry::Item { id: ACT_OPEN_FILE_LOCATION, glyph: Some('\u{E8B7}'), label: "Open file location".into(), shortcut: "", checked: false, enabled: entry.path.parent().is_some() },
        ];
        if !entry.is_dir && !entry.path.as_os_str().is_empty() {
            entries.push(MenuEntry::Item { id: ACT_OPEN_WITH, glyph: Some('\u{E7AC}'), label: "Open with...".into(), shortcut: "", checked: false, enabled: true });
        }
        entries.push(MenuEntry::Separator);
        entries.push(MenuEntry::Item { id: ACT_COPY_PATH, glyph: Some('\u{E71B}'), label: "Copy as path".into(), shortcut: "Ctrl+Shift+C", checked: false, enabled: true });
        entries.push(MenuEntry::Item { id: ACT_PROPERTIES, glyph: Some('\u{E946}'), label: "Properties".into(), shortcut: "Alt+Enter", checked: false, enabled: true });
        entries.push(MenuEntry::Separator);
        entries.push(MenuEntry::Item { id: ACT_SHOW_MORE, glyph: Some('\u{E8A7}'), label: "Show more options".into(), shortcut: "Shift+F10", checked: false, enabled: true });

        self.pending_modal = Some(PendingModal::Win11Menu {
            spec: PopupMenuSpec { top_icons, entries },
            sx,
            sy,
            kind: MenuKind::HomeRecent(entry),
        });
    }

    fn queue_background_context_menu(&mut self, sx: i32, sy: i32) {
        let can_write = matches!(self.tabs[self.active_tab].location, Location::Path(_));
        let is_recycle = self.tabs[self.active_tab].location == Location::RecycleBin;
        let mut entries = vec![
            MenuEntry::Item { id: ACT_REFRESH, glyph: Some('\u{E72C}'), label: "Refresh".into(), shortcut: "F5", checked: false, enabled: true },
        ];
        if is_recycle {
            entries.push(MenuEntry::Item {
                id: ACT_EMPTY_BIN,
                glyph: Some('\u{E74D}'),
                label: "Empty Recycle Bin".into(),
                shortcut: "",
                checked: false,
                enabled: !self.tabs[self.active_tab].entries.is_empty(),
            });
        } else if can_write {
            entries.push(MenuEntry::Separator);
            entries.push(MenuEntry::Item { id: ACT_PASTE, glyph: Some('\u{E77F}'), label: "Paste".into(), shortcut: "Ctrl+V", checked: false, enabled: has_clipboard_files() });
            entries.push(MenuEntry::Item { id: ACT_UNDO, glyph: Some('\u{E7A7}'), label: "Undo".into(), shortcut: "Ctrl+Z", checked: false, enabled: !self.undo.is_empty() });
            entries.push(MenuEntry::Separator);
            entries.push(MenuEntry::Item { id: ACT_NEW_FOLDER, glyph: Some('\u{E8F4}'), label: "New folder".into(), shortcut: "Ctrl+Shift+N", checked: false, enabled: true });
            entries.push(MenuEntry::Item { id: ACT_NEW_TEXT, glyph: Some('\u{E8A5}'), label: "New text document".into(), shortcut: "", checked: false, enabled: true });
        }
        entries.push(MenuEntry::Separator);
        entries.push(MenuEntry::Item { id: ACT_PROPERTIES, glyph: Some('\u{E946}'), label: "Properties".into(), shortcut: "Alt+Enter", checked: false, enabled: true });
        if can_write {
            entries.push(MenuEntry::Item { id: ACT_SHOW_MORE_BG, glyph: Some('\u{E8A7}'), label: "Show more options".into(), shortcut: "Shift+F10", checked: false, enabled: true });
        }

        let snap = BgMenuSnapshot {
            tab_id: self.tabs[self.active_tab].id,
            location: self.tabs[self.active_tab].location.clone(),
        };
        self.pending_modal = Some(PendingModal::Win11Menu {
            spec: PopupMenuSpec { top_icons: vec![], entries },
            sx,
            sy,
            kind: MenuKind::BackgroundContext(snap),
        });
    }

    fn queue_location_context_menu(&mut self, loc: Location, sx: i32, sy: i32) {
        let mut entries = vec![
            MenuEntry::Item { id: 900, glyph: Some('\u{E710}'), label: "Open in new tab".into(), shortcut: "", checked: false, enabled: true },
        ];
        if pins::parsing_name(&loc).is_some() || pins::find(&self.pins, &loc).is_some() {
            entries.push(MenuEntry::Item {
                id: 901,
                glyph: Some('\u{E718}'),
                label: self.pin_label(&loc).into(),
                shortcut: "",
                checked: false,
                enabled: self.pins_loaded,
            });
        }
        if let Location::Path(_) = loc {
            entries.push(MenuEntry::Item { id: 902, glyph: Some('\u{E946}'), label: "Properties".into(), shortcut: "", checked: false, enabled: true });
        } else if loc == Location::RecycleBin {
            entries.push(MenuEntry::Item { id: 903, glyph: Some('\u{E74D}'), label: "Empty Recycle Bin".into(), shortcut: "", checked: false, enabled: true });
        }
        self.pending_modal = Some(PendingModal::Win11Menu {
            spec: PopupMenuSpec { top_icons: vec![], entries },
            sx,
            sy,
            kind: MenuKind::Location(loc),
        });
    }

    fn dispatch_location_menu_action(&mut self, loc: &Location, id: u32) {
        match id {
            900 => self.add_tab(loc.clone(), true),
            901 => self.toggle_pin(loc),
            902 => {
                if let Location::Path(p) = loc {
                    self.pending_modal = Some(PendingModal::Properties {
                        target: p.to_string_lossy().into_owned(),
                    });
                }
            }
            903 => self.action_empty_bin(),
            _ => {}
        }
    }

    fn dispatch_recent_menu_action(&mut self, entry: &FileEntry, id: u32, sx: i32, sy: i32) {
        match id {
            ACT_OPEN => {
                if let Some(loc) = entry_container_location(entry) {
                    self.navigate_active(loc, true);
                } else {
                    launch_item(self.hwnd, entry);
                }
            }
            ACT_OPEN_FILE_LOCATION => {
                if let Some(parent) = entry.path.parent().map(std::path::Path::to_path_buf) {
                    let name = entry.path.file_name().map(|n| n.to_string_lossy().into_owned());
                    self.navigate_active(Location::Path(parent), true);
                    self.tabs[self.active_tab].pending_select = name.map(PendingSelect::by_name);
                }
            }
            ACT_OPEN_WITH => {
                self.pending_modal = Some(PendingModal::OpenWith { path: entry.path.clone() });
            }
            ACT_COPY => {
                let target = if !entry.parsing_name.is_empty() {
                    entry.parsing_name.clone()
                } else {
                    entry.path.to_string_lossy().into_owned()
                };
                self.cut_paths.clear();
                let _ = set_clipboard_items(self.hwnd, &[target], false);
            }
            ACT_SHARE => {
                if !entry.path.as_os_str().is_empty() {
                    let _ = share_items(self.hwnd, std::slice::from_ref(&entry.path));
                }
            }
            ACT_COPY_PATH => {
                set_clipboard_text(self.hwnd, &format_copy_as_path(&[entry.path.as_path()]));
            }
            ACT_PROPERTIES => {
                let target = if !entry.parsing_name.is_empty() {
                    entry.parsing_name.clone()
                } else {
                    entry.path.to_string_lossy().into_owned()
                };
                self.pending_modal = Some(PendingModal::Properties { target });
            }
            ACT_SHOW_MORE => {
                let target = if !entry.parsing_name.is_empty() {
                    entry.parsing_name.clone()
                } else {
                    entry.path.to_string_lossy().into_owned()
                };
                self.pending_modal = Some(PendingModal::SystemItemMenu { targets: vec![target], sx, sy });
            }
            _ => {}
        }
    }

    /// Dispatches an item context menu (or More overflow menu) action strictly against the
    /// entries snapshotted BEFORE the modal menu opened, never re-reading mutated selection!
    fn dispatch_item_menu_action(&mut self, snap: ItemMenuSnapshot, id: u32, sx: i32, sy: i32) {
        let targets_of = |entries: &[FileEntry]| -> Vec<String> {
            entries
                .iter()
                .map(|e| {
                    if !e.parsing_name.is_empty() {
                        e.parsing_name.clone()
                    } else {
                        e.path.to_string_lossy().into_owned()
                    }
                })
                .filter(|s| !s.is_empty())
                .collect()
        };

        match id {
            ACT_OPEN => {
                if let Some(first) = snap.entries.first() {
                    if let Some(loc) = entry_container_location(first) {
                        self.navigate_active(loc, true);
                    } else {
                        launch_item(self.hwnd, first);
                    }
                }
            }
            ACT_OPEN_NEW_TAB => {
                if let Some(first) = snap.entries.first() {
                    if let Some(loc) = entry_container_location(first) {
                        self.add_tab(loc, true);
                    }
                }
            }
            ACT_OPEN_WITH => {
                if let Some(first) = snap.entries.first() {
                    self.pending_modal = Some(PendingModal::OpenWith { path: first.path.clone() });
                }
            }
            ACT_CUT => {
                if !matches!(snap.location, Location::Path(_)) || snap.entries.is_empty() {
                    return;
                }
                let targets = targets_of(&snap.entries);
                if !targets.is_empty() {
                    if set_clipboard_items(self.hwnd, &targets, true) {
                        self.cut_paths = snap.entries.iter().map(|e| e.key.to_ascii_lowercase()).collect();
                    }
                    self.recompute_layout();
                    self.invalidate();
                }
            }
            ACT_COPY => {
                let targets = targets_of(&snap.entries);
                if !targets.is_empty() {
                    self.cut_paths.clear();
                    let _ = set_clipboard_items(self.hwnd, &targets, false);
                    self.recompute_layout();
                    self.invalidate();
                }
            }
            ACT_RENAME => {
                let active = &self.tabs[self.active_tab];
                if matches!(active.location, Location::Path(_)) {
                    if let Some(idx) =
                        resolve_snapshot_rename_index(&snap, active.id, active.load_gen, &active.entries)
                    {
                        self.begin_inline_rename(idx);
                    }
                }
            }
            ACT_SHARE => {
                let paths: Vec<PathBuf> = snap
                    .entries
                    .iter()
                    .filter(|e| !e.path.as_os_str().is_empty())
                    .map(|e| e.path.clone())
                    .collect();
                if !paths.is_empty() && !share_items(self.hwnd, &paths) {
                    let refs: Vec<&Path> = paths.iter().map(PathBuf::as_path).collect();
                    set_clipboard_text(self.hwnd, &format_copy_as_path(&refs));
                    self.tabs[self.active_tab].status_hint =
                        Some("Share unavailable; copied path to clipboard".into());
                    self.invalidate();
                }
            }
            ACT_DELETE | ACT_DELETE_PERM => {
                let is_recycle = snap.location == Location::RecycleBin;
                if (!matches!(snap.location, Location::Path(_)) && !is_recycle) || snap.entries.is_empty() {
                    return;
                }
                let really_permanent = (id == ACT_DELETE_PERM) || is_recycle;
                let first_name = snap.entries[0].name.clone();
                let sources = targets_of(&snap.entries);
                if sources.is_empty() {
                    return;
                }
                if really_permanent {
                    self.pending_modal = Some(PendingModal::ConfirmPermanentDelete { sources, first_name });
                } else {
                    self.spawn_delete(sources, false);
                }
            }
            ACT_COPY_PATH => {
                let paths: Vec<PathBuf> = snap
                    .entries
                    .iter()
                    .map(|e| {
                        if !e.path.as_os_str().is_empty() {
                            e.path.clone()
                        } else {
                            PathBuf::from(&e.parsing_name)
                        }
                    })
                    .collect();
                if !paths.is_empty() {
                    let refs: Vec<&Path> = paths.iter().map(PathBuf::as_path).collect();
                    set_clipboard_text(self.hwnd, &format_copy_as_path(&refs));
                    self.tabs[self.active_tab].status_hint = Some("Copied path".into());
                    self.invalidate();
                }
            }
            ACT_PIN_TOGGLE => {
                if let Some(first) = snap.entries.first() {
                    if !first.path.as_os_str().is_empty() {
                        self.toggle_pin(&Location::Path(first.path.clone()));
                    }
                }
            }
            ACT_PROPERTIES => {
                if let Some(first) = snap.entries.first() {
                    let target = if !first.parsing_name.is_empty() {
                        first.parsing_name.clone()
                    } else {
                        first.path.to_string_lossy().into_owned()
                    };
                    self.pending_modal = Some(PendingModal::Properties { target });
                } else if let Location::Path(p) = &snap.location {
                    self.pending_modal = Some(PendingModal::Properties {
                        target: p.to_string_lossy().into_owned(),
                    });
                }
            }
            ACT_SHOW_MORE => {
                let targets = targets_of(&snap.entries);
                if !targets.is_empty() {
                    self.pending_modal = Some(PendingModal::SystemItemMenu { targets, sx, sy });
                }
            }
            ACT_PASTE => {
                if let Location::Path(dest_dir) = snap.location {
                    self.action_paste_into(dest_dir);
                }
            }
            ACT_RESTORE_BIN => {
                let names = targets_of(&snap.entries);
                if !names.is_empty() {
                    self.spawn_restore_bin(names);
                }
            }
            ACT_OVERFLOW_NEW => {
                let bg_snap = BgMenuSnapshot {
                    tab_id: snap.tab_id,
                    location: snap.location,
                };
                self.pending_modal = Some(PendingModal::Win11Menu {
                    spec: self.build_new_menu_spec(),
                    sx,
                    sy,
                    kind: MenuKind::BackgroundContext(bg_snap),
                });
            }
            ACT_OVERFLOW_SORT => {
                self.pending_modal = Some(PendingModal::Win11Menu {
                    spec: self.build_sort_menu_spec(),
                    sx,
                    sy,
                    kind: MenuKind::Standard,
                });
            }
            ACT_OVERFLOW_VIEW => {
                self.pending_modal = Some(PendingModal::Win11Menu {
                    spec: self.build_view_menu_spec(),
                    sx,
                    sy,
                    kind: MenuKind::Standard,
                });
            }
            ACT_SELECT_ALL | ACT_SELECT_NONE | ACT_INVERT_SEL | ACT_EMPTY_BIN => {
                if self
                    .tabs
                    .get(self.active_tab)
                    .map(|t| t.id == snap.tab_id && t.location == snap.location)
                    .unwrap_or(false)
                {
                    self.dispatch_menu_action(id, sx, sy);
                }
            }
            _ => self.dispatch_menu_action(id, sx, sy),
        }
    }

    fn dispatch_background_menu_action(&mut self, snap: BgMenuSnapshot, id: u32, sx: i32, sy: i32) {
        match id {
            ACT_SHOW_MORE_BG => {
                if let Location::Path(p) = &snap.location {
                    self.pending_modal = Some(PendingModal::SystemBackgroundMenu {
                        folder: p.to_string_lossy().into_owned(),
                        sx,
                        sy,
                    });
                }
            }
            ACT_PROPERTIES => {
                if let Location::Path(p) = &snap.location {
                    self.pending_modal = Some(PendingModal::Properties {
                        target: p.to_string_lossy().into_owned(),
                    });
                }
            }
            ACT_REFRESH => {
                if let Some(idx) = self.tabs.iter().position(|t| t.id == snap.tab_id) {
                    self.reload_tab(idx, true);
                }
            }
            _ => {
                // Only execute mutating background actions if the snapped tab is still at the same location.
                if self.tabs.get(self.active_tab).map(|t| t.id == snap.tab_id && t.location == snap.location).unwrap_or(false) {
                    self.dispatch_menu_action(id, sx, sy);
                }
            }
        }
    }

    fn dispatch_menu_action(&mut self, id: u32, sx: i32, sy: i32) {
        match id {
            ACT_OPEN => {
                if let Some(idx) = self.tabs[self.active_tab].selection.first_selected() {
                    self.activate_visible_entry(idx);
                }
            }
            ACT_OPEN_NEW_TAB => {
                if let Some(entry) = self.tabs[self.active_tab].selected_entries().first().cloned().cloned() {
                    if let Some(loc) = entry_container_location(&entry) {
                        self.add_tab(loc, true);
                    }
                }
            }
            ACT_OPEN_WITH => {
                if let Some(entry) = self.tabs[self.active_tab].selected_entries().first() {
                    self.pending_modal = Some(PendingModal::OpenWith { path: entry.path.clone() });
                }
            }
            ACT_CUT => self.action_cut(),
            ACT_COPY => self.action_copy(),
            ACT_PASTE => self.action_paste(),
            ACT_RENAME => {
                if matches!(self.tabs[self.active_tab].location, Location::Path(_)) {
                    if let Some(idx) = self.tabs[self.active_tab].selection.first_selected() {
                        self.begin_inline_rename(idx);
                    }
                }
            }
            ACT_SHARE => self.action_share(),
            ACT_DELETE => self.action_delete(false),
            ACT_DELETE_PERM => self.action_delete(true),
            ACT_COPY_PATH => self.action_copy_as_path(),
            ACT_PIN_TOGGLE => {
                let folder = self.tabs[self.active_tab].selected_entries().first().map(|e| e.path.clone());
                if let Some(folder) = folder.filter(|p| !p.as_os_str().is_empty()) {
                    self.toggle_pin(&Location::Path(folder));
                }
            }
            ACT_PROPERTIES => self.action_properties(),
            ACT_SHOW_MORE => {
                let targets: Vec<String> = self.tabs[self.active_tab]
                    .selected_entries()
                    .into_iter()
                    .map(|e| {
                        if !e.parsing_name.is_empty() {
                            e.parsing_name.clone()
                        } else {
                            e.key.clone()
                        }
                    })
                    .filter(|s| !s.is_empty())
                    .collect();
                if !targets.is_empty() {
                    self.pending_modal = Some(PendingModal::SystemItemMenu { targets, sx, sy });
                }
            }
            ACT_SHOW_MORE_BG => {
                // Folder BACKGROUND IContextMenu via IShellFolder::CreateViewObject (fixes #35)!
                if let Location::Path(p) = &self.tabs[self.active_tab].location {
                    self.pending_modal = Some(PendingModal::SystemBackgroundMenu {
                        folder: p.to_string_lossy().into_owned(),
                        sx,
                        sy,
                    });
                }
            }
            ACT_NEW_FOLDER => self.action_new_folder(),
            ACT_NEW_TEXT => self.action_new_file("New Text Document", Some("txt")),
            ACT_NEW_MD => self.action_new_file("New Document", Some("md")),
            ACT_REFRESH => {
                let idx = self.active_tab;
                self.reload_tab(idx, true);
            }
            ACT_DOCK_SETTINGS => self.open_dock_settings(),
            ACT_SELECT_ALL => {
                let total = self.tabs[self.active_tab].visible_entries().len();
                self.tabs[self.active_tab].selection.select_all(total);
                self.recompute_layout();
                self.invalidate();
            }
            ACT_SELECT_NONE => {
                self.tabs[self.active_tab].selection.clear();
                self.recompute_layout();
                self.invalidate();
            }
            ACT_INVERT_SEL => {
                let total = self.tabs[self.active_tab].visible_entries().len();
                self.tabs[self.active_tab].selection.invert(total);
                self.recompute_layout();
                self.invalidate();
            }
            ACT_UNDO => self.action_undo(),
            ACT_RESTORE_BIN => self.action_restore_bin(),
            ACT_EMPTY_BIN => self.action_empty_bin(),
            ACT_TOGGLE_HIDDEN => {
                self.config.show_hidden = !self.config.show_hidden;
                self.config.save();
                let idx = self.active_tab;
                self.reload_tab(idx, true);
            }
            ACT_TOGGLE_EXT => {
                self.config.show_extensions = !self.config.show_extensions;
                self.config.save();
                self.invalidate();
            }
            ACT_SORT_ASC => {
                self.tabs[self.active_tab].sort_order = SortOrder::Ascending;
                self.tabs[self.active_tab].resort_and_regroup();
                self.invalidate();
            }
            ACT_SORT_DESC => {
                self.tabs[self.active_tab].sort_order = SortOrder::Descending;
                self.tabs[self.active_tab].resort_and_regroup();
                self.invalidate();
            }
            x if (ACT_SORT_BASE..ACT_SORT_BASE + 4).contains(&x) => {
                let cols = [SortColumn::Name, SortColumn::DateModified, SortColumn::Type, SortColumn::Size];
                self.tabs[self.active_tab].sort_col = cols[(x - ACT_SORT_BASE) as usize];
                self.tabs[self.active_tab].resort_and_regroup();
                self.invalidate();
            }
            x if (ACT_GROUP_BASE..ACT_GROUP_BASE + 5).contains(&x) => {
                let groups = [GroupBy::None, GroupBy::Name, GroupBy::DateModified, GroupBy::Type, GroupBy::Size];
                self.tabs[self.active_tab].group_by = groups[(x - ACT_GROUP_BASE) as usize];
                self.tabs[self.active_tab].resort_and_regroup();
                self.invalidate();
            }
            x if (ACT_VIEW_BASE..ACT_VIEW_BASE + 8).contains(&x) => {
                if let Some(&mode) = ViewMode::ALL.get((x - ACT_VIEW_BASE) as usize) {
                    self.set_view_mode(mode);
                }
            }
            _ => {}
        }
    }

    fn save_config(&self) {
        if self.persist_config {
            self.config.save();
        }
    }

    fn set_view_mode(&mut self, mode: ViewMode) {
        self.tabs[self.active_tab].view_mode = mode;
        self.config.default_view = mode;
        self.save_config();
        self.requested_icons.clear();
        self.recompute_layout();
        self.invalidate();
    }

    fn toggle_right_pane(&mut self, target: RightPane) {
        self.config.right_pane = if self.config.right_pane == target {
            RightPane::None
        } else {
            target
        };
        self.save_config();
        self.recompute_layout();
        self.request_preview_for_selection();
        self.invalidate();
    }

    // --- File operations (run off UI thread; Shell IDataObject clipboard; verified Undo!) ---
    fn action_copy(&mut self) {
        // Supports BOTH filesystem AND virtual shell items (.zip, MTP, etc., fixes #23)!
        let targets: Vec<String> = self.tabs[self.active_tab]
            .selected_entries()
            .into_iter()
            .map(|e| {
                if !e.parsing_name.is_empty() {
                    e.parsing_name.clone()
                } else {
                    e.path.to_string_lossy().into_owned()
                }
            })
            .filter(|s| !s.is_empty())
            .collect();
        if !targets.is_empty() {
            self.cut_paths.clear();
            let _ = set_clipboard_items(self.hwnd, &targets, false);
            self.recompute_layout();
            self.invalidate();
        }
    }

    fn action_cut(&mut self) {
        if !matches!(self.tabs[self.active_tab].location, Location::Path(_)) {
            return;
        }
        let entries = self.tabs[self.active_tab].selected_entries();
        let targets: Vec<String> = entries
            .iter()
            .map(|e| {
                if !e.parsing_name.is_empty() {
                    e.parsing_name.clone()
                } else {
                    e.path.to_string_lossy().into_owned()
                }
            })
            .filter(|s| !s.is_empty())
            .collect();
        if !targets.is_empty() {
            if set_clipboard_items(self.hwnd, &targets, true) {
                self.cut_paths = entries.iter().map(|e| e.key.to_ascii_lowercase()).collect();
            }
            self.recompute_layout();
            self.invalidate();
        }
    }

    fn action_paste(&mut self) {
        let Some(dest_dir) = self.tabs[self.active_tab].location.as_path().map(PathBuf::from) else {
            return;
        };
        self.action_paste_into(dest_dir);
    }

    fn action_paste_into(&mut self, dest_dir: PathBuf) {
        let Some(payload) = get_clipboard_payload(self.hwnd) else { return };
        // Do NOT clear `self.cut_paths` here — only clear after the move succeeds in BgEvent::OpDone (fixes #23)!
        match payload {
            ClipboardPayload::ShellItems { array, is_cut } => {
                let _ = self.spawn_paste_shell_array(array, dest_dir, is_cut, is_cut);
            }
            ClipboardPayload::Paths { paths, is_cut } => {
                let sources: Vec<String> = paths.iter().map(|p| p.to_string_lossy().into_owned()).collect();
                self.spawn_copy_or_move(sources, dest_dir, is_cut, is_cut);
            }
        }
    }

    fn spawn_paste_shell_array(
        &mut self,
        array: IShellItemArray,
        dest_dir: PathBuf,
        is_move: bool,
        clear_cut_on_ok: bool,
    ) -> bool {
        // Marshal IShellItemArray into an IStream so the background STA worker can unmarshal it safely.
        let stream_ptr: usize = unsafe {
            let Ok(stream) = CoMarshalInterThreadInterfaceInStream(&IShellItemArray::IID, &array) else {
                return false;
            };
            stream.into_raw() as usize
        };

        let tab_id = self.tabs[self.active_tab].id;
        let op_load_gen = Some(self.tabs[self.active_tab].load_gen);
        let op_dir = Some(dest_dir.clone());
        let hwnd_raw = self.hwnd.0 as usize;
        let q = self.bg_queue.clone();

        let _ = thread::Builder::new().name("explorer-paste".into()).spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                // CoGetInterfaceAndReleaseStream ALWAYS releases the stream itself;
                // wrap in ManuallyDrop so Rust never double-releases the COM IStream!
                let stream = std::mem::ManuallyDrop::new(IStream::from_raw(stream_ptr as *mut _));
                let opts = OpOptions { hwnd: Some(HWND(hwnd_raw as *mut _)), silent: false };
                let ev = match CoGetInterfaceAndReleaseStream::<_, IShellItemArray>(&*stream) {
                    Ok(arr) => match paste_shell_array(&arr, &dest_dir, is_move, opts) {
                        Ok(outcome) => BgEvent::OpDone {
                            tab_id,
                            op_dir,
                            op_load_gen,
                            pending: None,
                            undo: outcome.undo,
                            error: None,
                            refresh_all_bins: false,
                            clear_cut: clear_cut_on_ok,
                            aborted: outcome.aborted,
                        },
                        Err(e) => BgEvent::OpDone {
                            tab_id,
                            op_dir,
                            op_load_gen,
                            pending: None,
                            undo: None,
                            error: Some(e),
                            refresh_all_bins: false,
                            clear_cut: false,
                            aborted: true,
                        },
                    },
                    Err(e) => BgEvent::OpDone {
                        tab_id,
                        op_dir,
                        op_load_gen,
                        pending: None,
                        undo: None,
                        error: Some(format!("Paste marshal error: {e}")),
                        refresh_all_bins: false,
                        clear_cut: false,
                        aborted: true,
                    },
                };
                CoUninitialize();
                if let Ok(mut lock) = q.lock() {
                    lock.push_back(ev);
                }
                let _ = PostMessageW(Some(HWND(hwnd_raw as *mut _)), WM_APP_BG_EVENT, WPARAM(0), LPARAM(0));
            }
        });
        true
    }

    fn spawn_copy_or_move(
        &mut self,
        sources: Vec<String>,
        dest_dir: PathBuf,
        is_move: bool,
        clear_cut_on_ok: bool,
    ) {
        let tab_id = self.tabs[self.active_tab].id;
        let op_load_gen = Some(self.tabs[self.active_tab].load_gen);
        let op_dir = Some(dest_dir.clone());
        let hwnd_raw = self.hwnd.0 as usize;
        let q = self.bg_queue.clone();
        let _ = thread::Builder::new().name("explorer-op".into()).spawn(move || {
            let opts = OpOptions { hwnd: Some(HWND(hwnd_raw as *mut _)), silent: false };
            let res = if is_move {
                move_items(&sources, &dest_dir, opts)
            } else {
                copy_items(&sources, &dest_dir, opts)
            };
            let ev = match res {
                Ok(outcome) => BgEvent::OpDone {
                    tab_id,
                    op_dir,
                    op_load_gen,
                    pending: None,
                    undo: outcome.undo,
                    error: None,
                    refresh_all_bins: false,
                    clear_cut: clear_cut_on_ok,
                    aborted: outcome.aborted,
                },
                Err(e) => BgEvent::OpDone {
                    tab_id,
                    op_dir,
                    op_load_gen,
                    pending: None,
                    undo: None,
                    error: Some(e),
                    refresh_all_bins: false,
                    clear_cut: false,
                    aborted: true,
                },
            };
            if let Ok(mut lock) = q.lock() {
                lock.push_back(ev);
            }
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd_raw as *mut _)), WM_APP_BG_EVENT, WPARAM(0), LPARAM(0));
            }
        });
    }

    fn action_delete(&mut self, permanent: bool) {
        let tab = &self.tabs[self.active_tab];
        // Never allow deleting invisible or Home/This PC entries (fixes #17)!
        let is_recycle = tab.location == Location::RecycleBin;
        if !matches!(tab.location, Location::Path(_)) && !is_recycle {
            return;
        }
        let sel = tab.selected_entries();
        if sel.is_empty() {
            return;
        }
        let really_permanent = permanent || is_recycle;
        let first_name = sel[0].name.clone();
        let sources: Vec<String> = sel
            .into_iter()
            .map(|e| {
                if !e.parsing_name.is_empty() {
                    e.parsing_name.clone()
                } else {
                    e.key.clone()
                }
            })
            .collect();

        if really_permanent {
            // Defer MessageBoxW outside RefMut borrow (fixes #20)!
            self.pending_modal = Some(PendingModal::ConfirmPermanentDelete { sources, first_name });
        } else {
            self.spawn_delete(sources, false);
        }
    }

    fn spawn_delete(&mut self, sources: Vec<String>, permanent: bool) {
        let tab_id = self.tabs[self.active_tab].id;
        let op_dir = self.tabs[self.active_tab].location.as_path().map(PathBuf::from);
        let op_load_gen = Some(self.tabs[self.active_tab].load_gen);
        let hwnd_raw = self.hwnd.0 as usize;
        let q = self.bg_queue.clone();
        let _ = thread::Builder::new().name("explorer-del".into()).spawn(move || {
            let opts = OpOptions { hwnd: Some(HWND(hwnd_raw as *mut _)), silent: false };
            let ev = match delete_items(&sources, permanent, opts) {
                Ok(outcome) => BgEvent::OpDone {
                    tab_id,
                    op_dir,
                    op_load_gen,
                    pending: None,
                    undo: outcome.undo,
                    error: None,
                    refresh_all_bins: true,
                    clear_cut: false,
                    aborted: outcome.aborted,
                },
                Err(e) => BgEvent::OpDone {
                    tab_id,
                    op_dir,
                    op_load_gen,
                    pending: None,
                    undo: None,
                    error: Some(e),
                    refresh_all_bins: true,
                    clear_cut: false,
                    aborted: true,
                },
            };
            if let Ok(mut lock) = q.lock() {
                lock.push_back(ev);
            }
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd_raw as *mut _)), WM_APP_BG_EVENT, WPARAM(0), LPARAM(0));
            }
        });
    }

    fn action_new_folder(&mut self) {
        let Some(parent) = self.tabs[self.active_tab].location.as_path().map(PathBuf::from) else {
            return;
        };
        let tab_id = self.tabs[self.active_tab].id;
        let op_load_gen = Some(self.tabs[self.active_tab].load_gen);
        let hwnd_raw = self.hwnd.0 as usize;
        let q = self.bg_queue.clone();
        let _ = thread::Builder::new().name("explorer-mkdir".into()).spawn(move || {
            let opts = OpOptions { hwnd: Some(HWND(hwnd_raw as *mut _)), silent: false };
            let ev = match create_folder(&parent, "New folder", opts) {
                Ok((created, undo)) => {
                    let pending = created.file_name().map(|n| PendingSelect {
                        name: n.to_string_lossy().into_owned(),
                        expected_dir: Some(parent.clone()),
                        expected_identity: query_file_identity(&created),
                        start_rename: true,
                    });
                    BgEvent::OpDone {
                        tab_id,
                        op_dir: Some(parent),
                        op_load_gen,
                        pending,
                        undo,
                        error: None,
                        refresh_all_bins: false,
                        clear_cut: false,
                        aborted: false,
                    }
                }
                Err(e) => BgEvent::OpDone {
                    tab_id,
                    op_dir: Some(parent),
                    op_load_gen,
                    pending: None,
                    undo: None,
                    error: Some(e),
                    refresh_all_bins: false,
                    clear_cut: false,
                    aborted: true,
                },
            };
            if let Ok(mut lock) = q.lock() {
                lock.push_back(ev);
            }
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd_raw as *mut _)), WM_APP_BG_EVENT, WPARAM(0), LPARAM(0));
            }
        });
    }

    fn action_new_file(&mut self, base: &'static str, ext: Option<&'static str>) {
        let Some(parent) = self.tabs[self.active_tab].location.as_path().map(PathBuf::from) else {
            return;
        };
        let tab_id = self.tabs[self.active_tab].id;
        let op_load_gen = Some(self.tabs[self.active_tab].load_gen);
        let hwnd_raw = self.hwnd.0 as usize;
        let q = self.bg_queue.clone();
        let _ = thread::Builder::new().name("explorer-mkfile".into()).spawn(move || {
            let opts = OpOptions { hwnd: Some(HWND(hwnd_raw as *mut _)), silent: false };
            let ev = match create_file(&parent, base, ext, opts) {
                Ok((created, undo)) => {
                    let pending = created.file_name().map(|n| PendingSelect {
                        name: n.to_string_lossy().into_owned(),
                        expected_dir: Some(parent.clone()),
                        expected_identity: query_file_identity(&created),
                        start_rename: true,
                    });
                    BgEvent::OpDone {
                        tab_id,
                        op_dir: Some(parent),
                        op_load_gen,
                        pending,
                        undo,
                        error: None,
                        refresh_all_bins: false,
                        clear_cut: false,
                        aborted: false,
                    }
                }
                Err(e) => BgEvent::OpDone {
                    tab_id,
                    op_dir: Some(parent),
                    op_load_gen,
                    pending: None,
                    undo: None,
                    error: Some(e),
                    refresh_all_bins: false,
                    clear_cut: false,
                    aborted: true,
                },
            };
            if let Ok(mut lock) = q.lock() {
                lock.push_back(ev);
            }
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd_raw as *mut _)), WM_APP_BG_EVENT, WPARAM(0), LPARAM(0));
            }
        });
    }

    fn action_undo(&mut self) {
        let Some(action) = self.undo.pop() else { return };
        let tab_id = self.tabs[self.active_tab].id;
        let hwnd_raw = self.hwnd.0 as usize;
        let q = self.bg_queue.clone();
        let _ = thread::Builder::new().name("explorer-undo".into()).spawn(move || {
            let opts = OpOptions { hwnd: Some(HWND(hwnd_raw as *mut _)), silent: false };
            let ev = match execute_undo(action, opts) {
                Ok(remaining) => BgEvent::OpDone {
                    tab_id,
                    op_dir: None,
                    op_load_gen: None,
                    pending: None,
                    // Preserve any remaining undo record if user aborted/cancelled undo!
                    undo: remaining,
                    error: None,
                    refresh_all_bins: true,
                    clear_cut: false,
                    aborted: false,
                },
                Err(e) => BgEvent::OpDone {
                    tab_id,
                    op_dir: None,
                    op_load_gen: None,
                    pending: None,
                    undo: None,
                    error: Some(e),
                    refresh_all_bins: true,
                    clear_cut: false,
                    aborted: false,
                },
            };
            if let Ok(mut lock) = q.lock() {
                lock.push_back(ev);
            }
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd_raw as *mut _)), WM_APP_BG_EVENT, WPARAM(0), LPARAM(0));
            }
        });
    }

    fn action_restore_bin(&mut self) {
        let names: Vec<String> = self.tabs[self.active_tab]
            .selected_entries()
            .into_iter()
            .map(|e| {
                if !e.parsing_name.is_empty() {
                    e.parsing_name.clone()
                } else {
                    e.key.clone()
                }
            })
            .collect();
        if !names.is_empty() {
            self.spawn_restore_bin(names);
        }
    }

    fn spawn_restore_bin(&mut self, names: Vec<String>) {
        let tab_id = self.tabs[self.active_tab].id;
        let hwnd_raw = self.hwnd.0 as usize;
        let q = self.bg_queue.clone();
        let _ = thread::Builder::new().name("explorer-restore".into()).spawn(move || {
            let res = restore_from_recycle_bin(HWND(hwnd_raw as *mut _), &names);
            let ev = BgEvent::OpDone {
                tab_id,
                op_dir: None,
                op_load_gen: None,
                pending: None,
                undo: None,
                error: res.err(),
                refresh_all_bins: true,
                clear_cut: false,
                aborted: false,
            };
            if let Ok(mut lock) = q.lock() {
                lock.push_back(ev);
            }
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd_raw as *mut _)), WM_APP_BG_EVENT, WPARAM(0), LPARAM(0));
            }
        });
    }

    fn action_empty_bin(&mut self) {
        let tab_id = self.tabs[self.active_tab].id;
        let hwnd_raw = self.hwnd.0 as usize;
        let q = self.bg_queue.clone();
        let _ = thread::Builder::new().name("explorer-emptybin".into()).spawn(move || {
            let res = empty_recycle_bin(HWND(hwnd_raw as *mut _));
            let ev = BgEvent::OpDone {
                tab_id,
                op_dir: None,
                op_load_gen: None,
                pending: None,
                undo: None,
                error: res.err(),
                refresh_all_bins: true,
                clear_cut: false,
                aborted: false,
            };
            if let Ok(mut lock) = q.lock() {
                lock.push_back(ev);
            }
            unsafe {
                let _ = PostMessageW(Some(HWND(hwnd_raw as *mut _)), WM_APP_BG_EVENT, WPARAM(0), LPARAM(0));
            }
        });
    }

    fn action_share(&mut self) {
        let paths: Vec<PathBuf> = self.tabs[self.active_tab]
            .selected_entries()
            .into_iter()
            .filter(|e| !e.path.as_os_str().is_empty())
            .map(|e| e.path.clone())
            .collect();
        if !paths.is_empty() && !share_items(self.hwnd, &paths) {
            let refs: Vec<&std::path::Path> = paths.iter().map(PathBuf::as_path).collect();
            set_clipboard_text(self.hwnd, &format_copy_as_path(&refs));
            self.tabs[self.active_tab].status_hint = Some("Share unavailable; copied path to clipboard".into());
            self.invalidate();
        }
    }

    fn action_copy_as_path(&mut self) {
        let paths: Vec<PathBuf> = self.tabs[self.active_tab]
            .selected_entries()
            .into_iter()
            .map(|e| {
                if !e.path.as_os_str().is_empty() {
                    e.path.clone()
                } else {
                    PathBuf::from(&e.parsing_name)
                }
            })
            .collect();
        if !paths.is_empty() {
            let refs: Vec<&std::path::Path> = paths.iter().map(PathBuf::as_path).collect();
            set_clipboard_text(self.hwnd, &format_copy_as_path(&refs));
            self.tabs[self.active_tab].status_hint = Some("Copied path".into());
            self.invalidate();
        }
    }

    fn action_properties(&mut self) {
        let tab = &self.tabs[self.active_tab];
        let sel = tab.selected_entries();
        if let Some(first) = sel.first() {
            let target = if !first.parsing_name.is_empty() {
                first.parsing_name.clone()
            } else {
                first.path.to_string_lossy().into_owned()
            };
            self.pending_modal = Some(PendingModal::Properties { target });
        } else if let Location::Path(p) = &tab.location {
            self.pending_modal = Some(PendingModal::Properties {
                target: p.to_string_lossy().into_owned(),
            });
        }
    }

    fn autofit_column(&mut self, col_idx: usize) {
        let Some(r) = self.renderer.as_ref() else { return };
        let tab = &mut self.tabs[self.active_tab];
        let mut max_w = tab.columns[col_idx].min_width;
        for e in tab.entries.iter().take(200) {
            let text = match col_idx {
                0 => e.display_name(self.config.show_extensions).to_string(),
                1 => crate::model::format_filetime(e.modified),
                2 => e.file_type.to_string(),
                3 => if e.is_dir { String::new() } else { crate::model::format_size(e.size) },
                _ => String::new(),
            };
            let extra = if col_idx == 0 { 44.0 } else { 22.0 };
            let w = r.measure_text_width(&text, 12.5, TextWeight::Normal) + extra;
            if w > max_w {
                max_w = w;
            }
        }
        tab.columns[col_idx].width = max_w.min(540.0);
        self.invalidate();
    }

    fn drop_dir_at(&self, x: f32, y: f32) -> Option<PathBuf> {
        match self.hit_test(x, y) {
            HoverTarget::NavItem(i) => self.nav_items.get(i).and_then(|n| n.location.as_path().map(PathBuf::from)),
            HoverTarget::FileItem(idx) => {
                let e = self.tabs[self.active_tab].entries.get(idx)?;
                if e.is_dir && !e.path.as_os_str().is_empty() {
                    Some(e.path.clone())
                } else {
                    self.tabs[self.active_tab].location.as_path().map(PathBuf::from)
                }
            }
            HoverTarget::HomePin(i) => self.pins.get(i).and_then(Pin::folder),
            HoverTarget::DriveTile(i) => self.tabs[self.active_tab].drives.get(i).map(|d| d.root.clone()),
            _ if pt_in_rect(x, y, self.layout.content_viewport) => {
                self.tabs[self.active_tab].location.as_path().map(PathBuf::from)
            }
            _ => None,
        }
    }

    fn update_drop_hover(&mut self, pos: Option<(i32, i32)>) {
        self.drop_highlight_nav = None;
        self.drop_highlight_item = None;
        self.drop_highlight_content = false;
        if let Some((px, py)) = pos {
            let (x, y) = self.px_to_dip(px, py);
            match self.hit_test(x, y) {
                HoverTarget::NavItem(i) if self.nav_items.get(i).and_then(|n| n.location.as_path()).is_some() => {
                    self.drop_highlight_nav = Some(i);
                }
                HoverTarget::FileItem(idx)
                    if self.tabs[self.active_tab]
                        .entries
                        .get(idx)
                        .map(|e| e.is_dir && !e.path.as_os_str().is_empty())
                        .unwrap_or(false) =>
                {
                    self.drop_highlight_item = Some(idx);
                }
                _ if pt_in_rect(x, y, self.layout.content_viewport)
                    && self.tabs[self.active_tab].location.as_path().is_some() =>
                {
                    self.drop_highlight_content = true;
                }
                _ => {}
            }
        }
        self.invalidate();
    }
}

fn entry_container_location(entry: &FileEntry) -> Option<Location> {
    if entry.is_dir && !entry.is_virtual && !entry.path.as_os_str().is_empty() {
        Some(Location::Path(entry.path.clone()))
    } else if entry.is_container {
        Some(Location::Shell {
            display_name: entry.name.clone(),
            parsing_name: if !entry.parsing_name.is_empty() {
                entry.parsing_name.clone()
            } else {
                entry.path.to_string_lossy().into_owned()
            },
        })
    } else {
        None
    }
}

fn read_hwnd_text(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; (len + 1) as usize];
        let got = GetWindowTextW(hwnd, &mut buf);
        String::from_utf16_lossy(&buf[..got as usize])
    }
}

fn create_ui_font(dpi: f32) -> HFONT {
    let height = -((13.0 * dpi / 96.0).round() as i32);
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            FONT_CHARSET(1),
            FONT_OUTPUT_PRECISION(0),
            FONT_CLIP_PRECISION(0),
            FONT_QUALITY(5),
            0,
            w!("Segoe UI Variable Text"),
        )
    }
}

fn is_ctrl() -> bool {
    unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 }
}
fn is_shift() -> bool {
    unsafe { (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 }
}
fn is_alt() -> bool {
    unsafe { (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(path: &str, name: &str) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            path: PathBuf::from(path),
            parsing_name: path.to_string(),
            key: path.to_string(),
            is_dir: false,
            is_container: false,
            is_hidden: false,
            is_system: false,
            is_readonly: false,
            is_reparse_point: false,
            size: 1,
            modified: 0,
            created: 0,
            file_type: "Text Document".into(),
            extension: "txt".into(),
            original_location: String::new(),
            date_deleted: 0,
            is_virtual: false,
        }
    }

    /// Regression test for #15: rename session bound to tab_id + load_gen + entry identity
    /// rejects commits after a tab switch, IPC handoff, or folder reload.
    #[test]
    fn regression_15_rename_session_rejects_cross_tab_and_stale_commits() {
        let session = RenameSession {
            tab_id: 1,
            load_gen: 7,
            entry_key: r"C:\FolderA\b.txt".into(),
            source_path: PathBuf::from(r"C:\FolderA\b.txt"),
            original_name: "b.txt".into(),
            file_identity: None,
        };
        let folder_a = vec![mk(r"C:\FolderA\a.txt", "a.txt"), mk(r"C:\FolderA\b.txt", "b.txt")];
        let folder_b = vec![mk(r"C:\FolderB\other.txt", "other.txt"), mk(r"C:\FolderB\b.txt", "b.txt")];

        // Valid when exact tab, generation, and identity match
        assert!(validate_rename_commit(&session, 1, 7, &folder_a));
        // Rejected when IPC opens tab 2 with another folder
        assert!(!validate_rename_commit(&session, 2, 1, &folder_b));
        // Rejected even if same tab id but folder reloaded (new load_gen)
        assert!(!validate_rename_commit(&session, 1, 8, &folder_a));
        // Rejected if entry identity is no longer present in the list
        assert!(!validate_rename_commit(&session, 1, 7, &folder_b));
    }

    /// Regression test for E1: verify_rename_identity rejects commit if the file on disk
    /// was replaced with a different file (different OS file identity) or if identity is unknown.
    #[test]
    fn regression_e1_verify_rename_identity_rejects_replacement_and_unknown() {
        let dir = std::env::temp_dir().join(format!("kimpor_e1_win_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        std::fs::write(&a, b"original").unwrap();
        std::fs::write(&b, b"replacement").unwrap();

        let id_a = query_file_identity(&a).expect("query a");
        let session = RenameSession {
            tab_id: 1,
            load_gen: 1,
            entry_key: a.to_string_lossy().into_owned(),
            source_path: a.clone(),
            original_name: "a.txt".into(),
            file_identity: Some(id_a),
        };
        assert!(verify_rename_identity(&session));

        // Replace a.txt with b.txt (different file identity)
        std::fs::remove_file(&a).unwrap();
        std::fs::rename(&b, &a).unwrap();
        assert!(!verify_rename_identity(&session), "must reject when file was replaced");

        // Unknown identity at session start must also be refused
        let unknown = RenameSession {
            file_identity: None,
            ..session
        };
        assert!(!verify_rename_identity(&unknown), "must refuse when identity is unknown");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Regression test for E5: real hidden Win32 window verifies that resizing via SetWindowPos
    /// (which dispatches WM_WINDOWPOSCHANGED -> DefWindowProcW -> synchronous WM_SIZE) updates
    /// layout without dropping WM_SIZE, and WM_CLOSE -> DestroyWindow -> synchronous WM_DESTROY
    /// runs cleanup and clears GWLP_USERDATA.
    #[test]
    fn regression_e5_hidden_window_resize_and_destroy_without_reentrancy_drop() {
        let dir = std::env::temp_dir().join(format!("kimpor-reg-e5-win-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        unsafe {
            let _ = windows::Win32::System::Ole::OleInitialize(None);
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let test_class = w!("KimporExplorerHiddenTestWindow");
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
                lpfnWndProc: Some(main_wnd_proc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
                lpszClassName: test_class,
                ..Default::default()
            };
            let _ = RegisterClassExW(&wc);

            let init_ptr = Box::into_raw(Box::new(LaunchRequest {
                new_window: true,
                location: Location::Path(dir.clone()),
                select_item: None,
            }));

            let hwnd = CreateWindowExW(
                WS_EX_APPWINDOW,
                test_class,
                w!("Kimpor Hidden E5 Test"),
                WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
                -32000,
                -32000,
                1100,
                720,
                None,
                None,
                Some(hinst.into()),
                Some(init_ptr.cast()),
            )
            .expect("create hidden test window");

            let rc = borrow_window_rc(hwnd).expect("window state stored in GWLP_USERDATA");
            rc.borrow_mut().persist_config = false;

            let initial_w = rc.borrow().layout.width;
            let initial_h = rc.borrow().layout.status_bar.bottom;
            assert!(initial_w > 500.0 && initial_h > 300.0);

            // Resize via SetWindowPos -> sends WM_WINDOWPOSCHANGED -> PassToDef -> DefWindowProcW -> WM_SIZE!
            SetWindowPos(
                hwnd,
                None,
                0,
                0,
                840,
                560,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            )
            .expect("SetWindowPos resize");

            let resized_w = rc.borrow().layout.width;
            let resized_h = rc.borrow().layout.status_bar.bottom;
            assert!(
                (resized_w - initial_w).abs() > 100.0 && (resized_h - initial_h).abs() > 80.0,
                "WM_SIZE must NOT be dropped during DefWindowProcW(WM_WINDOWPOSCHANGED): initial=({initial_w},{initial_h}) resized=({resized_w},{resized_h})"
            );

            // Close via WM_CLOSE -> CloseAndDestroy -> releases RefMut -> DestroyWindow -> WM_DESTROY!
            SendMessageW(hwnd, WM_CLOSE, Some(WPARAM(0)), Some(LPARAM(0)));

            assert!(
                rc.borrow().destroyed,
                "WM_DESTROY must run cleanup instead of failing try_borrow_mut()"
            );
            assert!(rc.borrow().renderer.is_none());
            assert!(rc.borrow().media.is_none());
            assert_eq!(GetWindowLongPtrW(hwnd, GWLP_USERDATA), 0);
            assert!(
                !windows::Win32::UI::WindowsAndMessaging::IsWindow(Some(hwnd)).as_bool(),
                "window must be destroyed"
            );

            // Drain WM_QUIT posted by WM_DESTROY so the test thread queue stays clean.
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, WM_QUIT, WM_QUIT, PM_REMOVE).as_bool() {}

            windows::Win32::System::Ole::OleUninitialize();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn regression_medium_menu_snapshot_ignores_post_modal_selection_change() {
        let a = mk(r"C:\Folder\a.txt", "a.txt");
        let b = mk(r"C:\Folder\b.txt", "b.txt");
        let snap = ItemMenuSnapshot {
            tab_id: 1,
            load_gen: 4,
            location: Location::Path(PathBuf::from(r"C:\Folder")),
            entries: vec![a.clone()],
        };
        let current = vec![a.clone(), b.clone()];
        // Exact match resolves a.txt (index 0)
        assert_eq!(resolve_snapshot_rename_index(&snap, 1, 4, &current), Some(0));
        // If directory reloaded while modal menu was open, rename must NOT fire on stale index
        assert_eq!(resolve_snapshot_rename_index(&snap, 1, 5, &current), None);
        // If active tab changed (e.g. IPC handoff) while modal menu was open, rename must NOT fire
        assert_eq!(resolve_snapshot_rename_index(&snap, 2, 4, &current), None);
        // If snapped item disappeared, rename must NOT fall back to another file
        assert_eq!(resolve_snapshot_rename_index(&snap, 1, 4, &[b]), None);
    }

    #[test]
    fn regression_medium_search_syncs_icon_worker_generation() {
        let dir = std::env::temp_dir().join(format!("kimpor-reg-med-icon-gen-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("alpha.txt"), "hello").unwrap();

        unsafe {
            let _ = windows::Win32::System::Ole::OleInitialize(None);
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let test_class = w!("KimporExplorerHiddenTestWindow");
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
                lpfnWndProc: Some(main_wnd_proc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
                lpszClassName: test_class,
                ..Default::default()
            };
            let _ = RegisterClassExW(&wc);

            let init_ptr = Box::into_raw(Box::new(LaunchRequest {
                new_window: true,
                location: Location::Path(dir.clone()),
                select_item: None,
            }));

            let hwnd = CreateWindowExW(
                WS_EX_APPWINDOW,
                test_class,
                w!("Kimpor Search Icon Gen Test"),
                WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
                -32000,
                -32000,
                900,
                600,
                None,
                None,
                Some(hinst.into()),
                Some(init_ptr.cast()),
            )
            .expect("create hidden test window");

            let rc = borrow_window_rc(hwnd).expect("window state");
            {
                let mut win = rc.borrow_mut();
                win.persist_config = false;
                let before_gen = win.tabs[win.active_tab].load_gen;
                win.start_search("alpha".into());
                let search_gen = win.tabs[win.active_tab].load_gen;
                assert!(search_gen > before_gen, "search must bump load_gen");
                let worker_gen = win.media.as_ref().expect("media worker").current_generation();
                assert_eq!(
                    worker_gen, search_gen,
                    "icon worker generation must sync with search load_gen so search icons are not dropped"
                );
                assert!(win.requested_icons.is_empty(), "requested_icons must reset on search");
            }

            SendMessageW(hwnd, WM_CLOSE, Some(WPARAM(0)), Some(LPARAM(0)));
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, WM_QUIT, WM_QUIT, PM_REMOVE).as_bool() {}
            windows::Win32::System::Ole::OleUninitialize();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Regression test for MEDIUM: narrow-window command bar moves hidden buttons into the More (...)
    /// overflow menu AND clicking overflow items opens working submenus / executes real commands.
    #[test]
    fn regression_medium_command_bar_overflow_menu_opens_and_dispatches() {
        let dir = std::env::temp_dir().join(format!("kimpor-reg-med-overflow-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        unsafe {
            let _ = windows::Win32::System::Ole::OleInitialize(None);
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let test_class = w!("KimporExplorerHiddenTestWindow");
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
                lpfnWndProc: Some(main_wnd_proc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
                lpszClassName: test_class,
                ..Default::default()
            };
            let _ = RegisterClassExW(&wc);

            let init_ptr = Box::into_raw(Box::new(LaunchRequest {
                new_window: true,
                location: Location::Path(dir.clone()),
                select_item: None,
            }));

            let hwnd = CreateWindowExW(
                WS_EX_APPWINDOW,
                test_class,
                w!("Kimpor Overflow Menu Test"),
                WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
                -32000,
                -32000,
                640,
                500,
                None,
                None,
                Some(hinst.into()),
                Some(init_ptr.cast()),
            )
            .expect("create narrow hidden test window");

            let rc = borrow_window_rc(hwnd).expect("window state");
            {
                let mut win = rc.borrow_mut();
                win.persist_config = false;
                // Compute a narrow layout (560px) where Sort and View overflow into More (...)
                let st = CmdState {
                    can_write: true,
                    has_selection: false,
                    single_selection: false,
                    has_clipboard: false,
                    is_recycle_bin: false,
                    has_items: true,
                    right_pane: RightPane::None,
                };
                win.layout = WindowLayout::compute(560.0, 500.0, 1, 180.0, RightPane::None, 240.0, true, st);
                assert!(
                    win.layout.overflow_buttons.iter().any(|b| b.id == CmdId::Sort)
                        && win.layout.overflow_buttons.iter().any(|b| b.id == CmdId::View),
                    "Sort and View must be in overflow_buttons on narrow width"
                );
                let more_btn = win
                    .layout
                    .cmd_buttons
                    .iter()
                    .find(|b| b.id == CmdId::More)
                    .cloned()
                    .expect("More (...) button must exist");
                win.handle_command_button(&more_btn);

                // Verify More (...) queued a Win11Menu containing ACT_OVERFLOW_SORT & ACT_OVERFLOW_VIEW
                let modal = win.pending_modal.take().expect("More menu queued");
                let snap = match modal {
                    PendingModal::Win11Menu { spec, kind: MenuKind::ItemContext(snap), .. } => {
                        let ids: Vec<u32> = spec
                            .entries
                            .iter()
                            .filter_map(|e| match e {
                                MenuEntry::Item { id, .. } => Some(*id),
                                _ => None,
                            })
                            .collect();
                        assert!(ids.contains(&ACT_OVERFLOW_SORT), "More menu must contain Sort...");
                        assert!(ids.contains(&ACT_OVERFLOW_VIEW), "More menu must contain View...");
                        snap
                    }
                    _ => panic!("expected Win11Menu with ItemContext from More button"),
                };

                // Clicking Sort... in overflow must queue the Sort submenu at (410, 190)!
                win.dispatch_item_menu_action(snap.clone(), ACT_OVERFLOW_SORT, 410, 190);
                match win.pending_modal.take().expect("Sort submenu queued") {
                    PendingModal::Win11Menu { spec, sx, sy, .. } => {
                        assert_eq!((sx, sy), (410, 190));
                        assert!(spec.entries.iter().any(|e| matches!(e, MenuEntry::Item { id, .. } if *id == ACT_SORT_BASE)));
                    }
                    _ => panic!("expected Sort Win11Menu"),
                }

                // Clicking View... in overflow must queue the View submenu at (410, 190),
                // and selecting a view mode must actually update the active tab!
                win.dispatch_item_menu_action(snap, ACT_OVERFLOW_VIEW, 410, 190);
                match win.pending_modal.take().expect("View submenu queued") {
                    PendingModal::Win11Menu { spec, sx, sy, .. } => {
                        assert_eq!((sx, sy), (410, 190));
                        assert!(spec.entries.iter().any(|e| matches!(e, MenuEntry::Item { id, .. } if *id == ACT_VIEW_BASE + 1)));
                    }
                    _ => panic!("expected View Win11Menu"),
                }
                let target_mode = ViewMode::ALL[1];
                win.dispatch_menu_action(ACT_VIEW_BASE + 1, 410, 190);
                assert_eq!(win.tabs[win.active_tab].view_mode, target_mode);
            }

            SendMessageW(hwnd, WM_CLOSE, Some(WPARAM(0)), Some(LPARAM(0)));
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, WM_QUIT, WM_QUIT, PM_REMOVE).as_bool() {}
            windows::Win32::System::Ole::OleUninitialize();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Regression test for MEDIUM: context menu actions execute on the entries snapshotted
    /// BEFORE the modal menu opened, even if selection changes while the menu is open.
    #[test]
    fn regression_medium_menu_action_uses_pre_modal_snapshot_after_selection_changes() {
        let dir = std::env::temp_dir().join(format!("kimpor-reg-med-menusnap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let a_path = dir.join("a.txt");
        let b_path = dir.join("b.txt");
        std::fs::write(&a_path, "a").unwrap();
        std::fs::write(&b_path, "b").unwrap();

        unsafe {
            let _ = windows::Win32::System::Ole::OleInitialize(None);
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let test_class = w!("KimporExplorerHiddenTestWindow");
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
                lpfnWndProc: Some(main_wnd_proc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
                lpszClassName: test_class,
                ..Default::default()
            };
            let _ = RegisterClassExW(&wc);

            let init_ptr = Box::into_raw(Box::new(LaunchRequest {
                new_window: true,
                location: Location::Path(dir.clone()),
                select_item: None,
            }));

            let hwnd = CreateWindowExW(
                WS_EX_APPWINDOW,
                test_class,
                w!("Kimpor Menu Snapshot Test"),
                WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
                -32000,
                -32000,
                900,
                600,
                None,
                None,
                Some(hinst.into()),
                Some(init_ptr.cast()),
            )
            .expect("create hidden test window");

            let rc = borrow_window_rc(hwnd).expect("window state");
            {
                let mut win = rc.borrow_mut();
                win.persist_config = false;
                let a = mk(&a_path.to_string_lossy(), "a.txt");
                let b = mk(&b_path.to_string_lossy(), "b.txt");
                let active = win.active_tab;
                win.tabs[active].apply_loaded_entries(vec![a, b]);
                // Select a.txt (index 0) and open item context menu
                win.tabs[active].selection.click(0, false, false, 2);
                win.queue_item_context_menu(120, 120);

                // Mutate selection to b.txt (index 1) while the modal menu is open!
                win.tabs[active].selection.click(1, false, false, 2);

                let snap = match win.pending_modal.take().expect("item menu queued") {
                    PendingModal::Win11Menu { kind: MenuKind::ItemContext(snap), .. } => snap,
                    _ => panic!("expected ItemContext Win11Menu"),
                };
                // Choose Properties -> must target a.txt (pre-modal snapshot), NOT b.txt!
                win.dispatch_item_menu_action(snap.clone(), ACT_PROPERTIES, 120, 120);
                match win.pending_modal.take().expect("Properties queued") {
                    PendingModal::Properties { target } => {
                        assert_eq!(target, a_path.to_string_lossy());
                    }
                    _ => panic!("expected Properties modal"),
                }
                // Choose Show more options -> must target a.txt, NOT b.txt!
                win.dispatch_item_menu_action(snap, ACT_SHOW_MORE, 120, 120);
                match win.pending_modal.take().expect("SystemItemMenu queued") {
                    PendingModal::SystemItemMenu { targets, .. } => {
                        assert_eq!(targets, vec![a_path.to_string_lossy().into_owned()]);
                    }
                    _ => panic!("expected SystemItemMenu modal"),
                }
            }

            SendMessageW(hwnd, WM_CLOSE, Some(WPARAM(0)), Some(LPARAM(0)));
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, WM_QUIT, WM_QUIT, PM_REMOVE).as_bool() {}
            windows::Win32::System::Ole::OleUninitialize();
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Regression test for #26: Alt+F4 must NOT open address editor; must pass through to close window.
    #[test]
    fn regression_26_alt_f4_passes_through_while_f4_focuses_address() {
        assert_eq!(resolve_shortcut(VK_F4.0, false, false, true), None);
        assert_eq!(resolve_shortcut(VK_F4.0, false, false, false), Some(Shortcut::FocusAddress));
        assert_eq!(resolve_shortcut(b'D' as u16, false, false, true), Some(Shortcut::FocusAddress));
        assert_eq!(resolve_shortcut(b'L' as u16, true, false, false), Some(Shortcut::FocusAddress));
    }

    fn perf_median(mut v: Vec<f64>) -> f64 {
        v.sort_by(|a, b| a.partial_cmp(b).unwrap());
        v[v.len() / 2]
    }

    unsafe fn perf_pump() {
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            if msg.message == WM_QUIT {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    unsafe fn perf_close(hwnd: HWND) {
        let _ = SendMessageW(hwnd, WM_CLOSE, Some(WPARAM(0)), Some(LPARAM(0)));
        let mut msg = MSG::default();
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {}
    }

    unsafe fn perf_create_hidden_window(
        class: PCWSTR,
        hinst: windows::Win32::Foundation::HMODULE,
        title: PCWSTR,
        location: Location,
    ) -> HWND {
        let init_ptr = Box::into_raw(Box::new(LaunchRequest {
            new_window: true,
            location,
            select_item: None,
        }));
        CreateWindowExW(
            WS_EX_APPWINDOW,
            class,
            title,
            WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
            -32000,
            -32000,
            1100,
            720,
            None,
            None,
            Some(hinst.into()),
            Some(init_ptr.cast()),
        )
        .expect("create hidden perf window")
    }

    #[test]
    #[ignore = "performance benchmark; run explicitly with --ignored --nocapture"]
    fn perf_bench() {
        const FIXTURE_FILES: u32 = 10_000;
        const FIXTURE_DIRS: u32 = 500;
        let dir = std::env::temp_dir().join(format!("kimpor-perf-bench-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for i in 0..FIXTURE_DIRS {
            std::fs::create_dir_all(dir.join(format!("folder_{i:03}"))).unwrap();
        }
        for i in 0..FIXTURE_FILES {
            let letter = (b'a' + (i % 26) as u8) as char;
            std::fs::File::create(dir.join(format!("{letter}_{i:05}.txt"))).unwrap();
        }

        // (a) Enumerate + sort + group the 10k-file / 500-folder folder until ready to paint.
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let mut a_times = Vec::new();
        let mut grouped_tab = Tab::new(1, Location::Path(dir.clone()), ViewMode::Details);
        grouped_tab.group_by = GroupBy::Name;
        for _ in 0..3 {
            let t0 = Instant::now();
            let entries = enumerate_directory(&dir, false, &cancel).unwrap();
            grouped_tab.apply_loaded_entries(entries);
            a_times.push(t0.elapsed().as_secs_f64() * 1000.0);
        }
        assert_eq!(grouped_tab.entries.len() as u32, FIXTURE_FILES + FIXTURE_DIRS);
        let a_ms = perf_median(a_times);
        println!("perf_bench a_enumerate_sort_group: {a_ms:.3} ms (median of 3, 10500 items, GroupBy::Name)");

        unsafe {
            let _ = windows::Win32::System::Ole::OleInitialize(None);
            let hinst = GetModuleHandleW(None).unwrap_or_default();
            let bench_class = w!("KimporExplorerPerfBenchWindow");
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
                lpfnWndProc: Some(main_wnd_proc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
                lpszClassName: bench_class,
                ..Default::default()
            };
            let _ = RegisterClassExW(&wc);

            // Window loaded with the benchmark folder for (b) and (c).
            let hwnd = perf_create_hidden_window(
                bench_class,
                hinst,
                w!("Kimpor Perf Bench"),
                Location::Path(dir.clone()),
            );
            let rc = borrow_window_rc(hwnd).expect("window state");
            {
                let mut win = rc.borrow_mut();
                win.persist_config = false;
                let active = win.active_tab;
                let tab = &mut win.tabs[active];
                tab.group_by = GroupBy::Name;
                tab.view_mode = ViewMode::Details;
            }
            let wait_start = Instant::now();
            loop {
                perf_pump();
                let loaded = {
                    let win = rc.borrow();
                    let tab = &win.tabs[win.active_tab];
                    !tab.loading && tab.entries.len() as u32 == FIXTURE_FILES + FIXTURE_DIRS
                };
                if loaded {
                    break;
                }
                assert!(wait_start.elapsed().as_secs() < 60, "background folder load timed out");
                thread::sleep(std::time::Duration::from_millis(5));
            }

            // (b) Type-ahead scan + re-sort/regroup + filter scan on the loaded listing.
            let b_iters = 20u32;
            let t0 = Instant::now();
            for i in 0..b_iters {
                {
                    let win = &mut *rc.borrow_mut();
                    let tab = &mut win.tabs[win.active_tab];
                    tab.sort_order = if i % 2 == 0 { SortOrder::Descending } else { SortOrder::Ascending };
                    tab.resort_and_regroup();
                    win.type_ahead.clear();
                    win.type_ahead.push_str("zzz");
                    win.type_ahead_at = Instant::now();
                    win.on_char('q'); // no match: scans the whole listing
                }
                let needle = "item_9";
                let hits = rc
                    .borrow()
                    .tabs[0]
                    .entries
                    .iter()
                    .filter(|e| e.name.to_lowercase().contains(needle))
                    .count();
                std::hint::black_box(hits);
            }
            let b_ms = t0.elapsed().as_secs_f64() * 1000.0 / b_iters as f64;
            println!(
                "perf_bench b_typeahead_resort_filter: {b_ms:.3} ms per interaction (avg of {b_iters}: toggle re-sort/regroup + type-ahead scan + filter scan)"
            );

            // (c) Layout + paint CPU per frame while scrolling the hidden window (no vsync wait).
            {
                let mut win = rc.borrow_mut();
                if let Some(r) = win.renderer.as_mut() {
                    r.skip_present_sync = true;
                }
                for _ in 0..3 {
                    win.paint();
                }
            }
            let viewport_h = rc.borrow().layout.content_viewport.bottom - rc.borrow().layout.content_viewport.top;
            let content_h = rc.borrow().current_content_height();
            let max_scroll = (content_h - viewport_h).max(1.0);
            let frames = 30u32;
            let t0 = Instant::now();
            for f in 0..frames {
                let y = (f as f32 * 240.0) % max_scroll;
                let mut win = rc.borrow_mut();
                let active = win.active_tab;
                win.tabs[active].scroll_y = y;
                win.paint();
            }
            let c_ms = t0.elapsed().as_secs_f64() * 1000.0 / frames as f64;
            println!(
                "perf_bench c_scroll_layout_paint_cpu: {c_ms:.3} ms per frame (avg of {frames}, 1100x720 hidden window, 10500 items grouped)"
            );

            perf_close(hwnd);

            // (d) Window creation to first frame (hidden, real Present timing, Home location).
            let mut d_times = Vec::new();
            for pass in 0..4 {
                let t0 = Instant::now();
                let h = perf_create_hidden_window(
                    bench_class,
                    hinst,
                    w!("Kimpor Perf Bench D"),
                    Location::Home,
                );
                let wrc = borrow_window_rc(h).expect("window state");
                {
                    let mut win = wrc.borrow_mut();
                    win.persist_config = false;
                    win.paint();
                }
                let dt = t0.elapsed().as_secs_f64() * 1000.0;
                perf_close(h);
                if pass > 0 {
                    d_times.push(dt);
                }
            }
            let d_ms = perf_median(d_times);
            println!("perf_bench d_window_create_to_first_frame: {d_ms:.3} ms (median of 3 after 1 warm-up, 1100x720 hidden Home window)");

            windows::Win32::System::Ole::OleUninitialize();
        }

        // (e) Sidebar build + startup folder data (KnownFolders, stand-in pins, drives, nav items, recent).
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let e_iters = 5u32;
        let t0 = Instant::now();
        for _ in 0..e_iters {
            let known = KnownFolders::resolve();
            let pins = pins::stand_in(&known);
            let drives = enumerate_drives();
            let drive_tuples: Vec<(String, PathBuf, char)> = drives
                .iter()
                .map(|d| (d.display_name.clone(), d.root.clone(), 'd'))
                .collect();
            let nav = pins::nav_items(&pins, false, &drive_tuples, true);
            let recent = enumerate_recent(30, &cancel);
            std::hint::black_box((&nav, &recent));
        }
        let e_ms = t0.elapsed().as_secs_f64() * 1000.0 / e_iters as f64;
        println!("perf_bench e_sidebar_startup_data: {e_ms:.3} ms (avg of {e_iters}: KnownFolders::resolve + stand_in pins + enumerate_drives + nav_items + enumerate_recent(30))");
        unsafe {
            CoUninitialize();
        }

        let _ = std::fs::remove_dir_all(&dir);
    }
}
