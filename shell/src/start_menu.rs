//! Windows 11 style rounded Start menu built with Direct2D + DirectWrite + Segoe Fluent Icons.
//!
//! Features: top search box with live Unicode-aware filtering, 6-column Pinned grid,
//! alphabetical scrollable All Apps list, and bottom user + Power menu bar.

use crate::d2d::{
    bitmap_from_bgra, create_hwnd_target_from, draw_text, fill_rect, fill_rounded, rect_f,
    stroke_rounded, D2d,
};
use crate::theme::{apply_dwm_style, rgba, Theme};
use crate::util::{
    enumerate_installed_apps, extract_shell_icon, launch_async, open_folder, search_apps,
    system_exe, AppEntry, RgbaIcon,
};
use std::collections::HashMap;
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap, ID2D1Factory1, ID2D1HwndRenderTarget, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
};
use windows::Win32::Graphics::DirectWrite::IDWriteTextFormat;
use windows::Win32::Graphics::Gdi::{InvalidateRect, ValidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Shutdown::{
    ExitWindowsEx, LockWorkStation, EWX_LOGOFF, SHTDN_REASON_MAJOR_OTHER,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    SetFocus, VK_BACK, VK_DOWN, VK_ESCAPE, VK_RETURN, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::*;

pub const WM_START_DATA: u32 = WM_APP + 50;
pub const WM_START_PIN_TASKBAR: u32 = WM_APP + 51;
pub const WM_START_RESTORE_EXPLORER: u32 = WM_APP + 52;

const START_W_DIP: f32 = 620.0;
const START_H_DIP: f32 = 640.0;
const FOOTER_H_DIP: f32 = 58.0;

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
    selected_row: usize,
    hover_index: Option<i32>,
    hover_footer_power: bool,
    hover_toggle_btn: bool,
    user_name: String,

    apps: Vec<AppEntry>,
    pins: Vec<PinnedApp>,
    raw_icons: HashMap<String, RgbaIcon>,
    bitmaps: HashMap<String, ID2D1Bitmap>,
    requested_icons: std::collections::HashSet<String>,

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
    ) -> windows::core::Result<Box<Self>> {
        let (tx, rx) = mpsc::channel();
        let dpi = crate::session::primary_monitor_dpi();
        let w_px = crate::session::scale_dip(START_W_DIP as i32, dpi) as u32;
        let h_px = crate::session::scale_dip(START_H_DIP as i32, dpi) as u32;
        let pins = load_pins(&config_dir);
        let user_name = std::env::var("USERNAME").unwrap_or_else(|_| "User".into());

        let mut state = Box::new(Self {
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
            selected_row: 0,
            hover_index: None,
            hover_footer_power: false,
            hover_toggle_btn: false,
            user_name,
            apps: Vec::new(),
            pins,
            raw_icons: HashMap::new(),
            bitmaps: HashMap::new(),
            requested_icons: std::collections::HashSet::new(),
            rx,
            tx,
        });

        unsafe {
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

            let ptr = state.as_mut() as *mut Self as *const c_void;
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                cls,
                w!("Start"),
                WS_POPUP,
                0,
                0,
                w_px as i32,
                h_px as i32,
                None,
                None,
                Some(hinst.into()),
                Some(ptr),
            )?;
            state.hwnd = hwnd;
            apply_dwm_style(hwnd, theme.is_dark, true);
        }

        state.rt = d2d
            .create_hwnd_target(state.hwnd, state.width_px, state.height_px)
            .ok();
        state.refresh_catalog();
        Ok(state)
    }

    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
        if !self.hwnd.is_invalid() {
            apply_dwm_style(self.hwnd, theme.is_dark, true);
        }
        self.invalidate();
    }

    pub fn toggle(&mut self, anchor_rect: RECT, focus_search: bool) {
        if self.visible && !focus_search {
            self.hide();
        } else {
            self.show(anchor_rect, focus_search);
        }
    }

    pub fn show(&mut self, anchor_rect: RECT, focus_search: bool) {
        self.query.clear();
        self.show_all_apps = false;
        self.scroll_y = 0.0;
        self.selected_row = 0;
        if focus_search {
            self.show_all_apps = false;
        }
        let dpi = crate::session::primary_monitor_dpi();
        self.dpi = dpi;
        let w = crate::session::scale_dip(START_W_DIP as i32, dpi);
        let h = crate::session::scale_dip(START_H_DIP as i32, dpi);
        let gap = crate::session::scale_dip(12, dpi);
        let mon = crate::session::primary_monitor_rect();

        let cx = (anchor_rect.left + anchor_rect.right) / 2;
        let x = (cx - w / 2).clamp(mon.left + gap, (mon.right - w - gap).max(mon.left));
        let y = (anchor_rect.top - h - gap).clamp(mon.top + gap, (mon.bottom - h - gap).max(mon.top));

        self.width_px = w.max(1) as u32;
        self.height_px = h.max(1) as u32;
        if let Some(rt) = &self.rt {
            unsafe {
                let _ = rt.Resize(&windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_U {
                    width: self.width_px,
                    height: self.height_px,
                });
            }
        }

        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                w,
                h,
                SWP_SHOWWINDOW,
            );
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            let _ = SetForegroundWindow(self.hwnd);
            let _ = SetFocus(Some(self.hwnd));
        }
        self.visible = true;
        self.request_missing_icons();
        self.invalidate();
    }

    pub fn hide(&mut self) {
        if !self.visible {
            return;
        }
        self.visible = false;
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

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
            if !self.raw_icons.contains_key(&p.target) && self.requested_icons.insert(p.target.clone()) {
                todo.push(p.target.clone());
            }
        }
        for a in self.apps.iter().take(60) {
            if !self.raw_icons.contains_key(&a.target) && self.requested_icons.insert(a.target.clone()) {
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
                        save_pins(&self.config_dir, &self.pins);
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

    fn invalidate(&self) {
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
    }

    fn search_box_rect(&self) -> D2D_RECT_F {
        rect_f(24.0, 22.0, START_W_DIP - 24.0, 60.0)
    }

    fn toggle_btn_rect(&self) -> D2D_RECT_F {
        rect_f(START_W_DIP - 116.0, 76.0, START_W_DIP - 24.0, 102.0)
    }

    fn power_btn_rect(&self) -> D2D_RECT_F {
        let y0 = START_H_DIP - FOOTER_H_DIP;
        rect_f(START_W_DIP - 62.0, y0 + 11.0, START_W_DIP - 26.0, y0 + 47.0)
    }

    fn pin_rect(&self, idx: usize) -> D2D_RECT_F {
        let col = (idx % 6) as f32;
        let row = (idx / 6) as f32;
        let cell_w = (START_W_DIP - 48.0) / 6.0;
        let cell_h = 92.0;
        let x0 = 24.0 + col * cell_w;
        let y0 = 114.0 + row * cell_h;
        rect_f(x0 + 3.0, y0 + 3.0, x0 + cell_w - 3.0, y0 + cell_h - 3.0)
    }

    fn list_area(&self) -> D2D_RECT_F {
        rect_f(24.0, 110.0, START_W_DIP - 24.0, START_H_DIP - FOOTER_H_DIP - 10.0)
    }

    fn list_items(&self) -> Vec<usize> {
        if !self.query.is_empty() {
            search_apps(&self.apps, &self.query)
        } else {
            (0..self.apps.len()).collect()
        }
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
        let list_mode = !self.query.is_empty() || self.show_all_apps;
        let hits = if list_mode { self.list_items() } else { Vec::new() };

        unsafe {
            rt.SetDpi(dpi, dpi);
            rt.BeginDraw();
            rt.Clear(Some(&self.theme.surface_bg));

            // Outer border hairline
            stroke_rounded(
                &rt,
                rect_f(0.5, 0.5, START_W_DIP - 0.5, START_H_DIP - 0.5),
                8.0,
                1.0,
                self.theme.surface_border,
            );

            // Search pill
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
                    draw_text(
                        &rt,
                        body,
                        "Search for apps",
                        text_r,
                        self.theme.text_muted,
                    );
                } else {
                    let display = format!("{}|", self.query);
                    draw_text(&rt, body, &display, text_r, self.theme.text_primary);
                }
            }

            // Header row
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
                    rect_f(32.0, 76.0, 260.0, 102.0),
                    self.theme.text_primary,
                );
            }

            // "All apps >" / "< Back" pill button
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

            // Main content: Pinned Grid OR Search/All Apps list
            if !list_mode {
                for (i, pin) in self.pins.iter().take(18).enumerate() {
                    let r = self.pin_rect(i);
                    if self.hover_index == Some(i as i32) {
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
            } else {
                let area = self.list_area();
                rt.PushAxisAlignedClip(&area, windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
                let row_h = 40.0;
                if hits.is_empty() {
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
                        let y = area.top + pos as f32 * row_h - self.scroll_y;
                        if y + row_h < area.top || y > area.bottom {
                            continue;
                        }
                        let r = rect_f(area.left, y + 2.0, area.right, y + row_h - 2.0);
                        let is_sel = !self.query.is_empty() && pos == self.selected_row;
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
            }

            // Footer bar
            let fy = START_H_DIP - FOOTER_H_DIP;
            fill_rect(&rt, rect_f(0.0, fy, START_W_DIP, START_H_DIP), self.theme.surface_footer);
            fill_rect(&rt, rect_f(0.0, fy, START_W_DIP, fy + 1.0), self.theme.surface_border);

            // User avatar + name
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
                    rect_f(68.0, fy + 12.0, 320.0, fy + 46.0),
                    self.theme.text_primary,
                );
            }

            // Power button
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

    fn launch_target(&mut self, target: &str) {
        self.hide();
        if target.to_lowercase().ends_with(kimpor_common::EXPLORER_EXE) {
            open_folder(None, false);
        } else {
            launch_async(target.to_string(), None, None);
        }
    }

    fn show_power_menu(&mut self) {
        self.menu_open = true;
        unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                self.menu_open = false;
                return;
            };
            const ID_LOCK: usize = 1;
            const ID_SIGNOUT: usize = 2;
            const ID_SLEEP: usize = 3;
            const ID_RESTART: usize = 4;
            const ID_SHUTDOWN: usize = 5;
            const ID_EXPLORER: usize = 6;

            let _ = AppendMenuW(menu, MF_STRING, ID_LOCK, w!("Lock"));
            let _ = AppendMenuW(menu, MF_STRING, ID_SIGNOUT, w!("Sign out"));
            let _ = AppendMenuW(menu, MF_STRING, ID_SLEEP, w!("Sleep"));
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, ID_SHUTDOWN, w!("Shut down"));
            let _ = AppendMenuW(menu, MF_STRING, ID_RESTART, w!("Restart"));
            if !self.preview {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                let _ = AppendMenuW(menu, MF_STRING, ID_EXPLORER, w!("Restore Windows Explorer"));
            }

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let cmd = TrackPopupMenu(
                menu,
                TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_BOTTOMALIGN,
                pt.x,
                pt.y,
                None,
                self.hwnd,
                None,
            );
            let _ = DestroyMenu(menu);
            self.menu_open = false;

            match cmd.0 as usize {
                ID_LOCK => {
                    self.hide();
                    let _ = LockWorkStation();
                }
                ID_SIGNOUT if !self.preview => {
                    self.hide();
                    let _ = ExitWindowsEx(EWX_LOGOFF, SHTDN_REASON_MAJOR_OTHER);
                }
                ID_SLEEP if !self.preview => {
                    self.hide();
                    let rundll = system_exe("rundll32.exe").to_string_lossy().into_owned();
                    launch_async(rundll, Some("powrprof.dll,SetSuspendState 0,1,0".into()), None);
                }
                ID_SHUTDOWN if !self.preview => {
                    self.hide();
                    let sd = system_exe("shutdown.exe").to_string_lossy().into_owned();
                    launch_async(sd, Some("/s /t 0".into()), None);
                }
                ID_RESTART if !self.preview => {
                    self.hide();
                    let sd = system_exe("shutdown.exe").to_string_lossy().into_owned();
                    launch_async(sd, Some("/r /t 0".into()), None);
                }
                ID_EXPLORER if !self.preview => {
                    self.hide();
                    let _ = PostMessageW(
                        Some(self.host_hwnd),
                        WM_START_RESTORE_EXPLORER,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
                _ => {}
            }
        }
    }

    fn show_item_context_menu(&mut self, name: String, target: String, is_pinned_view: bool, pin_idx: Option<usize>) {
        self.menu_open = true;
        unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                self.menu_open = false;
                return;
            };
            const ID_OPEN: usize = 1;
            const ID_PIN_START: usize = 2;
            const ID_UNPIN_START: usize = 3;
            const ID_PIN_TASKBAR: usize = 4;

            let _ = AppendMenuW(menu, MF_STRING, ID_OPEN, w!("Open"));
            if is_pinned_view {
                let _ = AppendMenuW(menu, MF_STRING, ID_UNPIN_START, w!("Unpin from Start"));
            } else {
                let _ = AppendMenuW(menu, MF_STRING, ID_PIN_START, w!("Pin to Start"));
            }
            let _ = AppendMenuW(menu, MF_STRING, ID_PIN_TASKBAR, w!("Pin to taskbar"));

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let cmd = TrackPopupMenu(
                menu,
                TPM_RIGHTBUTTON | TPM_RETURNCMD,
                pt.x,
                pt.y,
                None,
                self.hwnd,
                None,
            );
            let _ = DestroyMenu(menu);
            self.menu_open = false;

            match cmd.0 as usize {
                ID_OPEN => self.launch_target(&target),
                ID_UNPIN_START => {
                    if let Some(i) = pin_idx {
                        if i < self.pins.len() {
                            self.pins.remove(i);
                            save_pins(&self.config_dir, &self.pins);
                            self.invalidate();
                        }
                    }
                }
                ID_PIN_START => {
                    if !self.pins.iter().any(|p| p.target.eq_ignore_ascii_case(&target)) {
                        self.pins.push(PinnedApp { name, target });
                        save_pins(&self.config_dir, &self.pins);
                        self.request_missing_icons();
                        self.invalidate();
                    }
                }
                ID_PIN_TASKBAR => {
                    let boxed = Box::new((name, target));
                    let raw = Box::into_raw(boxed) as isize;
                    let _ = PostMessageW(
                        Some(self.host_hwnd),
                        WM_START_PIN_TASKBAR,
                        WPARAM(0),
                        LPARAM(raw),
                    );
                }
                _ => {}
            }
        }
    }

    fn hit_test_content(&self, x: f32, y: f32) -> Option<usize> {
        let list_mode = !self.query.is_empty() || self.show_all_apps;
        if !list_mode {
            for i in 0..self.pins.len().min(18) {
                let r = self.pin_rect(i);
                if contains(r, x, y) {
                    return Some(i);
                }
            }
            None
        } else {
            let area = self.list_area();
            if !contains(area, x, y) {
                return None;
            }
            let pos = ((y - area.top + self.scroll_y) / 40.0).floor() as isize;
            let count = self.list_items().len() as isize;
            (pos >= 0 && pos < count).then_some(pos as usize)
        }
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
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut StartMenu;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let state = &mut *ptr;

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            state.paint();
            let _ = ValidateRect(Some(hwnd), None);
            LRESULT(0)
        }
        WM_START_DATA => {
            state.drain_worker();
            LRESULT(0)
        }
        WM_ACTIVATE => {
            let active = (wp.0 & 0xFFFF) != WA_INACTIVE as usize;
            if !active && !state.menu_open {
                state.hide();
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let s = state.scale();
            let x = (lp.0 as i16) as f32 / s;
            let y = ((lp.0 >> 16) as i16) as f32 / s;
            let pwr = contains(state.power_btn_rect(), x, y);
            let tog = state.query.is_empty() && contains(state.toggle_btn_rect(), x, y);
            let idx = state.hit_test_content(x, y).map(|i| i as i32);
            if pwr != state.hover_footer_power || tog != state.hover_toggle_btn || idx != state.hover_index {
                state.hover_footer_power = pwr;
                state.hover_toggle_btn = tog;
                state.hover_index = idx;
                state.invalidate();
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp.0 >> 16) as i16) as f32 / 120.0;
            let list_mode = !state.query.is_empty() || state.show_all_apps;
            if list_mode {
                let count = state.list_items().len() as f32;
                let area = state.list_area();
                let max_scroll = (count * 40.0 - (area.bottom - area.top)).max(0.0);
                state.scroll_y = (state.scroll_y - delta * 60.0).clamp(0.0, max_scroll);
                state.invalidate();
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let s = state.scale();
            let x = (lp.0 as i16) as f32 / s;
            let y = ((lp.0 >> 16) as i16) as f32 / s;
            if contains(state.power_btn_rect(), x, y) {
                state.show_power_menu();
                return LRESULT(0);
            }
            if state.query.is_empty() && contains(state.toggle_btn_rect(), x, y) {
                state.show_all_apps = !state.show_all_apps;
                state.scroll_y = 0.0;
                state.invalidate();
                return LRESULT(0);
            }
            if let Some(idx) = state.hit_test_content(x, y) {
                let list_mode = !state.query.is_empty() || state.show_all_apps;
                if !list_mode {
                    if let Some(pin) = state.pins.get(idx).cloned() {
                        state.launch_target(&pin.target);
                    }
                } else {
                    let hits = state.list_items();
                    if let Some(&app_i) = hits.get(idx) {
                        let target = state.apps[app_i].target.clone();
                        state.launch_target(&target);
                    }
                }
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let s = state.scale();
            let x = (lp.0 as i16) as f32 / s;
            let y = ((lp.0 >> 16) as i16) as f32 / s;
            if let Some(idx) = state.hit_test_content(x, y) {
                let list_mode = !state.query.is_empty() || state.show_all_apps;
                if !list_mode {
                    if let Some(pin) = state.pins.get(idx).cloned() {
                        state.show_item_context_menu(pin.name, pin.target, true, Some(idx));
                    }
                } else {
                    let hits = state.list_items();
                    if let Some(&app_i) = hits.get(idx) {
                        let app = state.apps[app_i].clone();
                        state.show_item_context_menu(app.name, app.target, false, None);
                    }
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(wp.0 as u16);
            match vk {
                VK_ESCAPE => {
                    if !state.query.is_empty() {
                        state.query.clear();
                        state.selected_row = 0;
                        state.invalidate();
                    } else {
                        state.hide();
                    }
                }
                VK_BACK => {
                    state.query.pop();
                    state.selected_row = 0;
                    state.scroll_y = 0.0;
                    state.invalidate();
                }
                VK_DOWN => {
                    let n = state.list_items().len();
                    if n > 0 {
                        state.selected_row = (state.selected_row + 1).min(n - 1);
                        state.invalidate();
                    }
                }
                VK_UP => {
                    state.selected_row = state.selected_row.saturating_sub(1);
                    state.invalidate();
                }
                VK_RETURN => {
                    let hits = state.list_items();
                    if let Some(&app_i) = hits.get(state.selected_row) {
                        let target = state.apps[app_i].target.clone();
                        state.launch_target(&target);
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_CHAR => {
            if let Some(ch) = char::from_u32(wp.0 as u32) {
                if !ch.is_control() {
                    state.query.push(ch);
                    state.selected_row = 0;
                    state.scroll_y = 0.0;
                    state.invalidate();
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            state.hide();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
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
        if let Some(found) = apps.iter().find(|a| a.key_lower == w || a.key_lower.contains(w)) {
            if !pins.iter().any(|p: &PinnedApp| p.target.eq_ignore_ascii_case(&found.target)) {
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
