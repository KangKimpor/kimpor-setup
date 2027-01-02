//! The Windows 11 look of the Dock: its measures, colours, motions, and the fixed values that stand in for the floating islands'
//! saved `dock_*` settings while [`win11`] is true.
//!
//! While it is on, the look is fixed here. The saved `dock_*` settings of the floating islands are neither read for it nor changed by it
//! (docs/superpowers/specs/2027-01-01-two-looks-and-no-explorer-design.md). Only `dock_autohide` stays as the user's real option.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use super::look::Tint;
use super::size_pref::DockSizePref;
use crate::settings::{DockLook, DockMagnify, DockMaximizedBackdrop, DockPosition, Settings};
use rf_win::dock::status_order::Status;

static WIN11: AtomicBool = AtomicBool::new(false);

/// Whether this Dock is drawn as Windows 11's taskbar.
pub(crate) fn win11() -> bool {
    WIN11.load(Relaxed)
}

/// The bar is Windows 11's although the settings ask for the macOS look: with no Explorer, this process's own bar stands in for the
/// macOS Dock when that cannot run (`host::own_bar_stands_in`).
static STANDS_IN: AtomicBool = AtomicBool::new(false);

pub(crate) fn stands_in() -> bool {
    STANDS_IN.load(Relaxed)
}

/// Called by the Dock's process when it starts, when it reads the settings again and when its own bar comes or goes.
pub(crate) fn follow(s: &Settings) {
    let stands_in = s.kimpor_dock_look != DockLook::Windows11 && super::host::own_bar_stands_in(s.kimpor_dock_look);
    STANDS_IN.store(stands_in, Relaxed);
    let on = s.kimpor_dock_look == DockLook::Windows11 || stands_in;
    WIN11.store(on, Relaxed);
    rf_win::dock::layout::set_win11(on);
    rf_win::dock::layout::set_rtl(on && is_rtl());
    rf_win::dock::layout::set_win11_align_left(on && !align_center());
}

/// Read-only snapshot of Windows 11's own taskbar settings (registry).
pub(crate) fn os_settings() -> rf_win::dock::win11_settings::Win11TaskbarSettings {
    rf_win::dock::win11_settings::current()
}

/// Whether Windows 11's search box is hidden, icon-only, or field (follows `SearchboxTaskbarMode`).
pub(crate) fn search_pref() -> Option<rf_win::dock::monitors::Search> {
    use rf_win::dock::monitors::Search;
    use rf_win::dock::win11_settings::SearchBoxMode;
    if rf_win::toasts::fake_from_env().is_some() {
        match std::env::var("KIMPORS_DOCK_TEST_SEARCH").as_deref() {
            Ok("0") => return None,
            Ok("1") => return Some(Search::Button),
            Ok("2") | Ok("3") => return Some(Search::Field),
            _ => {}
        }
    }
    match os_settings().search_mode {
        SearchBoxMode::Hidden => None,
        SearchBoxMode::IconOnly => Some(Search::Button),
        SearchBoxMode::Box | SearchBoxMode::IconAndLabel => Some(Search::Field),
    }
}

/// Whether the Task View button is shown (`ShowTaskViewButton`).
pub(crate) fn show_task_view() -> bool {
    os_settings().show_task_view
}

/// Whether taskbar buttons are centred (`TaskbarAl`: 0 left, 1 or missing centre).
pub(crate) fn align_center() -> bool {
    os_settings().align_center
}

/// Whether seconds are shown in the system clock (`ShowSecondsInSystemClock`).
pub(crate) fn show_seconds() -> bool {
    os_settings().show_seconds
}

/// Whether the Show desktop strip at the far edge is enabled (`TaskbarSd`).
pub(crate) fn show_desktop_strip() -> bool {
    os_settings().show_desktop
}

/// Whether the notification bell has its place beside the clock (`ShowNotificationIcon`; Windows shows it only when asked to).
pub(crate) fn show_bell() -> bool {
    os_settings().bell
}

/// Whether notification badges on taskbar icons are enabled (`TaskbarBadges`).
pub(crate) fn show_badges() -> bool {
    os_settings().badges
}

/// Whether flashing attention indicators are enabled (`TaskbarFlashing`).
pub(crate) fn show_flashing() -> bool {
    os_settings().flashing
}

/// Whether Windows' accent colour fills the taskbar background (`ColorPrevalence`).
pub(crate) fn accent_on_taskbar() -> bool {
    os_settings().accent_on_taskbar
}

/// Whether the interface is currently laid out right-to-left.
pub(crate) fn is_rtl() -> bool {
    gpui::layout_rtl()
}

/// Active system light/dark setting for the Windows 11 look (`SystemUsesLightTheme`, NOT `AppsUseLightTheme`).
/// In automated test runs (`RUSTYFILES_TOASTS_FAKE` set), `KIMPORS_DOCK_TEST_DARK=0|1` overrides it without touching the registry.
pub(crate) fn is_dark() -> bool {
    if rf_win::toasts::fake_from_env().is_some() {
        match std::env::var("KIMPORS_DOCK_TEST_DARK").as_deref() {
            Ok("0") => return false,
            Ok("1") => return true,
            _ => {}
        }
    }
    os_settings().dark
}

/// Whether transparency effects are enabled for the Windows 11 look (`EnableTransparency`).
/// Always false in High Contrast mode (M17: opaque surfaces in system colours, no acrylic).
/// In automated test runs (`RUSTYFILES_TOASTS_FAKE` set), `KIMPORS_DOCK_TEST_TRANSPARENT=0|1` overrides it without touching the registry.
pub(crate) fn transparency_enabled() -> bool {
    if os_settings().high_contrast.enabled {
        return false;
    }
    if rf_win::toasts::fake_from_env().is_some() {
        match std::env::var("KIMPORS_DOCK_TEST_TRANSPARENT").as_deref() {
            Ok("0") => return false,
            Ok("1") => return true,
            _ => {}
        }
    }
    os_settings().transparency
}

