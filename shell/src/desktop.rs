//! Direct2D + DirectWrite desktop window: wallpaper, User + Public Desktop icons,
//! identity-based selection, grid drag-reposition, OLE Drag & Drop in/out, Cut/Copy/Paste
//! (`CF_HDROP` + `Preferred DropEffect`), inline `F2` rename, explicit Recycle/Permanent delete
//! with checked `IFileOperation` results, and Windows 11 + system `IContextMenu` ("Show more options").
//!
//! Review-round-1 fixes:
//! - Propagates Direct2D render-target creation error & posts `WM_DESKTOP_PAINTED_OK` after first
//!   successful `EndDraw` (#3).
//! - Selection tracks canonical path identity (`HashSet<String>`), never unstable `usize` indices (#10).
//! - Explicit Recycle (`FOFX_RECYCLEONDELETE | FOF_ALLOWUNDO`) vs Permanent delete flags, checking
//!   `PerformOperations()` + `GetAnyOperationsAborted()` and reporting failures (#10).
//! - `--preview` writes zero files (`desktop-colour.txt`, `desktop-layout.ini`) and disables all
//!   mutating file/system actions (#12).
//! - Snapshots targets and drops `&mut DesktopWindow` before modal `TrackPopupMenu`/`IContextMenu`/`MessageBoxW` (#32).
//! - Full OLE DnD in/out, Cut/Copy/Paste, F2 inline rename, and system `IContextMenu` ("Show more options") (#35).

use crate::d2d::{
    bitmap_from_bgra, create_hwnd_target_from, draw_text, fill_rect, fill_rounded, rect_f,
    stroke_rounded, D2d,
};
use crate::theme::{rgba, Theme};
use crate::util::{
    extract_shell_icon, launch_async, open_folder, shell_execute_sync, take_pwstr, RgbaIcon,
};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::ffi::{c_void, OsStr};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use windows::core::{implement, w, BOOL, Interface, Ref, Result as WinResult, HSTRING, PCSTR, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_RECT_F};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap, ID2D1Factory1, ID2D1HwndRenderTarget, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
};
use windows::Win32::Graphics::DirectWrite::IDWriteTextFormat;
use windows::Win32::Graphics::Gdi::{InvalidateRect, ValidateRect};
use windows::Win32::Storage::FileSystem::{
    FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
    FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM, FILE_NOTIFY_CHANGE_DIR_NAME,
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IDataObject, CLSCTX_ALL,
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, COINIT_MULTITHREADED, DVASPECT_CONTENT,
    FORMATETC, TYMED_HGLOBAL,
};
use windows::Win32::System::DataExchange::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Memory::*;
use windows::Win32::System::Ole::{
    DoDragDrop, IDropSource, IDropSource_Impl, IDropTarget, IDropTarget_Impl, RegisterDragDrop,
    ReleaseStgMedium, RevokeDragDrop, CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK,
    DROPEFFECT_MOVE, DROPEFFECT_NONE,
};
use windows::Win32::System::Registry::*;
use windows::Win32::System::SystemServices::{
    MK_CONTROL, MK_LBUTTON, MK_RBUTTON, MK_SHIFT, MODIFIERKEYS_FLAGS,
};
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::Win32::UI::Controls::EM_SETSEL;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_A, VK_C, VK_CONTROL, VK_DELETE, VK_DOWN,
    VK_ESCAPE, VK_F2, VK_F5, VK_LEFT, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_UP, VK_V, VK_X,
};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    DefSubclassProc, DragQueryFileW, FileOperation, IContextMenu, IContextMenu2, IContextMenu3,
    IFileOperation, IShellItem, RemoveWindowSubclass, SHCreateDataObject,
    SHCreateItemFromParsingName, SHCreateShellItemArrayFromIDLists, SHGetKnownFolderPath,
    SHParseDisplayName, SetWindowSubclass, BHID_DataObject, BHID_SFUIObject, CMF_EXPLORE,
    CMF_NORMAL, CMIC_MASK_PTINVOKE, CMINVOKECOMMANDINFOEX, DROPFILES, FOFX_RECYCLEONDELETE,
    FOF_ALLOWUNDO, FOF_WANTNUKEWARNING, FOLDERID_Desktop, FOLDERID_PublicDesktop, HDROP,
    KF_FLAG_DEFAULT, SEE_MASK_UNICODE,
};
use windows::Win32::UI::WindowsAndMessaging::*;

pub const WM_DESKTOP_DATA: u32 = WM_APP + 30;
pub const WM_DESKTOP_DIR_CHANGED: u32 = WM_APP + 31;
pub const WM_DESKTOP_PAINTED_OK: u32 = WM_APP + 32;
const WM_DESKTOP_OP_ERROR: u32 = WM_APP + 33;
const WM_DESKTOP_COMMIT_RENAME: u32 = WM_APP + 34;
const WM_DESKTOP_CANCEL_RENAME: u32 = WM_APP + 35;
pub const WM_DESKTOP_RENDER_FAILED: u32 = WM_APP + 36;

// Active system IContextMenu2/IContextMenu3 while "Show more options" is open.
thread_local! {
    static ACTIVE_SYS_CM2: RefCell<Option<IContextMenu2>> = const { RefCell::new(None) };
    static ACTIVE_SYS_CM3: RefCell<Option<IContextMenu3>> = const { RefCell::new(None) };
    static LAST_OP_ERROR: RefCell<Option<String>> = const { RefCell::new(None) };
}

/// Canonical path identity key so selection NEVER drifts to a different file across refreshes (#10).
pub fn path_identity(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

/// Filters a selection set against the current item identities, keeping only still-existing items.
pub fn retain_existing_selection(selected: &mut HashSet<String>, current_ids: &[String]) {
    let alive: HashSet<&str> = current_ids.iter().map(|s| s.as_str()).collect();
    selected.retain(|k| alive.contains(k.as_str()));
}

/// Collapses a multi-selection to the clicked item on plain left mouse-up when no drag occurred.
pub fn apply_desktop_click_collapse(
    selected: &mut HashSet<String>,
    pending_collapse_id: Option<String>,
    drag_moved: bool,
) {
    if !drag_moved {
        if let Some(id) = pending_collapse_id {
            if selected.contains(&id) && selected.len() > 1 {
                selected.clear();
                selected.insert(id);
            }
        }
    }
}

/// Pure OLE drop-effect selector strictly respecting the drag source's `allowed` mask (S4).
pub fn choose_drop_effect(
    allowed: DROPEFFECT,
    ctrl: bool,
    shift: bool,
    same_drive: bool,
) -> DROPEFFECT {
    let can_copy = (allowed.0 & DROPEFFECT_COPY.0) != 0;
    let can_move = (allowed.0 & DROPEFFECT_MOVE.0) != 0;
    if ctrl {
        return if can_copy { DROPEFFECT_COPY } else { DROPEFFECT_NONE };
    }
    if shift {
        return if can_move { DROPEFFECT_MOVE } else { DROPEFFECT_NONE };
    }
    if same_drive {
        if can_move {
            DROPEFFECT_MOVE
        } else if can_copy {
            DROPEFFECT_COPY
        } else {
            DROPEFFECT_NONE
        }
    } else if can_copy {
        DROPEFFECT_COPY
    } else if can_move {
        DROPEFFECT_MOVE
    } else {
        DROPEFFECT_NONE
    }
}

/// Atomically creates a unique "New folder" or "New Text Document.txt" inside `dir` using
/// `create_new(true)` / `create_dir`, retrying on `AlreadyExists` so an existing file is NEVER
/// truncated (S5).
pub fn create_unique_desktop_entry(dir: &Path, is_folder: bool) -> Result<PathBuf, String> {
    let (base, ext) = if is_folder {
        ("New folder", "")
    } else {
        ("New Text Document", ".txt")
    };
    for n in 0..10_000 {
        let name = if n == 0 {
            format!("{base}{ext}")
        } else {
            format!("{base} ({n}){ext}")
        };
        let p = dir.join(name);
        let res = if is_folder {
            std::fs::create_dir(&p)
        } else {
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&p)
                .map(|_| ())
        };
        match res {
            Ok(()) => return Ok(p),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("Could not create '{}': {e}", p.display())),
        }
    }
    Err(format!(
        "Could not allocate unique name for '{base}{ext}' in '{}'",
        dir.display()
    ))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IconSize {
    Small,
    Medium,
    Large,
}

