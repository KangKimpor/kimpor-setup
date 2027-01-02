//! Brief slide/fade banner showing the desktop's name when switching desktops via Win+Ctrl+*.
//! Shows no motion when Windows' Animation effects are turned off.

use std::time::{Duration, Instant};

use gpui::*;
use rf_win::dock::panel as geo;
use rf_win::vdesk::SwitchNotice;

const HOLD_MS: u64 = 750;
const FADE_MS: u64 = 160;

struct ActiveOsd {
    handle: WindowHandle<OsdView>,
    serial: u64,
}
impl Global for ActiveOsd {}

static GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub struct OsdView {
    name: String,
    direction: i32,
    dark: bool,
    animations: bool,
    started: Instant,
    closing: bool,
}

impl OsdView {
    fn opacity(&self) -> f32 {
        if !self.animations {
            return if self.closing { 0.0 } else { 1.0 };
        }
        let ms = self.started.elapsed().as_millis() as f32;
        if ms < FADE_MS as f32 {
            (ms / FADE_MS as f32).clamp(0.0, 1.0)
        } else if ms > HOLD_MS as f32 {
            (1.0 - (ms - HOLD_MS as f32) / FADE_MS as f32).clamp(0.0, 1.0)
        } else {
            1.0
        }
    }

    fn shift_x(&self) -> f32 {
        if !self.animations || self.direction == 0 {
            return 0.0;
        }
        let t = (self.started.elapsed().as_millis() as f32 / FADE_MS as f32).clamp(0.0, 1.0);
        let ease = 1.0 - (1.0 - t).powi(3);
        (1.0 - ease) * 18.0 * (self.direction as f32)
    }
}

impl Render for OsdView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let bg = if self.dark { rgba(0x202020E6) } else { rgba(0xF6F6F6E8) };
        let border = if self.dark { rgba(0xFFFFFF22) } else { rgba(0x00000018) };
        let fg = if self.dark { rgb(0xFFFFFF) } else { rgb(0x1B1B1B) };
        let op = self.opacity();
        let dx = self.shift_x();
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .opacity(op)
            .child(
                div()
                    .px(px(20.0))
                    .py(px(10.0))
                    .ml(px(dx))
                    .rounded(px(8.0))
                    .bg(bg)
                    .border_1()
                    .border_color(border)
                    .text_color(fg)
                    .text_size(px(14.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .font_family("Segoe UI Variable Text")
                    .child(self.name.clone()),
            )
    }
}

pub fn show(notice: SwitchNotice, cx: &mut App) {
    show_themed(notice, rf_win::accent::system_is_dark(), cx);
}

pub fn show_themed(notice: SwitchNotice, dark: bool, cx: &mut App) {
    if let Some(old) = cx.try_global::<ActiveOsd>() {
        let h = old.handle;
        let _ = h.update(cx, |_, window, _| window.remove_window());
        cx.remove_global::<ActiveOsd>();
    }
    let Some(mon) = rf_win::dock::primary_monitor() else {
        return;
    };
    let animations = rf_win::sysparams::client_area_animation();
    let scale = mon.scale();
    let w = (260.0 * scale).round() as i32;
    let h = (52.0 * scale).round() as i32;
    let x = mon.work.left + (mon.work.width() - w) / 2;
    let y = mon.work.bottom - h - (28.0 * scale).round() as i32;
    let rect = rf_win::dock::layout::Rect::from_xywh(x, y, w, h);
    let display = DisplayId::new(mon.handle as u64);
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(x as f32 / scale), px(y as f32 / scale)), size(px(260.0), px(52.0))))),
        display_id: Some(display),
        titlebar: None,
        focus: false,
        show: false,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    };
    let name = notice.name.clone();
    let dir = notice.direction;
    let Ok(handle) = cx.open_window_sync(opts, move |_, cx| {
        cx.new(|_| OsdView { name, direction: dir, dark, animations, started: Instant::now(), closing: false })
    }) else {
        return;
    };
    let serial = GEN.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
    cx.set_global(ActiveOsd { handle, serial });
    let hwnd = handle
        .update(cx, |_, window, _| {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            window.refresh();
            match window.window_handle().ok().map(|w| w.as_raw()) {
                Some(RawWindowHandle::Win32(h)) => h.hwnd.get(),
                _ => 0,
            }
        })
        .unwrap_or(0);
    let total = if animations { HOLD_MS + FADE_MS } else { HOLD_MS };
    if animations {
        // Wait for one rendered frame before showing so the pill never flashes blank,
        // then drive fade/slide on each display refresh by elapsed time.
        let task = crate::shell::motion::run_on_vsync("desktop_osd", cx, move |elapsed, cx| {
            let alive = cx.try_global::<ActiveOsd>().is_some_and(|a| a.serial == serial);
            if !alive {
                return false;
            }
            if elapsed.as_millis() >= u128::from(total) {
                let _ = handle.update(cx, |v, window, _| {
                    v.closing = true;
                    rf_win::switcher::unmark_shell_window(hwnd);
                    window.remove_window();
                });
                cx.remove_global::<ActiveOsd>();
                return false;
            }
            let _ = handle.update(cx, |_, _, cx| cx.notify());
            true
        });
        cx.spawn(async move |cx| {
            cx.background_executor().spawn(async { rf_win::dock::band_backdrop::wait_vsync() }).await;
            if !cx.update(|cx| cx.try_global::<ActiveOsd>().is_some_and(|a| a.serial == serial)) {
                return;
            }
            if hwnd != 0 {
                rf_win::switcher::mark_shell_window(hwnd);
                rf_win::window::answer_no_activate(hwnd);
                geo::show_at(hwnd, rect);
                if rf_win::dock::island::rect(hwnd) != Some(rect) {
                    geo::show_at(hwnd, rect);
                }
            }
            task.await;
        })
        .detach();
    } else {
        cx.spawn(async move |cx| {
            cx.background_executor().spawn(async { rf_win::dock::band_backdrop::wait_vsync() }).await;
            if !cx.update(|cx| cx.try_global::<ActiveOsd>().is_some_and(|a| a.serial == serial)) {
                return;
            }
            if hwnd != 0 {
                rf_win::switcher::mark_shell_window(hwnd);
                rf_win::window::answer_no_activate(hwnd);
                geo::show_at(hwnd, rect);
                if rf_win::dock::island::rect(hwnd) != Some(rect) {
                    geo::show_at(hwnd, rect);
                }
            }
            cx.background_executor().timer(Duration::from_millis(total)).await;
            cx.update(|cx| {
                if cx.try_global::<ActiveOsd>().is_some_and(|a| a.serial == serial) {
                    let _ = handle.update(cx, |v, window, _| {
                        v.closing = true;
                        rf_win::switcher::unmark_shell_window(hwnd);
                        window.remove_window();
                    });
                    cx.remove_global::<ActiveOsd>();
                }
            });
        })
        .detach();
    }
}