/// Windows 11 flyout opening/closing motion: short vertical slide and fade, disabled when animations are off.
pub(crate) fn flyout_frame(elapsed_ms: u32, opening: bool, animate: bool) -> rf_win::dock::panel::Frame {
    if !animate || elapsed_ms >= FLYOUT_ANIM_MS {
        return rf_win::dock::panel::Frame {
            opacity: if opening { 1.0 } else { 0.0 },
            drop_px: if opening { 0.0 } else { FLYOUT_SLIDE_PX },
            done: true,
        };
    }
    let t = (elapsed_ms as f32 / FLYOUT_ANIM_MS as f32).clamp(0.0, 1.0);
    // Cubic ease-out for opening, quick ease-in for closing.
    let e = if opening { 1.0 - (1.0 - t).powi(3) } else { t * t };
    let u = if opening { e } else { 1.0 - e };
    rf_win::dock::panel::Frame {
        opacity: u,
        drop_px: (1.0 - u) * FLYOUT_SLIDE_PX,
        done: false,
    }
}

// ---------------------------------------------------------------- measures (logical px at 100 %)

/// Font family used across the Windows 11 taskbar and its flyouts.
pub const FONT_FAMILY: &str = "Segoe UI Variable Text";

/// Full-width taskbar height, flush with the bottom edge (reserved work area is exactly this).
pub const BAR_H: f32 = rf_win::dock::layout::WIN11_HEIGHT;
/// Gap between buttons in the centred group (real Windows 11 build 26300: 0 px).
pub const CELL_GAP: f32 = rf_win::dock::layout::WIN11_CELL_GAP;
/// Outer button cell (44 × 48, no gaps) and inner hover/pressed plate (40 × 40, radius 4).
pub const CELL_SIZE: f32 = 44.0;
pub const PLATE_SIZE: f32 = 40.0;
pub const PLATE_RADIUS: f32 = 4.0;
/// App icon size inside a 44 × 48 cell (y 12..36).
pub const ICON_SIZE: f32 = 24.0;
/// Start logo size (23 × 23 dip measured on build 26300).
pub const START_LOGO_SIZE: f32 = 23.0;
/// Running indicator line under the icon: from y = 40 to y = 43 of the 48 dip bar.
pub const INDICATOR_INACTIVE_W: f32 = 6.0;
pub const INDICATOR_ACTIVE_W: f32 = 16.0;
pub const INDICATOR_H: f32 = 3.0;
pub const INDICATOR_RADIUS: f32 = 1.5;
pub const INDICATOR_TOP: f32 = 40.0;

/// Search pill width on the Windows 11 taskbar when shown as a field.
pub const SEARCH_FIELD_W: f32 = 216.0;
pub const SEARCH_FIELD_H: f32 = 32.0;

/// Right-side tray icons, language, Quick Settings button, clock, and show desktop strip (measured on build 26300).
pub const TRAY_ICON_SIZE: f32 = 16.0;
pub const TRAY_CELL_W: f32 = 32.0;
pub const CHEVRON_CELL_W: f32 = 32.0;
pub const RIGHT_PAD_START: f32 = 0.0;
pub const RIGHT_PAD_END: f32 = 12.0;
pub const SYSTEM_BTN_PAD_X: f32 = 4.0;
pub const SYSTEM_ICON_SIZE: f32 = 16.0;
pub const SYSTEM_ICON_GAP: f32 = 4.0;
pub const SYSTEM_NET_W: f32 = 24.0;
pub const SYSTEM_VOL_W: f32 = 24.0;
pub const SYSTEM_BAT_W: f32 = 28.0;
pub const LANG_BTN_W: f32 = 44.0;
/// A symbol that stands on its own beside the clock (safe removal, Windows Security, an input method's mode).
pub const SINGLE_BTN_W: f32 = 32.0;
pub const BELL_BTN_W: f32 = 36.0;
pub const CLOCK_PAD_LEFT: f32 = 8.0;
/// Right edge of clock text ends 19 dip from the screen's edge (7 dip before the 12 dip show-desktop strip).
pub const CLOCK_PAD_RIGHT_WITH_STRIP: f32 = 6.2;
pub const CLOCK_PAD_RIGHT_NO_STRIP: f32 = 12.0;
pub const CLOCK_TEXT_SIZE: f32 = 12.0;
pub const CLOCK_LINE_H: f32 = 16.0;
/// Conservative per-character advance for 12 px Segoe UI Variable Text so no date or time string clips.
pub const CLOCK_CHAR_W: f32 = 6.8;
pub const CLOCK_MIN_W: f32 = 56.0;
pub const SHOW_DESKTOP_W: f32 = 12.0;

/// Flyout measures (logical px at 100 %, measured from Windows 11 build 26300 in NATIVE.md).
pub const START_W: f32 = 641.0;
pub const START_GAP: f32 = 12.0;
pub const QUICK_SETTINGS_W: f32 = 360.0;
pub const FLYOUT_GAP: f32 = 12.0;
pub const FLYOUT_RADIUS: f32 = 8.0;
pub const CALENDAR_W: f32 = 336.0;

/// Subtle Windows 11 motions (disabled when animations are off).
pub const FLYOUT_SLIDE_PX: f32 = 16.0;
pub const FLYOUT_ANIM_MS: u32 = 160;
pub const PLATE_FADE_MS: u32 = 120;
pub const INDICATOR_ANIM_MS: u32 = 150;
pub const PRESS_SCALE: f32 = 0.90;
pub const PRESS_MS: u32 = 80;

// ---------------------------------------------------------------- colours