impl IconSize {
    fn icon_dip(self) -> f32 {
        match self {
            IconSize::Small => 32.0,
            IconSize::Medium => 48.0,
            IconSize::Large => 64.0,
        }
    }
    fn cell_w(self) -> f32 {
        match self {
            IconSize::Small => 84.0,
            IconSize::Medium => 96.0,
            IconSize::Large => 116.0,
        }
    }
    fn cell_h(self) -> f32 {
        match self {
            IconSize::Small => 82.0,
            IconSize::Medium => 100.0,
            IconSize::Large => 122.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WallpaperStyle {
    Fill,
    Fit,
    Stretch,
    Tile,
    Center,
}

struct WallpaperData {
    width: u32,
    height: u32,
    bgra: Vec<u8>,
    style: WallpaperStyle,
    bg_color: D2D1_COLOR_F,
}

#[derive(Clone)]
struct DesktopItemData {
    id: String,
    name: String,
    path: PathBuf,
    is_dir: bool,
    modified: u64,
    icon: Option<RgbaIcon>,
}

enum WorkerMsg {
    Wallpaper(WallpaperData),
    Items(Vec<DesktopItemData>),
    OpError(String),
}

struct DesktopItem {
    data: DesktopItemData,
    grid: (i32, i32),
    bitmap: Option<ID2D1Bitmap>,
}

struct RenameEditor {
    edit_hwnd: HWND,
    target_path: PathBuf,
}

pub struct DesktopWindow {
    pub hwnd: HWND,
    host_hwnd: HWND,
    preview: bool,
    config_dir: PathBuf,
    theme: Theme,
    factory: ID2D1Factory1,
    rt: Option<ID2D1HwndRenderTarget>,
    painted_once: bool,
    consecutive_paint_errors: u32,
    label_font: Option<IDWriteTextFormat>,
    width: u32,
    height: u32,
    dpi: u32,
    work_bottom_inset: f32,

    wallpaper_raw: Option<WallpaperData>,
    wallpaper_bmp: Option<ID2D1Bitmap>,
    bg_color: D2D1_COLOR_F,

    items: Vec<DesktopItem>,
    saved_positions: HashMap<String, (i32, i32)>,
    icon_size: IconSize,
    /// Selection tracked strictly by canonical path identity (`path_identity(&item.path)`).
    selected: HashSet<String>,
    hover_id: Option<String>,
    anchor_id: Option<String>,

    // Drag / rubber-band state
    dragging_id: Option<String>,
    pending_collapse_id: Option<String>,
    drag_start: (f32, f32),
    drag_cur: (f32, f32),
    drag_moved: bool,
    rubber_band: Option<(f32, f32, f32, f32)>,

    // Inline F2 rename editor
    rename_editor: Option<RenameEditor>,
    ole_drop_registered: bool,

    rx: Receiver<WorkerMsg>,
    tx: Sender<WorkerMsg>,
}

impl DesktopWindow {
    pub fn create(
        d2d: &D2d,
        host_hwnd: HWND,
        preview: bool,
        bounds: RECT,
        work_bottom_inset: f32,
        config_dir: PathBuf,
        theme: Theme,
    ) -> WinResult<Box<Self>> {
        let (tx, rx) = mpsc::channel();
        let saved_positions = if preview {
            HashMap::new()
        } else {
            load_layout(&config_dir)
        };
        let mut state = Box::new(Self {
            hwnd: HWND::default(),
            host_hwnd,
            preview,
            config_dir,
            theme,
            factory: d2d.factory.clone(),
            rt: None,
            painted_once: false,
            consecutive_paint_errors: 0,
            label_font: d2d.ui_font_multiline(12.0, true).ok(),
            width: (bounds.right - bounds.left).max(1) as u32,
            height: (bounds.bottom - bounds.top).max(1) as u32,
            dpi: crate::session::primary_monitor_dpi(),
            work_bottom_inset,
            wallpaper_raw: None,
            wallpaper_bmp: None,
            bg_color: rgba(16, 32, 56, 1.0),
            items: Vec::new(),
            saved_positions,
            icon_size: IconSize::Medium,
            selected: HashSet::new(),
            hover_id: None,
            anchor_id: None,
            dragging_id: None,
            pending_collapse_id: None,
            drag_start: (0.0, 0.0),
            drag_cur: (0.0, 0.0),
            drag_moved: false,
            rubber_band: None,
            rename_editor: None,
            ole_drop_registered: false,
            rx,
            tx,
        });

        unsafe {
            let hinst = GetModuleHandleW(None)?;
            let cls_name = if preview {
                w!("KimporDesktopPreview")
            } else {
                w!("Progman")
            };
            let wc = WNDCLASSW {
                style: CS_DBLCLKS,
                lpfnWndProc: Some(desktop_wnd_proc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: cls_name,
                ..Default::default()
            };
            RegisterClassW(&wc);

            let (ex, style, title) = if preview {
                (
                    WINDOW_EX_STYLE(0),
                    WS_OVERLAPPEDWINDOW | WS_VISIBLE,
                    w!("Kimpor Desktop (Preview)"),
                )
            } else {
                (
                    WS_EX_TOOLWINDOW,
                    WS_POPUP | WS_VISIBLE | WS_CLIPCHILDREN,
                    w!("Program Manager"),
                )
            };

            let ptr = state.as_mut() as *mut Self as *const c_void;
            let hwnd = CreateWindowExW(
                ex,
                cls_name,
                title,
                style,
                bounds.left,
                bounds.top,
                bounds.right - bounds.left,
                bounds.bottom - bounds.top,
                None,
                None,
                Some(hinst.into()),
                Some(ptr),
            )?;
            state.hwnd = hwnd;

            if !preview {
                let _ = SetWindowPos(
                    hwnd,
                    Some(HWND_BOTTOM),
                    bounds.left,
                    bounds.top,
                    bounds.right - bounds.left,
                    bounds.bottom - bounds.top,
                    SWP_NOACTIVATE,
                );
                // Register OLE IDropTarget so external files can be dragged/copied/moved onto Desktop.
                let target: IDropTarget = DesktopDropTarget {
                    desktop_hwnd: hwnd,
                    tx: state.tx.clone(),
                    cached_paths: RefCell::new(Vec::new()),
                }
                .into();
                if RegisterDragDrop(hwnd, &target).is_ok() {
                    state.ole_drop_registered = true;
                }
            } else {
                crate::theme::apply_dwm_style(hwnd, theme.is_dark, true);
            }
        }

        // Propagate Direct2D render target creation error so guard knows if desktop cannot render (#3).
        let rt = d2d.create_hwnd_target(state.hwnd, state.width, state.height)?;
        state.rt = Some(rt);
        state.reload_wallpaper();
        state.reload_items();
        state.start_directory_watchers();
        state.invalidate();
        Ok(state)
    }

    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
        if self.preview && !self.hwnd.is_invalid() {
            crate::theme::apply_dwm_style(self.hwnd, theme.is_dark, true);
        }
        self.invalidate();
    }

    pub fn set_work_bottom_inset(&mut self, dip: f32) {
        self.work_bottom_inset = dip;
        self.invalidate();
    }

    pub fn reload_wallpaper(&self) {
        let tx = self.tx.clone();
        let hwnd_raw = self.hwnd.0 as isize;
        let cfg_dir = self.config_dir.clone();
        let preview = self.preview;
        let _ = std::thread::Builder::new()
            .name("desktop-wallpaper".into())
            .stack_size(256 << 10)
            .spawn(move || {
                let data = load_wallpaper_async();
                // NEVER write desktop-colour.txt in --preview mode (#12)!
                if !preview {
                    if let Some((r, g, b)) = average_wallpaper_rgb(&data.bgra) {
                        let _ = std::fs::create_dir_all(&cfg_dir);
                        let _ = std::fs::write(
                            cfg_dir.join("desktop-colour.txt"),
                            format!("{r} {g} {b}\n"),
                        );
                    }
                }
                let _ = tx.send(WorkerMsg::Wallpaper(data));
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(hwnd_raw as *mut c_void)),
                        WM_DESKTOP_DATA,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            });
    }

    pub fn reload_items(&self) {
        let tx = self.tx.clone();
        let hwnd_raw = self.hwnd.0 as isize;
        let icon_px = ((self.icon_size.icon_dip() * self.dpi as f32 / 96.0).round() as i32)
            .clamp(24, 96);
        let _ = std::thread::Builder::new()
            .name("desktop-items".into())
            .stack_size(512 << 10)
            .spawn(move || {
                let items = enumerate_desktop_items(icon_px);
                let _ = tx.send(WorkerMsg::Items(items));
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(hwnd_raw as *mut c_void)),
                        WM_DESKTOP_DATA,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            });
    }

    fn start_directory_watchers(&self) {
        let hwnd_raw = self.hwnd.0 as isize;
        for dir in desktop_directories() {
            let _ = std::thread::Builder::new()
                .name("desktop-watch".into())
                .stack_size(128 << 10)
                .spawn(move || unsafe {
                    let wide = HSTRING::from(dir.as_os_str());
                    let Ok(handle) = FindFirstChangeNotificationW(
                        &wide,
                        false,
                        FILE_NOTIFY_CHANGE_FILE_NAME
                            | FILE_NOTIFY_CHANGE_DIR_NAME
                            | FILE_NOTIFY_CHANGE_LAST_WRITE,
                    ) else {
                        return;
                    };
                    loop {
                        if WaitForSingleObject(handle, 1500) == WAIT_OBJECT_0 {
                            if !IsWindow(Some(HWND(hwnd_raw as *mut c_void))).as_bool() {
                                break;
                            }
                            let _ = PostMessageW(
                                Some(HWND(hwnd_raw as *mut c_void)),
                                WM_DESKTOP_DIR_CHANGED,
                                WPARAM(0),
                                LPARAM(0),
                            );
                            if FindNextChangeNotification(handle).is_err() {
                                break;
                            }
                        } else if !IsWindow(Some(HWND(hwnd_raw as *mut c_void))).as_bool() {
                            break;
                        }
                    }
                    let _ = FindCloseChangeNotification(handle);
                });
        }
    }

    fn drain_worker(&mut self) {
        let mut dirty = false;
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                WorkerMsg::Wallpaper(wp) => {
                    self.bg_color = wp.bg_color;
                    self.wallpaper_bmp = None;
                    self.wallpaper_raw = Some(wp);
                    self.upload_wallpaper();
                    dirty = true;
                }
                WorkerMsg::Items(raw_items) => {
                    self.rebuild_items(raw_items);
                    dirty = true;
                }
                WorkerMsg::OpError(err) => {
                    LAST_OP_ERROR.with(|c| *c.borrow_mut() = Some(err));
                    unsafe {
                        let _ = PostMessageW(
                            Some(self.hwnd),
                            WM_DESKTOP_OP_ERROR,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
            }
        }
        if dirty {
            self.invalidate();
        }
    }

    fn upload_wallpaper(&mut self) {
        let (Some(rt), Some(wp)) = (&self.rt, &self.wallpaper_raw) else {
            return;
        };
        if wp.width > 0 && wp.height > 0 && !wp.bgra.is_empty() {
            self.wallpaper_bmp = bitmap_from_bgra(rt, wp.width, wp.height, &wp.bgra).ok();
        }
    }

    fn rebuild_items(&mut self, raw_items: Vec<DesktopItemData>) {
        let max_rows = self.grid_rows().max(1);
        let mut occupied: HashSet<(i32, i32)> = HashSet::new();
        let mut built = Vec::with_capacity(raw_items.len());
        let mut unplaced = Vec::new();

        for data in raw_items {
            let bmp = self.rt.as_ref().and_then(|rt| {
                data.icon
                    .as_ref()
                    .and_then(|ic| bitmap_from_bgra(rt, ic.width, ic.height, &ic.bgra).ok())
            });
            if let Some(&pos) = self.saved_positions.get(&data.id) {
                if pos.0 >= 0 && pos.1 >= 0 && occupied.insert(pos) {
                    built.push(DesktopItem {
                        data,
                        grid: pos,
                        bitmap: bmp,
                    });
                    continue;
                }
            }
            unplaced.push((data, bmp));
        }

        let next_cell = |occupied: &mut HashSet<(i32, i32)>| -> (i32, i32) {
            let (mut col, mut row) = (0i32, 0i32);
            while !occupied.insert((col, row)) {
                row += 1;
                if row >= max_rows {
                    row = 0;
                    col += 1;
                }
            }
            (col, row)
        };

        for (data, bmp) in unplaced {
            let grid = next_cell(&mut occupied);
            built.push(DesktopItem {
                data,
                grid,
                bitmap: bmp,
            });
        }
        let ids: Vec<String> = built.iter().map(|i| i.data.id.clone()).collect();
        retain_existing_selection(&mut self.selected, &ids);
        if let Some(a) = &self.anchor_id {
            if !ids.iter().any(|x| x == a) {
                self.anchor_id = None;
            }
        }
        if let Some(h) = &self.hover_id {
            if !ids.iter().any(|x| x == h) {
                self.hover_id = None;
            }
        }
        self.items = built;
    }

    /// Returns currently selected paths after revalidating both item identity and filesystem existence.
    fn selected_paths(&self) -> Vec<PathBuf> {
        self.items
            .iter()
            .filter(|i| {
                self.selected.contains(&i.data.id)
                    && path_identity(&i.data.path) == i.data.id
                    && i.data.path.exists()
            })
            .map(|i| i.data.path.clone())
            .collect()
    }

    fn revalidate_selection(&mut self) {
        let valid_ids: Vec<String> = self
            .items
            .iter()
            .filter(|i| path_identity(&i.data.path) == i.data.id && i.data.path.exists())
            .map(|i| i.data.id.clone())
            .collect();
        retain_existing_selection(&mut self.selected, &valid_ids);
        if let Some(a) = &self.anchor_id {
            if !valid_ids.iter().any(|x| x == a) {
                self.anchor_id = None;
            }
        }
    }

    fn find_by_id(&self, id: &str) -> Option<usize> {
        self.items.iter().position(|i| i.data.id == id)
    }

    fn scale(&self) -> f32 {
        self.dpi.max(96) as f32 / 96.0
    }

    fn dip_size(&self) -> (f32, f32) {
        let s = self.scale();
        (self.width as f32 / s, self.height as f32 / s)
    }

    fn grid_rows(&self) -> i32 {
        let (_, h) = self.dip_size();
        let usable = (h - self.work_bottom_inset - 16.0).max(self.icon_size.cell_h());
        (usable / self.icon_size.cell_h()).floor() as i32
    }

    fn cell_rect(&self, (col, row): (i32, i32)) -> D2D_RECT_F {
        let pad = 12.0;
        let cw = self.icon_size.cell_w();
        let ch = self.icon_size.cell_h();
        let l = pad + col as f32 * cw;
        let t = pad + row as f32 * ch;
        rect_f(l, t, l + cw - 8.0, t + ch - 6.0)
    }

    fn pixel_to_cell(&self, x: f32, y: f32) -> (i32, i32) {
        let cw = self.icon_size.cell_w();
        let ch = self.icon_size.cell_h();
        let col = ((x - 12.0) / cw).floor().max(0.0) as i32;
        let max_r = (self.grid_rows() - 1).max(0);
        let row = (((y - 12.0) / ch).floor() as i32).clamp(0, max_r);
        (col, row)
    }

    fn hit_test_id(&self, x: f32, y: f32) -> Option<String> {
        for item in &self.items {
            let r = self.cell_rect(item.grid);
            if x >= r.left && x <= r.right && y >= r.top && y <= r.bottom {
                return Some(item.data.id.clone());
            }
        }
        None
    }

    fn invalidate(&self) {
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
    }

    fn resize(&mut self, w: u32, h: u32) {
        if w == 0 || h == 0 {
            return;
        }
        self.width = w;
        self.height = h;
        if let Some(rt) = &self.rt {
            unsafe {
                let _ = rt.Resize(&windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_U {
                    width: w,
                    height: h,
                });
            }
        }
        self.invalidate();
    }

    fn paint(&mut self) {
        if self.rt.is_none() && !self.hwnd.is_invalid() {
            if let Ok(rt) =
                create_hwnd_target_from(&self.factory, self.hwnd, self.width, self.height)
            {
                self.rt = Some(rt);
                self.upload_wallpaper();
                if let Some(rt) = &self.rt {
                    for item in &mut self.items {
                        item.bitmap = item.data.icon.as_ref().and_then(|ic| {
                            bitmap_from_bgra(rt, ic.width, ic.height, &ic.bgra).ok()
                        });
                    }
                }
            }
        }
        let Some(rt) = self.rt.clone() else {
            self.consecutive_paint_errors = self.consecutive_paint_errors.saturating_add(1);
            if self.consecutive_paint_errors >= 5 && !self.preview {
                unsafe {
                    let _ = PostMessageW(
                        Some(self.host_hwnd),
                        WM_DESKTOP_RENDER_FAILED,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
            return;
        };
        let dpi = self.dpi.max(96) as f32;
        let (w_dip, h_dip) = self.dip_size();
        unsafe {
            rt.SetDpi(dpi, dpi);
            rt.BeginDraw();
            rt.Clear(Some(&self.bg_color));

            if let (Some(bmp), Some(wp)) = (&self.wallpaper_bmp, &self.wallpaper_raw) {
                draw_wallpaper(
                    &rt,
                    bmp,
                    wp.width as f32,
                    wp.height as f32,
                    w_dip,
                    h_dip,
                    wp.style,
                );
            }

            let icon_sz = self.icon_size.icon_dip();
            for item in &self.items {
                let mut r = self.cell_rect(item.grid);
                if self.drag_moved && self.dragging_id.as_deref() == Some(item.data.id.as_str()) {
                    let dx = self.drag_cur.0 - self.drag_start.0;
                    let dy = self.drag_cur.1 - self.drag_start.1;
                    r = rect_f(r.left + dx, r.top + dy, r.right + dx, r.bottom + dy);
                }

                let is_sel = self.selected.contains(&item.data.id);
                let is_hov = self.hover_id.as_deref() == Some(item.data.id.as_str());
                if is_sel {
                    fill_rounded(&rt, r, 6.0, self.theme.selection_fill);
                    stroke_rounded(&rt, r, 6.0, 1.0, self.theme.selection_border);
                } else if is_hov {
                    fill_rounded(&rt, r, 6.0, rgba(255, 255, 255, 0.14));
                }

                let cx = (r.left + r.right) * 0.5;
                let icon_rect = rect_f(
                    cx - icon_sz * 0.5,
                    r.top + 6.0,
                    cx + icon_sz * 0.5,
                    r.top + 6.0 + icon_sz,
                );
                if let Some(bmp) = &item.bitmap {
                    rt.DrawBitmap(
                        bmp,
                        Some(&icon_rect),
                        1.0,
                        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                        None,
                    );
                } else {
                    fill_rounded(&rt, icon_rect, 6.0, rgba(255, 255, 255, 0.2));
                }

                if let Some(fmt) = &self.label_font {
                    let label_rect = rect_f(
                        r.left + 3.0,
                        icon_rect.bottom + 4.0,
                        r.right - 3.0,
                        r.bottom - 2.0,
                    );
                    let shadow_rect = rect_f(
                        label_rect.left + 1.0,
                        label_rect.top + 1.0,
                        label_rect.right + 1.0,
                        label_rect.bottom + 1.0,
                    );
                    draw_text(&rt, fmt, &item.data.name, shadow_rect, rgba(0, 0, 0, 0.78));
                    draw_text(
                        &rt,
                        fmt,
                        &item.data.name,
                        label_rect,
                        rgba(255, 255, 255, 0.98),
                    );
                }
            }

            if let Some((x0, y0, x1, y1)) = self.rubber_band {
                let rr = rect_f(x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1));
                fill_rect(&rt, rr, self.theme.selection_fill);
                stroke_rounded(&rt, rr, 1.0, 1.0, self.theme.selection_border);
            }

            match rt.EndDraw(None, None) {
                Ok(()) => {
                    self.consecutive_paint_errors = 0;
                    if !self.painted_once {
                        self.painted_once = true;
                        let _ = PostMessageW(
                            Some(self.host_hwnd),
                            WM_DESKTOP_PAINTED_OK,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
                Err(e) if e == D2DERR_RECREATE_TARGET.into() => {
                    self.rt = None;
                    self.wallpaper_bmp = None;
                    for item in &mut self.items {
                        item.bitmap = None;
                    }
                    self.consecutive_paint_errors = self.consecutive_paint_errors.saturating_add(1);
                    if self.consecutive_paint_errors >= 5 && !self.preview {
                        let _ = PostMessageW(
                            Some(self.host_hwnd),
                            WM_DESKTOP_RENDER_FAILED,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
                Err(_) => {
                    self.consecutive_paint_errors = self.consecutive_paint_errors.saturating_add(1);
                    if self.consecutive_paint_errors >= 5 && !self.preview {
                        let _ = PostMessageW(
                            Some(self.host_hwnd),
                            WM_DESKTOP_RENDER_FAILED,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
            }
        }
    }

    fn open_path(&self, path: &Path, is_dir: bool) {
        if self.preview {
            return;
        }
        let path_str = path.to_string_lossy().into_owned();
        if is_dir {
            open_folder(Some(&path_str), false);
        } else {
            launch_async(path_str, None, None);
        }
    }

    fn sort_items(&mut self, by: u32) {
        match by {
            0 => self.items.sort_by(|a, b| {
                a.data
                    .name
                    .to_lowercase()
                    .cmp(&b.data.name.to_lowercase())
            }),
            1 => self
                .items
                .sort_by(|a, b| b.data.modified.cmp(&a.data.modified)),
            2 => self.items.sort_by(|a, b| {
                b.data.is_dir.cmp(&a.data.is_dir).then_with(|| {
                    a.data
                        .path
                        .extension()
                        .cmp(&b.data.path.extension())
                        .then_with(|| {
                            a.data
                                .name
                                .to_lowercase()
                                .cmp(&b.data.name.to_lowercase())
                        })
                })
            }),
            _ => {}
        }
        let max_rows = self.grid_rows().max(1);
        self.saved_positions.clear();
        for (idx, item) in self.items.iter_mut().enumerate() {
            let col = (idx as i32) / max_rows;
            let row = (idx as i32) % max_rows;
            item.grid = (col, row);
            self.saved_positions.insert(item.data.id.clone(), item.grid);
        }
        if !self.preview {
            save_layout(&self.config_dir, &self.saved_positions);
        }
        self.invalidate();
    }

    fn begin_inline_rename(&mut self) {
        if self.preview {
            return;
        }
        self.cancel_inline_rename();
        let target_id = self
            .anchor_id
            .as_deref()
            .filter(|id| self.selected.contains(*id))
            .or_else(|| self.selected.iter().next().map(|s| s.as_str()))
            .map(|s| s.to_string());
        let Some(id) = target_id else { return };
        let Some(idx) = self.find_by_id(&id) else {
            return;
        };
        let item = &self.items[idx];
        let path = item.data.path.clone();
        let file_name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| item.data.name.clone());
        let cell = self.cell_rect(item.grid);
        let s = self.scale();
        let icon_h = self.icon_size.icon_dip();
        let x = ((cell.left + 2.0) * s).round() as i32;
        let y = ((cell.top + icon_h + 8.0) * s).round() as i32;
        let w = ((cell.right - cell.left - 4.0) * s).round().max(72.0) as i32;
        let h = (24.0 * s).round().max(22.0) as i32;

        unsafe {
            let Ok(hinst) = GetModuleHandleW(None) else {
                return;
            };
            let Ok(edit) = CreateWindowExW(
                WS_EX_CLIENTEDGE,
                w!("EDIT"),
                &HSTRING::from(&file_name),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32 | ES_CENTER as u32),
                x,
                y,
                w,
                h,
                Some(self.hwnd),
                None,
                Some(hinst.into()),
                None,
            ) else {
                return;
            };
            let _ = SetWindowSubclass(
                edit,
                Some(rename_edit_subclass),
                1,
                self.hwnd.0 as usize,
            );
            let _ = SetFocus(Some(edit));
            // Select stem (without extension) for regular files, full name for folders.
            let stem_len = if item.data.is_dir {
                file_name.encode_utf16().count()
            } else {
                file_name
                    .rfind('.')
                    .filter(|&dot| dot > 0)
                    .map(|dot| file_name[..dot].encode_utf16().count())
                    .unwrap_or_else(|| file_name.encode_utf16().count())
            };
            let _ = SendMessageW(edit, EM_SETSEL, Some(WPARAM(0)), Some(LPARAM(stem_len as isize)));
            self.rename_editor = Some(RenameEditor {
                edit_hwnd: edit,
                target_path: path,
            });
        }
    }

    fn commit_inline_rename(&mut self) {
        let Some(ed) = self.rename_editor.take() else {
            return;
        };
        let new_name = unsafe {
            let len = GetWindowTextLengthW(ed.edit_hwnd);
            let mut buf = vec![0u16; len.max(0) as usize + 1];
            let got = GetWindowTextW(ed.edit_hwnd, &mut buf);
            let _ = RemoveWindowSubclass(ed.edit_hwnd, Some(rename_edit_subclass), 1);
            let _ = DestroyWindow(ed.edit_hwnd);
            String::from_utf16_lossy(&buf[..got.max(0) as usize])
                .trim()
                .to_string()
        };
        if new_name.is_empty()
            || ed
                .target_path
                .file_name()
                .is_some_and(|cur| cur.to_string_lossy() == new_name)
        {
            return;
        }
        let tx = self.tx.clone();
        let desktop_hwnd_raw = self.hwnd.0 as isize;
        let path = ed.target_path;
        let _ = std::thread::Builder::new()
            .name("desktop-rename".into())
            .stack_size(256 << 10)
            .spawn(move || {
                if let Err(e) = rename_file_via_shell(&path, &new_name) {
                    send_op_error(&tx, desktop_hwnd_raw, format!("Rename failed: {e}"));
                }
            });
    }

    fn cancel_inline_rename(&mut self) {
        if let Some(ed) = self.rename_editor.take() {
            unsafe {
                let _ = RemoveWindowSubclass(ed.edit_hwnd, Some(rename_edit_subclass), 1);
                let _ = DestroyWindow(ed.edit_hwnd);
            }
        }
    }

    fn copy_or_cut_selected(&mut self, is_cut: bool) {
        // Never replace the user's real clipboard in --preview!
        if self.preview {
            return;
        }
        self.revalidate_selection();
        let paths = self.selected_paths();
        if !paths.is_empty() {
            let _ = set_clipboard_files(self.hwnd, &paths, is_cut);
        }
    }

    fn paste_into_desktop(&self) {
        if self.preview {
            return;
        }
        let Some((paths, is_cut)) = get_clipboard_files(self.hwnd) else {
            return;
        };
        let Some(dest_dir) = user_desktop_dir() else {
            return;
        };
        spawn_file_transfer(
            self.tx.clone(),
            self.hwnd.0 as isize,
            paths,
            dest_dir,
            is_cut,
        );
    }

    fn on_key_down(&mut self, vk: u16) {
        let ctrl = unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 };
        let key = windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(vk);
        if ctrl {
            match key {
                VK_C => self.copy_or_cut_selected(false),
                VK_X if !self.preview => self.copy_or_cut_selected(true),
                VK_V if !self.preview => self.paste_into_desktop(),
                VK_A => {
                    self.selected = self.items.iter().map(|i| i.data.id.clone()).collect();
                    self.invalidate();
                }
                _ => {}
            }
            return;
        }

        match key {
            VK_F5 => {
                self.reload_wallpaper();
                self.reload_items();
            }
            VK_F2 if !self.preview => self.begin_inline_rename(),
            VK_RETURN => {
                let to_open: Vec<(PathBuf, bool)> = self
                    .items
                    .iter()
                    .filter(|i| self.selected.contains(&i.data.id))
                    .map(|i| (i.data.path.clone(), i.data.is_dir))
                    .collect();
                for (p, is_dir) in to_open {
                    self.open_path(&p, is_dir);
                }
            }
            VK_DOWN | VK_UP | VK_LEFT | VK_RIGHT => {
                if self.items.is_empty() {
                    return;
                }
                let cur = self
                    .anchor_id
                    .as_deref()
                    .and_then(|id| self.find_by_id(id))
                    .unwrap_or(0);
                let next = match key {
                    VK_DOWN | VK_RIGHT => (cur + 1) % self.items.len(),
                    _ => (cur + self.items.len() - 1) % self.items.len(),
                };
                let next_id = self.items[next].data.id.clone();
                self.selected.clear();
                self.selected.insert(next_id.clone());
                self.anchor_id = Some(next_id);
                self.invalidate();
            }
            _ => {}
        }
    }
}

impl Drop for DesktopWindow {
    fn drop(&mut self) {
        self.cancel_inline_rename();
        if self.ole_drop_registered && !self.hwnd.is_invalid() {
            unsafe {
                let _ = RevokeDragDrop(self.hwnd);
            }
            self.ole_drop_registered = false;
        }
    }
}

/// Snapshot taken BEFORE releasing `&mut DesktopWindow` for modal menus/dialogs (#32).
struct DesktopMenuSnapshot {
    hwnd: HWND,
    preview: bool,
    pt: POINT,
    icon_size: IconSize,
    can_paste: bool,
    hit_path: Option<(PathBuf, bool)>,
    selected_paths: Vec<PathBuf>,
}

const DM_OPEN: usize = 1001;
const DM_OPEN_KIMPOR: usize = 1002;
const DM_CUT: usize = 1003;
const DM_COPY: usize = 1004;
const DM_COPY_PATH: usize = 1005;
const DM_RENAME: usize = 1006;
const DM_DELETE: usize = 1007;
const DM_PROPS: usize = 1008;
const DM_MORE_OPTIONS: usize = 1009;
const DM_VIEW_LARGE: usize = 2001;
const DM_VIEW_MED: usize = 2002;
const DM_VIEW_SMALL: usize = 2003;
const DM_SORT_NAME: usize = 2010;
const DM_SORT_DATE: usize = 2011;
const DM_SORT_TYPE: usize = 2012;
const DM_REFRESH: usize = 2020;
const DM_PASTE: usize = 2025;
const DM_NEW_FOLDER: usize = 2030;
const DM_NEW_TEXT: usize = 2031;
const DM_TERMINAL: usize = 2040;
const DM_DISPLAY: usize = 2041;
const DM_PERSONALIZE: usize = 2042;

fn run_desktop_menu_modal(snap: &DesktopMenuSnapshot) -> usize {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return 0;
        };
        if let Some((_, is_dir)) = &snap.hit_path {
            let act_flags = if snap.preview {
                MF_STRING | MF_GRAYED
            } else {
                MF_STRING
            };
            let _ = AppendMenuW(menu, act_flags, DM_OPEN, w!("Open"));
            if *is_dir {
                let _ = AppendMenuW(menu, act_flags, DM_OPEN_KIMPOR, w!("Open in Kimpor Explorer"));
            }
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            if !snap.preview {
                let _ = AppendMenuW(menu, MF_STRING, DM_CUT, w!("Cut\tCtrl+X"));
            }
            let _ = AppendMenuW(menu, act_flags, DM_COPY, w!("Copy\tCtrl+C"));
            let _ = AppendMenuW(menu, act_flags, DM_COPY_PATH, w!("Copy as path"));
            if !snap.preview {
                if snap.selected_paths.len() == 1 {
                    let _ = AppendMenuW(menu, MF_STRING, DM_RENAME, w!("Rename\tF2"));
                }
                let _ = AppendMenuW(menu, MF_STRING, DM_DELETE, w!("Delete (Recycle Bin)\tDel"));
            }
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, act_flags, DM_PROPS, w!("Properties"));
            if !snap.preview {
                let _ = AppendMenuW(menu, MF_STRING, DM_MORE_OPTIONS, w!("Show more options"));
            }
        } else {
            let chk = |active: bool| {
                if active {
                    MF_STRING | MF_CHECKED
                } else {
                    MF_STRING
                }
            };
            let _ = AppendMenuW(menu, chk(snap.icon_size == IconSize::Large), DM_VIEW_LARGE, w!("Large icons"));
            let _ = AppendMenuW(menu, chk(snap.icon_size == IconSize::Medium), DM_VIEW_MED, w!("Medium icons"));
            let _ = AppendMenuW(menu, chk(snap.icon_size == IconSize::Small), DM_VIEW_SMALL, w!("Small icons"));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, DM_SORT_NAME, w!("Sort by Name"));
            let _ = AppendMenuW(menu, MF_STRING, DM_SORT_DATE, w!("Sort by Date modified"));
            let _ = AppendMenuW(menu, MF_STRING, DM_SORT_TYPE, w!("Sort by Type"));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, DM_REFRESH, w!("Refresh\tF5"));
            if !snap.preview {
                let paste_flags = if snap.can_paste {
                    MF_STRING
                } else {
                    MF_STRING | MF_GRAYED
                };
                let _ = AppendMenuW(menu, paste_flags, DM_PASTE, w!("Paste\tCtrl+V"));
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                let _ = AppendMenuW(menu, MF_STRING, DM_NEW_FOLDER, w!("New folder"));
                let _ = AppendMenuW(menu, MF_STRING, DM_NEW_TEXT, w!("New text document"));
            }
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let launch_flags = if snap.preview {
                MF_STRING | MF_GRAYED
            } else {
                MF_STRING
            };
            let _ = AppendMenuW(menu, launch_flags, DM_TERMINAL, w!("Open in Terminal"));
            let _ = AppendMenuW(menu, launch_flags, DM_DISPLAY, w!("Display settings"));
            let _ = AppendMenuW(menu, launch_flags, DM_PERSONALIZE, w!("Personalize"));
        }

        let _ = SetForegroundWindow(snap.hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD,
            snap.pt.x,
            snap.pt.y,
            None,
            snap.hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
        cmd.0 as usize
    }
}

/// Hosts Windows' native COM `IContextMenu` ("Show more options") for third-party shell extensions (#35).
fn show_system_context_menu(owner: HWND, paths: &[PathBuf], pt: POINT) {
    if paths.is_empty() {
        return;
    }
    unsafe {
        let mut pidls: Vec<*const ITEMIDLIST> = Vec::with_capacity(paths.len());
        for p in paths {
            let mut pidl = std::ptr::null_mut();
            if SHParseDisplayName(&HSTRING::from(p.as_os_str()), None, &mut pidl, 0, None).is_ok()
                && !pidl.is_null()
            {
                pidls.push(pidl as *const ITEMIDLIST);
            }
        }
        if pidls.is_empty() {
            return;
        }
        let array = SHCreateShellItemArrayFromIDLists(&pidls);
        for p in &pidls {
            CoTaskMemFree(Some((*p).cast()));
        }
        let Ok(array) = array else { return };
        let Ok(cm) = array.BindToHandler::<_, IContextMenu>(None, &BHID_SFUIObject) else {
            return;
        };
        let cm2 = cm.cast::<IContextMenu2>().ok();
        let cm3 = cm.cast::<IContextMenu3>().ok();

        let Ok(hmenu) = CreatePopupMenu() else {
            return;
        };
        const ID_FIRST: u32 = 1;
        const ID_LAST: u32 = 0x7FFF;
        if cm
            .QueryContextMenu(hmenu, 0, ID_FIRST, ID_LAST, CMF_NORMAL | CMF_EXPLORE)
            .is_err()
        {
            let _ = DestroyMenu(hmenu);
            return;
        }

        ACTIVE_SYS_CM2.with(|c| *c.borrow_mut() = cm2);
        ACTIVE_SYS_CM3.with(|c| *c.borrow_mut() = cm3);
        let _ = SetForegroundWindow(owner);
        let chosen = TrackPopupMenu(
            hmenu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD,
            pt.x,
            pt.y,
            None,
            owner,
            None,
        );
        ACTIVE_SYS_CM2.with(|c| *c.borrow_mut() = None);
        ACTIVE_SYS_CM3.with(|c| *c.borrow_mut() = None);

        if chosen.0 as u32 >= ID_FIRST {
            let verb_id = (chosen.0 as u32 - ID_FIRST) as usize;
            let ici = CMINVOKECOMMANDINFOEX {
                cbSize: std::mem::size_of::<CMINVOKECOMMANDINFOEX>() as u32,
                fMask: SEE_MASK_UNICODE | CMIC_MASK_PTINVOKE,
                hwnd: owner,
                lpVerb: PCSTR(verb_id as *const u8),
                lpVerbW: PCWSTR(verb_id as *const u16),
                nShow: SW_SHOWNORMAL.0,
                ptInvoke: pt,
                ..Default::default()
            };
            let _ = cm.InvokeCommand((&ici as *const CMINVOKECOMMANDINFOEX).cast());
        }
        let _ = DestroyMenu(hmenu);
    }
}

fn confirm_and_delete(hwnd: HWND, tx: Sender<WorkerMsg>, paths: Vec<PathBuf>, permanent: bool) {
    if paths.is_empty() {
        return;
    }
    if permanent {
        let prompt = HSTRING::from(format!(
            "Are you sure you want to permanently delete {} item(s)?",
            paths.len()
        ));
        let res = unsafe {
            MessageBoxW(
                Some(hwnd),
                &prompt,
                w!("Delete permanently"),
                MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
            )
        };
        if res != IDYES {
            return;
        }
    }
    let hwnd_raw = hwnd.0 as isize;
    let _ = std::thread::Builder::new()
        .name("desktop-delete".into())
        .stack_size(256 << 10)
        .spawn(move || {
            if let Err(e) = delete_files_via_shell(&paths, permanent) {
                send_op_error(&tx, hwnd_raw, format!("Delete failed: {e}"));
            }
        });
}

fn delete_files_via_shell(paths: &[PathBuf], permanent: bool) -> Result<(), String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let res = (|| -> Result<(), String> {
            let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)
                .map_err(|e| format!("CoCreateInstance(IFileOperation): {e}"))?;
            // Explicit recycle vs permanent delete flags (#10).
            let flags = if permanent {
                FOF_WANTNUKEWARNING
            } else {
                FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE
            };
            op.SetOperationFlags(flags)
                .map_err(|e| format!("SetOperationFlags: {e}"))?;
            for p in paths {
                let item: IShellItem =
                    SHCreateItemFromParsingName(&HSTRING::from(p.as_os_str()), None)
                        .map_err(|e| format!("item '{}': {e}", p.display()))?;
                op.DeleteItem(&item, None)
                    .map_err(|e| format!("DeleteItem '{}': {e}", p.display()))?;
            }
            op.PerformOperations()
                .map_err(|e| format!("PerformOperations: {e}"))?;
            if op.GetAnyOperationsAborted().is_ok_and(|ab| ab.as_bool()) {
                return Err("operation was cancelled or partially aborted".into());
            }
            Ok(())
        })();
        CoUninitialize();
        res
    }
}

fn rename_file_via_shell(path: &Path, new_name: &str) -> Result<(), String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
        let res = (|| -> Result<(), String> {
            let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)
                .map_err(|e| format!("CoCreateInstance(IFileOperation): {e}"))?;
            op.SetOperationFlags(FOF_ALLOWUNDO)
                .map_err(|e| format!("SetOperationFlags: {e}"))?;
            let item: IShellItem =
                SHCreateItemFromParsingName(&HSTRING::from(path.as_os_str()), None)
                    .map_err(|e| format!("item '{}': {e}", path.display()))?;
            op.RenameItem(&item, &HSTRING::from(new_name), None)
                .map_err(|e| format!("RenameItem: {e}"))?;
            op.PerformOperations()
                .map_err(|e| format!("PerformOperations: {e}"))?;
            if op.GetAnyOperationsAborted().is_ok_and(|ab| ab.as_bool()) {
                return Err("rename was cancelled or aborted".into());
            }
            Ok(())
        })();
        CoUninitialize();
        res
    }
}

