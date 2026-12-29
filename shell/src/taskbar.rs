//! Windows 11 style Direct2D + DirectWrite taskbar with centred icons, overflow paging,
//! unlimited floating tray overflow flyout, live DWM hover previews, system indicators,
//! locale clock/date, Show Desktop strip, and re-entrancy-safe menus.
//!
//! Fixes from review round 1:
//! - Propagates Direct2D render-target creation failure and signals first successful `EndDraw`
//!   so `kimpor-guard` knows the taskbar actually painted (#3).
//! - Uses `fit_popup_above_anchor` so hover preview and tray overflow never panic at any DPI (#9).
//! - In `--preview`: disables volume control, dock switching, window closing, and disk writes (#12).
//! - Unlimited tray overflow flyout + `<`/`>` taskbar button paging when bar is full (#13).
//! - Snapshots menu targets before releasing `&mut TaskbarWindow` for `TrackPopupMenu`/`MessageBoxW` (#32).

use crate::d2d::{
    bitmap_from_bgra, create_hwnd_target_from, draw_start_logo, draw_text, fill_rect, fill_rounded,
    rect_f, stroke_rounded, D2d,
};
use crate::session::{
    fit_popup_above_anchor, primary_monitor_dpi, primary_monitor_rect, primary_work_area_rect,
    scale_dip, TASKBAR_HEIGHT_DIP,
};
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
pub const WM_TASKBAR_PAINTED_OK: u32 = WM_APP + 65;
pub const WM_TASKBAR_RENDER_FAILED: u32 = WM_APP + 66;