pub const BAR_DARK_RGB: u32 = rf_win::glass::WinAcrylic::SOLID_TASKBAR_DARK;
pub const BAR_LIGHT_RGB: u32 = rf_win::glass::WinAcrylic::SOLID_TASKBAR_LIGHT;
pub const BAR_ACRYLIC_ALPHA: f32 = 0.85;

pub const FLYOUT_DARK_RGB: u32 = rf_win::glass::WinAcrylic::SOLID_PANEL_DARK;
pub const FLYOUT_LIGHT_RGB: u32 = rf_win::glass::WinAcrylic::SOLID_PANEL_LIGHT;
pub const FLYOUT_ACRYLIC_ALPHA: f32 = 0.92;

/// Windows 11 Start button cyan-to-blue gradient (sampled from build 26300: top-left 116,240,255 -> bottom-right 16,161,255).
/// Slightly extended past the corners to compensate for the per-tile gradient interpolation.
pub const START_BLUE_FROM: u32 = 0x7FF6FF;
pub const START_BLUE_TO: u32 = 0x0093FF;

/// Taskbar surface fill: system background in High Contrast, accent dark shade when `ColorPrevalence` is on, otherwise system dark/light tint.
pub fn bar_fill_rgb(dark: bool, accent_prevalence: bool, accent: u32) -> u32 {
    let hc = os_settings().high_contrast;
    if hc.enabled {
        return hc.bg;
    }
    if accent_prevalence {
        if dark { rf_win::accent::from_color(accent).shades[5] } else { rf_win::accent::from_color(accent).base() }
    } else if dark {
        BAR_DARK_RGB
    } else {
        BAR_LIGHT_RGB
    }
}

/// Taskbar surface fill: acrylic tint at 85 % while transparency effects are on, solid at 100 % when off.
pub fn bar_fill(dark: bool, transparency: bool) -> Tint {
    let rgb = if dark { BAR_DARK_RGB } else { BAR_LIGHT_RGB };
    let alpha = if transparency { BAR_ACRYLIC_ALPHA } else { 1.0 };
    Tint::new(rgb, alpha)
}

/// 1 px top hairline border of the Windows 11 taskbar (measured on build 26300: white 15 % -> 69,66,69 over 36,31,36).
pub fn bar_top_line(dark: bool) -> Tint {
    if dark { Tint::new(0xFFFFFF, 0.15) } else { Tint::new(0x000000, 0.08) }
}

/// Blended opaque RGB of the 1 px top line over the solid bar fill (for GDI layered rendering).
pub fn bar_top_line_rgb(dark: bool) -> u32 {
    let bg = Tint::new(if dark { BAR_DARK_RGB } else { BAR_LIGHT_RGB }, 1.0);
    let fg = bar_top_line(dark);
    Tint::mix(bg, Tint::new(fg.rgb, 1.0), fg.alpha).rgb
}

/// Hover plate: white 6 % dark (measured 51,48,47 over 36,31,36), black 4 % light.
pub fn plate_hover(dark: bool) -> Tint {
    if dark { Tint::new(0xFFFFFF, 0.06) } else { Tint::new(0x000000, 0.04) }
}

/// Pressed plate: weaker than hover.
pub fn plate_pressed(dark: bool) -> Tint {
    if dark { Tint::new(0xFFFFFF, 0.04) } else { Tint::new(0x000000, 0.025) }
}

/// Active/open app plate behind the focused window's button (measured white ~6.5 % on build 26300).
pub fn plate_active(dark: bool) -> Tint {
    if dark { Tint::new(0xFFFFFF, 0.068) } else { Tint::new(0x000000, 0.05) }
}

/// Hairline border around the active/hovered button plate (composited over active fill: ~59, matching native 55,52,51).
pub fn plate_border(dark: bool) -> Tint {
    if dark { Tint::new(0xFFFFFF, 0.04) } else { Tint::new(0x000000, 0.05) }
}

/// Subtle top-edge highlight of the active button plate (composited over active fill: ~65, matching native 66,63,63).
pub fn plate_border_top(dark: bool) -> Tint {
    if dark { Tint::new(0xFFFFFF, 0.07) } else { Tint::new(0x000000, 0.06) }
}

/// Attention plate behind a flashing app's button (warm amber).
pub fn plate_attention(dark: bool) -> Tint {
    if dark { Tint::new(0xC96F12, 0.38) } else { Tint::new(0xE08A1E, 0.28) }
}

/// Primary and secondary foreground text/icon colours.
pub fn text(dark: bool) -> Tint {
    if dark { Tint::new(0xFFFFFF, 1.0) } else { Tint::new(0x000000, 0.895) }
}

pub fn text_secondary(dark: bool) -> Tint {
    if dark { Tint::new(0xFFFFFF, 0.786) } else { Tint::new(0x000000, 0.61) }
}

/// Running indicator line size: 6 × 3 inactive, 16 × 3 active.
pub const fn running_indicator_size(active: bool) -> (f32, f32) {
    if active { (INDICATOR_ACTIVE_W, INDICATOR_H) } else { (INDICATOR_INACTIVE_W, INDICATOR_H) }
}

/// Running indicator line colour: grey (measured 156,155,154) inactive, accent light 2 (dark) / dark 1 (light) active.
pub fn running_indicator_color(dark: bool, active: bool, accent: u32) -> Tint {
    if active {
        let rgb = if dark {
            if rf_win::accent::override_color().is_none() && accent == rf_win::accent::color() {
                rf_win::accent::system_palette().map_or_else(|| rf_win::accent::from_color(accent).light2(), |p| p.light2())
            } else {
                rf_win::accent::from_color(accent).light2()
            }
        } else {
            rf_win::accent::from_color(accent).dark1()
        };
        Tint::new(rgb, 1.0)
    } else if dark {
        Tint::new(0x9C9B9A, 1.0)
    } else {
        Tint::new(0x747474, 1.0)
    }
}