fn transfer_files_via_shell_sync(
    paths: &[PathBuf],
    dest_dir: &Path,
    is_move: bool,
) -> Result<usize, String> {
    unsafe {
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)
            .map_err(|e| format!("CoCreateInstance: {e}"))?;
        op.SetOperationFlags(FOF_ALLOWUNDO)
            .map_err(|e| format!("SetOperationFlags: {e}"))?;
        let dest: IShellItem =
            SHCreateItemFromParsingName(&HSTRING::from(dest_dir.as_os_str()), None)
                .map_err(|e| format!("dest '{}': {e}", dest_dir.display()))?;
        let mut queued = 0usize;
        for src in paths {
            if is_move && src.parent().is_some_and(|p| p == dest_dir) {
                continue;
            }
            let item: IShellItem =
                SHCreateItemFromParsingName(&HSTRING::from(src.as_os_str()), None)
                    .map_err(|e| format!("source '{}': {e}", src.display()))?;
            if is_move {
                op.MoveItem(&item, &dest, PCWSTR::null(), None)
                    .map_err(|e| format!("MoveItem: {e}"))?;
            } else {
                op.CopyItem(&item, &dest, PCWSTR::null(), None)
                    .map_err(|e| format!("CopyItem: {e}"))?;
            }
            queued += 1;
        }
        if queued > 0 {
            op.PerformOperations()
                .map_err(|e| format!("PerformOperations: {e}"))?;
            if op.GetAnyOperationsAborted().is_ok_and(|ab| ab.as_bool()) {
                return Err("file transfer was cancelled or partially aborted".into());
            }
        }
        Ok(queued)
    }
}

