//! Windows 11 style rounded Start menu built with Direct2D + DirectWrite + Segoe Fluent Icons.
//!
//! Safety & UX guarantees:
//! - Uses `RefCell<StartMenuInner>` and drops every borrow BEFORE synchronous Win32 calls
//!   (`SetWindowPos`, `ShowWindow`, `SetForegroundWindow`, `SetFocus`, `TrackPopupMenu`) so
//!   re-entrant `WM_ACTIVATE`/`WM_SIZE` messages can NEVER alias `&mut` state (S10).
//! - Fits safely inside monitor work area at any DPI (including 1920x1080 @ 175%) (#9).
//! - Scrolls keyboard selection into view in both Pinned grid (>18 items) and All Apps / Search.
//! - In `--preview`: writes nothing to disk and disables Power actions and app launches.

use crate::d2d::{
    bitmap_from_bgra, create_hwnd_target_from, draw_text, fill_rect, fill_rounded, rect_f,
    stroke_rounded, D2d,
};
use crate::session::{fit_popup_above_anchor, primary_monitor_dpi, primary_work_area_rect};
use crate::theme::{apply_dwm_style, rgba, Theme};
use crate::util::{
    enumerate_installed_apps, extract_shell_icon, launch_async, open_folder, search_apps,
    system_exe, AppEntry, RgbaIcon,
};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Mutex;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap, ID2D1Factory1, ID2D1HwndRenderTarget, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
};
use windows::Win32::Graphics::DirectWrite::IDWriteTextFormat;
use windows::Win32::Graphics::Gdi::{InvalidateRect, ValidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Shutdown::{
    ExitWindowsEx, LockWorkStation, EWX_LOGOFF, SHTDN_REASON_MAJOR_OTHER,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SetFocus, VK_BACK, VK_DOWN, VK_ESCAPE, VK_LEFT, VK_RETURN, VK_RIGHT, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::*;

pub const WM_START_DATA: u32 = WM_APP + 50;
pub const WM_START_PIN_TASKBAR: u32 = WM_APP + 51;
pub const WM_START_RESTORE_EXPLORER: u32 = WM_APP + 52;

const START_DESIRED_W_DIP: i32 = 620;
const START_DESIRED_H_DIP: i32 = 640;
const FOOTER_H_DIP: f32 = 58.0;
const PIN_COLS: usize = 6;
const PIN_CELL_H: f32 = 92.0;
const LIST_ROW_H: f32 = 40.0;

static PENDING_TASKBAR_PINS: Mutex<VecDeque<(String, String)>> = Mutex::new(VecDeque::new());

pub fn take_pending_taskbar_pins() -> Vec<(String, String)> {
    PENDING_TASKBAR_PINS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .drain(..)
        .collect()
}

fn enqueue_taskbar_pin(host_hwnd: HWND, name: String, target: String) {
    PENDING_TASKBAR_PINS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push_back((name, target));
    unsafe {
        let _ = PostMessageW(Some(host_hwnd), WM_START_PIN_TASKBAR, WPARAM(0), LPARAM(0));
    }
}

#[derive(Clone)]
struct PinnedApp {
    name: String,
    target: String,
}

enum WorkerMsg {
    Catalog(Vec<AppEntry>),
    Icon(String, RgbaIcon),
}

pub struct StartMenu {
    pub hwnd: HWND,
    inner: Box<RefCell<StartMenuInner>>,
}

struct StartMenuInner {
    hwnd: HWND,
    host_hwnd: HWND,
    preview: bool,
    config_dir: PathBuf,
    theme: Theme,
    factory: ID2D1Factory1,
    rt: Option<ID2D1HwndRenderTarget>,
    font_title: Option<IDWriteTextFormat>,
    font_body: Option<IDWriteTextFormat>,
    font_small_center: Option<IDWriteTextFormat>,
    font_icon: Option<IDWriteTextFormat>,

    visible: bool,
    menu_open: bool,
    dpi: u32,
    width_px: u32,
    height_px: u32,

    query: String,
    show_all_apps: bool,
    scroll_y: f32,
    pin_scroll_y: f32,
    selected_row: usize,
    selected_pin: Option<usize>,
    hover_index: Option<i32>,
    hover_footer_power: bool,
    hover_toggle_btn: bool,
    user_name: String,

    apps: Vec<AppEntry>,
    pins: Vec<PinnedApp>,
    raw_icons: HashMap<String, RgbaIcon>,
    bitmaps: HashMap<String, ID2D1Bitmap>,
    requested_icons: HashSet<String>,

    rx: Receiver<WorkerMsg>,
    tx: Sender<WorkerMsg>,
}

impl StartMenu {
    pub fn create(
        d2d: &D2d,
        host_hwnd: HWND,
        preview: bool,
        config_dir: PathBuf,
        theme: Theme,
    ) -> windows::core::Result<Self> {
        let (tx, rx) = mpsc::channel();
        let dpi = primary_monitor_dpi();
        let work = primary_work_area_rect();
        let fitted = fit_popup_above_anchor(
            START_DESIRED_W_DIP,
            START_DESIRED_H_DIP,
            12,
            dpi,
            RECT {
                left: work.left,
                top: work.bottom,
                right: work.right,
                bottom: work.bottom,
            },
            work,
        );
        let w_px = (fitted.right - fitted.left).max(1) as u32;
        let h_px = (fitted.bottom - fitted.top).max(1) as u32;
        let pins = if preview {
            Vec::new()
        } else {
            load_pins(&config_dir)
        };
        let user_name = std::env::var("USERNAME").unwrap_or_else(|_| "User".into());

        let inner = Box::new(RefCell::new(StartMenuInner {
            hwnd: HWND::default(),
            host_hwnd,
            preview,
            config_dir,
            theme,
            factory: d2d.factory.clone(),
            rt: None,
            font_title: d2d.ui_font(14.0, true, false).ok(),
            font_body: d2d.ui_font(13.0, false, false).ok(),
            font_small_center: d2d.ui_font_multiline(11.5, true).ok(),
            font_icon: d2d.icon_font(15.0).ok(),
            visible: false,
            menu_open: false,
            dpi,
            width_px: w_px,
            height_px: h_px,
            query: String::new(),
            show_all_apps: false,
            scroll_y: 0.0,
            pin_scroll_y: 0.0,
            selected_row: 0,
            selected_pin: None,
            hover_index: None,
            hover_footer_power: false,
            hover_toggle_btn: false,
            user_name,
            apps: Vec::new(),
            pins,
            raw_icons: HashMap::new(),
            bitmaps: HashMap::new(),
            requested_icons: HashSet::new(),
            rx,
            tx,
        }));

        let hwnd = unsafe {
            let hinst = GetModuleHandleW(None)?;
            let cls = w!("KimporStartMenu");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(start_wnd_proc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: cls,
                ..Default::default()
            };
            RegisterClassW(&wc);

            let ptr: *const RefCell<StartMenuInner> = &*inner;
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                cls,
                w!("Start"),
                WS_POPUP,
                fitted.left,
                fitted.top,
                w_px as i32,
                h_px as i32,
                None,
                None,
                Some(hinst.into()),
                Some(ptr.cast::<c_void>()),
            )?;
            apply_dwm_style(hwnd, theme.is_dark, true);
            hwnd
        };

        {
            let mut st = inner.borrow_mut();
            st.hwnd = hwnd;
            st.rt = d2d.create_hwnd_target(hwnd, w_px, h_px).ok();
            st.refresh_catalog();
        }
        Ok(Self { hwnd, inner })
    }

    pub fn set_theme(&self, theme: Theme) {
        {
            let mut st = self.inner.borrow_mut();
            st.theme = theme;
        }
        if !self.hwnd.is_invalid() {
            apply_dwm_style(self.hwnd, theme.is_dark, true);
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
    }

    pub fn toggle(&self, anchor_rect: RECT, focus_search: bool) {
        let should_hide = {
            let st = self.inner.borrow();
            st.visible && !focus_search
        };
        if should_hide {
            self.hide();
        } else {
            self.show(anchor_rect, focus_search);
        }
    }

    pub fn show(&self, anchor_rect: RECT, _focus_search: bool) {
        let (r, w, h) = {
            let mut st = self.inner.borrow_mut();
            st.query.clear();
            st.show_all_apps = false;
            st.scroll_y = 0.0;
            st.pin_scroll_y = 0.0;
            st.selected_row = 0;
            st.selected_pin = None;

            let dpi = primary_monitor_dpi();
            st.dpi = dpi;
            let work = primary_work_area_rect();
            let r = fit_popup_above_anchor(
                START_DESIRED_W_DIP,
                START_DESIRED_H_DIP,
                12,
                dpi,
                anchor_rect,
                work,
            );
            let w = (r.right - r.left).max(1);
            let h = (r.bottom - r.top).max(1);
            st.width_px = w as u32;
            st.height_px = h as u32;
            if let Some(rt) = &st.rt {
                unsafe {
                    let _ = rt.Resize(&windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_U {
                        width: st.width_px,
                        height: st.height_px,
                    });
                }
            }
            st.visible = true;
            st.request_missing_icons();
            (r, w, h)
        }; // Drop RefCell borrow BEFORE synchronous Win32 window calls (S10)!

        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                r.left,
                r.top,
                w,
                h,
                SWP_SHOWWINDOW,
            );
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            let _ = SetForegroundWindow(self.hwnd);
            let _ = SetFocus(Some(self.hwnd));
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    pub fn hide(&self) {
        let was_visible = {
            let mut st = self.inner.borrow_mut();
            let prev = st.visible;
            st.visible = false;
            prev
        }; // Drop RefCell borrow BEFORE synchronous ShowWindow (S10)!
        if was_visible {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
    }
}

impl Drop for StartMenu {
    fn drop(&mut self) {
        if !self.hwnd.is_invalid() {
            unsafe {
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(self.hwnd);
            }
            self.hwnd = HWND::default();
        }
    }
}

fn scroll_offset_for_item(scroll_y: f32, item_index: usize, item_h: f32, view_h: f32) -> f32 {
    let view_h = view_h.max(item_h);
    let item_top = item_index as f32 * item_h;
    let item_bot = item_top + item_h;
    if item_top < scroll_y {
        item_top.max(0.0)
    } else if item_bot > scroll_y + view_h {
        (item_bot - view_h).max(0.0)
    } else {
        scroll_y.max(0.0)
    }
}

impl StartMenuInner {
    fn refresh_catalog(&self) {
        let tx = self.tx.clone();
        let hwnd_raw = self.hwnd.0 as isize;
        let _ = std::thread::Builder::new()
            .name("start-catalog".into())
            .stack_size(512 << 10)
            .spawn(move || {
                let apps = enumerate_installed_apps();
                let _ = tx.send(WorkerMsg::Catalog(apps));
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(hwnd_raw as *mut c_void)),
                        WM_START_DATA,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            });
    }

    fn request_missing_icons(&mut self) {
        let mut todo = Vec::new();
        for p in &self.pins {
            if !self.raw_icons.contains_key(&p.target)
                && self.requested_icons.insert(p.target.clone())
            {
                todo.push(p.target.clone());
            }
        }
        for a in self.apps.iter().take(120) {
            if !self.raw_icons.contains_key(&a.target)
                && self.requested_icons.insert(a.target.clone())
            {
                todo.push(a.target.clone());
            }
        }
        if todo.is_empty() {
            return;
        }
        let tx = self.tx.clone();
        let hwnd_raw = self.hwnd.0 as isize;
        let _ = std::thread::Builder::new()
            .name("start-icons".into())
            .stack_size(512 << 10)
            .spawn(move || unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(
                    None,
                    windows::Win32::System::Com::COINIT_APARTMENTTHREADED
                        | windows::Win32::System::Com::COINIT_DISABLE_OLE1DDE,
                );
                for target in todo {
                    if let Some(ic) = extract_shell_icon(&target, 48) {
                        let _ = tx.send(WorkerMsg::Icon(target, ic));
                        let _ = PostMessageW(
                            Some(HWND(hwnd_raw as *mut c_void)),
                            WM_START_DATA,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
                windows::Win32::System::Com::CoUninitialize();
            });
    }

    fn drain_worker(&mut self) {
        let mut dirty = false;
        while let Ok(msg) = self.rx.try_recv() {
            match msg {
                WorkerMsg::Catalog(apps) => {
                    self.apps = apps;
                    if self.pins.is_empty() {
                        self.pins = default_start_pins(&self.apps);
                        if !self.preview {
                            save_pins(&self.config_dir, &self.pins);
                        }
                    }
                    self.request_missing_icons();
                    dirty = true;
                }
                WorkerMsg::Icon(target, ic) => {
                    if let Some(rt) = &self.rt {
                        if let Ok(bmp) = bitmap_from_bgra(rt, ic.width, ic.height, &ic.bgra) {
                            self.bitmaps.insert(target.clone(), bmp);
                        }
                    }
                    self.raw_icons.insert(target, ic);
                    dirty = true;
                }
            }
        }
        if dirty && self.visible {
            self.invalidate();
        }
    }

    fn scale(&self) -> f32 {
        self.dpi.max(96) as f32 / 96.0
    }

    fn dip_size(&self) -> (f32, f32) {
        let s = self.scale();
        (
            (self.width_px as f32 / s).max(200.0),
            (self.height_px as f32 / s).max(200.0),
        )
    }

    fn invalidate(&self) {
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
    }

    fn search_box_rect(&self) -> D2D_RECT_F {
        let (w, _) = self.dip_size();
        rect_f(24.0, 20.0, (w - 24.0).max(100.0), 58.0)
    }

    fn toggle_btn_rect(&self) -> D2D_RECT_F {
        let (w, _) = self.dip_size();
        rect_f((w - 116.0).max(160.0), 74.0, (w - 24.0).max(220.0), 100.0)
    }

    fn power_btn_rect(&self) -> D2D_RECT_F {
        let (w, h) = self.dip_size();
        let y0 = h - FOOTER_H_DIP;
        rect_f(w - 62.0, y0 + 11.0, w - 26.0, y0 + 47.0)
    }

    fn list_area(&self) -> D2D_RECT_F {
        let (w, h) = self.dip_size();
        rect_f(
            24.0,
            108.0,
            (w - 24.0).max(100.0),
            (h - FOOTER_H_DIP - 10.0).max(140.0),
        )
    }

    fn pin_rect(&self, idx: usize) -> D2D_RECT_F {
        let area = self.list_area();
        let col = (idx % PIN_COLS) as f32;
        let row = (idx / PIN_COLS) as f32;
        let cell_w = (area.right - area.left) / PIN_COLS as f32;
        let x0 = area.left + col * cell_w;
        let y0 = area.top + row * PIN_CELL_H - self.pin_scroll_y;
        rect_f(x0 + 3.0, y0 + 3.0, x0 + cell_w - 3.0, y0 + PIN_CELL_H - 3.0)
    }

    fn list_items(&self) -> Vec<usize> {
        if !self.query.is_empty() {
            search_apps(&self.apps, &self.query)
        } else {
            (0..self.apps.len()).collect()
        }
    }

    fn ensure_list_row_visible(&mut self) {
        let area = self.list_area();
        self.scroll_y = scroll_offset_for_item(
            self.scroll_y,
            self.selected_row,
            LIST_ROW_H,
            area.bottom - area.top,
        );
    }

    fn ensure_pin_visible(&mut self) {
        let Some(idx) = self.selected_pin else { return };
        let area = self.list_area();
        self.pin_scroll_y = scroll_offset_for_item(
            self.pin_scroll_y,
            idx / PIN_COLS,
            PIN_CELL_H,
            area.bottom - area.top,
        );
    }

    fn paint(&mut self) {
        if self.rt.is_none() && !self.hwnd.is_invalid() {
            if let Ok(rt) =
                create_hwnd_target_from(&self.factory, self.hwnd, self.width_px, self.height_px)
            {
                for (k, ic) in &self.raw_icons {
                    if let Ok(bmp) = bitmap_from_bgra(&rt, ic.width, ic.height, &ic.bgra) {
                        self.bitmaps.insert(k.clone(), bmp);
                    }
                }
                self.rt = Some(rt);
            }
        }
        let Some(rt) = self.rt.clone() else { return };
        let dpi = self.dpi.max(96) as f32;
        let (w_dip, h_dip) = self.dip_size();
        let list_mode = !self.query.is_empty() || self.show_all_apps;
        let hits = if list_mode { self.list_items() } else { Vec::new() };
        let area = self.list_area();

        unsafe {
            rt.SetDpi(dpi, dpi);
            rt.BeginDraw();
            rt.Clear(Some(&self.theme.surface_bg));

            stroke_rounded(
                &rt,
                rect_f(0.5, 0.5, w_dip - 0.5, h_dip - 0.5),
                8.0,
                1.0,
                self.theme.surface_border,
            );

            let sb = self.search_box_rect();
            fill_rounded(&rt, sb, 19.0, self.theme.search_bg);
            stroke_rounded(&rt, sb, 19.0, 1.0, self.theme.search_border);
            if let Some(ico) = &self.font_icon {
                draw_text(
                    &rt,
                    ico,
                    "\u{E721}",
                    rect_f(sb.left + 10.0, sb.top, sb.left + 36.0, sb.bottom),
                    self.theme.text_secondary,
                );
            }
            if let Some(body) = &self.font_body {
                let text_r = rect_f(sb.left + 40.0, sb.top, sb.right - 16.0, sb.bottom);
                if self.query.is_empty() {
                    draw_text(&rt, body, "Search for apps", text_r, self.theme.text_muted);
                } else {
                    let display = format!("{}|", self.query);
                    draw_text(&rt, body, &display, text_r, self.theme.text_primary);
                }
            }

            if let Some(title) = &self.font_title {
                let heading = if !self.query.is_empty() {
                    "Best match"
                } else if self.show_all_apps {
                    "All apps"
                } else {
                    "Pinned"
                };
                draw_text(
                    &rt,
                    title,
                    heading,
                    rect_f(32.0, 74.0, 260.0, 100.0),
                    self.theme.text_primary,
                );
            }

            if self.query.is_empty() {
                let tb = self.toggle_btn_rect();
                fill_rounded(
                    &rt,
                    tb,
                    4.0,
                    if self.hover_toggle_btn {
                        self.theme.item_active
                    } else {
                        self.theme.item_hover
                    },
                );
                stroke_rounded(&rt, tb, 4.0, 1.0, self.theme.surface_border);
                if let Some(body) = &self.font_body {
                    let lbl = if self.show_all_apps {
                        "<  Back"
                    } else {
                        "All apps  >"
                    };
                    draw_text(
                        &rt,
                        body,
                        lbl,
                        rect_f(tb.left + 12.0, tb.top, tb.right - 8.0, tb.bottom),
                        self.theme.text_primary,
                    );
                }
            }

            rt.PushAxisAlignedClip(&area, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            if !list_mode {
                for (i, pin) in self.pins.iter().enumerate() {
                    let r = self.pin_rect(i);
                    if r.bottom < area.top || r.top > area.bottom {
                        continue;
                    }
                    if self.selected_pin == Some(i) {
                        fill_rounded(&rt, r, 6.0, self.theme.item_active);
                        stroke_rounded(&rt, r, 6.0, 1.0, self.theme.accent);
                    } else if self.hover_index == Some(i as i32) {
                        fill_rounded(&rt, r, 6.0, self.theme.item_hover);
                    }
                    let cx = (r.left + r.right) * 0.5;
                    let icon_r = rect_f(cx - 18.0, r.top + 10.0, cx + 18.0, r.top + 46.0);
                    if let Some(bmp) = self.bitmaps.get(&pin.target) {
                        rt.DrawBitmap(
                            bmp,
                            Some(&icon_r),
                            1.0,
                            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                            None,
                        );
                    } else {
                        fill_rounded(&rt, icon_r, 8.0, self.theme.item_active);
                    }
                    if let Some(lbl) = &self.font_small_center {
                        draw_text(
                            &rt,
                            lbl,
                            &pin.name,
                            rect_f(r.left + 4.0, icon_r.bottom + 6.0, r.right - 4.0, r.bottom - 2.0),
                            self.theme.text_primary,
                        );
                    }
                }
            } else if hits.is_empty() {
                if let Some(body) = &self.font_body {
                    draw_text(
                        &rt,
                        body,
                        "No matching apps found",
                        rect_f(area.left + 12.0, area.top + 12.0, area.right, area.top + 42.0),
                        self.theme.text_muted,
                    );
                }
            } else {
                for (pos, &app_idx) in hits.iter().enumerate() {
                    let y = area.top + pos as f32 * LIST_ROW_H - self.scroll_y;
                    if y + LIST_ROW_H < area.top || y > area.bottom {
                        continue;
                    }
                    let r = rect_f(area.left, y + 2.0, area.right, y + LIST_ROW_H - 2.0);
                    let is_sel = pos == self.selected_row;
                    let is_hov = self.hover_index == Some(pos as i32);
                    if is_sel {
                        fill_rounded(&rt, r, 6.0, self.theme.item_active);
                    } else if is_hov {
                        fill_rounded(&rt, r, 6.0, self.theme.item_hover);
                    }
                    let app = &self.apps[app_idx];
                    let icon_r = rect_f(r.left + 10.0, r.top + 6.0, r.left + 34.0, r.top + 30.0);
                    if let Some(bmp) = self.bitmaps.get(&app.target) {
                        rt.DrawBitmap(
                            bmp,
                            Some(&icon_r),
                            1.0,
                            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                            None,
                        );
                    } else {
                        fill_rounded(&rt, icon_r, 5.0, self.theme.item_active);
                    }
                    if let Some(body) = &self.font_body {
                        draw_text(
                            &rt,
                            body,
                            &app.name,
                            rect_f(icon_r.right + 12.0, r.top, r.right - 12.0, r.bottom),
                            self.theme.text_primary,
                        );
                    }
                }
            }
            rt.PopAxisAlignedClip();

            let fy = h_dip - FOOTER_H_DIP;
            fill_rect(&rt, rect_f(0.0, fy, w_dip, h_dip), self.theme.surface_footer);
            fill_rect(&rt, rect_f(0.0, fy, w_dip, fy + 1.0), self.theme.surface_border);

            let av = rect_f(28.0, fy + 14.0, 58.0, fy + 44.0);
            fill_rounded(&rt, av, 15.0, self.theme.accent);
            if let Some(ico) = &self.font_icon {
                draw_text(&rt, ico, "\u{E77B}", av, rgba(255, 255, 255, 1.0));
            }
            if let Some(body) = &self.font_body {
                draw_text(
                    &rt,
                    body,
                    &self.user_name,
                    rect_f(68.0, fy + 12.0, (w_dip - 80.0).max(100.0), fy + 46.0),
                    self.theme.text_primary,
                );
            }

            let pb = self.power_btn_rect();
            if self.hover_footer_power {
                fill_rounded(&rt, pb, 6.0, self.theme.item_hover);
            }
            if let Some(ico) = &self.font_icon {
                draw_text(&rt, ico, "\u{E7E8}", pb, self.theme.text_primary);
            }

            if rt.EndDraw(None, None) == Err(D2DERR_RECREATE_TARGET.into()) {
                self.rt = None;
                self.bitmaps.clear();
            }
        }
    }

    fn hit_test_content(&self, x: f32, y: f32) -> Option<usize> {
        let area = self.list_area();
        if !contains(area, x, y) {
            return None;
        }
        let list_mode = !self.query.is_empty() || self.show_all_apps;
        if !list_mode {
            (0..self.pins.len()).find(|&i| contains(self.pin_rect(i), x, y))
        } else {
            let pos = ((y - area.top + self.scroll_y) / LIST_ROW_H).floor() as isize;
            let count = self.list_items().len() as isize;
            (pos >= 0 && pos < count).then_some(pos as usize)
        }
    }
}

/// Deferred action executed AFTER releasing the `RefCell<StartMenuInner>` borrow (prevents S10 UB).
enum StartPostAction {
    HideOnly,
    Launch { target: String, preview: bool },
    ShowPopup(StartMenuPopupSnapshot),
}

struct StartMenuPopupSnapshot {
    hwnd: HWND,
    host_hwnd: HWND,
    preview: bool,
    kind: StartPopupKind,
}

enum StartPopupKind {
    Power,
    Item {
        name: String,
        target: String,
        is_pinned_view: bool,
    },
}

fn launch_start_target(hwnd: HWND, target: &str, preview: bool) {
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
    // In --preview mode never launch real apps (Medium safety fix)!
    if preview {
        return;
    }
    if target.to_lowercase().ends_with(kimpor_common::EXPLORER_EXE) {
        open_folder(None, false);
    } else {
        launch_async(target.to_string(), None, None);
    }
}

fn run_start_popup_modal(snap: &StartMenuPopupSnapshot) -> usize {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return 0;
        };
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let flags = match &snap.kind {
            StartPopupKind::Power => {
                let dis = if snap.preview {
                    MF_STRING | MF_GRAYED
                } else {
                    MF_STRING
                };
                let _ = AppendMenuW(menu, dis, 1, w!("Lock"));
                let _ = AppendMenuW(menu, dis, 2, w!("Sign out"));
                let _ = AppendMenuW(menu, dis, 3, w!("Sleep"));
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                let _ = AppendMenuW(menu, dis, 5, w!("Shut down"));
                let _ = AppendMenuW(menu, dis, 4, w!("Restart"));
                if !snap.preview {
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                    let _ = AppendMenuW(menu, MF_STRING, 6, w!("Restore Windows Explorer"));
                }
                TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_BOTTOMALIGN
            }
            StartPopupKind::Item { is_pinned_view, .. } => {
                let open_flags = if snap.preview {
                    MF_STRING | MF_GRAYED
                } else {
                    MF_STRING
                };
                let _ = AppendMenuW(menu, open_flags, 10, w!("Open"));
                if *is_pinned_view {
                    let _ = AppendMenuW(menu, MF_STRING, 12, w!("Unpin from Start"));
                } else {
                    let _ = AppendMenuW(menu, MF_STRING, 11, w!("Pin to Start"));
                }
                let _ = AppendMenuW(menu, MF_STRING, 13, w!("Pin to taskbar"));
                TPM_RIGHTBUTTON | TPM_RETURNCMD
            }
        };
        let cmd = TrackPopupMenu(menu, flags, pt.x, pt.y, None, snap.hwnd, None);
        let _ = DestroyMenu(menu);
        cmd.0 as usize
    }
}

fn apply_start_popup_result(
    cell: &RefCell<StartMenuInner>,
    snap: StartMenuPopupSnapshot,
    cmd: usize,
) {
    match snap.kind {
        StartPopupKind::Power => {
            if snap.preview {
                return;
            }
            if let Ok(mut st) = cell.try_borrow_mut() {
                st.visible = false;
            }
            unsafe {
                let _ = ShowWindow(snap.hwnd, SW_HIDE);
            }
            match cmd {
                1 => unsafe {
                    let _ = LockWorkStation();
                },
                2 => unsafe {
                    let _ = ExitWindowsEx(EWX_LOGOFF, SHTDN_REASON_MAJOR_OTHER);
                },
                3 => {
                    let rundll = system_exe("rundll32.exe").to_string_lossy().into_owned();
                    launch_async(rundll, Some("powrprof.dll,SetSuspendState 0,1,0".into()), None);
                }
                4 => {
                    let sd = system_exe("shutdown.exe").to_string_lossy().into_owned();
                    launch_async(sd, Some("/r /t 0".into()), None);
                }
                5 => {
                    let sd = system_exe("shutdown.exe").to_string_lossy().into_owned();
                    launch_async(sd, Some("/s /t 0".into()), None);
                }
                6 => unsafe {
                    let _ = PostMessageW(
                        Some(snap.host_hwnd),
                        WM_START_RESTORE_EXPLORER,
                        WPARAM(0),
                        LPARAM(0),
                    );
                },
                _ => {}
            }
        }
        StartPopupKind::Item { name, target, .. } => match cmd {
            10 => {
                if let Ok(mut st) = cell.try_borrow_mut() {
                    st.visible = false;
                }
                launch_start_target(snap.hwnd, &target, snap.preview);
            }
            11 => {
                if let Ok(mut st) = cell.try_borrow_mut() {
                    if !st
                        .pins
                        .iter()
                        .any(|p| p.target.eq_ignore_ascii_case(&target))
                    {
                        st.pins.push(PinnedApp { name, target });
                        if !st.preview {
                            save_pins(&st.config_dir, &st.pins);
                        }
                        st.request_missing_icons();
                        st.invalidate();
                    }
                }
            }
            12 => {
                if let Ok(mut st) = cell.try_borrow_mut() {
                    st.pins.retain(|p| !p.target.eq_ignore_ascii_case(&target));
                    if !st.preview {
                        save_pins(&st.config_dir, &st.pins);
                    }
                    st.selected_pin = None;
                    st.invalidate();
                }
            }
            13 => enqueue_taskbar_pin(snap.host_hwnd, name, target),
            _ => {}
        },
    }
}

fn contains(r: D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= r.left && x <= r.right && y >= r.top && y <= r.bottom
}

unsafe extern "system" fn start_wnd_proc(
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
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<StartMenuInner>;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let cell = &*ptr;

    let mut post_action: Option<StartPostAction> = None;
    let handled = {
        let Ok(mut state) = cell.try_borrow_mut() else {
            return DefWindowProcW(hwnd, msg, wp, lp);
        };
        match msg {
            WM_ERASEBKGND => Some(LRESULT(1)),
            WM_PAINT => {
                state.paint();
                let _ = ValidateRect(Some(hwnd), None);
                Some(LRESULT(0))
            }
            WM_START_DATA => {
                state.drain_worker();
                Some(LRESULT(0))
            }
            WM_ACTIVATE => {
                let active = (wp.0 & 0xFFFF) != WA_INACTIVE as usize;
                if !active && !state.menu_open && state.visible {
                    state.visible = false;
                    post_action = Some(StartPostAction::HideOnly);
                }
                Some(LRESULT(0))
            }
            WM_MOUSEMOVE => {
                let s = state.scale();
                let x = (lp.0 as i16) as f32 / s;
                let y = ((lp.0 >> 16) as i16) as f32 / s;
                let pwr = contains(state.power_btn_rect(), x, y);
                let tog = state.query.is_empty() && contains(state.toggle_btn_rect(), x, y);
                let idx = state.hit_test_content(x, y).map(|i| i as i32);
                if pwr != state.hover_footer_power
                    || tog != state.hover_toggle_btn
                    || idx != state.hover_index
                {
                    state.hover_footer_power = pwr;
                    state.hover_toggle_btn = tog;
                    state.hover_index = idx;
                    state.invalidate();
                }
                Some(LRESULT(0))
            }
            WM_MOUSEWHEEL => {
                let delta = ((wp.0 >> 16) as i16) as f32 / 120.0;
                let list_mode = !state.query.is_empty() || state.show_all_apps;
                let area = state.list_area();
                let view_h = area.bottom - area.top;
                if list_mode {
                    let count = state.list_items().len() as f32;
                    let max_scroll = (count * LIST_ROW_H - view_h).max(0.0);
                    state.scroll_y = (state.scroll_y - delta * 60.0).clamp(0.0, max_scroll);
                } else {
                    let rows = state.pins.len().div_ceil(PIN_COLS) as f32;
                    let max_scroll = (rows * PIN_CELL_H - view_h).max(0.0);
                    state.pin_scroll_y = (state.pin_scroll_y - delta * 60.0).clamp(0.0, max_scroll);
                }
                state.invalidate();
                Some(LRESULT(0))
            }
            WM_LBUTTONUP => {
                let s = state.scale();
                let x = (lp.0 as i16) as f32 / s;
                let y = ((lp.0 >> 16) as i16) as f32 / s;
                if contains(state.power_btn_rect(), x, y) {
                    state.menu_open = true;
                    post_action = Some(StartPostAction::ShowPopup(StartMenuPopupSnapshot {
                        hwnd: state.hwnd,
                        host_hwnd: state.host_hwnd,
                        preview: state.preview,
                        kind: StartPopupKind::Power,
                    }));
                } else if state.query.is_empty() && contains(state.toggle_btn_rect(), x, y) {
                    state.show_all_apps = !state.show_all_apps;
                    state.scroll_y = 0.0;
                    state.pin_scroll_y = 0.0;
                    state.selected_pin = None;
                    state.invalidate();
                } else if let Some(idx) = state.hit_test_content(x, y) {
                    let list_mode = !state.query.is_empty() || state.show_all_apps;
                    let target = if !list_mode {
                        state.pins.get(idx).map(|p| p.target.clone())
                    } else {
                        let hits = state.list_items();
                        hits.get(idx).map(|&ai| state.apps[ai].target.clone())
                    };
                    if let Some(target) = target {
                        state.visible = false;
                        post_action = Some(StartPostAction::Launch {
                            target,
                            preview: state.preview,
                        });
                    }
                }
                Some(LRESULT(0))
            }
            WM_RBUTTONUP => {
                let s = state.scale();
                let x = (lp.0 as i16) as f32 / s;
                let y = ((lp.0 >> 16) as i16) as f32 / s;
                if let Some(idx) = state.hit_test_content(x, y) {
                    let list_mode = !state.query.is_empty() || state.show_all_apps;
                    let snap = if !list_mode {
                        state.pins.get(idx).map(|p| StartMenuPopupSnapshot {
                            hwnd: state.hwnd,
                            host_hwnd: state.host_hwnd,
                            preview: state.preview,
                            kind: StartPopupKind::Item {
                                name: p.name.clone(),
                                target: p.target.clone(),
                                is_pinned_view: true,
                            },
                        })
                    } else {
                        let hits = state.list_items();
                        hits.get(idx)
                            .and_then(|&ai| state.apps.get(ai))
                            .map(|a| StartMenuPopupSnapshot {
                                hwnd: state.hwnd,
                                host_hwnd: state.host_hwnd,
                                preview: state.preview,
                                kind: StartPopupKind::Item {
                                    name: a.name.clone(),
                                    target: a.target.clone(),
                                    is_pinned_view: false,
                                },
                            })
                    };
                    if let Some(snap) = snap {
                        state.menu_open = true;
                        post_action = Some(StartPostAction::ShowPopup(snap));
                    }
                }
                Some(LRESULT(0))
            }
            WM_KEYDOWN => {
                let vk = windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(wp.0 as u16);
                let list_mode = !state.query.is_empty() || state.show_all_apps;
                match vk {
                    VK_ESCAPE => {
                        if !state.query.is_empty() {
                            state.query.clear();
                            state.selected_row = 0;
                            state.invalidate();
                        } else if state.visible {
                            state.visible = false;
                            post_action = Some(StartPostAction::HideOnly);
                        }
                    }
                    VK_BACK => {
                        state.query.pop();
                        state.selected_row = 0;
                        state.scroll_y = 0.0;
                        state.invalidate();
                    }
                    VK_DOWN => {
                        if list_mode {
                            let n = state.list_items().len();
                            if n > 0 {
                                state.selected_row = (state.selected_row + 1).min(n - 1);
                                state.ensure_list_row_visible();
                                state.invalidate();
                            }
                        } else if !state.pins.is_empty() {
                            let next = match state.selected_pin {
                                None => 0,
                                Some(i) => (i + PIN_COLS).min(state.pins.len() - 1),
                            };
                            state.selected_pin = Some(next);
                            state.ensure_pin_visible();
                            state.invalidate();
                        }
                    }
                    VK_UP => {
                        if list_mode {
                            state.selected_row = state.selected_row.saturating_sub(1);
                            state.ensure_list_row_visible();
                            state.invalidate();
                        } else if let Some(i) = state.selected_pin {
                            state.selected_pin = Some(i.saturating_sub(PIN_COLS));
                            state.ensure_pin_visible();
                            state.invalidate();
                        }
                    }
                    VK_RIGHT if !list_mode && !state.pins.is_empty() => {
                        let next = match state.selected_pin {
                            None => 0,
                            Some(i) => (i + 1).min(state.pins.len() - 1),
                        };
                        state.selected_pin = Some(next);
                        state.ensure_pin_visible();
                        state.invalidate();
                    }
                    VK_LEFT if !list_mode && !state.pins.is_empty() => {
                        let next = match state.selected_pin {
                            None => 0,
                            Some(i) => i.saturating_sub(1),
                        };
                        state.selected_pin = Some(next);
                        state.ensure_pin_visible();
                        state.invalidate();
                    }
                    VK_RETURN => {
                        let target = if !list_mode {
                            state
                                .selected_pin
                                .and_then(|i| state.pins.get(i))
                                .map(|p| p.target.clone())
                        } else {
                            let hits = state.list_items();
                            hits.get(state.selected_row)
                                .map(|&ai| state.apps[ai].target.clone())
                        };
                        if let Some(target) = target {
                            state.visible = false;
                            post_action = Some(StartPostAction::Launch {
                                target,
                                preview: state.preview,
                            });
                        }
                    }
                    _ => {}
                }
                Some(LRESULT(0))
            }
            WM_CHAR => {
                if let Some(ch) = char::from_u32(wp.0 as u32) {
                    if !ch.is_control() {
                        state.query.push(ch);
                        state.selected_row = 0;
                        state.selected_pin = None;
                        state.scroll_y = 0.0;
                        state.invalidate();
                    }
                }
                Some(LRESULT(0))
            }
            WM_CLOSE => {
                if state.visible {
                    state.visible = false;
                    post_action = Some(StartPostAction::HideOnly);
                }
                Some(LRESULT(0))
            }
            _ => None,
        }
    }; // RefCell borrow DROPPED before any synchronous Win32 window calls!

    if let Some(action) = post_action {
        match action {
            StartPostAction::HideOnly => {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            StartPostAction::Launch { target, preview } => {
                launch_start_target(hwnd, &target, preview);
            }
            StartPostAction::ShowPopup(snap) => {
                let cmd = run_start_popup_modal(&snap);
                if IsWindow(Some(hwnd)).as_bool() {
                    let fresh =
                        GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<StartMenuInner>;
                    if !fresh.is_null() {
                        let c = &*fresh;
                        if let Ok(mut st) = c.try_borrow_mut() {
                            st.menu_open = false;
                        }
                        if cmd != 0 {
                            apply_start_popup_result(c, snap, cmd);
                        }
                    }
                }
            }
        }
    }

    handled.unwrap_or_else(|| DefWindowProcW(hwnd, msg, wp, lp))
}

fn default_start_pins(apps: &[AppEntry]) -> Vec<PinnedApp> {
    let mut pins = Vec::new();
    let wanted = [
        "kimpor explorer",
        "settings",
        "terminal",
        "microsoft edge",
        "google chrome",
        "notepad",
        "calculator",
        "paint",
        "task manager",
        "visual studio code",
        "powershell",
        "snipping tool",
    ];
    for w in wanted {
        if let Some(found) = apps
            .iter()
            .find(|a| a.key_lower == w || a.key_lower.contains(w))
        {
            if !pins
                .iter()
                .any(|p: &PinnedApp| p.target.eq_ignore_ascii_case(&found.target))
            {
                pins.push(PinnedApp {
                    name: found.name.clone(),
                    target: found.target.clone(),
                });
            }
        }
    }
    if pins.is_empty() {
        for a in apps.iter().take(12) {
            pins.push(PinnedApp {
                name: a.name.clone(),
                target: a.target.clone(),
            });
        }
    }
    pins
}

fn load_pins(config_dir: &Path) -> Vec<PinnedApp> {
    let Ok(text) = std::fs::read_to_string(config_dir.join("start-pins.txt")) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|l| {
            let (name, target) = l.split_once('\t')?;
            (!name.is_empty() && !target.is_empty()).then(|| PinnedApp {
                name: name.to_string(),
                target: target.to_string(),
            })
        })
        .collect()
}

fn save_pins(config_dir: &Path, pins: &[PinnedApp]) {
    let _ = std::fs::create_dir_all(config_dir);
    let text: String = pins
        .iter()
        .map(|p| format!("{}\t{}\n", p.name, p.target))
        .collect();
    let _ = std::fs::write(config_dir.join("start-pins.txt"), text);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keyboard_selection_scrolls_list_and_pins_into_view() {
        // List view: 120 DIP tall, 40 DIP rows -> 3 rows fit (0, 1, 2). Selecting row 5 scrolls down.
        let s1 = scroll_offset_for_item(0.0, 5, LIST_ROW_H, 120.0);
        assert_eq!(s1, 6.0 * LIST_ROW_H - 120.0);
        // Selecting row 1 scrolls back up so row 1 is at the top.
        let s2 = scroll_offset_for_item(s1, 1, LIST_ROW_H, 120.0);
        assert_eq!(s2, LIST_ROW_H);
        // Selecting already-visible row 2 leaves scroll unchanged.
        let s3 = scroll_offset_for_item(s2, 2, LIST_ROW_H, 120.0);
        assert_eq!(s3, s2);
        // Pinned grid: row 4 (pin #24+) scrolls into view when viewport holds 2 rows.
        let sp = scroll_offset_for_item(0.0, 4, PIN_CELL_H, PIN_CELL_H * 2.0);
        assert_eq!(sp, 3.0 * PIN_CELL_H);
    }
}
