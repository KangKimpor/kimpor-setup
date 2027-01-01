//! Small popup showing the apps that do not fit on the Windows 11 taskbar (`...` overflow button).
//!
//! Opens above the overflow button with the normal app click, right-click menu, and hover preview actions.
//! Closes on Escape, a click elsewhere, or a second click on the overflow button.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::*;
use rf_ui::FluentBuilder as _;
use rf_win::dock::DockApp;
use rf_win::dock::layout::Rect;
use rf_win::dock::panel::{self as geo, CloseCause};
use rf_win::dock::preview as place;

use super::app_menu;
use super::backdrop::IslandGlass;
use super::host;
use super::look::Palette;
use super::popup_win;
use super::skin;
use crate::glass_watch::{self, PopupGlass};

const WATCH_EVERY: Duration = Duration::from_millis(50);
const COLS: usize = 4;
const PAD: f32 = 8.0;
const CELL: f32 = 44.0;
const GAP: f32 = 4.0;

#[derive(Clone)]
pub struct OverflowItem {
    pub app: DockApp,
    pub icon: Option<Arc<RenderImage>>,
    pub icon_small: Option<Arc<RenderImage>>,
}

struct Made {
    handle: WindowHandle<OverflowView>,
    hwnd: isize,
}

#[derive(Default)]
struct OverflowHost {
    made: Option<Made>,
    open: bool,
    serial: u64,
    anchor_x: i32,
    opened_at: Option<Instant>,
    been_front: bool,
    mouse_was_down: bool,
    watcher: Option<Task<()>>,
}

impl Global for OverflowHost {}

fn host_g(cx: &mut App) -> &mut OverflowHost {
    if !cx.has_global::<OverflowHost>() {
        cx.set_global(OverflowHost::default());
    }
    cx.global_mut::<OverflowHost>()
}

pub fn is_open(cx: &App) -> bool {
    cx.try_global::<OverflowHost>().is_some_and(|h| h.open)
}

pub fn popup_size(count: usize) -> (f32, f32) {
    let n = count.max(1);
    let cols = n.min(COLS);
    let rows = n.div_ceil(COLS);
    let w = 2.0 * PAD + cols as f32 * CELL + cols.saturating_sub(1) as f32 * GAP;
    let h = 2.0 * PAD + rows as f32 * CELL + rows.saturating_sub(1) as f32 * GAP;
    (w, h)
}

pub fn toggle(items: Vec<OverflowItem>, anchor_x: f32, glass: Rc<RefCell<IslandGlass>>, cx: &mut App) {
    if is_open(cx) {
        close(CloseCause::Button, cx);
        return;
    }
    if items.is_empty() || host::is_fullscreen(cx) {
        return;
    }
    let Some((scale, work, glass_rect)) = popup_win::anchor_basis(cx) else { return };
    let made = if let Some(m) = cx.try_global::<OverflowHost>().and_then(|h| h.made.as_ref()) {
        (m.handle, m.hwnd)
    } else {
        let display = cx.primary_display().map(|d| d.id());
        let g = glass.clone();
        let Some(handle) = popup_win::open_hidden(popup_size(items.len()), display, glass_rect, scale, on_window_close, move |window, cx| OverflowView::new(g, window, cx), cx) else {
            return;
        };
        let Some(hwnd) = handle.update(cx, |_, window, _| crate::look::window::hwnd_of(window)).ok().filter(|h| *h != 0) else {
            return;
        };
        geo::prepare_panel_window(hwnd);
        host_g(cx).made = Some(Made { handle, hwnd });
        (handle, hwnd)
    };
    let (handle, hwnd) = made;
    let size = popup_size(items.len());
    let rect = place::above_icon_with_gap(anchor_x.round() as i32, glass_rect.top, size, scale, skin::FLYOUT_GAP, work);
    let dark = skin::is_dark();
    let serial = {
        let p = host_g(cx);
        p.serial += 1;
        p.open = true;
        p.anchor_x = anchor_x.round() as i32;
        p.opened_at = Some(Instant::now());
        p.been_front = false;
        p.mouse_was_down = geo::any_button_down();
        p.serial
    };
    let _ = handle.update(cx, |v, _, cx| v.set_items(items, glass, cx));
    cx.spawn(async move |cx| {
        rf_win::window::set_dark_mode(hwnd, dark);
        geo::show_at(hwnd, rect);
        rf_win::window::bring_to_front_quietly(hwnd);
        let _ = cx.update(|cx| {
            let _ = handle.update(cx, |v, window, cx| v.on_shown(dark, window, cx));
        });
    })
    .detach();
    let watcher = cx.spawn(async move |cx| {
        loop {
            cx.background_executor().timer(WATCH_EVERY).await;
            if !cx.update(|cx| watch_once(serial, cx)) {
                break;
            }
        }
    });
    host_g(cx).watcher = Some(watcher);
}