fn spawn_file_transfer(
    tx: Sender<WorkerMsg>,
    hwnd_raw: isize,
    paths: Vec<PathBuf>,
    dest_dir: PathBuf,
    is_move: bool,
) {
    let _ = std::thread::Builder::new()
        .name("desktop-transfer".into())
        .stack_size(256 << 10)
        .spawn(move || unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
            let res = transfer_files_via_shell_sync(&paths, &dest_dir, is_move);
            CoUninitialize();
            if let Err(e) = res {
                send_op_error(&tx, hwnd_raw, format!("File operation failed: {e}"));
            }
        });
}

fn send_op_error(tx: &Sender<WorkerMsg>, hwnd_raw: isize, msg: String) {
    let _ = tx.send(WorkerMsg::OpError(msg));
    unsafe {
        let _ = PostMessageW(
            Some(HWND(hwnd_raw as *mut c_void)),
            WM_DESKTOP_DATA,
            WPARAM(0),
            LPARAM(0),
        );
    }
}

/// Starts an OLE `DoDragDrop` drag-out session for desktop items so they can be dragged into
/// Kimpor Explorer, Windows apps, browsers, etc. (#35).
fn start_ole_drag_out(paths: &[PathBuf]) {
    if paths.is_empty() {
        return;
    }
    unsafe {
        let mut pidls: Vec<*const ITEMIDLIST> = Vec::with_capacity(paths.len());
        for p in paths {
            let mut pidl = std::ptr::null_mut();
            if SHParseDisplayName(&HSTRING::from(p.as_os_str()), None, &mut pidl, 0, None).is_ok()
                && !pidl.is_null()
            {
                pidls.push(pidl as *const ITEMIDLIST);
            }
        }
        if pidls.is_empty() {
            return;
        }
        let data_obj: Option<IDataObject> = SHCreateShellItemArrayFromIDLists(&pidls)
            .ok()
            .and_then(|arr| arr.BindToHandler(None, &BHID_DataObject).ok())
            .or_else(|| SHCreateDataObject(None, Some(&pidls), None).ok());
        for p in &pidls {
            CoTaskMemFree(Some((*p).cast()));
        }
        let Some(data_obj) = data_obj else { return };
        let source: IDropSource = DesktopDropSource.into();
        let mut effect = DROPEFFECT_NONE;
        let _ = DoDragDrop(
            &data_obj,
            &source,
            DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK,
            &mut effect,
        );
    }
}

