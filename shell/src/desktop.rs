//! Direct2D + DirectWrite desktop window: wallpaper, User + Public Desktop icons,
//! grid drag-reposition, external file drop, keyboard navigation, and right-click context menus.
//!
//! All disk enumeration, WIC wallpaper decoding, icon extraction, and file operations run off
//! the UI thread. In `--preview` mode the desktop runs in an ordinary overlapped window and
//! never mutates the real Desktop folder or system z-order.

use crate::d2d::{
    bitmap_from_bgra, create_hwnd_target_from, draw_text, fill_rect, fill_rounded, rect_f,
    stroke_rounded, D2d,
};
use crate::theme::{rgba, Theme};
use crate::util::{extract_shell_icon, launch_async, open_folder, shell_execute_sync, take_pwstr, RgbaIcon};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use windows::core::{w, HSTRING, PCWSTR};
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
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_APARTMENTTHREADED,
    COINIT_DISABLE_OLE1DDE, COINIT_MULTITHREADED,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::*;
use windows::Win32::System::Threading::WaitForSingleObject;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, VK_CONTROL, VK_DELETE, VK_DOWN, VK_F5,
    VK_LEFT, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_UP,
};
use windows::Win32::UI::Shell::{
    DragAcceptFiles, DragFinish, DragQueryFileW, FileOperation, IFileOperation, IShellItem,
    SHCreateItemFromParsingName, SHGetKnownFolderPath, FOLDERID_Desktop, FOLDERID_PublicDesktop,
    FOF_ALLOWUNDO, HDROP, KF_FLAG_DEFAULT,
};
use windows::Win32::UI::WindowsAndMessaging::*;

pub const WM_DESKTOP_DATA: u32 = WM_APP + 30;
pub const WM_DESKTOP_DIR_CHANGED: u32 = WM_APP + 31;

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
    name: String,
    path: PathBuf,
    is_dir: bool,
    modified: u64,
    icon: Option<RgbaIcon>,
}

enum WorkerMsg {
    Wallpaper(WallpaperData),
    Items(Vec<DesktopItemData>),
}

struct DesktopItem {
    data: DesktopItemData,
    grid: (i32, i32),
    bitmap: Option<ID2D1Bitmap>,
}

pub struct DesktopWindow {
    pub hwnd: HWND,
    preview: bool,
    config_dir: PathBuf,
    theme: Theme,
    factory: ID2D1Factory1,
    rt: Option<ID2D1HwndRenderTarget>,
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
    selected: HashSet<usize>,
    hover: Option<usize>,
    anchor: Option<usize>,

    // Drag / rubber-band state
    dragging_item: Option<usize>,
    drag_start: (f32, f32),
    drag_cur: (f32, f32),
    drag_moved: bool,
    rubber_band: Option<(f32, f32, f32, f32)>,

    rx: Receiver<WorkerMsg>,
    tx: Sender<WorkerMsg>,
}