const TIMER_POLL_WINDOWS: usize = 1;
const TIMER_POLL_STATUS: usize = 2;
const INLINE_TRAY_COUNT: usize = 4;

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
    ScrollPrev,
    ScrollNext,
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
    painted_once: bool,
    consecutive_paint_errors: u32,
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
    app_scroll: usize,
    tray_icons: Vec<TrayIcon>,

    raw_icons: HashMap<String, RgbaIcon>,
    bitmaps: HashMap<String, ID2D1Bitmap>,
    requested_icons: HashSet<String>,

    status: SystemStatus,
    hover: Option<HoverTarget>,

    preview_popup: Option<Box<HoverPreview>>,
    tray_overflow_popup: Option<Box<TrayOverflowPopup>>,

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
        let dpi = primary_monitor_dpi();
        let pins = if preview {
            default_taskbar_pins()
        } else {
            load_taskbar_pins(&config_dir)
        };
        let (t_str, d_str) = crate::util::format_clock_now();
        let status = SystemStatus {
            time_str: t_str,
            date_str: d_str,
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
            painted_once: false,
            consecutive_paint_errors: 0,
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
            app_scroll: 0,
            tray_icons: Vec::new(),
            raw_icons: HashMap::new(),
            bitmaps: HashMap::new(),
            requested_icons: HashSet::new(),
            status,
            hover: None,
            preview_popup: None,
            tray_overflow_popup: None,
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

        // Propagate Direct2D creation error AND verify first paint succeeds synchronously (#3, CONTRACT).
        let rt = d2d.create_hwnd_target(state.hwnd, state.width_px, state.height_px)?;
        state.rt = Some(rt);
        state.preview_popup = HoverPreview::create(d2d, theme, preview).ok();
        state.tray_overflow_popup = TrayOverflowPopup::create(d2d, theme).ok();
        state.refresh_windows();
        state.spawn_status_poll();
        if !state.paint() {
            unsafe {
                let _ = DestroyWindow(state.hwnd);
            }
            return Err(windows::Win32::Foundation::E_FAIL.into());
        }
        Ok(state)
    }

    pub fn has_painted(&self) -> bool {
        self.painted_once
    }

    pub fn paint_now(&mut self) -> bool {
        self.paint()
    }

    pub fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
        if !self.hwnd.is_invalid() {
            apply_dwm_style(self.hwnd, theme.is_dark, self.preview);
        }
        if let Some(p) = &mut self.preview_popup {
            p.set_theme(theme);
        }
        if let Some(o) = &mut self.tray_overflow_popup {
            o.set_theme(theme);
        }
        self.invalidate();
    }

    pub fn pin_app(&mut self, name: String, target: String) {
        if self
            .pins
            .iter()
            .any(|p| p.target.eq_ignore_ascii_case(&target))
        {
            return;
        }
        let id = app_id_from_target(&target);
        self.pins.push(PinnedTaskbarApp { name, target, id });
        if !self.preview {
            save_taskbar_pins(&self.config_dir, &self.pins);
        }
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
        if let Some(ov) = &mut self.tray_overflow_popup {
            let overflow_icons: Vec<TrayIcon> =
                self.tray_icons.iter().skip(INLINE_TRAY_COUNT).cloned().collect();
            ov.update_icons(overflow_icons);
        }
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
        if self.app_scroll >= self.buttons.len() {
            self.app_scroll = 0;
        }
        self.request_missing_icons();
        self.invalidate();
    }

    pub fn activate_index(&mut self, idx: usize, new_instance: bool) {
        if self.preview {
            return;
        }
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
        let mut keys_targets: Vec<(String, String, Option<isize>)> = Vec::new();
        for btn in &self.buttons {
            let key = btn.id.key();
            if !self.raw_icons.contains_key(&key) && self.requested_icons.insert(key.clone()) {
                let hwnd = btn.windows.first().map(|w| w.hwnd);
                keys_targets.push((key, btn.target.clone(), hwnd));
            }
        }
        if keys_targets.is_empty() {
            return;
        }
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
                    let icon = extract_shell_icon(&target, 32).or_else(|| {
                        win_hwnd.and_then(|h| window_icon_bgra(hwnd_from_isize(h), 32))
                    });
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
        let btn_w = 40.0_f32;
        let btn_h = 40.0_f32.min((h - 6.0).max(20.0));
        let btn_y = (h - btn_h) * 0.5;
        let gap = 4.0_f32;

        // Right-side anchored elements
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
        let shown_count = self.tray_icons.len().min(INLINE_TRAY_COUNT);
        for ic in self.tray_icons.iter().take(shown_count).rev() {
            let r = rect_f(cursor_x - 26.0, btn_y + 4.0, cursor_x, btn_y + btn_h - 4.0);
            tray_slots.push((ic.key, r));
            cursor_x = r.left - 2.0;
        }
        tray_slots.reverse();

        let tray_overflow = if self.tray_icons.len() > INLINE_TRAY_COUNT {
            let r = rect_f(cursor_x - 24.0, btn_y + 4.0, cursor_x, btn_y + btn_h - 4.0);
            cursor_x = r.left - 4.0;
            Some(r)
        } else {
            None
        };

        // Centred strip with overflow paging (< and >) so buttons NEVER vanish (#13).
        let max_right = (cursor_x - 10.0).max(160.0);
        let fixed_w = 2.0 * btn_w + gap; // Start + Search
        let avail_for_apps = (max_right - 8.0 - fixed_w - gap).max(btn_w);
        let step = btn_w + gap;
        let full_cap = ((avail_for_apps + gap) / step).floor().max(1.0) as usize;
        let overflow = self.buttons.len() > full_cap;
        let arrow_w = 22.0_f32;
        let visible_cap = if overflow {
            (((avail_for_apps - (arrow_w + gap) * 2.0) + gap) / step)
                .floor()
                .max(1.0) as usize
        } else {
            self.buttons.len()
        };

        let scroll = if overflow {
            self.app_scroll
                .min(self.buttons.len().saturating_sub(visible_cap))
        } else {
            0
        };
        let shown_apps = self.buttons.len().saturating_sub(scroll).min(visible_cap);

        let apps_w = if shown_apps > 0 {
            shown_apps as f32 * btn_w + (shown_apps - 1) as f32 * gap
        } else {
            0.0
        };
        let total_w = fixed_w
            + if shown_apps > 0 { gap + apps_w } else { 0.0 }
            + if overflow { (arrow_w + gap) * 2.0 } else { 0.0 };
        let start_x = ((w - total_w) * 0.5)
            .min(max_right - total_w)
            .max(8.0);

        let start = rect_f(start_x, btn_y, start_x + btn_w, btn_y + btn_h);
        let search = rect_f(start.right + gap, btn_y, start.right + gap + btn_w, btn_y + btn_h);
        let mut x = search.right + gap;

        let scroll_prev = if overflow {
            let r = rect_f(x, btn_y + 4.0, x + arrow_w, btn_y + btn_h - 4.0);
            x = r.right + gap;
            Some(r)
        } else {
            None
        };

        let mut apps = Vec::with_capacity(shown_apps);
        for i in scroll..(scroll + shown_apps) {
            apps.push((i, rect_f(x, btn_y, x + btn_w, btn_y + btn_h)));
            x += btn_w + gap;
        }

        let scroll_next = if overflow {
            Some(rect_f(x, btn_y + 4.0, x + arrow_w, btn_y + btn_h - 4.0))
        } else {
            None
        };

        TaskbarLayout {
            start,
            search,
            scroll_prev,
            scroll_next,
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
        if lay.scroll_prev.is_some_and(|r| contains(r, x, y)) {
            return Some(HoverTarget::ScrollPrev);
        }
        if lay.scroll_next.is_some_and(|r| contains(r, x, y)) {
            return Some(HoverTarget::ScrollNext);
        }
        for &(i, r) in &lay.apps {
            if contains(r, x, y) {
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

    fn paint(&mut self) -> bool {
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
        let Some(rt) = self.rt.clone() else {
            self.consecutive_paint_errors = self.consecutive_paint_errors.saturating_add(1);
            if self.consecutive_paint_errors >= 5 && !self.preview {
                unsafe {
                    let _ = PostMessageW(
                        Some(self.host_hwnd),
                        WM_TASKBAR_RENDER_FAILED,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
            return false;
        };
        let lay = self.layout();
        self.sync_tray_rects(&lay);
        let dpi = self.dpi.max(96) as f32;
        let (w_dip, h_dip) = self.dip_size();

        unsafe {
            rt.SetDpi(dpi, dpi);
            rt.BeginDraw();
            rt.Clear(Some(&self.theme.taskbar_bg));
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

            // Overflow paging arrows (< / >)
            if let Some(prev) = lay.scroll_prev {
                if self.hover == Some(HoverTarget::ScrollPrev) {
                    fill_rounded(&rt, prev, 4.0, self.theme.item_hover);
                }
                if let Some(ico) = &self.font_icon {
                    draw_text(&rt, ico, "\u{E76B}", prev, self.theme.text_secondary);
                }
            }
            if let Some(next) = lay.scroll_next {
                if self.hover == Some(HoverTarget::ScrollNext) {
                    fill_rounded(&rt, next, 4.0, self.theme.item_hover);
                }
                if let Some(ico) = &self.font_icon {
                    draw_text(&rt, ico, "\u{E76C}", next, self.theme.text_secondary);
                }
            }

            // App buttons
            for &(i, r) in &lay.apps {
                let btn = &self.buttons[i];
                let hovered = self.hover == Some(HoverTarget::App(i));
                if btn.flashing {
                    fill_rounded(&rt, r, 6.0, rgba(255, 160, 40, 0.28));
                } else if btn.active {
                    fill_rounded(&rt, r, 6.0, self.theme.item_active);
                    stroke_rounded(&rt, r, 6.0, 1.0, self.theme.surface_border);
                } else if hovered {
                    fill_rounded(&rt, r, 6.0, self.theme.item_hover);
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

                if !btn.windows.is_empty() {
                    let pill_w = if btn.active { 16.0 } else { 6.0 };
                    let pill_c = if btn.active {
                        self.theme.accent
                    } else {
                        self.theme.indicator_inactive
                    };
                    fill_rounded(
                        &rt,
                        rect_f(
                            cx - pill_w * 0.5,
                            r.bottom - 3.5,
                            cx + pill_w * 0.5,
                            r.bottom - 0.5,
                        ),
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
                    draw_text(&rt, ico, "\u{E70E}", ov, self.theme.text_primary);
                }
            }

            // Inline hosted tray icons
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
                            rt.DrawBitmap(
                                &bmp,
                                Some(&ir),
                                1.0,
                                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                                None,
                            );
                        }
                    }
                }
            }

            // System indicators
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

            // Clock
            if self.hover == Some(HoverTarget::Clock) {
                fill_rounded(&rt, lay.clock, 6.0, self.theme.item_hover);
            }
            let mid = (lay.clock.top + lay.clock.bottom) * 0.5;
            if let Some(ft) = &self.font_clock_time {
                draw_text(
                    &rt,
                    ft,
                    &self.status.time_str,
                    rect_f(
                        lay.clock.left + 8.0,
                        lay.clock.top + 2.0,
                        lay.clock.right - 6.0,
                        mid + 1.0,
                    ),
                    self.theme.text_primary,
                );
            }
            if let Some(fd) = &self.font_clock_date {
                draw_text(
                    &rt,
                    fd,
                    &self.status.date_str,
                    rect_f(
                        lay.clock.left + 8.0,
                        mid - 1.0,
                        lay.clock.right - 6.0,
                        lay.clock.bottom - 2.0,
                    ),
                    self.theme.text_secondary,
                );
            }

            // Show Desktop sliver
            if self.hover == Some(HoverTarget::ShowDesktop) {
                fill_rect(
                    &rt,
                    rect_f(
                        lay.show_desktop.left,
                        8.0,
                        lay.show_desktop.left + 1.0,
                        h_dip - 8.0,
                    ),
                    self.theme.text_muted,
                );
                fill_rect(&rt, lay.show_desktop, self.theme.item_hover);
            }

            match rt.EndDraw(None, None) {
                Ok(()) => {
                    self.consecutive_paint_errors = 0;
                    if !self.painted_once {
                        self.painted_once = true;
                        let _ = PostMessageW(
                            Some(self.host_hwnd),
                            WM_TASKBAR_PAINTED_OK,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                    true
                }
                Err(e) if e == D2DERR_RECREATE_TARGET.into() => {
                    self.rt = None;
                    self.bitmaps.clear();
                    self.consecutive_paint_errors = self.consecutive_paint_errors.saturating_add(1);
                    if self.consecutive_paint_errors >= 5 && !self.preview {
                        let _ = PostMessageW(
                            Some(self.host_hwnd),
                            WM_TASKBAR_RENDER_FAILED,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                    false
                }
                Err(_) => {
                    self.consecutive_paint_errors = self.consecutive_paint_errors.saturating_add(1);
                    if self.consecutive_paint_errors >= 5 && !self.preview {
                        let _ = PostMessageW(
                            Some(self.host_hwnd),
                            WM_TASKBAR_RENDER_FAILED,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                    false
                }
            }
        }
    }

    fn update_hover_preview(&mut self, target: Option<HoverTarget>) {
        if let Some(HoverTarget::App(idx)) = target {
            if let Some(btn) = self.buttons.get(idx) {
                if let Some(win) = btn.windows.first() {
                    let lay = self.layout();
                    if let Some(&(_, r)) = lay.apps.iter().find(|&&(bi, _)| bi == idx) {
                        let wr = self.window_rect();
                        let s = self.scale();
                        let anchor = RECT {
                            left: wr.left + (r.left * s).round() as i32,
                            top: wr.top,
                            right: wr.left + (r.right * s).round() as i32,
                            bottom: wr.bottom,
                        };
                        if let Some(popup) = &mut self.preview_popup {
                            popup.show_for_window(
                                win.hwnd,
                                &win.title,
                                win.minimized,
                                anchor,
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
}

/// Owned snapshot taken BEFORE releasing `&mut TaskbarWindow` for modal `TrackPopupMenu` (#32).
struct TaskbarMenuSnapshot {
    hwnd: HWND,
    host_hwnd: HWND,
    preview: bool,
    pt: POINT,
    app: Option<AppMenuSnapshot>,
}

struct AppMenuSnapshot {
    name: String,
    target: String,
    id: AppId,
    pinned: bool,
    hwnds: Vec<isize>,
}

fn run_taskbar_menu_modal(snap: &TaskbarMenuSnapshot) -> usize {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return 0;
        };
        if let Some(app) = &snap.app {
            let launch_flags = if snap.preview {
                MF_STRING | MF_GRAYED
            } else {
                MF_STRING
            };
            let _ = AppendMenuW(menu, launch_flags, 101, w!("Open new window"));
            if app.pinned {
                let _ = AppendMenuW(menu, MF_STRING, 103, w!("Unpin from taskbar"));
            } else {
                let _ = AppendMenuW(menu, MF_STRING, 102, w!("Pin to taskbar"));
            }
            if !app.hwnds.is_empty() {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                // Disable closing real user windows in --preview (#12)!
                let close_flags = if snap.preview {
                    MF_STRING | MF_GRAYED
                } else {
                    MF_STRING
                };
                let _ = AppendMenuW(menu, close_flags, 104, w!("Close window"));
            }
        } else {
            // Disable switching next sign-in's taskbar and launching external apps in --preview (#12)!
            let sys_flags = if snap.preview {
                MF_STRING | MF_GRAYED
            } else {
                MF_STRING
            };
            let _ = AppendMenuW(menu, sys_flags, 201, w!("Use Kimpor's Dock"));
            let checked = if kimpor_common::file_manager::is_on() { MF_CHECKED } else { MF_UNCHECKED };
            let _ = AppendMenuW(menu, sys_flags | checked, 205, w!("Use Kimpor Explorer"));
            let _ = AppendMenuW(menu, sys_flags, 202, w!("Task Manager"));
            let _ = AppendMenuW(menu, sys_flags, 203, w!("Taskbar settings"));
            if !snap.preview {
                let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                let _ = AppendMenuW(menu, MF_STRING, 204, w!("Restore Windows Explorer..."));
            }
        }
        let _ = SetForegroundWindow(snap.hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_BOTTOMALIGN,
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

fn apply_taskbar_menu_result(state: &mut TaskbarWindow, snap: TaskbarMenuSnapshot, cmd: usize) {
    match cmd {
        101 if !snap.preview => {
            if let Some(app) = snap.app {
                launch_taskbar_target(&app.target, true);
            }
        }
        102 => {
            if let Some(app) = snap.app {
                state.pin_app(app.name, app.target);
            }
        }
        103 => {
            if let Some(app) = snap.app {
                state.pins.retain(|p| !p.id.matches(&app.id));
                if !state.preview {
                    save_taskbar_pins(&state.config_dir, &state.pins);
                }
                state.refresh_windows();
            }
        }
        104 if !snap.preview => {
            if let Some(app) = snap.app {
                for raw in app.hwnds {
                    unsafe {
                        let _ = PostMessageW(
                            Some(hwnd_from_isize(raw)),
                            WM_CLOSE,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
            }
        }
        201 if !snap.preview => unsafe {
            let _ = PostMessageW(
                Some(snap.host_hwnd),
                WM_TASKBAR_USE_DOCK,
                WPARAM(0),
                LPARAM(0),
            );
        },
        202 if !snap.preview => launch_task_manager(),
        205 if !snap.preview => {
            // The menu reads the handlers again next time, so a failure shows as no change.
            if kimpor_common::file_manager::is_on() {
                let _ = kimpor_common::file_manager::switch_off();
            } else if let Some(program) = kimpor_common::sibling(kimpor_common::DOCK_EXE) {
                let _ = kimpor_common::file_manager::switch_on(&program);
            }
        }
        203 if !snap.preview => launch_async("ms-settings:taskbar".into(), None, None),
        204 if !snap.preview => unsafe {
            let _ = PostMessageW(
                Some(snap.host_hwnd),
                WM_TASKBAR_RESTORE_EXPLORER,
                WPARAM(0),
                LPARAM(0),
            );
        },
        _ => {}
    }
}

struct TaskbarLayout {
    start: D2D_RECT_F,
    search: D2D_RECT_F,
    scroll_prev: Option<D2D_RECT_F>,
    scroll_next: Option<D2D_RECT_F>,
    apps: Vec<(usize, D2D_RECT_F)>,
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

    // Handle WM_RBUTTONUP without holding `&mut TaskbarWindow` across modal `TrackPopupMenu` (#32).
    if msg == WM_RBUTTONUP {
        let menu_snap = {
            let state = &mut *ptr;
            state.hide_hover_preview();
            let s = state.scale();
            let x = (lp.0 as i16) as f32 / s;
            let y = ((lp.0 >> 16) as i16) as f32 / s;
            let hit = state.hit_test(x, y);
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            if let Some(HoverTarget::Tray(key)) = hit {
                tray_host::click_icon(key, true, pt.x, pt.y);
                None
            } else {
                let app = match hit {
                    Some(HoverTarget::App(idx)) => state.buttons.get(idx).map(|b| AppMenuSnapshot {
                        name: b.name.clone(),
                        target: b.target.clone(),
                        id: b.id.clone(),
                        pinned: b.pinned,
                        hwnds: b.windows.iter().map(|w| w.hwnd).collect(),
                    }),
                    _ => None,
                };
                Some(TaskbarMenuSnapshot {
                    hwnd: state.hwnd,
                    host_hwnd: state.host_hwnd,
                    preview: state.preview,
                    pt,
                    app,
                })
            }
        };
        if let Some(snap) = menu_snap {
            let cmd = run_taskbar_menu_modal(&snap);
            if cmd != 0 && IsWindow(Some(hwnd)).as_bool() {
                let fresh = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut TaskbarWindow;
                if !fresh.is_null() {
                    apply_taskbar_menu_result(&mut *fresh, snap, cmd);
                }
            }
        }
        return LRESULT(0);
    }

    let state = &mut *ptr;
    match msg {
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
            let over_preview = state.preview_popup.as_ref().is_some_and(|p| p.cursor_inside());
            if !over_preview {
                state.hide_hover_preview();
            }
            state.invalidate();
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            // Never change real system volume in --preview (#12)!
            if !state.preview && state.hover == Some(HoverTarget::SystemStatus) {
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
                Some(HoverTarget::ScrollPrev) => {
                    state.app_scroll = state.app_scroll.saturating_sub(1);
                    state.invalidate();
                }
                Some(HoverTarget::ScrollNext) => {
                    if state.app_scroll + 1 < state.buttons.len() {
                        state.app_scroll += 1;
                        state.invalidate();
                    }
                }
                Some(HoverTarget::App(idx)) => state.activate_index(idx, false),
                Some(HoverTarget::TrayOverflow) => {
                    let wr = state.window_rect();
                    let lay = state.layout();
                    if let Some(ov_r) = lay.tray_overflow {
                        let anchor = RECT {
                            left: wr.left + (ov_r.left * s).round() as i32,
                            top: wr.top,
                            right: wr.left + (ov_r.right * s).round() as i32,
                            bottom: wr.bottom,
                        };
                        let extra: Vec<TrayIcon> = state
                            .tray_icons
                            .iter()
                            .skip(INLINE_TRAY_COUNT)
                            .cloned()
                            .collect();
                        if let Some(popup) = &mut state.tray_overflow_popup {
                            popup.toggle(extra, anchor, state.dpi);
                        }
                    }
                }
                Some(HoverTarget::Tray(key)) => {
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    tray_host::click_icon(key, false, pt.x, pt.y);
                }
                Some(HoverTarget::SystemStatus) if !state.preview => {
                    adjust_volume(0.0, true);
                    state.spawn_status_poll();
                }
                Some(HoverTarget::ShowDesktop) if !state.preview => {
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
        WM_CLOSE if state.preview => {
            PostQuitMessage(0);
            LRESULT(0)
        }
        WM_CLOSE => LRESULT(0),
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Pure layout helper for `TrayOverflowPopup`: chooses grid columns/visible rows that fit within
/// the available work area without clipping icons, enabling vertical scrolling if needed.
pub(crate) fn compute_tray_overflow_grid(
    icon_count: usize,
    avail_w_dip: f32,
    avail_h_dip: f32,
    default_cols: usize,
    cell_dip: f32,
    pad_dip: f32,
) -> (usize, usize, usize, i32, i32) {
    let count = icon_count.max(1);
    let max_cols_fit = (((avail_w_dip - pad_dip * 2.0) / cell_dip).floor() as isize).max(1) as usize;
    let max_rows_fit = (((avail_h_dip - pad_dip * 2.0) / cell_dip).floor() as isize).max(1) as usize;
    let mut cols = count.min(default_cols.max(1)).min(max_cols_fit).max(1);
    // If more rows than fit, expand columns up to what fits horizontally before scrolling.
    if count.div_ceil(cols) > max_rows_fit && max_cols_fit > cols {
        let needed_cols = count.div_ceil(max_rows_fit).min(max_cols_fit);
        cols = needed_cols.max(cols);
    }
    let total_rows = count.div_ceil(cols).max(1);
    let visible_rows = total_rows.min(max_rows_fit).max(1);
    let scrollbar_extra = if total_rows > visible_rows { 6.0 } else { 0.0 };
    let w_dip = (cols as f32 * cell_dip + pad_dip * 2.0 + scrollbar_extra).ceil() as i32;
    let h_dip = (visible_rows as f32 * cell_dip + pad_dip * 2.0).ceil() as i32;
    (cols, total_rows, visible_rows, w_dip, h_dip)
}

/// Floating tray overflow flyout supporting unlimited notification icons (#13).
struct TrayOverflowPopup {
    hwnd: HWND,
    theme: Theme,
    factory: ID2D1Factory1,
    rt: Option<ID2D1HwndRenderTarget>,
    dpi: u32,
    width_px: u32,
    height_px: u32,
    visible: bool,
    icons: Vec<TrayIcon>,
    hover_idx: Option<usize>,
    cols: usize,
    total_rows: usize,
    visible_rows: usize,
    scroll_row: usize,
}

impl TrayOverflowPopup {
    const COLS: usize = 5;
    const CELL_DIP: f32 = 34.0;
    const PAD_DIP: f32 = 8.0;

    fn create(d2d: &D2d, theme: Theme) -> windows::core::Result<Box<Self>> {
        let mut state = Box::new(Self {
            hwnd: HWND::default(),
            theme,
            factory: d2d.factory.clone(),
            rt: None,
            dpi: primary_monitor_dpi(),
            width_px: 180,
            height_px: 60,
            visible: false,
            icons: Vec::new(),
            hover_idx: None,
            cols: Self::COLS,
            total_rows: 1,
            visible_rows: 1,
            scroll_row: 0,
        });
        unsafe {
            let hinst = GetModuleHandleW(None)?;
            let cls = w!("KimporTrayOverflowPopup");
            let wc = WNDCLASSW {
                lpfnWndProc: Some(tray_overflow_proc),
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
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                180,
                60,
                None,
                None,
                Some(hinst.into()),
                Some(ptr),
            )?;
            state.hwnd = hwnd;
            apply_dwm_style(hwnd, theme.is_dark, true);
        }
        Ok(state)
    }

    fn set_theme(&mut self, theme: Theme) {
        self.theme = theme;
        if !self.hwnd.is_invalid() {
            apply_dwm_style(self.hwnd, theme.is_dark, true);
        }
    }

    fn update_icons(&mut self, icons: Vec<TrayIcon>) {
        self.icons = icons;
        self.total_rows = self.icons.len().div_ceil(self.cols.max(1)).max(1);
        let max_scroll = self.total_rows.saturating_sub(self.visible_rows);
        if self.scroll_row > max_scroll {
            self.scroll_row = max_scroll;
        }
        if self.icons.is_empty() {
            self.hide();
        } else if self.visible {
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
    }

    fn toggle(&mut self, icons: Vec<TrayIcon>, anchor: RECT, dpi: u32) {
        if self.visible || icons.is_empty() {
            self.hide();
            return;
        }
        self.icons = icons;
        self.dpi = dpi;
        self.scroll_row = 0;
        let work = primary_work_area_rect();
        let s = dpi.max(96) as f32 / 96.0;
        let avail_w_dip = ((work.right - work.left).max(1) as f32 / s - 24.0).max(60.0);
        let avail_h_dip = ((work.bottom - work.top).max(1) as f32 / s - 24.0).max(60.0);
        let (cols, total_rows, visible_rows, w_dip, h_dip) = compute_tray_overflow_grid(
            self.icons.len(),
            avail_w_dip,
            avail_h_dip,
            Self::COLS,
            Self::CELL_DIP,
            Self::PAD_DIP,
        );
        self.cols = cols;
        self.total_rows = total_rows;
        self.visible_rows = visible_rows;
        let r = fit_popup_above_anchor(w_dip, h_dip, 8, dpi, anchor, work);
        self.width_px = (r.right - r.left).max(1) as u32;
        self.height_px = (r.bottom - r.top).max(1) as u32;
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
                r.left,
                r.top,
                self.width_px as i32,
                self.height_px as i32,
                SWP_SHOWWINDOW,
            );
            let _ = SetForegroundWindow(self.hwnd);
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
        self.visible = true;
    }

    fn hide(&mut self) {
        self.visible = false;
        self.hover_idx = None;
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    fn cell_rect_visible(&self, i: usize) -> Option<D2D_RECT_F> {
        let cols = self.cols.max(1);
        let row = i / cols;
        if row < self.scroll_row || row >= self.scroll_row + self.visible_rows {
            return None;
        }
        let col = (i % cols) as f32;
        let vis_row = (row - self.scroll_row) as f32;
        let x0 = Self::PAD_DIP + col * Self::CELL_DIP;
        let y0 = Self::PAD_DIP + vis_row * Self::CELL_DIP;
        Some(rect_f(
            x0 + 2.0,
            y0 + 2.0,
            x0 + Self::CELL_DIP - 2.0,
            y0 + Self::CELL_DIP - 2.0,
        ))
    }

    fn hit(&self, x: f32, y: f32) -> Option<usize> {
        (0..self.icons.len()).find(|&i| self.cell_rect_visible(i).is_some_and(|r| contains(r, x, y)))
    }

    fn scroll_by(&mut self, delta_rows: isize) {
        let max_scroll = self.total_rows.saturating_sub(self.visible_rows);
        if max_scroll == 0 {
            return;
        }
        let next = (self.scroll_row as isize + delta_rows).clamp(0, max_scroll as isize) as usize;
        if next != self.scroll_row {
            self.scroll_row = next;
            self.hover_idx = None;
            unsafe {
                let _ = InvalidateRect(Some(self.hwnd), None, false);
            }
        }
    }

    fn paint(&mut self) {
        if self.rt.is_none() && !self.hwnd.is_invalid() {
            self.rt = create_hwnd_target_from(
                &self.factory,
                self.hwnd,
                self.width_px,
                self.height_px,
            )
            .ok();
        }
        let Some(rt) = self.rt.clone() else { return };
        let dpi = self.dpi.max(96) as f32;
        let s = dpi / 96.0;
        let (w_dip, h_dip) = (self.width_px as f32 / s, self.height_px as f32 / s);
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
            for (i, ic) in self.icons.iter().enumerate() {
                let Some(r) = self.cell_rect_visible(i) else {
                    continue;
                };
                if self.hover_idx == Some(i) {
                    fill_rounded(&rt, r, 5.0, self.theme.item_hover);
                }
                if let Some(px) = &ic.icon {
                    if let Ok(bmp) = bitmap_from_bgra(&rt, px.width, px.height, &px.bgra) {
                        let cx = (r.left + r.right) * 0.5;
                        let cy = (r.top + r.bottom) * 0.5;
                        let ir = rect_f(cx - 8.0, cy - 8.0, cx + 8.0, cy + 8.0);
                        rt.DrawBitmap(&bmp, Some(&ir), 1.0, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, None);
                    }
                }
            }
            if self.total_rows > self.visible_rows {
                let track_top = Self::PAD_DIP;
                let track_h = (h_dip - Self::PAD_DIP * 2.0).max(16.0);
                let thumb_h = (track_h * self.visible_rows as f32 / self.total_rows as f32)
                    .max(16.0)
                    .min(track_h);
                let max_s = (self.total_rows - self.visible_rows) as f32;
                let frac = (self.scroll_row as f32 / max_s).clamp(0.0, 1.0);
                let ty = track_top + frac * (track_h - thumb_h);
                fill_rounded(
                    &rt,
                    rect_f(w_dip - 6.0, ty, w_dip - 3.0, ty + thumb_h),
                    1.5,
                    self.theme.text_muted,
                );
            }
            if rt.EndDraw(None, None) == Err(D2DERR_RECREATE_TARGET.into()) {
                self.rt = None;
            }
        }
    }
}

impl Drop for TrayOverflowPopup {
    fn drop(&mut self) {
        if !self.hwnd.is_invalid() {
            unsafe {
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

unsafe extern "system" fn tray_overflow_proc(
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
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut TrayOverflowPopup;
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
        WM_ACTIVATE => {
            if (wp.0 & 0xFFFF) == WA_INACTIVE as usize {
                state.hide();
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let s = state.dpi.max(96) as f32 / 96.0;
            let h = state.hit((lp.0 as i16) as f32 / s, ((lp.0 >> 16) as i16) as f32 / s);
            if h != state.hover_idx {
                state.hover_idx = h;
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            LRESULT(0)
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp.0 >> 16) as i16) as i32;
            state.scroll_by(if delta > 0 { -1 } else { 1 });
            LRESULT(0)
        }
        WM_LBUTTONUP | WM_RBUTTONUP => {
            let s = state.dpi.max(96) as f32 / 96.0;
            if let Some(i) =
                state.hit((lp.0 as i16) as f32 / s, ((lp.0 >> 16) as i16) as f32 / s)
            {
                if let Some(key) = state.icons.get(i).map(|ic| ic.key) {
                    let mut pt = POINT::default();
                    let _ = GetCursorPos(&mut pt);
                    tray_host::click_icon(key, msg == WM_RBUTTONUP, pt.x, pt.y);
                }
            }
            state.hide();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Live hover preview popup showing a running window's title, state, and DWM thumbnail.
struct HoverPreview {
    hwnd: HWND,
    preview_mode: bool,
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
    const W_DIP: i32 = 240;
    const H_DIP: i32 = 166;

    fn close_rect() -> D2D_RECT_F {
        rect_f(Self::W_DIP as f32 - 30.0, 4.0, Self::W_DIP as f32 - 6.0, 28.0)
    }

    fn create(d2d: &D2d, theme: Theme, preview_mode: bool) -> windows::core::Result<Box<Self>> {
        let dpi = primary_monitor_dpi();
        let w = scale_dip(Self::W_DIP, dpi) as u32;
        let h = scale_dip(Self::H_DIP, dpi) as u32;
        let mut state = Box::new(Self {
            hwnd: HWND::default(),
            preview_mode,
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
        anchor: RECT,
        dpi: u32,
    ) {
        self.dpi = dpi;
        self.target_hwnd = target;
        self.title = title.to_string();
        self.minimized = minimized;
        self.unregister_thumb();

        let work = primary_work_area_rect();
        let r = fit_popup_above_anchor(Self::W_DIP, Self::H_DIP, 8, dpi, anchor, work);
        let w = (r.right - r.left).max(1);
        let h = (r.bottom - r.top).max(1);

        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                r.left,
                r.top,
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
                        right: (w - pad).max(pad + 1),
                        bottom: (h - pad).max(top + 1),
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
        let wf = Self::W_DIP as f32;
        let hf = Self::H_DIP as f32;
        unsafe {
            rt.SetDpi(dpi, dpi);
            rt.BeginDraw();
            rt.Clear(Some(&self.theme.surface_bg));
            stroke_rounded(
                &rt,
                rect_f(0.5, 0.5, wf - 0.5, hf - 0.5),
                8.0,
                1.0,
                self.theme.surface_border,
            );
            if let Some(ft) = &self.font_title {
                let right_lim = if self.preview_mode { wf - 12.0 } else { wf - 34.0 };
                draw_text(
                    &rt,
                    ft,
                    &self.title,
                    rect_f(12.0, 6.0, right_lim, 28.0),
                    self.theme.text_primary,
                );
            }
            // Hide close button in --preview so preview can never close real user windows (#12).
            if !self.preview_mode {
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
                        rect_f(12.0, 66.0, wf - 12.0, 100.0),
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
            if !state.preview_mode {
                let s = state.dpi.max(96) as f32 / 96.0;
                let x = (lp.0 as i16) as f32 / s;
                let y = ((lp.0 >> 16) as i16) as f32 / s;
                let over = contains(HoverPreview::close_rect(), x, y);
                if over != state.hover_close {
                    state.hover_close = over;
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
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
            if !state.preview_mode && contains(HoverPreview::close_rect(), x, y) {
                let _ = PostMessageW(Some(target), WM_CLOSE, WPARAM(0), LPARAM(0));
            } else if !state.preview_mode && state.target_hwnd != 0 {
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
    if let Some(cur) = windows.iter().position(|w| w.active) {
        let next = &windows[(cur + 1) % windows.len()];
        activate_window(hwnd_from_isize(next.hwnd));
    } else if let Some(first) = windows.first() {
        activate_window(hwnd_from_isize(first.hwnd));
    }
}

fn launch_taskbar_target(target: &str, new_window: bool) {
    if kimpor_common::is_explorer(target) {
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
    if let Some(exp) = kimpor_common::sibling(kimpor_common::DOCK_EXE) {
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
    let mon = primary_monitor_rect();
    let h = scale_dip(TASKBAR_HEIGHT_DIP, dpi);
    RECT {
        left: mon.left,
        top: mon.bottom - h,
        right: mon.right,
        bottom: mon.bottom,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_overflow_grid_fits_cramped_work_area_without_clipping() {
        // 40 overflow icons in a cramped 220x140 DIP work area (e.g. high DPI small screen)
        let (cols, total_rows, visible_rows, w_dip, h_dip) =
            compute_tray_overflow_grid(40, 220.0, 140.0, 5, 34.0, 8.0);
        assert!(cols >= 1);
        assert!(w_dip as f32 <= 226.0, "width {w_dip} exceeded work area");
        assert!(h_dip as f32 <= 140.0, "height {h_dip} exceeded work area");
        assert!(visible_rows < total_rows, "must scroll instead of clipping");
        assert_eq!(total_rows, 40usize.div_ceil(cols));
    }

    #[test]
    fn tray_overflow_grid_expands_columns_before_scrolling_when_room_exists() {
        // 30 icons in a wide 600x160 DIP work area: expands columns horizontally to avoid clipping.
        let (cols, total_rows, visible_rows, w_dip, h_dip) =
            compute_tray_overflow_grid(30, 600.0, 160.0, 5, 34.0, 8.0);
        assert!(cols > 5);
        assert_eq!(total_rows, visible_rows);
        assert!(w_dip as f32 <= 600.0);
        assert!(h_dip as f32 <= 160.0);
    }
}