#[implement(IDropSource)]
struct DesktopDropSource;

#[allow(non_snake_case)]
impl IDropSource_Impl for DesktopDropSource_Impl {
    fn QueryContinueDrag(
        &self,
        fescape_pressed: BOOL,
        grf_key_state: MODIFIERKEYS_FLAGS,
    ) -> windows::core::HRESULT {
        if fescape_pressed.as_bool() {
            return DRAGDROP_S_CANCEL;
        }
        if (grf_key_state.0 & (MK_LBUTTON.0 | MK_RBUTTON.0)) == 0 {
            return DRAGDROP_S_DROP;
        }
        S_OK
    }

    fn GiveFeedback(&self, _dw_effect: DROPEFFECT) -> windows::core::HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

#[implement(IDropTarget)]
struct DesktopDropTarget {
    desktop_hwnd: HWND,
    tx: Sender<WorkerMsg>,
    cached_paths: RefCell<Vec<PathBuf>>,
}

impl DesktopDropTarget {
    fn compute_effect(
        &self,
        allowed: DROPEFFECT,
        key_state: MODIFIERKEYS_FLAGS,
        dest: &Path,
        paths: &[PathBuf],
    ) -> DROPEFFECT {
        let ctrl = (key_state.0 & MK_CONTROL.0) != 0;
        let shift = (key_state.0 & MK_SHIFT.0) != 0;
        let d_drv: String = dest.to_string_lossy().chars().take(2).collect();
        let same_drive = !paths.is_empty()
            && d_drv.ends_with(':')
            && paths.iter().all(|p| {
                let s_drv: String = p.to_string_lossy().chars().take(2).collect();
                s_drv.eq_ignore_ascii_case(&d_drv)
            });
        choose_drop_effect(allowed, ctrl, shift, same_drive)
    }
}

#[allow(non_snake_case)]
impl IDropTarget_Impl for DesktopDropTarget_Impl {
    fn DragEnter(
        &self,
        data_obj: Ref<IDataObject>,
        grf_key_state: MODIFIERKEYS_FLAGS,
        _pt: &POINTL,
        pdw_effect: *mut DROPEFFECT,
    ) -> WinResult<()> {
        let allowed = if pdw_effect.is_null() {
            DROPEFFECT_NONE
        } else {
            unsafe { *pdw_effect }
        };
        let paths = data_obj.as_ref().map(extract_hdrop_paths).unwrap_or_default();
        let eff = if !paths.is_empty() {
            user_desktop_dir()
                .map(|d| self.compute_effect(allowed, grf_key_state, &d, &paths))
                .unwrap_or(DROPEFFECT_NONE)
        } else {
            DROPEFFECT_NONE
        };
        *self.cached_paths.borrow_mut() = paths;
        unsafe {
            if !pdw_effect.is_null() {
                *pdw_effect = eff;
            }
        }
        Ok(())
    }

    fn DragOver(
        &self,
        grf_key_state: MODIFIERKEYS_FLAGS,
        _pt: &POINTL,
        pdw_effect: *mut DROPEFFECT,
    ) -> WinResult<()> {
        let allowed = if pdw_effect.is_null() {
            DROPEFFECT_NONE
        } else {
            unsafe { *pdw_effect }
        };
        let paths = self.cached_paths.borrow();
        let eff = if !paths.is_empty() {
            user_desktop_dir()
                .map(|d| self.compute_effect(allowed, grf_key_state, &d, &paths))
                .unwrap_or(DROPEFFECT_NONE)
        } else {
            DROPEFFECT_NONE
        };
        unsafe {
            if !pdw_effect.is_null() {
                *pdw_effect = eff;
            }
        }
        Ok(())
    }

    fn DragLeave(&self) -> WinResult<()> {
        self.cached_paths.borrow_mut().clear();
        Ok(())
    }

    fn Drop(
        &self,
        data_obj: Ref<IDataObject>,
        grf_key_state: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdw_effect: *mut DROPEFFECT,
    ) -> WinResult<()> {
        let _ = pt;
        let allowed = if pdw_effect.is_null() {
            DROPEFFECT_NONE
        } else {
            unsafe { *pdw_effect }
        };
        let paths = data_obj
            .as_ref()
            .map(extract_hdrop_paths)
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| self.cached_paths.borrow().clone());
        self.cached_paths.borrow_mut().clear();