/// The accent a flyout fills its buttons, sliders and today with, and the colour on it: Windows' light 2 under black on dark, dark 1
/// under white on light.
pub fn flyout_accent(dark: bool) -> (gpui::Hsla, gpui::Hsla) {
    let fill = running_indicator_color(dark, true, rf_win::accent::color()).hsla();
    (fill, if dark { gpui::black() } else { gpui::white() })
}

/// Flyout surface fill: opaque system colour in High Contrast or when transparency is off,
/// transparent when Windows 11 Acrylic GPU glass is running, and matching translucent fallback
/// while glass starts so the panel never pops from a solid opaque box to blurred glass.
pub fn panel_fill_win11(dark: bool, glass_fallback: bool) -> Tint {
    let hc = os_settings().high_contrast;
    if hc.enabled {
        return Tint::new(hc.bg, 1.0);
    }
    if !transparency_enabled() {
        let rgb = if dark { FLYOUT_DARK_RGB } else { FLYOUT_LIGHT_RGB };
        return Tint::new(rgb, 1.0);
    }
    if !glass_fallback {
        Tint::new(0x000000, 0.0)
    } else {
        // Match the panel acrylic's effective tone while the engine starts its first frame. With no usable graphics device there will
        // never be a blur behind it: solid then, or the windows below would show through sharp.
        let rgb = if dark { FLYOUT_DARK_RGB } else { FLYOUT_LIGHT_RGB };
        Tint::new(rgb, if crate::settings::glass_available() { FLYOUT_ACRYLIC_ALPHA } else { 1.0 })
    }
}

/// Flyout surface fill and outer border hairline.
pub fn flyout_fill(dark: bool, transparency: bool) -> Tint {
    let rgb = if dark { FLYOUT_DARK_RGB } else { FLYOUT_LIGHT_RGB };
    Tint::new(rgb, if transparency { FLYOUT_ACRYLIC_ALPHA } else { 1.0 })
}

pub fn flyout_border(dark: bool) -> Tint {
    let hc = os_settings().high_contrast;
    if hc.enabled {
        return Tint::new(hc.text, 1.0);
    }
    if dark { Tint::new(0xFFFFFF, 0.10) } else { Tint::new(0x000000, 0.08) }
}

/// One of the Windows 11 look's controls at the taskbar's right end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RightControl {
    TrayIcon,
    Chevron,
    /// A button of its own, or one of the three symbols of the network, volume and battery button.
    Status(Status),
    Clock,
    Bell,
    ShowDesktop,
}

/// Whether the symbol is one of the three that share one button (it opens the quick settings).
pub(crate) fn in_system_button(s: Status) -> bool {
    matches!(s, Status::Network | Status::Volume | Status::Battery)
}

/// The width of a button that stands on its own.
pub(crate) fn single_button_width(s: Status) -> f32 {
    if s == Status::Language { LANG_BTN_W } else { SINGLE_BTN_W }
}

/// The three symbols of the shared button that are shown, in Windows' order, each with its share of the button's width: how much room
/// is before its picture, the picture's own width, and how much is after it.
pub(crate) fn system_parts(shown: &[Status]) -> Vec<(Status, f32, f32, f32)> {
    let parts: Vec<(Status, f32)> =
        [(Status::Network, SYSTEM_NET_W), (Status::Volume, SYSTEM_VOL_W), (Status::Battery, SYSTEM_BAT_W)].into_iter().filter(|(s, _)| shown.contains(s)).collect();
    let (last, half) = (parts.len().saturating_sub(1), SYSTEM_ICON_GAP / 2.0);
    parts.iter().enumerate().map(|(i, &(s, w))| (s, if i == 0 { SYSTEM_BTN_PAD_X } else { half }, w, if i == last { SYSTEM_BTN_PAD_X } else { half })).collect()
}

/// Where each control at the right end is: its box in logical px from the group's top left corner. `right.rs` draws them in this order
/// and with these widths; what is clicked, right-clicked and named by a tip is found here, so both must be changed together.
/// `tray`: the boxes of the other programs' icons and of the chevron in their block, and the block's width.
pub(crate) fn right_controls(tray: &[(RightControl, [f32; 4])], tray_w: f32, buttons: &[Status], clock_w: f32, bell: bool, strip: bool, rtl: bool) -> Vec<(RightControl, [f32; 4])> {
    let plate_y = (BAR_H - PLATE_SIZE) / 2.0;
    let mut out: Vec<(RightControl, [f32; 4])> = tray.iter().map(|&(c, [x, y, w, h])| (c, [RIGHT_PAD_START + x, y, w, h])).collect();
    let mut x = RIGHT_PAD_START + tray_w;
    let mut push = |c: RightControl, y: f32, w: f32, h: f32| {
        out.push((c, [x, y, w, h]));
        x += w;
    };
    for &b in buttons.iter().filter(|b| !in_system_button(**b)) {
        push(RightControl::Status(b), plate_y, single_button_width(b), PLATE_SIZE);
    }
    for (b, before, w, after) in system_parts(buttons) {
        push(RightControl::Status(b), plate_y, before + w + after, PLATE_SIZE);
    }
    push(RightControl::Clock, plate_y, clock_w, PLATE_SIZE);
    if bell {
        push(RightControl::Bell, plate_y, BELL_BTN_W, PLATE_SIZE);
    }
    if strip {
        push(RightControl::ShowDesktop, 0.0, SHOW_DESKTOP_W, BAR_H);
    }
    if rtl {
        for (_, b) in &mut out {
            b[0] = x - b[0] - b[2];
        }
    }
    out
}

// ---------------------------------------------------------------- fixed settings overlay