pub fn close(_cause: CloseCause, cx: &mut App) {
    let Some(h) = cx.try_global::<OverflowHost>() else { return };
    if !h.open {
        return;
    }
    let made = h.made.as_ref().map(|m| (m.handle, m.hwnd));
    {
        let h = cx.global_mut::<OverflowHost>();
        h.open = false;
        h.serial += 1;
        h.watcher = None;
    }
    if let Some((handle, hwnd)) = made {
        geo::hide(hwnd);
        let _ = handle.update(cx, |v, _, cx| v.on_hidden(cx));
    }
}

fn on_window_close(cx: &mut App) {
    close(CloseCause::WindowClose, cx);
}

fn watch_once(serial: u64, cx: &mut App) -> bool {
    let Some(h) = cx.try_global::<OverflowHost>() else { return false };
    if !h.open || h.serial != serial {
        return false;
    }
    let Some(made) = h.made.as_ref() else { return false };
    let hwnd = made.hwnd;
    let fg = rf_win::dock::foreground_root();
    let front = fg == hwnd;
    let down = geo::any_button_down();
    let since = h.opened_at.map_or(0, |t| t.elapsed().as_millis() as u64);
    let (was_down, been_front) = (h.mouse_was_down, h.been_front);
    {
        let h = cx.global_mut::<OverflowHost>();
        h.mouse_was_down = down;
        if front {
            h.been_front = true;
        }
    }
    if down && !was_down && !front {
        if let Some((x, y)) = geo::cursor() {
            let r = win_rect(hwnd);
            if x < r.left || x >= r.right || y < r.top || y >= r.bottom {
                close(CloseCause::ClickOutside, cx);
                return false;
            }
        }
    }
    if geo::lost_foreground(hwnd, fg, been_front || front, since) && !app_menu::is_open(cx) {
        close(CloseCause::ForegroundLost, cx);
        return false;
    }
    true
}

fn win_rect(hwnd: isize) -> Rect {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
    let mut r = RECT::default();
    if hwnd != 0 && unsafe { GetWindowRect(HWND(hwnd as *mut _), &mut r) }.is_ok() {
        Rect::new(r.left, r.top, r.right, r.bottom)
    } else {
        Rect::default()
    }
}

struct OverflowView {
    glass: Rc<RefCell<IslandGlass>>,
    hwnd: isize,
    popup: Option<PopupGlass>,
    _watch: Option<Task<()>>,
    shown: bool,
    items: Vec<OverflowItem>,
    focus: FocusHandle,
}

impl OverflowView {
    fn new(glass: Rc<RefCell<IslandGlass>>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        Self {
            glass,
            hwnd: crate::look::window::hwnd_of(window),
            popup: None,
            _watch: None,
            shown: false,
            items: Vec::new(),
            focus: cx.focus_handle(),
        }
    }

    fn set_items(&mut self, items: Vec<OverflowItem>, glass: Rc<RefCell<IslandGlass>>, cx: &mut Context<Self>) {
        self.items = items;
        self.glass = glass;
        self.shown = true;
        cx.notify();
    }

