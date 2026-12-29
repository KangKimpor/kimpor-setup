//! Windows 11 style Direct2D + DirectWrite taskbar with centred icons, hover window preview
//! (using live DWM thumbnails), hosted tray icons, system indicators (network, volume, battery),
//! locale clock/date, Show Desktop strip, and right-click switching to Kimpor's Dock.

use crate::d2d::{
    bitmap_from_bgra, create_hwnd_target_from, draw_start_logo, draw_text, fill_rect, fill_rounded,
    rect_f, stroke_rounded, D2d,
};
use crate::session::{scale_dip, TASKBAR_HEIGHT_DIP};
use crate::theme::{apply_dwm_style, rgba, Theme};
use crate::tray_host::{self, TrayIcon};
use crate::util::{
    activate_window, adjust_volume, battery_glyph, enumerate_app_windows, extract_shell_icon,
    file_display_name, hwnd_from_isize, launch_async, launch_task_manager, network_glyph,
    open_folder, poll_system_status, volume_glyph, window_icon_bgra, AppId, RgbaIcon, SystemStatus,
    TrackedWindow,
};
use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::{
    ID2D1Bitmap, ID2D1Factory1, ID2D1HwndRenderTarget, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
};
use windows::Win32::Graphics::DirectWrite::IDWriteTextFormat;
use windows::Win32::Graphics::Dwm::{
    DwmRegisterThumbnail, DwmUnregisterThumbnail, DwmUpdateThumbnailProperties,
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_RECTDESTINATION, DWM_TNP_SOURCECLIENTAREAONLY,
    DWM_TNP_VISIBLE,
};
use windows::Win32::Graphics::Gdi::{InvalidateRect, ValidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::*;

pub const WM_TASKBAR_DATA: u32 = WM_APP + 60;
pub const WM_TASKBAR_OPEN_START: u32 = WM_APP + 61;
pub const WM_TASKBAR_SHOW_DESKTOP: u32 = WM_APP + 62;
pub const WM_TASKBAR_USE_DOCK: u32 = WM_APP + 63;
pub const WM_TASKBAR_RESTORE_EXPLORER: u32 = WM_APP + 64;

const TIMER_POLL_WINDOWS: usize = 1;
const TIMER_POLL_STATUS: usize = 2;

#[derive(Clone, Debug)]
pub struct PinnedTaskbarApp {
    pub name: String,
    pub target: String,
    pub id: AppId,
}

#[derive(Clone, Debug)]
struct TaskButton {
    name: String,
    target: String,
    id: AppId,
    pinned: bool,
    windows: Vec<TrackedWindow>,
    active: bool,
    flashing: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HoverTarget {
    Start,
    Search,
    App(usize),
    TrayOverflow,
    Tray(u32),
    SystemStatus,
    Clock,
    ShowDesktop,
}

enum WorkerMsg {
    Status(SystemStatus),
    Icon(String, RgbaIcon),
}

pub struct TaskbarWindow {
    pub hwnd: HWND,
    host_hwnd: HWND,
    preview: bool,
    config_dir: PathBuf,
    theme: Theme,
    factory: ID2D1Factory1,
    rt: Option<ID2D1HwndRenderTarget>,
    font_clock_time: Option<IDWriteTextFormat>,
    font_clock_date: Option<IDWriteTextFormat>,
    font_icon: Option<IDWriteTextFormat>,

    dpi: u32,
    width_px: u32,
    height_px: u32,
    tracking_mouse: bool,

    pins: Vec<PinnedTaskbarApp>,
    id_cache: HashMap<isize, AppId>,
    flashing: HashSet<isize>,
    buttons: Vec<TaskButton>,
    tray_icons: Vec<TrayIcon>,
    tray_overflow_open: bool,

    raw_icons: HashMap<String, RgbaIcon>,
    bitmaps: HashMap<String, ID2D1Bitmap>,
    requested_icons: HashSet<String>,

    status: SystemStatus,
    hover: Option<HoverTarget>,

    // Hover preview popup
    preview_popup: Option<Box<HoverPreview>>,

    rx: Receiver<WorkerMsg>,
    tx: Sender<WorkerMsg>,
}

impl TaskbarWindow {
    pub fn create(
        d2d: &D2d,
        host_hwnd: HWND,
        preview: bool,
        bounds: RECT,
        config_dir: PathBuf,
        theme: Theme,
    ) -> windows::core::Result<Box<Self>> {
        let (tx, rx) = mpsc::channel();
        let dpi = crate::session::primary_monitor_dpi();
        let pins = load_taskbar_pins(&config_dir);
        let status = SystemStatus {
            time_str: crate::util::format_clock_now().0,
            date_str: crate::util::format_clock_now().1,
            ..Default::default()
        };

        let mut state = Box::new(Self {
            hwnd: HWND::default(),
            host_hwnd,
            preview,
            config_dir,
            theme,
            factory: d2d.factory.clone(),
            rt: None,
            font_clock_time: d2d.ui_font(12.0, false, false).ok(),
            font_clock_date: d2d.ui_font(11.0, false, false).ok(),
            font_icon: d2d.icon_font(15.0).ok(),
            dpi,
            width_px: (bounds.right - bounds.left).max(1) as u32,
            height_px: (bounds.bottom - bounds.top).max(1) as u32,
            tracking_mouse: false,
            pins,
            id_cache: HashMap::new(),
            flashing: HashSet::new(),
            buttons: Vec::new(),
            tray_icons: Vec::new(),
            tray_overflow_open: false,
            raw_icons: HashMap::new(),
            bitmaps: HashMap::new(),
            requested_icons: HashSet::new(),
            status,
            hover: None,
            preview_popup: None,
            rx,
            tx,
        });

        unsafe {
            let hinst = GetModuleHandleW(None)?;
            let cls = if preview {
                w!("KimporTaskbarPreview")
            } else {
                w!("KimporTaskbar")
            };
            let wc = WNDCLASSW {
                lpfnWndProc: Some(taskbar_wnd_proc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: cls,
                ..Default::default()
            };
            RegisterClassW(&wc);

            let (ex, style, title) = if preview {
                (
                    WINDOW_EX_STYLE(0),
                    WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_THICKFRAME | WS_VISIBLE,
                    w!("Kimpor Taskbar (Preview)"),
                )
            } else {
                (
                    WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                    WS_POPUP | WS_VISIBLE,
                    w!("Kimpor Taskbar"),
                )
            };

            let ptr = state.as_mut() as *mut Self as *const c_void;
            let hwnd = CreateWindowExW(
                ex,
                cls,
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
            apply_dwm_style(hwnd, theme.is_dark, preview);

            let mut client = RECT::default();
            if GetClientRect(hwnd, &mut client).is_ok() {
                state.width_px = (client.right - client.left).max(1) as u32;
                state.height_px = (client.bottom - client.top).max(1) as u32;
            }
            let _ = SetTimer(Some(hwnd), TIMER_POLL_WINDOWS, 650, None);
            let _ = SetTimer(Some(hwnd), TIMER_POLL_STATUS, 3000, None);
        }

        state.rt = d2d
            .create_hwnd_target(state.hwnd, state.width_px, state.height_px)
            .ok();
        state.preview_popup = HoverPreview::create(d2d, theme).ok();
        state.refresh_windows();
        state.spawn_status_poll();
        Ok(state)
    }

    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
        if !self.hwnd.is_invalid() {
            apply_dwm_style(self.hwnd, theme.is_dark, self.preview);
        }
        if let Some(p) = &mut self.preview_popup {
            p.set_theme(theme);
        }
        self.invalidate();
    }

    pub fn pin_app(&mut self, name: String, target: String) {
        if self.pins.iter().any(|p| p.target.eq_ignore_ascii_case(&target)) {
            return;
        }
        let id = app_id_from_target(&target);
        self.pins.push(PinnedTaskbarApp { name, target, id });
        save_taskbar_pins(&self.config_dir, &self.pins);
        self.refresh_windows();
    }

    pub fn mark_flashing(&mut self, hwnd: isize, on: bool) {
        if on {
            self.flashing.insert(hwnd);
        } else {
            self.flashing.remove(&hwnd);
        }
        self.refresh_windows();
    }

    pub fn refresh_tray(&mut self) {
        self.tray_icons = tray_host::visible_icons();
        self.invalidate();
    }

    pub fn refresh_windows(&mut self) {
        let running = enumerate_app_windows(&mut self.id_cache, &self.flashing);
        self.flashing
            .retain(|h| running.iter().any(|w| w.hwnd == *h && !w.active));

        let mut buttons: Vec<TaskButton> = self
            .pins
            .iter()
            .map(|p| TaskButton {
                name: p.name.clone(),
                target: p.target.clone(),
                id: p.id.clone(),
                pinned: true,
                windows: Vec::new(),
                active: false,
                flashing: false,
            })
            .collect();

        for win in running {
            if let Some(btn) = buttons.iter_mut().find(|b| b.id.matches(&win.id)) {
                btn.active |= win.active;
                btn.flashing |= win.flashing;
                btn.windows.push(win);
            } else {
                let target = if !win.id.aumid.is_empty() {
                    format!("shell:AppsFolder\\{}", win.id.aumid)
                } else {
                    win.id.exe.clone()
                };
                let name = if !win.id.exe.is_empty() {
                    file_display_name(&win.id.exe)
                } else {
                    win.title.clone()
                };
                buttons.push(TaskButton {
                    name,
                    target,
                    id: win.id.clone(),
                    pinned: false,
                    active: win.active,
                    flashing: win.flashing,
                    windows: vec![win],
                });
            }
        }

        self.buttons = buttons;
        self.request_missing_icons();
        self.invalidate();
    }

    /// Activates or launches the N-th (0-indexed) taskbar app button (for `Win+1..9`).
    pub fn activate_index(&mut self, idx: usize, new_instance: bool) {
        let Some(btn) = self.buttons.get(idx).cloned() else {
            return;
        };
        if new_instance || btn.windows.is_empty() {
            launch_taskbar_target(&btn.target, new_instance);
        } else {
            activate_or_toggle_group(&btn.windows);
        }
    }

    pub fn window_rect(&self) -> RECT {
        let mut r = RECT::default();
        unsafe {
            let _ = GetWindowRect(self.hwnd, &mut r);
        }
        r
    }

    pub fn hide_hover_preview(&mut self) {
        if let Some(p) = &mut self.preview_popup {
            p.hide();
        }
    }

    fn spawn_status_poll(&self) {
        let tx = self.tx.clone();
        let hwnd_raw = self.hwnd.0 as isize;
        let _ = std::thread::Builder::new()
            .name("taskbar-status".into())
            .stack_size(128 << 10)
            .spawn(move || {
                let status = poll_system_status();
                let _ = tx.send(WorkerMsg::Status(status));
                unsafe {
                    let _ = PostMessageW(
                        Some(HWND(hwnd_raw as *mut c_void)),
                        WM_TASKBAR_DATA,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            });
    }

    fn request_missing_icons(&mut self) {
        let mut todo: Vec<(String, Option<isize>)> = Vec::new();
        for btn in &self.buttons {
            let key = btn.id.key();
            if !self.raw_icons.contains_key(&key) && self.requested_icons.insert(key.clone()) {
                let hwnd = btn.windows.first().map(|w| w.hwnd);
                todo.push((btn.target.clone(), hwnd));
            }
        }
        if todo.is_empty() {
            return;
        }
        let keys_targets: Vec<(String, String, Option<isize>)> = self
            .buttons
            .iter()
            .filter_map(|b| {
                let k = b.id.key();
                todo.iter()
                    .find(|(t, _)| t == &b.target)
                    .map(|(_, h)| (k, b.target.clone(), *h))
            })
            .collect();
        let tx = self.tx.clone();
        let hwnd_raw = self.hwnd.0 as isize;
        let _ = std::thread::Builder::new()
            .name("taskbar-icons".into())
            .stack_size(256 << 10)
            .spawn(move || unsafe {
                let _ = windows::Win32::System::Com::CoInitializeEx(
                    None,
                    windows::Win32::System::Com::COINIT_APARTMENTTHREADED
                        | windows::Win32::System::Com::COINIT_DISABLE_OLE1DDE,
                );
                for (key, target, win_hwnd) in keys_targets {
                    let icon = extract_shell_icon(&target, 32)
                        .or_else(|| win_hwnd.and_then(|h| window_icon_bgra(hwnd_from_isize(h), 32)));
                    if let Some(ic) = icon {
                        let _ = tx.send(WorkerMsg::Icon(key, ic));
                        let _ = PostMessageW(
                            Some(HWND(hwnd_raw as *mut c_void)),
                            WM_TASKBAR_DATA,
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
                WorkerMsg::Status(s) => {
                    if s != self.status {
                        self.status = s;
                        dirty = true;
                    }
                }
                WorkerMsg::Icon(key, ic) => {
                    if let Some(rt) = &self.rt {
                        if let Ok(bmp) = bitmap_from_bgra(rt, ic.width, ic.height, &ic.bgra) {
                            self.bitmaps.insert(key.clone(), bmp);
                        }
                    }
                    self.raw_icons.insert(key, ic);
                    dirty = true;
                }
            }
        }
        if dirty {
            self.invalidate();
        }
    }

    fn scale(&self) -> f32 {
        self.dpi.max(96) as f32 / 96.0
    }

    fn dip_size(&self) -> (f32, f32) {
        let s = self.scale();
        (self.width_px as f32 / s, self.height_px as f32 / s)
    }

    fn invalidate(&self) {
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
    }

    fn layout(&self) -> TaskbarLayout {
        let (w, h) = self.dip_size();
        let btn_w = 40.0;
        let btn_h = 40.0_f32.min(h - 6.0);
        let btn_y = (h - btn_h) * 0.5;
        let gap = 4.0;

        // Right-side anchored elements (right to left)
        let show_desktop = rect_f(w - 7.0, 0.0, w, h);
        let clock = rect_f(show_desktop.left - 82.0, 4.0, show_desktop.left - 4.0, h - 4.0);
        let sys_w = if self.status.battery_percent.is_some() {
            76.0
        } else {
            52.0
        };
        let system_status = rect_f(clock.left - sys_w - 4.0, 4.0, clock.left - 4.0, h - 4.0);

        let mut tray_slots = Vec::new();
        let mut cursor_x = system_status.left - 6.0;
        let max_inline = if self.tray_overflow_open { 12 } else { 4 };
        let shown_count = self.tray_icons.len().min(max_inline);
        for ic in self.tray_icons.iter().take(shown_count).rev() {
            let r = rect_f(cursor_x - 26.0, btn_y + 4.0, cursor_x, btn_y + btn_h - 4.0);
            tray_slots.push((ic.key, r));
            cursor_x = r.left - 2.0;
        }
        tray_slots.reverse();

        let tray_overflow = if self.tray_icons.len() > 4 {
            let r = rect_f(cursor_x - 24.0, btn_y + 4.0, cursor_x, btn_y + btn_h - 4.0);
            cursor_x = r.left - 4.0;
            Some(r)
        } else {
            None
        };

        // Centred strip: Start + Search + app buttons (clamped left of tray area)
        let total_items = 2 + self.buttons.len();
        let strip_w = total_items as f32 * btn_w + (total_items.saturating_sub(1)) as f32 * gap;
        let max_right = (cursor_x - 10.0).max(120.0);
        let start_x = ((w - strip_w) * 0.5).min(max_right - strip_w).max(8.0);

        let start = rect_f(start_x, btn_y, start_x + btn_w, btn_y + btn_h);
        let search = rect_f(start.right + gap, btn_y, start.right + gap + btn_w, btn_y + btn_h);
        let mut apps = Vec::with_capacity(self.buttons.len());
        let mut x = search.right + gap;
        for _ in &self.buttons {
            if x + btn_w > max_right {
                break;
            }
            apps.push(rect_f(x, btn_y, x + btn_w, btn_y + btn_h));
            x += btn_w + gap;
        }

        TaskbarLayout {
            start,
            search,
            apps,
            tray_overflow,
            tray_slots,
            system_status,
            clock,
            show_desktop,
        }
    }

    fn hit_test(&self, x: f32, y: f32) -> Option<HoverTarget> {
        let lay = self.layout();
        if contains(lay.start, x, y) {
            return Some(HoverTarget::Start);
        }
        if contains(lay.search, x, y) {
            return Some(HoverTarget::Search);
        }
        for (i, r) in lay.apps.iter().enumerate() {
            if contains(*r, x, y) {
                return Some(HoverTarget::App(i));
            }
        }
        if lay.tray_overflow.is_some_and(|r| contains(r, x, y)) {
            return Some(HoverTarget::TrayOverflow);
        }
        for (key, r) in &lay.tray_slots {
            if contains(*r, x, y) {
                return Some(HoverTarget::Tray(*key));
            }
        }
        if contains(lay.system_status, x, y) {
            return Some(HoverTarget::SystemStatus);
        }
        if contains(lay.clock, x, y) {
            return Some(HoverTarget::Clock);
        }
        if contains(lay.show_desktop, x, y) {
            return Some(HoverTarget::ShowDesktop);
        }
        None
    }

    fn sync_tray_rects(&self, lay: &TaskbarLayout) {
        if self.preview {
            return;
        }
        let wr = self.window_rect();
        let s = self.scale();
        let rects: Vec<(u32, RECT)> = lay
            .tray_slots
            .iter()
            .map(|(k, r)| {
                (
                    *k,
                    RECT {
                        left: wr.left + (r.left * s).round() as i32,
                        top: wr.top + (r.top * s).round() as i32,
                        right: wr.left + (r.right * s).round() as i32,
                        bottom: wr.top + (r.bottom * s).round() as i32,
                    },
                )
            })
            .collect();
        tray_host::update_icon_rects(rects);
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
        let lay = self.layout();
        self.sync_tray_rects(&lay);
        let dpi = self.dpi.max(96) as f32;
        let (w_dip, h_dip) = self.dip_size();

        unsafe {
            rt.SetDpi(dpi, dpi);
            rt.BeginDraw();
            rt.Clear(Some(&self.theme.taskbar_bg));

            // Top 1px separator hairline
            fill_rect(&rt, rect_f(0.0, 0.0, w_dip, 1.0), self.theme.taskbar_border);

            // Start button
            if self.hover == Some(HoverTarget::Start) {
                fill_rounded(&rt, lay.start, 6.0, self.theme.item_hover);
            }
            let logo_r = rect_f(
                lay.start.left + 10.0,
                lay.start.top + 10.0,
                lay.start.right - 10.0,
                lay.start.bottom - 10.0,
            );
            draw_start_logo(&rt, logo_r, self.theme.is_dark);

            // Search button
            if self.hover == Some(HoverTarget::Search) {
                fill_rounded(&rt, lay.search, 6.0, self.theme.item_hover);
            }
            if let Some(ico) = &self.font_icon {
                draw_text(&rt, ico, "\u{E721}", lay.search, self.theme.text_primary);
            }

            // App buttons
            for (i, r) in lay.apps.iter().enumerate() {
                let btn = &self.buttons[i];
                let hovered = self.hover == Some(HoverTarget::App(i));
                if btn.flashing {
                    fill_rounded(&rt, *r, 6.0, rgba(255, 160, 40, 0.28));
                } else if btn.active {
                    fill_rounded(&rt, *r, 6.0, self.theme.item_active);
                    stroke_rounded(&rt, *r, 6.0, 1.0, self.theme.surface_border);
                } else if hovered {
                    fill_rounded(&rt, *r, 6.0, self.theme.item_hover);
                }

                let cx = (r.left + r.right) * 0.5;
                let cy = (r.top + r.bottom) * 0.5;
                let icon_r = rect_f(cx - 12.0, cy - 12.0, cx + 12.0, cy + 12.0);
                if let Some(bmp) = self.bitmaps.get(&btn.id.key()) {
                    rt.DrawBitmap(
                        bmp,
                        Some(&icon_r),
                        1.0,
                        D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                        None,
                    );
                } else {
                    fill_rounded(&rt, icon_r, 5.0, self.theme.accent);
                }

                // Windows 11 bottom running/active pill indicator
                if !btn.windows.is_empty() {
                    let pill_w = if btn.active { 16.0 } else { 6.0 };
                    let pill_c = if btn.active {
                        self.theme.accent
                    } else {
                        self.theme.indicator_inactive
                    };
                    fill_rounded(
                        &rt,
                        rect_f(cx - pill_w * 0.5, r.bottom - 3.5, cx + pill_w * 0.5, r.bottom - 0.5),
                        1.5,
                        pill_c,
                    );
                }
            }

            // Tray overflow chevron
            if let Some(ov) = lay.tray_overflow {
                if self.hover == Some(HoverTarget::TrayOverflow) {
                    fill_rounded(&rt, ov, 5.0, self.theme.item_hover);
                }
                if let Some(ico) = &self.font_icon {
                    let glyph = if self.tray_overflow_open {
                        "\u{E70D}"
                    } else {
                        "\u{E70E}"
                    };
                    draw_text(&rt, ico, glyph, ov, self.theme.text_primary);
                }
            }

            // Hosted tray icons
            for (key, r) in &lay.tray_slots {
                if self.hover == Some(HoverTarget::Tray(*key)) {
                    fill_rounded(&rt, *r, 5.0, self.theme.item_hover);
                }
                if let Some(ic) = self.tray_icons.iter().find(|i| i.key == *key) {
                    if let Some(px) = &ic.icon {
                        if let Ok(bmp) = bitmap_from_bgra(&rt, px.width, px.height, &px.bgra) {
                            let cx = (r.left + r.right) * 0.5;
                            let cy = (r.top + r.bottom) * 0.5;
                            let ir = rect_f(cx - 8.0, cy - 8.0, cx + 8.0, cy + 8.0);
                            rt.DrawBitmap(&bmp, Some(&ir), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
                        }
                    }
                }
            }

            // System indicators (Network + Volume + Battery)
            if self.hover == Some(HoverTarget::SystemStatus) {
                fill_rounded(&rt, lay.system_status, 6.0, self.theme.item_hover);
            }
            if let Some(ico) = &self.font_icon {
                let mut sx = lay.system_status.left + 4.0;
                let y0 = lay.system_status.top;
                let y1 = lay.system_status.bottom;
                draw_text(
                    &rt,
                    ico,
                    network_glyph(self.status.network),
                    rect_f(sx, y0, sx + 22.0, y1),
                    self.theme.text_primary,
                );
                sx += 22.0;
                draw_text(
                    &rt,
                    ico,
                    volume_glyph(self.status.volume, self.status.muted),
                    rect_f(sx, y0, sx + 22.0, y1),
                    self.theme.text_primary,
                );
                sx += 22.0;
                if let Some(pct) = self.status.battery_percent {
                    draw_text(
                        &rt,
                        ico,
                        battery_glyph(pct, self.status.plugged),
                        rect_f(sx, y0, sx + 22.0, y1),
                        self.theme.text_primary,
                    );
                }
            }

            // Clock (Time + Date)
            if self.hover == Some(HoverTarget::Clock) {
                fill_rounded(&rt, lay.clock, 6.0, self.theme.item_hover);
            }
            let mid = (lay.clock.top + lay.clock.bottom) * 0.5;
            if let Some(ft) = &self.font_clock_time {
                draw_text(
                    &rt,
                    ft,
                    &self.status.time_str,
                    rect_f(lay.clock.left + 8.0, lay.clock.top + 2.0, lay.clock.right - 6.0, mid + 1.0),
                    self.theme.text_primary,
                );
            }
            if let Some(fd) = &self.font_clock_date {
                draw_text(
                    &rt,
                    fd,
                    &self.status.date_str,
                    rect_f(lay.clock.left + 8.0, mid - 1.0, lay.clock.right - 6.0, lay.clock.bottom - 2.0),
                    self.theme.text_secondary,
                );
            }

            // Show Desktop sliver
            if self.hover == Some(HoverTarget::ShowDesktop) {
                fill_rect(
                    &rt,
                    rect_f(lay.show_desktop.left, 8.0, lay.show_desktop.left + 1.0, h_dip - 8.0),
                    self.theme.text_muted,
                );
                fill_rect(&rt, lay.show_desktop, self.theme.item_hover);
            }

            if rt.EndDraw(None, None) == Err(D2DERR_RECREATE_TARGET.into()) {
                self.rt = None;
                self.bitmaps.clear();
            }
        }
    }

    fn update_hover_preview(&mut self, target: Option<HoverTarget>) {
        if let Some(HoverTarget::App(idx)) = target {
            if let Some(btn) = self.buttons.get(idx) {
                if let Some(win) = btn.windows.first() {
                    let lay = self.layout();
                    if let Some(r) = lay.apps.get(idx) {
                        let wr = self.window_rect();
                        let s = self.scale();
                        let anchor_cx = wr.left + (((r.left + r.right) * 0.5) * s).round() as i32;
                        let anchor_top = wr.top;
                        if let Some(popup) = &mut self.preview_popup {
                            popup.show_for_window(
                                win.hwnd,
                                &win.title,
                                win.minimized,
                                anchor_cx,
                                anchor_top,
                                self.dpi,
                            );
                            return;
                        }
                    }
                }
            }
        }
        self.hide_hover_preview();
    }

    fn show_taskbar_context_menu(&mut self, pt: POINT, target: Option<HoverTarget>) {
        self.hide_hover_preview();
        unsafe {
            let Ok(menu) = CreatePopupMenu() else { return };
            const ID_LAUNCH: usize = 101;
            const ID_PIN: usize = 102;
            const ID_UNPIN: usize = 103;
            const ID_CLOSE_ALL: usize = 104;
            const ID_USE_DOCK: usize = 201;
            const ID_TASKMGR: usize = 202;
            const ID_SETTINGS: usize = 203;
            const ID_RESTORE_EXP: usize = 204;

            if let Some(HoverTarget::App(idx)) = target {
                if let Some(btn) = self.buttons.get(idx) {
                    let _ = AppendMenuW(menu, MF_STRING, ID_LAUNCH, w!("Open new window"));
                    if btn.pinned {
                        let _ = AppendMenuW(menu, MF_STRING, ID_UNPIN, w!("Unpin from taskbar"));
                    } else {
                        let _ = AppendMenuW(menu, MF_STRING, ID_PIN, w!("Pin to taskbar"));
                    }
                    if !btn.windows.is_empty() {
                        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                        let _ = AppendMenuW(menu, MF_STRING, ID_CLOSE_ALL, w!("Close window"));
                    }
                }
            } else {
                let _ = AppendMenuW(menu, MF_STRING, ID_USE_DOCK, w!("Use Kimpor's Dock"));
                let _ = AppendMenuW(menu, MF_STRING, ID_TASKMGR, w!("Task Manager"));
                let _ = AppendMenuW(menu, MF_STRING, ID_SETTINGS, w!("Taskbar settings"));
                if !self.preview {
                    let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                    let _ = AppendMenuW(menu, MF_STRING, ID_RESTORE_EXP, w!("Restore Windows Explorer..."));
                }
            }

            let _ = SetForegroundWindow(self.hwnd);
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

            match cmd.0 as usize {
                ID_LAUNCH => {
                    if let Some(HoverTarget::App(idx)) = target {
                        if let Some(btn) = self.buttons.get(idx) {
                            launch_taskbar_target(&btn.target, true);
                        }
                    }
                }
                ID_PIN => {
                    if let Some(HoverTarget::App(idx)) = target {
                        if let Some(btn) = self.buttons.get(idx).cloned() {
                            self.pin_app(btn.name, btn.target);
                        }
                    }
                }
                ID_UNPIN => {
                    if let Some(HoverTarget::App(idx)) = target {
                        if let Some(btn) = self.buttons.get(idx).cloned() {
                            self.pins.retain(|p| !p.id.matches(&btn.id));
                            save_taskbar_pins(&self.config_dir, &self.pins);
                            self.refresh_windows();
                        }
                    }
                }
                ID_CLOSE_ALL => {
                    if let Some(HoverTarget::App(idx)) = target {
                        if let Some(btn) = self.buttons.get(idx) {
                            for w in &btn.windows {
                                let _ = PostMessageW(
                                    Some(hwnd_from_isize(w.hwnd)),
                                    WM_CLOSE,
                                    WPARAM(0),
                                    LPARAM(0),
                                );
                            }
                        }
                    }
                }
                ID_USE_DOCK => {
                    let _ = PostMessageW(
                        Some(self.host_hwnd),
                        WM_TASKBAR_USE_DOCK,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
                ID_TASKMGR => launch_task_manager(),
                ID_SETTINGS => launch_async("ms-settings:taskbar".into(), None, None),
                ID_RESTORE_EXP if !self.preview => {
                    let res = MessageBoxW(
                        Some(self.hwnd),
                        w!("Restore Windows Explorer as your desktop shell now?"),
                        w!("Kimpor Shell"),
                        MB_YESNO | MB_ICONQUESTION,
                    );
                    if res == IDYES {
                        let _ = PostMessageW(
                            Some(self.host_hwnd),
                            WM_TASKBAR_RESTORE_EXPLORER,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
                _ => {}
            }
        }
    }
}

struct TaskbarLayout {
    start: D2D_RECT_F,
    search: D2D_RECT_F,
    apps: Vec<D2D_RECT_F>,
    tray_overflow: Option<D2D_RECT_F>,
    tray_slots: Vec<(u32, D2D_RECT_F)>,
    system_status: D2D_RECT_F,
    clock: D2D_RECT_F,
    show_desktop: D2D_RECT_F,
}

fn contains(r: D2D_RECT_F, x: f32, y: f32) -> bool {
    x >= r.left && x <= r.right && y >= r.top && y <= r.bottom
}

unsafe extern "system" fn taskbar_wnd_proc(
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
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut TaskbarWindow;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let state = &mut *ptr;

    match msg {
        WM_SYSCOMMAND if (wp.0 & 0xFFF0) == SC_TASKLIST as usize => {
            // Ctrl+Shift+Esc routed to Taskman window by win32k!
            launch_task_manager();
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_SIZE => {
            let w = (lp.0 & 0xFFFF) as u32;
            let h = ((lp.0 >> 16) & 0xFFFF) as u32;
            if w > 0 && h > 0 {
                state.width_px = w;
                state.height_px = h;
                if let Some(rt) = &state.rt {
                    let _ = rt.Resize(&windows::Win32::Graphics::Direct2D::Common::D2D_SIZE_U {
                        width: w,
                        height: h,
                    });
                }
                state.invalidate();
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            state.dpi = (wp.0 & 0xFFFF) as u32;
            state.invalidate();
            LRESULT(0)
        }
        WM_TIMER => {
            match wp.0 {
                TIMER_POLL_WINDOWS => state.refresh_windows(),
                TIMER_POLL_STATUS => state.spawn_status_poll(),
                _ => {}
            }
            LRESULT(0)
        }
        WM_TASKBAR_DATA => {
            state.drain_worker();
            LRESULT(0)
        }
        WM_PAINT => {
            state.paint();
            let _ = ValidateRect(Some(hwnd), None);
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            if !state.tracking_mouse {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut tme);
                state.tracking_mouse = true;
            }
            let s = state.scale();
            let x = (lp.0 as i16) as f32 / s;
            let y = ((lp.0 >> 16) as i16) as f32 / s;
            let h = state.hit_test(x, y);
            if h != state.hover {
                state.hover = h;
                state.update_hover_preview(h);
                state.invalidate();
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            state.tracking_mouse = false;
            state.hover = None;
            // Keep preview open if cursor moved directly onto the hover preview card.
            let over_preview = state.preview_popup.as_ref().is_some_and(|p| p.cursor_inside());
            if !over_preview {
                state.hide_hover_preview();
            }
            state.invalidate();
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            if state.hover == Some(HoverTarget::SystemStatus) {
                let delta = ((wp.0 >> 16) as i16) as f32 / 120.0;
                adjust_volume(delta * 0.04, false);
                state.spawn_status_poll();
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            state.hide_hover_preview();
            let s = state.scale();
            let x = (lp.0 as i16) as f32 / s;
            let y = ((lp.0 >> 16) as i16) as f32 / s;
            match state.hit_test(x, y) {
                Some(HoverTarget::Start) => {
                    let _ = PostMessageW(
                        Some(state.host_hwnd),
                        WM_TASKBAR_OPEN_START,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
                Some(HoverTarget::Search) => {
                    let _ = PostMessageW(
                        Some(state.host_hwnd),
                        WM_TASKBAR_OPEN_START,
                        WPARAM(1),
                        LPARAM(0),
                    );
                }
                Some(HoverTarget::App(idx)) => state.activate_index(idx, false),
                Some(HoverTarget::TrayOverflow) => {
                    state.tray_overflow_open = !state.tray_overflow_open;
                    state.invalidate();
                }
                Some(HoverTarget::Tray(key)) => {
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    tray_host::click_icon(key, false, pt.x, pt.y);
                }
                Some(HoverTarget::SystemStatus) => {
                    adjust_volume(0.0, true);
                    state.spawn_status_poll();
                }
                Some(HoverTarget::ShowDesktop) => {
                    let _ = PostMessageW(
                        Some(state.host_hwnd),
                        WM_TASKBAR_SHOW_DESKTOP,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let s = state.scale();
            let x = (lp.0 as i16) as f32 / s;
            let y = ((lp.0 >> 16) as i16) as f32 / s;
            let hit = state.hit_test(x, y);
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            if let Some(HoverTarget::Tray(key)) = hit {
                tray_host::click_icon(key, true, pt.x, pt.y);
            } else {
                state.show_taskbar_context_menu(pt, hit);
            }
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

/// Live hover preview popup showing a running window's title, state, and DWM thumbnail.
struct HoverPreview {
    hwnd: HWND,
    theme: Theme,
    rt: Option<ID2D1HwndRenderTarget>,
    font_title: Option<IDWriteTextFormat>,
    font_sub: Option<IDWriteTextFormat>,
    font_icon: Option<IDWriteTextFormat>,
    dpi: u32,
    target_hwnd: isize,
    title: String,
    minimized: bool,
    thumb: isize,
    hover_close: bool,
    tracking_mouse: bool,
}

impl HoverPreview {
    const W_DIP: f32 = 240.0;
    const H_DIP: f32 = 166.0;

    fn close_rect() -> D2D_RECT_F {
        rect_f(Self::W_DIP - 30.0, 4.0, Self::W_DIP - 6.0, 28.0)
    }

    fn create(d2d: &D2d, theme: Theme) -> windows::core::Result<Box<Self>> {
        let dpi = crate::session::primary_monitor_dpi();
        let w = scale_dip(Self::W_DIP as i32, dpi) as u32;
        let h = scale_dip(Self::H_DIP as i32, dpi) as u32;
        let mut state = Box::new(Self {
            hwnd: HWND::default(),
            theme,
            rt: None,
            font_title: d2d.ui_font(12.0, true, false).ok(),
            font_sub: d2d.ui_font(11.0, false, false).ok(),
            font_icon: d2d.icon_font(10.0).ok(),
            dpi,
            target_hwnd: 0,
            title: String::new(),
            minimized: false,
            thumb: 0,
            hover_close: false,
            tracking_mouse: false,
        });
        unsafe {
            let hinst = GetModuleHandleW(None)?;
            let cls = w!("KimporTaskbarPreviewCard");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(preview_card_proc),
                hInstance: hinst.into(),
                lpszClassName: cls,
                ..Default::default()
            };
            RegisterClassW(&wc);
            let ptr = state.as_mut() as *mut Self as *const c_void;
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                cls,
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                w as i32,
                h as i32,
                None,
                None,
                Some(hinst.into()),
                Some(ptr),
            )?;
            state.hwnd = hwnd;
            apply_dwm_style(hwnd, theme.is_dark, true);
        }
        state.rt = d2d.create_hwnd_target(state.hwnd, w, h).ok();
        Ok(state)
    }

    fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
        if !self.hwnd.is_invalid() {
            apply_dwm_style(self.hwnd, theme.is_dark, true);
        }
    }

    fn show_for_window(
        &mut self,
        target: isize,
        title: &str,
        minimized: bool,
        anchor_cx: i32,
        anchor_top: i32,
        dpi: u32,
    ) {
        self.dpi = dpi;
        self.target_hwnd = target;
        self.title = title.to_string();
        self.minimized = minimized;
        self.unregister_thumb();

        let w = scale_dip(Self::W_DIP as i32, dpi);
        let h = scale_dip(Self::H_DIP as i32, dpi);
        let gap = scale_dip(8, dpi);
        let mon = crate::session::primary_monitor_rect();
        let x = (anchor_cx - w / 2).clamp(mon.left + gap, (mon.right - w - gap).max(mon.left));
        let y = (anchor_top - h - gap).max(mon.top + gap);

        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                w,
                h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            if let Ok(th) = DwmRegisterThumbnail(self.hwnd, hwnd_from_isize(target)) {
                self.thumb = th;
                let pad = scale_dip(10, dpi);
                let top = scale_dip(34, dpi);
                let props = DWM_THUMBNAIL_PROPERTIES {
                    dwFlags: DWM_TNP_RECTDESTINATION
                        | DWM_TNP_VISIBLE
                        | DWM_TNP_SOURCECLIENTAREAONLY,
                    rcDestination: RECT {
                        left: pad,
                        top,
                        right: w - pad,
                        bottom: h - pad,
                    },
                    fVisible: BOOL(1),
                    fSourceClientAreaOnly: BOOL(1),
                    ..Default::default()
                };
                let _ = DwmUpdateThumbnailProperties(th, &props);
            }
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    fn cursor_inside(&self) -> bool {
        unsafe {
            if !IsWindowVisible(self.hwnd).as_bool() {
                return false;
            }
            let (mut pt, mut r) = (POINT::default(), RECT::default());
            GetCursorPos(&mut pt).is_ok()
                && GetWindowRect(self.hwnd, &mut r).is_ok()
                && pt.x >= r.left
                && pt.x <= r.right
                && pt.y >= r.top
                && pt.y <= r.bottom
        }
    }

    fn hide(&mut self) {
        self.hover_close = false;
        self.tracking_mouse = false;
        self.unregister_thumb();
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    fn unregister_thumb(&mut self) {
        if self.thumb != 0 {
            unsafe {
                let _ = DwmUnregisterThumbnail(self.thumb);
            }
            self.thumb = 0;
        }
    }

    fn paint(&mut self) {
        let Some(rt) = self.rt.clone() else { return };
        let dpi = self.dpi.max(96) as f32;
        unsafe {
            rt.SetDpi(dpi, dpi);
            rt.BeginDraw();
            rt.Clear(Some(&self.theme.surface_bg));
            stroke_rounded(
                &rt,
                rect_f(0.5, 0.5, Self::W_DIP - 0.5, Self::H_DIP - 0.5),
                8.0,
                1.0,
                self.theme.surface_border,
            );
            if let Some(ft) = &self.font_title {
                draw_text(
                    &rt,
                    ft,
                    &self.title,
                    rect_f(12.0, 6.0, Self::W_DIP - 34.0, 28.0),
                    self.theme.text_primary,
                );
            }
            let cr = Self::close_rect();
            if self.hover_close {
                fill_rounded(&rt, cr, 4.0, self.theme.close_hover);
            }
            if let Some(fi) = &self.font_icon {
                let c = if self.hover_close {
                    rgba(255, 255, 255, 1.0)
                } else {
                    self.theme.text_secondary
                };
                draw_text(&rt, fi, "\u{E8BB}", cr, c);
            }
            if self.thumb == 0 {
                let state_text = if self.minimized {
                    "Minimized window"
                } else {
                    "Running window"
                };
                if let Some(fs) = &self.font_sub {
                    draw_text(
                        &rt,
                        fs,
                        state_text,
                        rect_f(12.0, 66.0, Self::W_DIP - 12.0, 100.0),
                        self.theme.text_secondary,
                    );
                }
            }
            let _ = rt.EndDraw(None, None);
        }
    }
}

impl Drop for HoverPreview {
    fn drop(&mut self) {
        self.unregister_thumb();
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

unsafe extern "system" fn preview_card_proc(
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
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut HoverPreview;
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
        WM_MOUSEMOVE => {
            if !state.tracking_mouse {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut tme);
                state.tracking_mouse = true;
            }
            let s = state.dpi.max(96) as f32 / 96.0;
            let x = (lp.0 as i16) as f32 / s;
            let y = ((lp.0 >> 16) as i16) as f32 / s;
            let over = contains(HoverPreview::close_rect(), x, y);
            if over != state.hover_close {
                state.hover_close = over;
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            state.hide();
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let s = state.dpi.max(96) as f32 / 96.0;
            let x = (lp.0 as i16) as f32 / s;
            let y = ((lp.0 >> 16) as i16) as f32 / s;
            let target = hwnd_from_isize(state.target_hwnd);
            if contains(HoverPreview::close_rect(), x, y) {
                let _ = PostMessageW(Some(target), WM_CLOSE, WPARAM(0), LPARAM(0));
            } else if state.target_hwnd != 0 {
                activate_window(target);
            }
            state.hide();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn activate_or_toggle_group(windows: &[TrackedWindow]) {
    if windows.len() == 1 {
        let w = &windows[0];
        let h = hwnd_from_isize(w.hwnd);
        if w.active && !w.minimized {
            unsafe {
                let _ = ShowWindowAsync(h, SW_MINIMIZE);
            }
        } else {
            activate_window(h);
        }
        return;
    }
    // Cycle to the next window in the group.
    if let Some(cur) = windows.iter().position(|w| w.active) {
        let next = &windows[(cur + 1) % windows.len()];
        activate_window(hwnd_from_isize(next.hwnd));
    } else if let Some(first) = windows.first() {
        activate_window(hwnd_from_isize(first.hwnd));
    }
}

fn launch_taskbar_target(target: &str, new_window: bool) {
    if target.to_lowercase().ends_with(kimpor_common::EXPLORER_EXE) {
        open_folder(None, new_window);
    } else {
        launch_async(target.to_string(), None, None);
    }
}

fn app_id_from_target(target: &str) -> AppId {
    if let Some(aumid) = target.strip_prefix("shell:AppsFolder\\") {
        AppId {
            aumid: aumid.to_string(),
            exe: String::new(),
        }
    } else {
        AppId {
            aumid: String::new(),
            exe: target.to_lowercase(),
        }
    }
}

fn load_taskbar_pins(config_dir: &Path) -> Vec<PinnedTaskbarApp> {
    if let Ok(text) = std::fs::read_to_string(config_dir.join("taskbar-pins.txt")) {
        let loaded: Vec<PinnedTaskbarApp> = text
            .lines()
            .filter_map(|l| {
                let (name, target) = l.split_once('\t')?;
                (!name.is_empty() && !target.is_empty()).then(|| PinnedTaskbarApp {
                    name: name.to_string(),
                    target: target.to_string(),
                    id: app_id_from_target(target),
                })
            })
            .collect();
        if !loaded.is_empty() {
            return loaded;
        }
    }
    default_taskbar_pins()
}

fn default_taskbar_pins() -> Vec<PinnedTaskbarApp> {
    let mut pins = Vec::new();
    if let Some(exp) = kimpor_common::sibling(kimpor_common::EXPLORER_EXE) {
        let t = exp.to_string_lossy().into_owned();
        pins.push(PinnedTaskbarApp {
            name: "Kimpor Explorer".into(),
            id: app_id_from_target(&t),
            target: t,
        });
    }
    let settings = "shell:AppsFolder\\windows.immersivecontrolpanel_cw5n1h2txyewy!microsoft.windows.immersivecontrolpanel".to_string();
    pins.push(PinnedTaskbarApp {
        name: "Settings".into(),
        id: app_id_from_target(&settings),
        target: settings,
    });
    let notepad = crate::util::system_exe("notepad.exe")
        .to_string_lossy()
        .into_owned();
    if Path::new(&notepad).is_file() {
        pins.push(PinnedTaskbarApp {
            name: "Notepad".into(),
            id: app_id_from_target(&notepad),
            target: notepad,
        });
    }
    pins
}

fn save_taskbar_pins(config_dir: &Path, pins: &[PinnedTaskbarApp]) {
    let _ = std::fs::create_dir_all(config_dir);
    let text: String = pins
        .iter()
        .map(|p| format!("{}\t{}\n", p.name, p.target))
        .collect();
    let _ = std::fs::write(config_dir.join("taskbar-pins.txt"), text);
}

pub fn taskbar_rect_for_primary_monitor(dpi: u32) -> RECT {
    let mon = crate::session::primary_monitor_rect();
    let h = scale_dip(TASKBAR_HEIGHT_DIP, dpi);
    RECT {
        left: mon.left,
        top: mon.bottom - h,
        right: mon.right,
        bottom: mon.bottom,
    }
}