/// Returns a working copy of `s` with the Windows 11 look's fixed values laid over the islands' `dock_*` settings.
/// The saved `Settings` is never mutated by this; `dock_autohide` stays as the user's real option.
pub(crate) fn effective_settings(s: &Settings) -> Settings {
    if s.kimpor_dock_look != DockLook::Windows11 && !stands_in() {
        return s.clone();
    }
    let mut out = s.clone();
    apply_fixed(&mut out);
    out
}

/// Overwrites only the floating islands' layout/appearance settings on a working copy.
/// Never call this on `cx.global_mut::<Settings>()` or before `Settings::save()`.
pub(crate) fn apply_fixed(s: &mut Settings) {
    s.dock_position = DockPosition::Bottom;
    s.dock_magnify = DockMagnify::Off;
    s.dock_corner_radius = 0;
    s.dock_edge_gap = 0;
    s.dock_size = DockSizePref::from_permille(1000);
    s.dock_side_same = true;
    s.dock_side_size = 100;
    s.dock_side_tall = false;
    s.dock_other_same = true;
    s.dock_other_size = 100;
    s.dock_labels = false;
    s.dock_opaque = false;
    s.dock_performance = false;
    s.dock_opacity = None;
    s.dock_maximized_backdrop = DockMaximizedBackdrop::Blur;
    s.dock_backdrop_always = true;
    s.dock_backdrop_hide_maximized = false;
    s.dock_left_centre = true;
    s.dock_left_centre_space = 0;
    s.dock_apps_left = false;
    s.dock_bar_app_theme = false;
    s.dock_window_titles = false;
    s.dock_thin_when_maximized = false;
    s.dock_show_desktop = true;
    s.dock_pins_left = false;
    s.dock_text_color = String::new();
    s.dock_adaptive_tone = false;
    s.dock_icon_shadow = false;
    s.dock_attention_bounce = false;
    s.dock_lively = false;
    s.dock_start_grow = false;
    s.dock_start_logo_round = false;
    s.dock_hide_recycle_bin = true;
    s.dock_hide_downloads = true;
    s.dock_show_task_manager = false;
    s.dock_running_divider = false;
    s.dock_recent_apps = false;
    s.dock_tray_compact = false;
    s.dock_tray_two_rows = false;
    s.dock_status_order = Vec::new();
    s.dock_status_hidden = Vec::new();
    s.dock_clock_seconds = false;
    s.dock_clock_hide_date = false;
    s.dock_battery_block = false;
    s.dock_battery_level = false;
    // `dock_autohide` is intentionally kept as the user's real option.
}

/// Pure width rule for the centred Windows 11 group's left half (Start + optional Search).
pub fn left_group_width(show_logo: bool, search: Option<rf_win::dock::monitors::Search>) -> f32 {
    use rf_win::dock::monitors::Search;
    let mut parts = 0usize;
    let mut w = 0.0;
    if show_logo {
        w += CELL_SIZE;
        parts += 1;
    }
    match search {
        Some(Search::Field) => {
            w += SEARCH_FIELD_W;
            parts += 1;
        }
        Some(Search::Button) => {
            w += CELL_SIZE;
            parts += 1;
        }
        None => {}
    }
    if parts > 1 {
        w += CELL_GAP * (parts - 1) as f32;
    }
    w
}

/// Pure layout result for the Windows 11 middle group (Task View + whole app cells + optional overflow button).
#[derive(Clone, Debug, PartialEq)]
pub struct MiddleLayout {
    pub width: f32,
    pub visible_apps: usize,
    pub overflow_apps: usize,
    pub task_view_x: f32,
    pub app_xs: Vec<f32>,
    pub overflow_x: Option<f32>,
}

/// Pure width rule for the centred Windows 11 group's middle half (Task View button + apps).
pub fn middle_group_width(app_count: usize, show_task_view: bool) -> f32 {
    let items = app_count + usize::from(show_task_view);
    if items == 0 {
        return 0.0;
    }
    items as f32 * CELL_SIZE + (items - 1) as f32 * CELL_GAP
}

/// Computes exact x-positions for Task View, whole 44 px app cells, and (if constrained by `max_width`)
/// a 44 px overflow `…` button so an icon is NEVER clipped in half.
pub fn layout_middle(app_count: usize, show_task_view: bool, max_width: f32, rtl: bool) -> MiddleLayout {
    let step = CELL_SIZE + CELL_GAP;
    let max_slots = if max_width.is_finite() {
        ((max_width.max(0.0) + CELL_GAP) / step).floor().max(0.0) as usize
    } else {
        usize::MAX
    };
    let tv = usize::from(show_task_view);
    let (visible_apps, overflow_apps) = if tv + app_count <= max_slots {
        (app_count, 0)
    } else {
        let app_room = max_slots.saturating_sub(tv + 1);
        let vis = app_room.min(app_count);
        (vis, app_count - vis)
    };
    let has_overflow = overflow_apps > 0;
    let total_slots = tv + visible_apps + usize::from(has_overflow);
    let width = if total_slots == 0 {
        0.0
    } else {
        total_slots as f32 * CELL_SIZE + (total_slots - 1) as f32 * CELL_GAP
    };
    let mut app_xs = Vec::with_capacity(visible_apps);
    let (task_view_x, overflow_x) = if rtl {
        let tv_x = if show_task_view { (width - CELL_SIZE).max(0.0) } else { 0.0 };
        let ov_x = has_overflow.then_some(0.0);
        let apps_start = if has_overflow { step } else { 0.0 };
        for i in 0..visible_apps {
            app_xs.push(apps_start + (visible_apps - 1 - i) as f32 * step);
        }
        (tv_x, ov_x)
    } else {
        let apps_start = if show_task_view { step } else { 0.0 };
        for i in 0..visible_apps {
            app_xs.push(apps_start + i as f32 * step);
        }
        let ov_x = has_overflow.then_some(apps_start + visible_apps as f32 * step);
        (0.0, ov_x)
    };
    MiddleLayout { width, visible_apps, overflow_apps, task_view_x, app_xs, overflow_x }
}