        // Perform the move/copy synchronously and ONLY report a non-NONE effect AFTER the
        // transfer actually succeeds, so a drag source NEVER deletes files on failure (S4).
        let mut completed_effect = DROPEFFECT_NONE;
        if !paths.is_empty() {
            if let Some(dest) = user_desktop_dir() {
                let desired = self.compute_effect(allowed, grf_key_state, &dest, &paths);
                if desired != DROPEFFECT_NONE {
                    let is_move = desired == DROPEFFECT_MOVE;
                    match transfer_files_via_shell_sync(&paths, &dest, is_move) {
                        Ok(n) if n > 0 => completed_effect = desired,
                        Ok(_) => completed_effect = DROPEFFECT_NONE,
                        Err(e) => {
                            completed_effect = DROPEFFECT_NONE;
                            send_op_error(
                                &self.tx,
                                self.desktop_hwnd.0 as isize,
                                format!("File drop failed: {e}"),
                            );
                        }
                    }
                }
            }
        }
        unsafe {
            if !pdw_effect.is_null() {
                *pdw_effect = completed_effect;
            }
        }
        Ok(())
    }
}

fn extract_hdrop_paths(data_obj: &IDataObject) -> Vec<PathBuf> {
    let fmt = FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    unsafe {
        let Ok(mut stg) = data_obj.GetData(&fmt) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let hdrop = HDROP(stg.u.hGlobal.0);
        let count = DragQueryFileW(hdrop, u32::MAX, None);
        for i in 0..count {
            let len = DragQueryFileW(hdrop, i, None);
            if len > 0 {
                let mut buf = vec![0u16; len as usize + 1];
                let got = DragQueryFileW(hdrop, i, Some(&mut buf));
                if got > 0 {
                    out.push(PathBuf::from(String::from_utf16_lossy(&buf[..got as usize])));
                }
            }
        }
        ReleaseStgMedium(&mut stg);
        out
    }
}

unsafe extern "system" fn rename_edit_subclass(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _uid: usize,
    ref_data: usize,
) -> LRESULT {
    let parent = HWND(ref_data as *mut c_void);
    match msg {
        WM_KEYDOWN => {
            let vk = windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(wp.0 as u16);
            if vk == VK_RETURN {
                let _ = PostMessageW(Some(parent), WM_DESKTOP_COMMIT_RENAME, WPARAM(0), LPARAM(0));
                return LRESULT(0);
            }
            if vk == VK_ESCAPE {
                let _ = PostMessageW(Some(parent), WM_DESKTOP_CANCEL_RENAME, WPARAM(0), LPARAM(0));
                return LRESULT(0);
            }
        }
        WM_KILLFOCUS => {
            let _ = PostMessageW(Some(parent), WM_DESKTOP_COMMIT_RENAME, WPARAM(0), LPARAM(0));
        }
        _ => {}
    }
    DefSubclassProc(hwnd, msg, wp, lp)
}