    fn on_shown(&mut self, dark: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.popup.is_none() && self.shown {
            self.popup = Some(PopupGlass::start_dock_panel(self.hwnd, dark));
            self._watch = Some(glass_watch::watch(cx, |this: &mut Self| this.popup.as_mut()));
        }
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn on_hidden(&mut self, cx: &mut Context<Self>) {
        self.shown = false;
        self.popup = None;
        self._watch = None;
        self.items.clear();
        cx.notify();
    }
}

impl Render for OverflowView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        if !self.shown || self.items.is_empty() {
            return div().size_full().into_any_element();
        }
        let dark = skin::is_dark();
        let pal = Palette::of(dark);
        let fill = skin::panel_fill_win11(dark, self.popup.as_ref().is_none_or(|g| g.fallback())).hsla();
        let hover_bg = skin::plate_hover(dark).hsla();
        let pressed_bg = skin::plate_pressed(dark).hsla();
        let border = skin::flyout_border(dark).hsla();
        let mut grid = div().flex().flex_wrap().gap(px(GAP)).w_full();
        for (i, item) in self.items.iter().enumerate() {
            let app = item.app.clone();
            let app_menu_app = item.app.clone();
            let icon_img = item.icon.clone();
            let icon_small = item.icon_small.clone();
            let glass = self.glass.clone();
            let name = app.name.clone();
            let running = app.running();
            let cell = div()
                .id(("overflow-app", i))
                .size(px(CELL))
                .rounded(px(skin::PLATE_RADIUS))
                .relative()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .active(move |s| s.bg(pressed_bg))
                .tooltip(move |_, cx| rf_ui::tooltip::text(name.clone(), cx))
                .child(match &icon_img {
                    Some(img) => gpui::img(img.clone()).size(px(skin::ICON_SIZE)).into_any_element(),
                    None => div()
                        .size(px(skin::ICON_SIZE))
                        .rounded(px(4.0))
                        .bg(pal.placeholder_fill().hsla())
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(12.0))
                        .child(super::plan::initial(&app.name))
                        .into_any_element(),
                })
                .when(running, |d| {
                    let (iw, ih) = skin::running_indicator_size(app.active);
                    let col = skin::running_indicator_color(dark, app.active, rf_win::accent::color()).hsla();
                    d.child(div().absolute().bottom(px(3.0)).left(px((CELL - iw) / 2.0)).w(px(iw)).h(px(ih)).rounded(px(skin::INDICATOR_RADIUS)).bg(col))
                })
                .on_click(move |_, _, cx| {
                    let fg = rf_win::dock::foreground_root();
                    super::actions::click_app(&app, fg);
                    close(CloseCause::Button, cx);
                })
                .on_mouse_up(MouseButton::Right, move |_, _, cx| {
                    let anchor_x = cx.try_global::<OverflowHost>().map_or(0.0, |h| h.anchor_x as f32);
                    app_menu::open(app_menu::MenuRequest { app: app_menu_app.clone(), icon: icon_small.clone(), anchor_x, glass: glass.clone() }, cx);
                });
            grid = grid.child(cell);
        }
        div()
            .id("dock-win11-overflow-panel")
            .size_full()
            .p(px(PAD))
            .bg(fill)
            .font_family(skin::FONT_FAMILY)
            .rounded(px(skin::FLYOUT_RADIUS))
            .border_1()
            .border_color(border)
            .text_color(pal.text().hsla())
            .track_focus(&self.focus)
            .on_key_down(|ev, _, cx| {
                if ev.keystroke.key == "escape" {
                    close(CloseCause::Escape, cx);
                }
            })
            .child(grid)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::popup_size;

    #[test]
    fn overflow_popup_sizes_cleanly_for_one_to_nine_apps() {
        assert_eq!(popup_size(1), (60.0, 60.0));
        assert_eq!(popup_size(4), (204.0, 60.0));
        assert_eq!(popup_size(5), (204.0, 108.0));
        assert_eq!(popup_size(9), (204.0, 156.0));
    }
}