/// Pure width rule for the Windows 11 clock block (12 px Segoe UI Variable Text, right-aligned).
/// Always wide enough for the longer of `time` and `date` plus left/right padding (ending 19 dip from screen edge with strip).
pub fn clock_box_width_for(time: &str, date: &str, show_desktop: bool) -> f32 {
    let measure = |s: &str| -> f32 {
        s.chars()
            .map(|c| {
                if (c as u32) > 0x2E7F { CLOCK_TEXT_SIZE } else { CLOCK_CHAR_W }
            })
            .sum()
    };
    let text_w = measure(time).max(measure(date));
    let pad_r = if show_desktop { CLOCK_PAD_RIGHT_WITH_STRIP } else { CLOCK_PAD_RIGHT_NO_STRIP };
    (text_w + CLOCK_PAD_LEFT + pad_r).max(CLOCK_MIN_W).ceil()
}

pub fn clock_box_width(time: &str, date: &str) -> f32 {
    clock_box_width_for(time, date, show_desktop_strip())
}

/// Pure width rule for the combined Windows 11 Quick Settings button (network 24 + volume 24 + battery 28, 4 px gaps).
pub fn system_button_width(has_net: bool, has_vol: bool, has_bat: bool) -> f32 {
    let mut w = 0.0;
    let mut count = 0usize;
    if has_net { w += SYSTEM_NET_W; count += 1; }
    if has_vol { w += SYSTEM_VOL_W; count += 1; }
    if has_bat { w += SYSTEM_BAT_W; count += 1; }
    if count == 0 {
        return 0.0;
    }
    2.0 * SYSTEM_BTN_PAD_X + w + (count - 1) as f32 * SYSTEM_ICON_GAP
}