impl DesktopWindow {
    pub fn create(
        d2d: &D2d,
        preview: bool,
        bounds: RECT,
        work_bottom_inset: f32,
        config_dir: PathBuf,
        theme: Theme,
    ) -> windows::core::Result<Box<Self>> {
        let (tx, rx) = mpsc::channel();
        let saved_positions = load_layout(&config_dir);
        let mut state = Box::new(Self {
            hwnd: HWND::default(),
            preview,
            config_dir,
            theme,
            factory: d2d.factory.clone(),
            rt: None,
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
            hover: None,
            anchor: None,
            dragging_item: None,
            drag_start: (0.0, 0.0),
            drag_cur: (0.0, 0.0),
            drag_moved: false,
            rubber_band: None,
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
                DragAcceptFiles(hwnd, true);
            } else {
                crate::theme::apply_dwm_style(hwnd, theme.is_dark, true);
            }
        }

        state.rt = d2d
            .create_hwnd_target(state.hwnd, state.width, state.height)
            .ok();
        state.reload_wallpaper();
        state.reload_items();
        state.start_directory_watchers();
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
        let _ = std::thread::Builder::new()
            .name("desktop-wallpaper".into())
            .stack_size(256 << 10)
            .spawn(move || {
                let data = load_wallpaper_async();
                if let Some((r, g, b)) = average_wallpaper_rgb(&data.bgra) {
                    let _ = std::fs::create_dir_all(&cfg_dir);
                    let _ = std::fs::write(cfg_dir.join("desktop-colour.txt"), format!("{r} {g} {b}\n"));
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
        let icon_px = ((self.icon_size.icon_dip() * self.dpi as f32 / 96.0).round() as i32).clamp(24, 96);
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
            if let Some(&pos) = self.saved_positions.get(&data.name) {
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
        self.items = built;
        self.selected.retain(|&i| i < self.items.len());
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

    fn hit_test(&self, x: f32, y: f32) -> Option<usize> {
        for (i, item) in self.items.iter().enumerate() {
            let r = self.cell_rect(item.grid);
            if x >= r.left && x <= r.right && y >= r.top && y <= r.bottom {
                return Some(i);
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
            if let Ok(rt) = create_hwnd_target_from(&self.factory, self.hwnd, self.width, self.height) {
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
            return;
        };
        let dpi = self.dpi.max(96) as f32;
        let (w_dip, h_dip) = self.dip_size();
        unsafe {
            rt.SetDpi(dpi, dpi);
            rt.BeginDraw();
            rt.Clear(Some(&self.bg_color));

            // 1. Wallpaper
            if let (Some(bmp), Some(wp)) = (&self.wallpaper_bmp, &self.wallpaper_raw) {
                draw_wallpaper(&rt, bmp, wp.width as f32, wp.height as f32, w_dip, h_dip, wp.style);
            }

            // 2. Desktop icons
            let icon_sz = self.icon_size.icon_dip();
            for (i, item) in self.items.iter().enumerate() {
                let mut r = self.cell_rect(item.grid);
                if self.drag_moved && self.dragging_item == Some(i) {
                    let dx = self.drag_cur.0 - self.drag_start.0;
                    let dy = self.drag_cur.1 - self.drag_start.1;
                    r = rect_f(r.left + dx, r.top + dy, r.right + dx, r.bottom + dy);
                }

                let is_sel = self.selected.contains(&i);
                let is_hov = self.hover == Some(i);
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
                    let label_rect = rect_f(r.left + 3.0, icon_rect.bottom + 4.0, r.right - 3.0, r.bottom - 2.0);
                    let shadow_rect = rect_f(
                        label_rect.left + 1.0,
                        label_rect.top + 1.0,
                        label_rect.right + 1.0,
                        label_rect.bottom + 1.0,
                    );
                    draw_text(&rt, fmt, &item.data.name, shadow_rect, rgba(0, 0, 0, 0.78));
                    draw_text(&rt, fmt, &item.data.name, label_rect, rgba(255, 255, 255, 0.98));
                }
            }

            // 3. Rubber-band selection rectangle
            if let Some((x0, y0, x1, y1)) = self.rubber_band {
                let rr = rect_f(x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1));
                fill_rect(&rt, rr, self.theme.selection_fill);
                stroke_rounded(&rt, rr, 1.0, 1.0, self.theme.selection_border);
            }

            if rt.EndDraw(None, None) == Err(D2DERR_RECREATE_TARGET.into()) {
                self.rt = None;
                self.wallpaper_bmp = None;
                for item in &mut self.items {
                    item.bitmap = None;
                }
            }
        }
    }

    fn open_item(&self, idx: usize) {
        let Some(item) = self.items.get(idx) else {
            return;
        };
        let path_str = item.data.path.to_string_lossy().into_owned();
        if item.data.is_dir {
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
            1 => self.items.sort_by(|a, b| b.data.modified.cmp(&a.data.modified)),
            2 => self.items.sort_by(|a, b| {
                b.data.is_dir.cmp(&a.data.is_dir).then_with(|| {
                    a.data
                        .path
                        .extension()
                        .cmp(&b.data.path.extension())
                        .then_with(|| a.data.name.to_lowercase().cmp(&b.data.name.to_lowercase()))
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
            self.saved_positions.insert(item.data.name.clone(), item.grid);
        }
        save_layout(&self.config_dir, &self.saved_positions);
        self.invalidate();
    }

    fn show_context_menu(&mut self, screen_pt: POINT, hit: Option<usize>) {
        unsafe {
            let Ok(menu) = CreatePopupMenu() else { return };
            const ID_OPEN: usize = 1001;
            const ID_OPEN_KIMPOR: usize = 1002;
            const ID_COPY_PATH: usize = 1003;
            const ID_DELETE: usize = 1004;
            const ID_PROPS: usize = 1005;
            const ID_VIEW_LARGE: usize = 2001;
            const ID_VIEW_MED: usize = 2002;
            const ID_VIEW_SMALL: usize = 2003;
            const ID_SORT_NAME: usize = 2010;
            const ID_SORT_DATE: usize = 2011;
            const ID_SORT_TYPE: usize = 2012;
            const ID_REFRESH: usize = 2020;
            const ID_NEW_FOLDER: usize = 2030;
            const ID_NEW_TEXT: usize = 2031;
            const ID_TERMINAL: usize = 2040;
            const ID_DISPLAY: usize = 2041;
            const ID_PERSONALIZE: usize = 2042;

            if let Some(idx) = hit {
                let is_dir = self.items.get(idx).is_some_and(|i| i.data.is_dir);
                let _ = AppendMenuW(menu, MF_STRING, ID_OPEN, w!("Open"));
                if is_dir {
                    let _ = AppendMenuW(menu, MF_STRING, ID_OPEN_KIMPOR, w!("Open in Kimpor Explorer"));
                }
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                let _ = AppendMenuW(menu, MF_STRING, ID_COPY_PATH, w!("Copy path"));
                if !self.preview {
                    let _ = AppendMenuW(menu, MF_STRING, ID_DELETE, w!("Delete (Recycle Bin)"));
                }
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                let _ = AppendMenuW(menu, MF_STRING, ID_PROPS, w!("Properties"));
            } else {
                let chk = |active: bool| {
                    if active {
                        MF_STRING | MF_CHECKED
                    } else {
                        MF_STRING
                    }
                };
                let _ = AppendMenuW(menu, chk(self.icon_size == IconSize::Large), ID_VIEW_LARGE, w!("Large icons"));
                let _ = AppendMenuW(menu, chk(self.icon_size == IconSize::Medium), ID_VIEW_MED, w!("Medium icons"));
                let _ = AppendMenuW(menu, chk(self.icon_size == IconSize::Small), ID_VIEW_SMALL, w!("Small icons"));
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                let _ = AppendMenuW(menu, MF_STRING, ID_SORT_NAME, w!("Sort by Name"));
                let _ = AppendMenuW(menu, MF_STRING, ID_SORT_DATE, w!("Sort by Date modified"));
                let _ = AppendMenuW(menu, MF_STRING, ID_SORT_TYPE, w!("Sort by Type"));
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                let _ = AppendMenuW(menu, MF_STRING, ID_REFRESH, w!("Refresh"));
                if !self.preview {
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                    let _ = AppendMenuW(menu, MF_STRING, ID_NEW_FOLDER, w!("New folder"));
                    let _ = AppendMenuW(menu, MF_STRING, ID_NEW_TEXT, w!("New text document"));
                }
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                let _ = AppendMenuW(menu, MF_STRING, ID_TERMINAL, w!("Open in Terminal"));
                let _ = AppendMenuW(menu, MF_STRING, ID_DISPLAY, w!("Display settings"));
                let _ = AppendMenuW(menu, MF_STRING, ID_PERSONALIZE, w!("Personalize"));
            }

            let _ = SetForegroundWindow(self.hwnd);
            let cmd = TrackPopupMenu(
                menu,
                TPM_RIGHTBUTTON | TPM_RETURNCMD,
                screen_pt.x,
                screen_pt.y,
                None,
                self.hwnd,
                None,
            );
            let _ = DestroyMenu(menu);

            match cmd.0 as usize {
                ID_OPEN => {
                    if let Some(i) = hit {
                        self.open_item(i);
                    }
                }
                ID_OPEN_KIMPOR => {
                    if let Some(item) = hit.and_then(|i| self.items.get(i)) {
                        open_folder(Some(&item.data.path.to_string_lossy()), true);
                    }
                }
                ID_COPY_PATH => {
                    if let Some(item) = hit.and_then(|i| self.items.get(i)) {
                        copy_text_to_clipboard(&item.data.path.to_string_lossy());
                    }
                }
                ID_DELETE if !self.preview => self.delete_selected(false),
                ID_PROPS => {
                    if let Some(item) = hit.and_then(|i| self.items.get(i)) {
                        let p = item.data.path.to_string_lossy().into_owned();
                        let _ = std::thread::spawn(move || {
                            shell_execute_sync(&p, None, Some("properties"));
                        });
                    }
                }
                ID_VIEW_LARGE => {
                    self.icon_size = IconSize::Large;
                    self.reload_items();
                }
                ID_VIEW_MED => {
                    self.icon_size = IconSize::Medium;
                    self.reload_items();
                }
                ID_VIEW_SMALL => {
                    self.icon_size = IconSize::Small;
                    self.reload_items();
                }
                ID_SORT_NAME => self.sort_items(0),
                ID_SORT_DATE => self.sort_items(1),
                ID_SORT_TYPE => self.sort_items(2),
                ID_REFRESH => {
                    self.reload_wallpaper();
                    self.reload_items();
                }
                ID_NEW_FOLDER if !self.preview => create_desktop_entry(true),
                ID_NEW_TEXT if !self.preview => create_desktop_entry(false),
                ID_TERMINAL => launch_async("wt.exe".into(), None, None),
                ID_DISPLAY => launch_async("ms-settings:display".into(), None, None),
                ID_PERSONALIZE => launch_async("ms-settings:personalization".into(), None, None),
                _ => {}
            }
        }
    }

    fn delete_selected(&self, permanent: bool) {
        if self.preview || self.selected.is_empty() {
            return;
        }
        let paths: Vec<PathBuf> = self
            .selected
            .iter()
            .filter_map(|&i| self.items.get(i).map(|it| it.data.path.clone()))
            .collect();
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
                    Some(self.hwnd),
                    &prompt,
                    w!("Delete permanently"),
                    MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
                )
            };
            if res != IDYES {
                return;
            }
        }
        let _ = std::thread::Builder::new()
            .name("desktop-delete".into())
            .stack_size(256 << 10)
            .spawn(move || unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
                if let Ok(op) =
                    CoCreateInstance::<_, IFileOperation>(&FileOperation, None, CLSCTX_ALL)
                {
                    if !permanent {
                        let _ = op.SetOperationFlags(FOF_ALLOWUNDO);
                    }
                    for p in &paths {
                        if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(
                            &HSTRING::from(p.as_os_str()),
                            None,
                        ) {
                            let _ = op.DeleteItem(&item, None);
                        }
                    }
                    let _ = op.PerformOperations();
                }
                CoUninitialize();
            });
    }

    fn handle_drop_files(&self, hdrop: HDROP) {
        if self.preview {
            unsafe { DragFinish(hdrop) };
            return;
        }
        let mut files = Vec::new();
        unsafe {
            let count = DragQueryFileW(hdrop, u32::MAX, None);
            for i in 0..count {
                let len = DragQueryFileW(hdrop, i, None);
                if len > 0 {
                    let mut buf = vec![0u16; len as usize + 1];
                    DragQueryFileW(hdrop, i, Some(&mut buf));
                    files.push(PathBuf::from(String::from_utf16_lossy(
                        &buf[..len as usize],
                    )));
                }
            }
            DragFinish(hdrop);
        }
        let Some(dest_dir) = user_desktop_dir() else {
            return;
        };
        let _ = std::thread::Builder::new()
            .name("desktop-drop".into())
            .stack_size(256 << 10)
            .spawn(move || unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
                if let (Ok(op), Ok(dest)) = (
                    CoCreateInstance::<_, IFileOperation>(&FileOperation, None, CLSCTX_ALL),
                    SHCreateItemFromParsingName::<_, _, IShellItem>(
                        &HSTRING::from(dest_dir.as_os_str()),
                        None,
                    ),
                ) {
                    let _ = op.SetOperationFlags(FOF_ALLOWUNDO);
                    for src in &files {
                        if src.parent().is_some_and(|p| p == dest_dir) {
                            continue;
                        }
                        if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(
                            &HSTRING::from(src.as_os_str()),
                            None,
                        ) {
                            let _ = op.CopyItem(&item, &dest, PCWSTR::null(), None);
                        }
                    }
                    let _ = op.PerformOperations();
                }
                CoUninitialize();
            });
    }

    fn on_key_down(&mut self, vk: u16) {
        match windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(vk) {
            VK_F5 => {
                self.reload_wallpaper();
                self.reload_items();
            }
            VK_RETURN => {
                let sel: Vec<usize> = self.selected.iter().copied().collect();
                for i in sel {
                    self.open_item(i);
                }
            }
            VK_DELETE if !self.preview => {
                let shift = unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 };
                self.delete_selected(shift);
            }
            VK_DOWN | VK_UP | VK_LEFT | VK_RIGHT => {
                if self.items.is_empty() {
                    return;
                }
                let cur = self.anchor.unwrap_or(0).min(self.items.len() - 1);
                let next = match windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(vk) {
                    VK_DOWN | VK_RIGHT => (cur + 1) % self.items.len(),
                    _ => (cur + self.items.len() - 1) % self.items.len(),
                };
                self.selected.clear();
                self.selected.insert(next);
                self.anchor = Some(next);
                self.invalidate();
            }
            _ => {}
        }
    }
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
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut DesktopWindow;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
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
        WM_MOUSEMOVE => {
            let s = state.scale();
            let x = (lp.0 as i16) as f32 / s;
            let y = ((lp.0 >> 16) as i16) as f32 / s;
            if state.dragging_item.is_some() {
                state.drag_cur = (x, y);
                if (x - state.drag_start.0).hypot(y - state.drag_start.1) > 6.0 {
                    state.drag_moved = true;
                }
                state.invalidate();
                return LRESULT(0);
            }
            if let Some((x0, y0, _, _)) = state.rubber_band {
                state.rubber_band = Some((x0, y0, x, y));
                let rr = rect_f(x0.min(x), y0.min(y), x0.max(x), y0.max(y));
                state.selected.clear();
                for (i, item) in state.items.iter().enumerate() {
                    let cr = state.cell_rect(item.grid);
                    if cr.left < rr.right && cr.right > rr.left && cr.top < rr.bottom && cr.bottom > rr.top {
                        state.selected.insert(i);
                    }
                }
                state.invalidate();
                return LRESULT(0);
            }
            let h = state.hit_test(x, y);
            if h != state.hover {
                state.hover = h;
                state.invalidate();
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let _ = SetFocus(Some(hwnd));
            let s = state.scale();
            let x = (lp.0 as i16) as f32 / s;
            let y = ((lp.0 >> 16) as i16) as f32 / s;
            let ctrl = GetKeyState(VK_CONTROL.0 as i32) < 0;
            let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;

            if let Some(hit) = state.hit_test(x, y) {
                if ctrl {
                    if !state.selected.remove(&hit) {
                        state.selected.insert(hit);
                    }
                } else if shift {
                    let a = state.anchor.unwrap_or(hit);
                    let (lo, hi) = (a.min(hit), a.max(hit));
                    state.selected.clear();
                    for i in lo..=hi {
                        state.selected.insert(i);
                    }
                } else if !state.selected.contains(&hit) {
                    state.selected.clear();
                    state.selected.insert(hit);
                }
                state.anchor = Some(hit);
                state.dragging_item = Some(hit);
                state.drag_start = (x, y);
                state.drag_cur = (x, y);
                state.drag_moved = false;
                let _ = SetCapture(hwnd);
            } else {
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
            if let Some(idx) = state.dragging_item.take() {
                if state.drag_moved {
                    let target = state.pixel_to_cell(state.drag_cur.0, state.drag_cur.1);
                    let occupied = state
                        .items
                        .iter()
                        .enumerate()
                        .any(|(i, it)| i != idx && it.grid == target);
                    if !occupied {
                        if let Some(item) = state.items.get_mut(idx) {
                            item.grid = target;
                            state.saved_positions.insert(item.data.name.clone(), target);
                            save_layout(&state.config_dir, &state.saved_positions);
                        }
                    }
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
            if let Some(hit) = state.hit_test(x, y) {
                state.open_item(hit);
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let s = state.scale();
            let x = (lp.0 as i16) as f32 / s;
            let y = ((lp.0 >> 16) as i16) as f32 / s;
            let hit = state.hit_test(x, y);
            if let Some(i) = hit {
                if !state.selected.contains(&i) {
                    state.selected.clear();
                    state.selected.insert(i);
                    state.invalidate();
                }
            }
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            state.show_context_menu(pt, hit);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            state.on_key_down(wp.0 as u16);
            LRESULT(0)
        }
        WM_DROPFILES => {
            state.handle_drop_files(HDROP(wp.0 as *mut c_void));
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
                        rt.DrawBitmap(bmp, Some(&dst), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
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
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey, Some(0), KEY_QUERY_VALUE, &mut key) != ERROR_SUCCESS {
            return None;
        }
        let mut size = 0u32;
        let mut kind = REG_VALUE_TYPE::default();
        if RegQueryValueExW(key, name, None, Some(&mut kind), None, Some(&mut size)) != ERROR_SUCCESS
            || size < 2
        {
            let _ = RegCloseKey(key);
            return None;
        }
        let mut buf = vec![0u16; (size as usize + 1) / 2];
        let mut cap = (buf.len() * 2) as u32;
        let ok = RegQueryValueExW(key, name, None, None, Some(buf.as_mut_ptr().cast()), Some(&mut cap))
            == ERROR_SUCCESS;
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
    let tile = read_hkcu_string(w!(r"Control Panel\Desktop"), w!("TileWallpaper"))
        .as_deref()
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
    let mut seen_names = HashSet::new();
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
            let display = if file_name.to_lowercase().ends_with(".lnk")
                || file_name.to_lowercase().ends_with(".url")
            {
                path.file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_else(|| file_name.to_string())
            } else {
                file_name.to_string()
            };
            if !seen_names.insert(display.to_lowercase()) {
                continue;
            }
            let modified = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs());
            let icon = extract_shell_icon(&path.to_string_lossy(), icon_px);
            out.push(DesktopItemData {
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

fn create_desktop_entry(is_folder: bool) {
    let Some(dir) = user_desktop_dir() else {
        return;
    };
    let _ = std::thread::Builder::new()
        .name("desktop-new".into())
        .stack_size(128 << 10)
        .spawn(move || {
            let (base, ext) = if is_folder {
                ("New folder", "")
            } else {
                ("New Text Document", ".txt")
            };
            for n in 0..1000 {
                let name = if n == 0 {
                    format!("{base}{ext}")
                } else {
                    format!("{base} ({n}){ext}")
                };
                let p = dir.join(name);
                if !p.exists() {
                    if is_folder {
                        let _ = std::fs::create_dir(&p);
                    } else {
                        let _ = std::fs::write(&p, b"");
                    }
                    break;
                }
            }
        });
}

fn copy_text_to_clipboard(text: &str) {
    use windows::Win32::System::DataExchange::*;
    use windows::Win32::System::Memory::*;
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = wide.len() * 2;
    unsafe {
        if OpenClipboard(None).is_ok() {
            let _ = EmptyClipboard();
            if let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, bytes) {
                let dst = GlobalLock(hmem);
                if !dst.is_null() {
                    std::ptr::copy_nonoverlapping(wide.as_ptr().cast::<u8>(), dst.cast::<u8>(), bytes);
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
        let (Some(name), Some(c), Some(r)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        if let (Ok(c), Ok(r)) = (c.parse::<i32>(), r.parse::<i32>()) {
            map.insert(name.to_string(), (c, r));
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