unsafe extern "system" fn desktop_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lp.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        return DefWindowProcW(hwnd, msg, wp, lp);
    }

    // Forward owner-drawn submenu messages to active COM IContextMenu2/3 ("Show more options").
    if matches!(msg, WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR) {
        let handled = ACTIVE_SYS_CM3.with(|c| {
            if let Some(cm3) = c.borrow().as_ref() {
                let mut res = LRESULT(0);
                if cm3.HandleMenuMsg2(msg, wp, lp, Some(&mut res)).is_ok() {
                    return Some(res);
                }
            }
            None
        });
        if let Some(res) = handled {
            return res;
        }
        let handled2 = ACTIVE_SYS_CM2.with(|c| {
            if let Some(cm2) = c.borrow().as_ref() {
                return cm2.HandleMenuMsg(msg, wp, lp).is_ok();
            }
            false
        });
        if handled2 {
            return LRESULT(0);
        }
    }

    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut DesktopWindow;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }

    // Modal error dialog outside `&mut DesktopWindow` borrow (#32).
    if msg == WM_DESKTOP_OP_ERROR {
        let err = LAST_OP_ERROR.with(|c| c.borrow_mut().take());
        if let Some(e) = err {
            let text = HSTRING::from(e);
            let _ = MessageBoxW(Some(hwnd), &text, w!("Kimpor Desktop"), MB_OK | MB_ICONERROR);
        }
        return LRESULT(0);
    }

    // Keyboard Delete outside `&mut DesktopWindow` borrow so MessageBoxW cannot re-enter (#32).
    if msg == WM_KEYDOWN
        && windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(wp.0 as u16) == VK_DELETE
    {
        let del_req = {
            let state = &mut *ptr;
            if state.preview {
                None
            } else {
                state.revalidate_selection();
                let paths = state.selected_paths();
                let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
                (!paths.is_empty()).then_some((state.tx.clone(), paths, shift))
            }
        };
        if let Some((tx, paths, permanent)) = del_req {
            confirm_and_delete(hwnd, tx, paths, permanent);
        }
        return LRESULT(0);
    }

    // Context menu outside `&mut DesktopWindow` borrow (#32).
    if msg == WM_RBUTTONUP {
        let snap = {
            let state = &mut *ptr;
            state.cancel_inline_rename();
            let s = state.scale();
            let x = (lp.0 as i16) as f32 / s;
            let y = ((lp.0 >> 16) as i16) as f32 / s;
            let hit_id = state.hit_test_id(x, y);
            let hit_path = if let Some(ref id) = hit_id {
                if !state.selected.contains(id) {
                    state.selected.clear();
                    state.selected.insert(id.clone());
                    state.anchor_id = Some(id.clone());
                    state.invalidate();
                }
                state
                    .find_by_id(id)
                    .map(|i| (state.items[i].data.path.clone(), state.items[i].data.is_dir))
            } else {
                None
            };
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            DesktopMenuSnapshot {
                hwnd: state.hwnd,
                preview: state.preview,
                pt,
                icon_size: state.icon_size,
                can_paste: has_clipboard_files(),
                hit_path,
                selected_paths: state.selected_paths(),
            }
        };

        let cmd = run_desktop_menu_modal(&snap);
        if cmd == DM_MORE_OPTIONS && !snap.preview {
            show_system_context_menu(snap.hwnd, &snap.selected_paths, snap.pt);
            return LRESULT(0);
        }
        if cmd == DM_DELETE && !snap.preview {
            let tx = {
                let fresh = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut DesktopWindow;
                (!fresh.is_null()).then(|| (&*fresh).tx.clone())
            };
            if let Some(tx) = tx {
                confirm_and_delete(hwnd, tx, snap.selected_paths, false);
            }
            return LRESULT(0);
        }

        if cmd != 0 && IsWindow(Some(hwnd)).as_bool() {
            let fresh = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut DesktopWindow;
            if !fresh.is_null() {
                let state = &mut *fresh;
                match cmd {
                    DM_OPEN if !snap.preview => {
                        if let Some((p, is_dir)) = &snap.hit_path {
                            state.open_path(p, *is_dir);
                        }
                    }
                    DM_OPEN_KIMPOR if !snap.preview => {
                        if let Some((p, _)) = &snap.hit_path {
                            open_folder(Some(&p.to_string_lossy()), true);
                        }
                    }
                    DM_CUT if !snap.preview => {
                        let _ = set_clipboard_files(hwnd, &snap.selected_paths, true);
                    }
                    DM_COPY if !snap.preview => {
                        let _ = set_clipboard_files(hwnd, &snap.selected_paths, false);
                    }
                    DM_COPY_PATH if !snap.preview => {
                        let joined = snap
                            .selected_paths
                            .iter()
                            .map(|p| format!("\"{}\"", p.display()))
                            .collect::<Vec<_>>()
                            .join("\r\n");
                        if !joined.is_empty() {
                            copy_text_to_clipboard(&joined);
                        }
                    }
                    DM_RENAME if !snap.preview => state.begin_inline_rename(),
                    DM_PROPS if !snap.preview => {
                        if let Some((p, _)) = &snap.hit_path {
                            let s = p.to_string_lossy().into_owned();
                            let _ = std::thread::spawn(move || {
                                shell_execute_sync(&s, None, Some("properties"));
                            });
                        }
                    }
                    DM_VIEW_LARGE => {
                        state.icon_size = IconSize::Large;
                        state.reload_items();
                    }
                    DM_VIEW_MED => {
                        state.icon_size = IconSize::Medium;
                        state.reload_items();
                    }
                    DM_VIEW_SMALL => {
                        state.icon_size = IconSize::Small;
                        state.reload_items();
                    }
                    DM_SORT_NAME => state.sort_items(0),
                    DM_SORT_DATE => state.sort_items(1),
                    DM_SORT_TYPE => state.sort_items(2),
                    DM_REFRESH => {
                        state.reload_wallpaper();
                        state.reload_items();
                    }
                    DM_PASTE if !snap.preview => state.paste_into_desktop(),
                    DM_NEW_FOLDER if !snap.preview => {
                        create_desktop_entry(true, state.tx.clone(), hwnd.0 as isize);
                    }
                    DM_NEW_TEXT if !snap.preview => {
                        create_desktop_entry(false, state.tx.clone(), hwnd.0 as isize);
                    }
                    DM_TERMINAL if !snap.preview => launch_async("wt.exe".into(), None, None),
                    DM_DISPLAY if !snap.preview => launch_async("ms-settings:display".into(), None, None),
                    DM_PERSONALIZE if !snap.preview => launch_async("ms-settings:personalization".into(), None, None),
                    _ => {}
                }
            }
        }
        return LRESULT(0);
    }

    // Handle OLE drag-out when dragging desktop icons onto another window (outside `&mut` borrow).
    if msg == WM_MOUSEMOVE {
        let ole_drag_paths = {
            let state = &mut *ptr;
            let s = state.scale();
            let x = (lp.0 as i16) as f32 / s;
            let y = ((lp.0 >> 16) as i16) as f32 / s;
            if state.dragging_id.is_some() {
                state.drag_cur = (x, y);
                let dist = (x - state.drag_start.0).hypot(y - state.drag_start.1);
                if dist > 6.0 {
                    state.drag_moved = true;
                    // If pointer is over another window (e.g. Kimpor Explorer) in real shell mode,
                    // seamlessly escalate to OLE DoDragDrop!
                    if !state.preview {
                        let mut pt = POINT::default();
                        if GetCursorPos(&mut pt).is_ok() {
                            let under = WindowFromPoint(pt);
                            let root = GetAncestor(under, GA_ROOT);
                            if !root.is_invalid() && root != hwnd {
                                let paths = state.selected_paths();
                                state.dragging_id = None;
                                state.drag_moved = false;
                                let _ = ReleaseCapture();
                                state.invalidate();
                                Some(paths)
                            } else {
                                state.invalidate();
                                None
                            }
                        } else {
                            state.invalidate();
                            None
                        }
                    } else {
                        state.invalidate();
                        None
                    }
                } else {
                    None
                }
            } else if let Some((x0, y0, _, _)) = state.rubber_band {
                state.rubber_band = Some((x0, y0, x, y));
                let rr = rect_f(x0.min(x), y0.min(y), x0.max(x), y0.max(y));
                state.selected.clear();
                for item in &state.items {
                    let cr = state.cell_rect(item.grid);
                    if cr.left < rr.right
                        && cr.right > rr.left
                        && cr.top < rr.bottom
                        && cr.bottom > rr.top
                    {
                        state.selected.insert(item.data.id.clone());
                    }
                }
                state.invalidate();
                None
            } else {
                let h = state.hit_test_id(x, y);
                if h != state.hover_id {
                    state.hover_id = h;
                    state.invalidate();
                }
                None
            }
        };
        if let Some(paths) = ole_drag_paths {
            start_ole_drag_out(&paths);
        }
        return LRESULT(0);
    }

    let state = &mut *ptr;
    match msg {
        WM_WINDOWPOSCHANGING if !state.preview => {
            let wp_info = &mut *(lp.0 as *mut WINDOWPOS);
            wp_info.hwndInsertAfter = HWND_BOTTOM;
            wp_info.flags &= !SWP_NOZORDER;
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_SIZE => {
            let w = (lp.0 & 0xFFFF) as u32;
            let h = ((lp.0 >> 16) & 0xFFFF) as u32;
            state.resize(w, h);
            LRESULT(0)
        }
        WM_DPICHANGED => {
            state.dpi = (wp.0 & 0xFFFF) as u32;
            state.invalidate();
            LRESULT(0)
        }
        WM_PAINT => {
            state.paint();
            let _ = ValidateRect(Some(hwnd), None);
            LRESULT(0)
        }
        WM_DESKTOP_DATA => {
            state.drain_worker();
            LRESULT(0)
        }
        WM_DESKTOP_DIR_CHANGED => {
            state.reload_items();
            LRESULT(0)
        }
        WM_DESKTOP_COMMIT_RENAME => {
            state.commit_inline_rename();
            LRESULT(0)
        }
        WM_DESKTOP_CANCEL_RENAME => {
            state.cancel_inline_rename();
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            state.cancel_inline_rename();
            let _ = SetFocus(Some(hwnd));
            let s = state.scale();
            let x = (lp.0 as i16) as f32 / s;
            let y = ((lp.0 >> 16) as i16) as f32 / s;
            let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
            let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;

            if let Some(hit_id) = state.hit_test_id(x, y) {
                state.pending_collapse_id = None;
                if ctrl {
                    if !state.selected.remove(&hit_id) {
                        state.selected.insert(hit_id.clone());
                    }
                } else if shift {
                    let a_idx = state
                        .anchor_id
                        .as_deref()
                        .and_then(|id| state.find_by_id(id))
                        .unwrap_or(0);
                    let h_idx = state.find_by_id(&hit_id).unwrap_or(a_idx);
                    let (lo, hi) = (a_idx.min(h_idx), a_idx.max(h_idx));
                    state.selected.clear();
                    for item in &state.items[lo..=hi] {
                        state.selected.insert(item.data.id.clone());
                    }
                } else if !state.selected.contains(&hit_id) {
                    state.selected.clear();
                    state.selected.insert(hit_id.clone());
                } else if state.selected.len() > 1 {
                    // Defer collapsing multi-selection until mouse-up without drag so multi-drag works.
                    state.pending_collapse_id = Some(hit_id.clone());
                }
                state.anchor_id = Some(hit_id.clone());
                state.dragging_id = Some(hit_id);
                state.drag_start = (x, y);
                state.drag_cur = (x, y);
                state.drag_moved = false;
                let _ = SetCapture(hwnd);
            } else {
                state.pending_collapse_id = None;
                if !ctrl {
                    state.selected.clear();
                }
                state.rubber_band = Some((x, y, x, y));
                let _ = SetCapture(hwnd);
            }
            state.invalidate();
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let _ = ReleaseCapture();
            let pending = state.pending_collapse_id.take();
            if let Some(drag_id) = state.dragging_id.take() {
                if state.drag_moved {
                    let target = state.pixel_to_cell(state.drag_cur.0, state.drag_cur.1);
                    let occupied = state
                        .items
                        .iter()
                        .any(|it| it.data.id != drag_id && it.grid == target);
                    if !occupied {
                        if let Some(item) = state.items.iter_mut().find(|i| i.data.id == drag_id) {
                            item.grid = target;
                            state.saved_positions.insert(item.data.id.clone(), target);
                            if !state.preview {
                                save_layout(&state.config_dir, &state.saved_positions);
                            }
                        }
                    }
                } else {
                    apply_desktop_click_collapse(&mut state.selected, pending, false);
                }
                state.drag_moved = false;
                state.invalidate();
            }
            if state.rubber_band.take().is_some() {
                state.invalidate();
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let s = state.scale();
            let x = (lp.0 as i16) as f32 / s;
            let y = ((lp.0 >> 16) as i16) as f32 / s;
            if let Some(hit_id) = state.hit_test_id(x, y) {
                if let Some(i) = state.find_by_id(&hit_id) {
                    let (p, d) = (state.items[i].data.path.clone(), state.items[i].data.is_dir);
                    state.open_path(&p, d);
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            state.on_key_down(wp.0 as u16);
            LRESULT(0)
        }
        WM_CLOSE if state.preview => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        WM_CLOSE => LRESULT(0),
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn drop_effect_format() -> u32 {
    unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) }
}

fn set_clipboard_files(hwnd: HWND, paths: &[PathBuf], is_cut: bool) -> bool {
    if paths.is_empty() {
        return false;
    }
    let mut wide_list: Vec<u16> = Vec::new();
    for p in paths {
        wide_list.extend(OsStr::new(p).encode_wide());
        wide_list.push(0);
    }
    wide_list.push(0);
    let header_size = std::mem::size_of::<DROPFILES>();
    let total_bytes = header_size + wide_list.len() * 2;
    unsafe {
        if OpenClipboard(Some(hwnd)).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let ok = (|| -> bool {
            let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, total_bytes) else {
                return false;
            };
            let ptr = GlobalLock(hmem);
            if ptr.is_null() {
                return false;
            }
            let df = DROPFILES {
                pFiles: header_size as u32,
                pt: POINT { x: 0, y: 0 },
                fNC: false.into(),
                fWide: true.into(),
            };
            std::ptr::copy_nonoverlapping(
                &df as *const DROPFILES as *const u8,
                ptr.cast::<u8>(),
                header_size,
            );
            std::ptr::copy_nonoverlapping(
                wide_list.as_ptr().cast::<u8>(),
                ptr.cast::<u8>().add(header_size),
                wide_list.len() * 2,
            );
            let _ = GlobalUnlock(hmem);
            if SetClipboardData(CF_HDROP.0 as u32, Some(HANDLE(hmem.0))).is_err() {
                return false;
            }
            let fmt = drop_effect_format();
            if fmt != 0 {
                if let Ok(heff) = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, 4) {
                    let eptr = GlobalLock(heff);
                    if !eptr.is_null() {
                        *(eptr.cast::<u32>()) = if is_cut {
                            DROPEFFECT_MOVE.0
                        } else {
                            DROPEFFECT_COPY.0
                        };
                        let _ = GlobalUnlock(heff);
                        let _ = SetClipboardData(fmt, Some(HANDLE(heff.0)));
                    }
                }
            }
            true
        })();
        let _ = CloseClipboard();
        ok
    }
}

fn get_clipboard_files(hwnd: HWND) -> Option<(Vec<PathBuf>, bool)> {
    unsafe {
        if IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_err() {
            return None;
        }
        if OpenClipboard(Some(hwnd)).is_err() {
            return None;
        }
        let result = (|| -> Option<(Vec<PathBuf>, bool)> {
            let h = GetClipboardData(CF_HDROP.0 as u32).ok()?;
            let hdrop = HDROP(h.0);
            let count = DragQueryFileW(hdrop, u32::MAX, None);
            if count == 0 {
                return None;
            }
            let mut paths = Vec::with_capacity(count as usize);
            for i in 0..count {
                let len = DragQueryFileW(hdrop, i, None);
                if len > 0 {
                    let mut buf = vec![0u16; len as usize + 1];
                    let got = DragQueryFileW(hdrop, i, Some(&mut buf));
                    if got > 0 {
                        paths.push(PathBuf::from(String::from_utf16_lossy(&buf[..got as usize])));
                    }
                }
            }
            if paths.is_empty() {
                return None;
            }
            let mut is_cut = false;
            let fmt = drop_effect_format();
            if fmt != 0 && IsClipboardFormatAvailable(fmt).is_ok() {
                if let Ok(heff) = GetClipboardData(fmt) {
                    let ptr = GlobalLock(HGLOBAL(heff.0));
                    if !ptr.is_null() {
                        let eff = *(ptr.cast::<u32>());
                        is_cut =
                            (eff & DROPEFFECT_MOVE.0) != 0 && (eff & DROPEFFECT_COPY.0) == 0;
                        let _ = GlobalUnlock(HGLOBAL(heff.0));
                    }
                }
            }
            Some((paths, is_cut))
        })();
        let _ = CloseClipboard();
        result
    }
}

fn has_clipboard_files() -> bool {
    unsafe { IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_ok() }
}

fn draw_wallpaper(
    rt: &ID2D1HwndRenderTarget,
    bmp: &ID2D1Bitmap,
    iw: f32,
    ih: f32,
    dw: f32,
    dh: f32,
    style: WallpaperStyle,
) {
    if iw <= 0.0 || ih <= 0.0 || dw <= 0.0 || dh <= 0.0 {
        return;
    }
    unsafe {
        match style {
            WallpaperStyle::Stretch => {
                let dst = rect_f(0.0, 0.0, dw, dh);
                rt.DrawBitmap(bmp, Some(&dst), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
            }
            WallpaperStyle::Fit => {
                let scale = (dw / iw).min(dh / ih);
                let (w, h) = (iw * scale, ih * scale);
                let dst = rect_f((dw - w) * 0.5, (dh - h) * 0.5, (dw + w) * 0.5, (dh + h) * 0.5);
                rt.DrawBitmap(bmp, Some(&dst), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
            }
            WallpaperStyle::Center => {
                let dst = rect_f((dw - iw) * 0.5, (dh - ih) * 0.5, (dw + iw) * 0.5, (dh + ih) * 0.5);
                rt.DrawBitmap(bmp, Some(&dst), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
            }
            WallpaperStyle::Tile => {
                let mut y = 0.0;
                while y < dh {
                    let mut x = 0.0;
                    while x < dw {
                        let dst = rect_f(x, y, x + iw, y + ih);
                        rt.DrawBitmap(
                            bmp,
                            Some(&dst),
                            1.0,
                            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                            None,
                        );
                        x += iw;
                    }
                    y += ih;
                }
            }
            WallpaperStyle::Fill => {
                let scale = (dw / iw).max(dh / ih);
                let (w, h) = (iw * scale, ih * scale);
                let dst = rect_f((dw - w) * 0.5, (dh - h) * 0.5, (dw + w) * 0.5, (dh + h) * 0.5);
                rt.DrawBitmap(bmp, Some(&dst), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
            }
        }
    }
}

fn average_wallpaper_rgb(bgra: &[u8]) -> Option<(u8, u8, u8)> {
    let pixels = bgra.len() / 4;
    if pixels == 0 {
        return None;
    }
    let step = (pixels / 4096).max(1);
    let (mut sr, mut sg, mut sb, mut n) = (0u64, 0u64, 0u64, 0u64);
    let mut i = 0usize;
    while i < pixels {
        let off = i * 4;
        sb += bgra[off] as u64;
        sg += bgra[off + 1] as u64;
        sr += bgra[off + 2] as u64;
        n += 1;
        i += step;
    }
    (n > 0).then(|| ((sr / n) as u8, (sg / n) as u8, (sb / n) as u8))
}

fn load_wallpaper_async() -> WallpaperData {
    let bg_color = read_desktop_bg_color();
    let style = read_wallpaper_style();
    let mut path_buf = [0u16; 1024];
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETDESKWALLPAPER,
            path_buf.len() as u32,
            Some(path_buf.as_mut_ptr().cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
    };
    if ok {
        let len = path_buf.iter().position(|&c| c == 0).unwrap_or(0);
        let path = String::from_utf16_lossy(&path_buf[..len]);
        if !path.is_empty() && Path::new(&path).is_file() {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            let decoded = D2d::decode_image_file(&path);
            unsafe { CoUninitialize() };
            if let Ok((width, height, bgra)) = decoded {
                return WallpaperData {
                    width,
                    height,
                    bgra,
                    style,
                    bg_color,
                };
            }
        }
    }
    WallpaperData {
        width: 0,
        height: 0,
        bgra: Vec::new(),
        style,
        bg_color,
    }
}

fn read_hkcu_string(subkey: PCWSTR, name: PCWSTR) -> Option<String> {
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey, Some(0), KEY_QUERY_VALUE, &mut key)
            != ERROR_SUCCESS
        {
            return None;
        }
        let mut size = 0u32;
        let mut kind = REG_VALUE_TYPE::default();
        if RegQueryValueExW(key, name, None, Some(&mut kind), None, Some(&mut size))
            != ERROR_SUCCESS
            || size < 2
        {
            let _ = RegCloseKey(key);
            return None;
        }
        let mut buf = vec![0u16; (size as usize + 1) / 2];
        let mut cap = (buf.len() * 2) as u32;
        let ok = RegQueryValueExW(
            key,
            name,
            None,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut cap),
        ) == ERROR_SUCCESS;
        let _ = RegCloseKey(key);
        if !ok {
            return None;
        }
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..len]))
    }
}