/// Single pure width rule for the entire Windows 11 right group (shared between layout sizing and rendering).
/// `singles_w`: the widths of the buttons that stand on their own, together.
pub fn right_group_width(tray_extra: f32, singles_w: f32, has_net: bool, has_vol: bool, has_bat: bool, clock_w: f32, show_bell: bool, show_desktop: bool) -> f32 {
    let sys_w = system_button_width(has_net, has_vol, has_bat);
    let bell_w = if show_bell { BELL_BTN_W } else { 0.0 };
    // Trailing edge holds the 12 px show-desktop strip flush with the screen edge (or 0 when hidden because clock has right inset).
    let end_w = if show_desktop { SHOW_DESKTOP_W } else { 0.0 };
    RIGHT_PAD_START + tray_extra + singles_w + sys_w + clock_w + bell_w + end_w
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bar_and_button_measures_match_native_spec() {
        assert_eq!(BAR_H, 48.0);
        assert_eq!(CELL_SIZE, 44.0);
        assert_eq!(CELL_GAP, 0.0);
        assert_eq!(PLATE_SIZE, 40.0);
        assert_eq!(PLATE_RADIUS, 4.0);
        assert_eq!(ICON_SIZE, 24.0);
        assert_eq!(START_LOGO_SIZE, 23.0);
        assert_eq!(running_indicator_size(false), (6.0, 3.0));
        assert_eq!(running_indicator_size(true), (16.0, 3.0));
        assert_eq!(INDICATOR_TOP, 40.0, "the line stands 50 px down at 125 %");
        assert_eq!(INDICATOR_RADIUS, 1.5);
        assert_eq!(TRAY_CELL_W, 32.0);
        assert_eq!(CHEVRON_CELL_W, 32.0);
        assert_eq!(LANG_BTN_W, 44.0);
        assert_eq!(SHOW_DESKTOP_W, 12.0);
        assert_eq!(START_W, 641.0);
        assert_eq!(START_GAP, 12.0);
        assert_eq!(QUICK_SETTINGS_W, 360.0);
        assert_eq!(FLYOUT_GAP, 12.0);
        assert_eq!(FLYOUT_RADIUS, 8.0);
        assert_eq!(FONT_FAMILY, "Segoe UI Variable Text");
    }

    #[test]
    fn bar_material_switches_to_solid_when_transparency_is_off() {
        assert_eq!(bar_fill(true, true), Tint::new(0x1C1C1C, 0.85));
        assert_eq!(bar_fill(false, true), Tint::new(0xEEEEEE, 0.85));
        assert_eq!(bar_fill(true, false), Tint::new(0x1C1C1C, 1.0));
        assert_eq!(bar_fill(false, false), Tint::new(0xEEEEEE, 1.0));
        assert_eq!(bar_top_line(true), Tint::new(0xFFFFFF, 0.15));
        assert_eq!(bar_top_line(false), Tint::new(0x000000, 0.08));
        assert_eq!(bar_top_line_rgb(true), 0x3E3E3E);
        assert_eq!(bar_top_line_rgb(false), 0xDBDBDB);
    }

    #[test]
    fn plates_follow_windows_11_hover_pressed_active_hierarchy() {
        for dark in [true, false] {
            assert!(plate_pressed(dark).alpha < plate_hover(dark).alpha, "pressed plate is weaker than hover");
            assert!(plate_active(dark).alpha > plate_hover(dark).alpha, "active plate stands above hover");
        }
        assert_eq!(plate_hover(true), Tint::new(0xFFFFFF, 0.06));
        assert_eq!(plate_hover(false), Tint::new(0x000000, 0.04));
    }

    #[test]
    fn running_indicator_uses_grey_when_inactive_and_accent_when_active() {
        assert_eq!(running_indicator_color(true, false, 0x0078D4).rgb, 0x9C9B9A);
        assert_eq!(running_indicator_color(false, false, 0x0078D4).rgb, 0x747474);
        let active_dark = running_indicator_color(true, true, 0xFF0000);
        let active_light = running_indicator_color(false, true, 0xFF0000);
        assert_ne!(active_dark.rgb, 0x9C9B9A);
        assert_ne!(active_light.rgb, 0x747474);
        assert_eq!(active_dark.alpha, 1.0);
        assert_eq!(active_light.alpha, 1.0);
    }

    #[test]
    fn centred_group_widths_keep_exact_44px_cells_with_no_gaps() {
        use rf_win::dock::monitors::Search;
        assert_eq!(left_group_width(true, None), 44.0);
        assert_eq!(left_group_width(true, Some(Search::Button)), 88.0);
        assert_eq!(left_group_width(true, Some(Search::Field)), 44.0 + SEARCH_FIELD_W);
        assert_eq!(middle_group_width(0, false), 0.0);
        assert_eq!(middle_group_width(0, true), 44.0);
        assert_eq!(middle_group_width(4, true), 5.0 * 44.0);
        assert_eq!(left_group_width(true, None) + middle_group_width(6, true), 8.0 * 44.0);
    }

    #[test]
    fn effective_settings_fixes_island_values_without_overwriting_saved_or_autohide() {
        let saved = Settings {
            kimpor_dock_look: DockLook::Windows11,
            dock_position: DockPosition::Right,
            dock_magnify: DockMagnify::Full,
            dock_corner_radius: 18,
            dock_edge_gap: 10,
            dock_size: DockSizePref::from_permille(1200),
            dock_labels: true,
            dock_opaque: true,
            dock_autohide: true,
            dock_start_grow: true,
            dock_hide_recycle_bin: false,
            dock_hide_downloads: false,
            ..Default::default()
        };
        let eff = effective_settings(&saved);
        assert_eq!(eff.dock_position, DockPosition::Bottom);
        assert_eq!(eff.dock_magnify, DockMagnify::Off);
        assert_eq!(eff.dock_corner_radius, 0);
        assert_eq!(eff.dock_edge_gap, 0);
        assert_eq!(eff.dock_size.permille(), 1000);
        assert!(!eff.dock_labels);
        assert!(!eff.dock_opaque);
        assert!(eff.dock_backdrop_always);
        assert_eq!(eff.dock_maximized_backdrop, DockMaximizedBackdrop::Blur);
        assert!(eff.dock_left_centre);
        assert!(!eff.dock_start_grow);
        assert!(eff.dock_hide_recycle_bin);
        assert!(eff.dock_hide_downloads);
        // Autohide remains the user's real option.
        assert!(eff.dock_autohide);
        // Original saved Settings stays completely untouched.
        assert_eq!(saved.dock_position, DockPosition::Right);
        assert_eq!(saved.dock_magnify, DockMagnify::Full);
        assert_eq!(saved.dock_corner_radius, 18);
        assert_eq!(saved.dock_edge_gap, 10);
        assert_eq!(saved.dock_size.permille(), 1200);
        assert!(saved.dock_labels);
        assert!(saved.dock_opaque);
    }

    #[test]
    fn saving_from_dock_menu_never_writes_fixed_win11_values() {
        let mut saved = Settings {
            kimpor_dock_look: DockLook::Windows11,
            dock_position: DockPosition::Right,
            dock_magnify: DockMagnify::Subtle,
            dock_corner_radius: 22,
            dock_edge_gap: 6,
            dock_size: DockSizePref::from_permille(1150),
            dock_labels: true,
            dock_opaque: true,
            dock_autohide: false,
            dock_lock_icons: false,
            ..Default::default()
        };
        // Reading Prefs through effective_settings applies the fixed look without mutating `saved`.
        let prefs = super::super::host::Prefs::of(&saved);
        assert_eq!(prefs.position, rf_win::dock::layout::DockEdge::Bottom);
        assert_eq!(prefs.magnify, DockMagnify::Off);
        assert_eq!(prefs.radius, 0);
        assert_eq!(prefs.edge_gap, 0);
        assert_eq!(prefs.size.permille(), 1000);
        // Simulating a Dock menu toggle (e.g. AutoHide or LockIcons) mutates `saved` and serializes it.
        saved.dock_autohide = true;
        saved.dock_lock_icons = true;
        let toml_text = toml::to_string(&saved).expect("serialize settings");
        let roundtrip: Settings = toml::from_str(&toml_text).expect("deserialize settings");
        assert!(roundtrip.dock_autohide);
        assert!(roundtrip.dock_lock_icons);
        assert_eq!(roundtrip.dock_position, DockPosition::Right);
        assert_eq!(roundtrip.dock_magnify, DockMagnify::Subtle);
        assert_eq!(roundtrip.dock_corner_radius, 22);
        assert_eq!(roundtrip.dock_edge_gap, 6);
        assert_eq!(roundtrip.dock_size.permille(), 1150);
        assert!(roundtrip.dock_labels);
        assert!(roundtrip.dock_opaque);
    }

    #[test]
    fn macos_look_returns_settings_unchanged() {
        let saved = Settings {
            kimpor_dock_look: DockLook::MacOs,
            dock_corner_radius: 24,
            dock_magnify: DockMagnify::Full,
            ..Default::default()
        };
        let got = effective_settings(&saved);
        assert_eq!(toml::to_string(&got).unwrap(), toml::to_string(&saved).unwrap());
    }

    #[test]
    fn middle_group_fits_whole_cells_and_overflows_cleanly_at_all_scales_and_sizes() {
        let sizes = [0.75_f32, 0.85, 1.0, 1.2, 1.4, 1.5];
        for scale in [1.0_f32, 1.25, 1.5] {
            for size in sizes {
                let unit = rf_win::dock::size::unit(scale, size);
                let screen_w = 1920.0 / unit;
                let max_mid = (screen_w - left_group_width(true, Some(rf_win::dock::monitors::Search::Field)) - 320.0).max(CELL_SIZE * 2.0);
                for count in [0usize, 1, 2, 10, 30] {
                    for rtl in [false, true] {
                        let lay = layout_middle(count, true, max_mid, rtl);
                        assert!(lay.width <= max_mid + 0.01, "count={count} scale={scale} size={size} rtl={rtl}: {} > {}", lay.width, max_mid);
                        assert_eq!(lay.visible_apps + lay.overflow_apps, count);
                        assert_eq!(lay.app_xs.len(), lay.visible_apps);
                        assert!(lay.task_view_x + CELL_SIZE <= lay.width + 0.01);
                        for &x in &lay.app_xs {
                            assert!(x >= -0.01 && x + CELL_SIZE <= lay.width + 0.01, "cell clipped: x={x}, w={}", lay.width);
                        }
                        if let Some(ox) = lay.overflow_x {
                            assert!(lay.overflow_apps > 0);
                            assert!(ox >= -0.01 && ox + CELL_SIZE <= lay.width + 0.01);
                        } else {
                            assert_eq!(lay.overflow_apps, 0);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn right_group_fits_longest_clock_and_date_with_12px_inset() {
        for (time, date) in [("12:00 PM", "12/30/2027"), ("23:59:59", "30.12.2027"), ("9:05 AM", "1/1/2027")] {
            let cw_strip = clock_box_width_for(time, date, true);
            let cw_nostrip = clock_box_width_for(time, date, false);
            let min_text = (time.len().max(date.len()) as f32) * 6.8;
            assert!(cw_strip >= min_text + CLOCK_PAD_LEFT + CLOCK_PAD_RIGHT_WITH_STRIP - 0.1, "clock box too narrow: {cw_strip}");
            assert!(cw_nostrip >= min_text + CLOCK_PAD_LEFT + 12.0 - 0.1, "clock box too narrow without strip: {cw_nostrip}");
            let rw_strip = right_group_width(0.0, LANG_BTN_W, true, true, true, cw_strip, false, true);
            let used_strip = RIGHT_PAD_START + LANG_BTN_W + system_button_width(true, true, true) + cw_strip + SHOW_DESKTOP_W;
            assert_eq!(rw_strip, used_strip);
            assert_eq!(system_button_width(true, true, true), 92.0);
            let rw_inset = right_group_width(0.0, LANG_BTN_W, true, true, true, cw_nostrip, false, false);
            assert!(rw_inset >= RIGHT_PAD_START + LANG_BTN_W + system_button_width(true, true, true) + min_text + 12.0);
        }
    }

    #[test]
    fn flyout_frame_slides_when_animated_and_snaps_when_off() {
        let off = flyout_frame(0, true, false);
        assert!(off.done && off.opacity == 1.0 && off.drop_px == 0.0);
        let mid = flyout_frame(FLYOUT_ANIM_MS / 2, true, true);
        assert!(!mid.done && mid.opacity > 0.0 && mid.opacity < 1.0 && mid.drop_px > 0.0);
        let end = flyout_frame(FLYOUT_ANIM_MS, true, true);
        assert!(end.done && end.opacity == 1.0 && end.drop_px == 0.0);
    }

    #[test]
    fn right_controls_fill_the_group_without_a_gap_and_mirror_right_to_left() {
        use RightControl as C;
        let tray = [(C::TrayIcon, [32.0, 8.0, 32.0, 32.0]), (C::TrayIcon, [64.0, 8.0, 32.0, 32.0]), (C::Chevron, [0.0, 8.0, 32.0, 32.0])];
        let all = [Status::Eject, Status::Network, Status::Language, Status::Volume, Status::Battery];
        for buttons in [&all[..], &all[1..4], &all[3..4], &[][..]] {
            for (bell, strip) in [(false, true), (true, true), (true, false), (false, false)] {
                let has = |s| buttons.contains(&s);
                let singles: f32 = buttons.iter().filter(|b| !in_system_button(**b)).map(|b| single_button_width(*b)).sum();
                let width = right_group_width(96.0, singles, has(Status::Network), has(Status::Volume), has(Status::Battery), 70.0, bell, strip);
                let ltr = right_controls(&tray, 96.0, buttons, 70.0, bell, strip, false);
                let rtl = right_controls(&tray, 96.0, buttons, 70.0, bell, strip, true);
                let mut spans: Vec<(f32, f32)> = ltr.iter().map(|(_, b)| (b[0], b[2])).collect();
                spans.sort_by(|a, b| a.0.total_cmp(&b.0));
                let mut x = 0.0;
                for (at, w) in spans {
                    assert!((at - x).abs() < 0.01, "{buttons:?}: a gap or an overlap at {x}, the next control is at {at}");
                    x = at + w;
                }
                assert!((x - width).abs() < 0.01, "the controls end at {x}, the group is {width} wide");
                for ((c, l), (d, r)) in ltr.iter().zip(&rtl) {
                    assert_eq!(c, d);
                    assert!((r[0] - (width - l[0] - l[2])).abs() < 0.01 && l[1..] == r[1..], "{c:?}");
                }
            }
        }
        let ltr = right_controls(&[], 0.0, &all, 70.0, true, true, false);
        let order: Vec<C> = ltr.iter().map(|(c, _)| *c).collect();
        let st = C::Status;
        assert_eq!(order, [st(Status::Eject), st(Status::Language), st(Status::Network), st(Status::Volume), st(Status::Battery), C::Clock, C::Bell, C::ShowDesktop]);
    }
}