fn read_desktop_bg_color() -> D2D1_COLOR_F {
    if let Some(s) = read_hkcu_string(w!(r"Control Panel\Colors"), w!("Background")) {
        let nums: Vec<u8> = s
            .split_whitespace()
            .filter_map(|p| p.parse::<u8>().ok())
            .collect();
        if nums.len() == 3 {
            return rgba(nums[0], nums[1], nums[2], 1.0);
        }
    }
    rgba(16, 32, 56, 1.0)
}

fn read_wallpaper_style() -> WallpaperStyle {
    let tile = read_hkcu_string(w!(r"Control Panel\Desktop"), w!("TileWallpaper")).as_deref()
        == Some("1");
    if tile {
        return WallpaperStyle::Tile;
    }
    match read_hkcu_string(w!(r"Control Panel\Desktop"), w!("WallpaperStyle")).as_deref() {
        Some("0") => WallpaperStyle::Center,
        Some("2") => WallpaperStyle::Stretch,
        Some("6") => WallpaperStyle::Fit,
        _ => WallpaperStyle::Fill,
    }
}

fn user_desktop_dir() -> Option<PathBuf> {
    unsafe {
        SHGetKnownFolderPath(&FOLDERID_Desktop, KF_FLAG_DEFAULT, None)
            .ok()
            .and_then(|p| take_pwstr(p))
            .map(PathBuf::from)
    }
}

fn desktop_directories() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for id in [&FOLDERID_Desktop, &FOLDERID_PublicDesktop] {
        let p = unsafe {
            SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None)
                .ok()
                .and_then(|s| take_pwstr(s))
                .map(PathBuf::from)
        };
        if let Some(d) = p {
            if d.is_dir() && !dirs.contains(&d) {
                dirs.push(d);
            }
        }
    }
    dirs
}

fn enumerate_desktop_items(icon_px: i32) -> Vec<DesktopItemData> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
    }
    let mut out = Vec::new();
    let mut seen_ids = HashSet::new();
    for dir in desktop_directories() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            if file_name.eq_ignore_ascii_case("desktop.ini") {
                continue;
            }
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            use std::os::windows::fs::MetadataExt;
            let attrs = meta.file_attributes();
            if (attrs & (FILE_ATTRIBUTE_HIDDEN.0 | FILE_ATTRIBUTE_SYSTEM.0)) != 0 {
                continue;
            }
            let id = path_identity(&path);
            if !seen_ids.insert(id.clone()) {
                continue;
            }
            let display = if file_name.to_lowercase().ends_with(".lnk")
                || file_name.to_lowercase().ends_with(".url")
            {
                path.file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| file_name.to_string())
            } else {
                file_name.to_string()
            };
            let modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            let icon = extract_shell_icon(&path.to_string_lossy(), icon_px);
            out.push(DesktopItemData {
                id,
                name: display,
                path,
                is_dir: meta.is_dir(),
                modified,
                icon,
            });
        }
    }
    unsafe { CoUninitialize() };
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    out
}

fn create_desktop_entry(is_folder: bool, tx: Sender<WorkerMsg>, hwnd_raw: isize) {
    let Some(dir) = user_desktop_dir() else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("desktop-new".into())
        .stack_size(128 << 10)
        .spawn(move || {
            if let Err(e) = create_unique_desktop_entry(&dir, is_folder) {
                send_op_error(&tx, hwnd_raw, e);
            }
        });
}

fn copy_text_to_clipboard(text: &str) {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = wide.len() * 2;
    unsafe {
        if OpenClipboard(None).is_ok() {
            let _ = EmptyClipboard();
            if let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, bytes) {
                let dst = GlobalLock(hmem);
                if !dst.is_null() {
                    std::ptr::copy_nonoverlapping(
                        wide.as_ptr().cast::<u8>(),
                        dst.cast::<u8>(),
                        bytes,
                    );
                    let _ = GlobalUnlock(hmem);
                    let _ = SetClipboardData(13 /* CF_UNICODETEXT */, Some(HANDLE(hmem.0)));
                }
            }
            let _ = CloseClipboard();
        }
    }
}

fn load_layout(config_dir: &Path) -> HashMap<String, (i32, i32)> {
    let mut map = HashMap::new();
    let Ok(text) = std::fs::read_to_string(config_dir.join("desktop-layout.ini")) else {
        return map;
    };
    for line in text.lines() {
        let mut parts = line.split('\t');
        let (Some(id), Some(c), Some(r)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        if let (Ok(c), Ok(r)) = (c.parse::<i32>(), r.parse::<i32>()) {
            map.insert(id.to_string(), (c, r));
        }
    }
    map
}

fn save_layout(config_dir: &Path, map: &HashMap<String, (i32, i32)>) {
    let _ = std::fs::create_dir_all(config_dir);
    let mut lines: Vec<String> = map
        .iter()
        .map(|(k, (c, r))| format!("{k}\t{c}\t{r}\n"))
        .collect();
    lines.sort();
    let _ = std::fs::write(config_dir.join("desktop-layout.ini"), lines.concat());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_selection_survives_insertions_reordering_and_deletions() {
        let a = path_identity(Path::new(r"C:\Users\Por\Desktop\A.txt"));
        let b = path_identity(Path::new(r"C:\Users\Por\Desktop\B.txt"));
        let c = path_identity(Path::new(r"C:\Users\Por\Desktop\C.txt"));
        let new_first = path_identity(Path::new(r"C:\Users\Por\Desktop\0_New.txt"));

        let mut selected: HashSet<String> = [b.clone()].into_iter().collect();

        // A new item is inserted at index 0 and A is deleted; selection MUST stay strictly on B!
        retain_existing_selection(&mut selected, &[new_first.clone(), b.clone(), c.clone()]);
        assert_eq!(selected.len(), 1);
        assert!(selected.contains(&b));
        assert!(!selected.contains(&new_first));
        assert!(!selected.contains(&a));

        // If B itself is deleted externally, selection becomes empty (never shifts to C!).
        retain_existing_selection(&mut selected, &[new_first, c]);
        assert!(selected.is_empty());
    }

    #[test]
    fn plain_click_collapses_multi_selection_only_when_not_dragged() {
        let a = path_identity(Path::new(r"C:\Desktop\A.txt"));
        let b = path_identity(Path::new(r"C:\Desktop\B.txt"));
        let mut selected: HashSet<String> = [a.clone(), b.clone()].into_iter().collect();

        // Dragging preserves multi-selection.
        apply_desktop_click_collapse(&mut selected, Some(a.clone()), true);
        assert_eq!(selected.len(), 2);

        // Plain click without drag collapses to just the clicked item.
        apply_desktop_click_collapse(&mut selected, Some(a.clone()), false);
        assert_eq!(selected.len(), 1);
        assert!(selected.contains(&a));
        assert!(!selected.contains(&b));
    }

    #[test]
    fn drop_effect_respects_allowed_mask_and_modifiers() {
        let copy_and_move = DROPEFFECT_COPY | DROPEFFECT_MOVE;
        // Same-drive defaults to MOVE when allowed.
        assert_eq!(choose_drop_effect(copy_and_move, false, false, true), DROPEFFECT_MOVE);
        // Same-drive MUST fall back to COPY when source only allows COPY (S4)!
        assert_eq!(choose_drop_effect(DROPEFFECT_COPY, false, false, true), DROPEFFECT_COPY);
        // Cross-drive defaults to COPY when allowed, or MOVE if only MOVE allowed.
        assert_eq!(choose_drop_effect(copy_and_move, false, false, false), DROPEFFECT_COPY);
        assert_eq!(choose_drop_effect(DROPEFFECT_MOVE, false, false, false), DROPEFFECT_MOVE);
        // Ctrl forces COPY (NONE if COPY disallowed); Shift forces MOVE (NONE if MOVE disallowed).
        assert_eq!(choose_drop_effect(copy_and_move, true, false, true), DROPEFFECT_COPY);
        assert_eq!(choose_drop_effect(DROPEFFECT_MOVE, true, false, true), DROPEFFECT_NONE);
        assert_eq!(choose_drop_effect(copy_and_move, false, true, false), DROPEFFECT_MOVE);
        assert_eq!(choose_drop_effect(DROPEFFECT_COPY, false, true, false), DROPEFFECT_NONE);
        // Nothing allowed -> NONE.
        assert_eq!(choose_drop_effect(DROPEFFECT_NONE, false, false, true), DROPEFFECT_NONE);
    }

    #[test]
    fn new_text_document_uses_create_new_and_never_truncates_existing_files() {
        let dir = std::env::temp_dir().join(format!("kimpor-s5-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let existing = dir.join("New Text Document.txt");
        std::fs::write(&existing, b"precious user notes").unwrap();

        let created = create_unique_desktop_entry(&dir, false).expect("must create unique file");
        assert_eq!(created, dir.join("New Text Document (1).txt"));
        assert_eq!(
            std::fs::read(&existing).unwrap(),
            b"precious user notes",
            "existing file MUST NOT be truncated (S5)"
        );
        assert!(created.is_file());

        let folder1 = create_unique_desktop_entry(&dir, true).unwrap();
        let folder2 = create_unique_desktop_entry(&dir, true).unwrap();
        assert_eq!(folder1, dir.join("New folder"));
        assert_eq!(folder2, dir.join("New folder (1)"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
