//! The Windows 11 look of the Dock: its measures, colours, motions, and the fixed values that stand in for the floating islands'
//! saved `dock_*` settings while [`win11`] is true.
//!
//! While it is on, the look is fixed here. The saved `dock_*` settings of the floating islands are neither read for it nor changed by it
//! (docs/superpowers/specs/2027-01-01-two-looks-and-no-explorer-design.md). Only `dock_autohide` stays as the user's real option.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use super::look::Tint;
use super::size_pref::DockSizePref;
use crate::settings::{DockLook, DockMagnify, DockMaximizedBackdrop, DockPosition, Settings};

static WIN11: AtomicBool = AtomicBool::new(false);

/// Whether this Dock is drawn as Windows 11's taskbar.
pub(crate) fn win11() -> bool {
    WIN11.load(Relaxed)
}

/// Called by the Dock's process when it starts and when it reads the settings again.
pub(crate) fn follow(s: &Settings) {
    let on = s.kimpor_dock_look == DockLook::Windows11;
    WIN11.store(on, Relaxed);
    rf_win::dock::layout::set_win11(on);
    rf_win::dock::layout::set_rtl(on && is_rtl());
}

/// Whether the interface is currently laid out right-to-left.
pub(crate) fn is_rtl() -> bool {
    gpui::layout_rtl()
}

// ---------------------------------------------------------------- measures (logical px at 100 %)

/// Font family used across the Windows 11 taskbar and its flyouts.
pub const FONT_FAMILY: &str = "Segoe UI Variable Text";

/// Full-width taskbar height, flush with the bottom edge (reserved work area is exactly this).
pub const BAR_H: f32 = rf_win::dock::layout::WIN11_HEIGHT;
/// Gap between buttons in the centred group.
pub const CELL_GAP: f32 = rf_win::dock::layout::WIN11_CELL_GAP;
/// Outer button cell (44 × 44) and inner hover/pressed plate (40 × 40, radius 4).
pub const CELL_SIZE: f32 = 44.0;
pub const PLATE_SIZE: f32 = 40.0;
pub const PLATE_RADIUS: f32 = 4.0;
/// App icon size inside a 44 × 44 cell.
pub const ICON_SIZE: f32 = 24.0;
/// Running indicator line under the icon.
pub const INDICATOR_INACTIVE_W: f32 = 6.0;
pub const INDICATOR_ACTIVE_W: f32 = 16.0;
pub const INDICATOR_H: f32 = 3.0;
pub const INDICATOR_RADIUS: f32 = 1.5;
pub const INDICATOR_BOTTOM: f32 = 2.0;

/// Search pill width on the Windows 11 taskbar when shown as a field.
pub const SEARCH_FIELD_W: f32 = 216.0;
pub const SEARCH_FIELD_H: f32 = 32.0;

/// Right-side tray icons, clock, and show desktop strip.
pub const TRAY_ICON_SIZE: f32 = 16.0;
pub const TRAY_CELL_W: f32 = 24.0;
pub const CLOCK_TEXT_SIZE: f32 = 12.0;
pub const CLOCK_LINE_H: f32 = 15.0;
pub const SHOW_DESKTOP_W: f32 = 12.0;

/// Flyout measures (logical px at 100 %).
pub const START_W: f32 = 640.0;
pub const START_GAP: f32 = 24.0;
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

pub const BAR_DARK_RGB: u32 = 0x202020;
pub const BAR_LIGHT_RGB: u32 = 0xF3F3F3;
pub const BAR_ACRYLIC_ALPHA: f32 = 0.85;

pub const FLYOUT_DARK_RGB: u32 = 0x2C2C2C;
pub const FLYOUT_LIGHT_RGB: u32 = 0xF9F9F9;
pub const FLYOUT_ACRYLIC_ALPHA: f32 = 0.92;

/// Windows 11 Start button blue gradient (top-left light blue -> bottom-right Windows blue).
pub const START_BLUE_FROM: u32 = 0x4CC2FF;
pub const START_BLUE_TO: u32 = 0x0078D4;

/// Taskbar surface fill: acrylic tint at 85 % while transparency effects are on, solid at 100 % when off.
pub fn bar_fill(dark: bool, transparency: bool) -> Tint {
    let rgb = if dark { BAR_DARK_RGB } else { BAR_LIGHT_RGB };
    let alpha = if transparency { BAR_ACRYLIC_ALPHA } else { 1.0 };
    Tint::new(rgb, alpha)
}

/// 1 px top hairline border of the Windows 11 taskbar.
pub fn bar_top_line(dark: bool) -> Tint {
    if dark { Tint::new(0xFFFFFF, 0.08) } else { Tint::new(0x000000, 0.06) }
}

/// Blended opaque RGB of the 1 px top line over the solid bar fill (for GDI layered rendering).
pub fn bar_top_line_rgb(dark: bool) -> u32 {
    let bg = Tint::new(if dark { BAR_DARK_RGB } else { BAR_LIGHT_RGB }, 1.0);
    let fg = bar_top_line(dark);
    Tint::mix(bg, Tint::new(fg.rgb, 1.0), fg.alpha).rgb
}

/// Hover plate: white 6 % dark, black 4 % light.
pub fn plate_hover(dark: bool) -> Tint {
    if dark { Tint::new(0xFFFFFF, 0.06) } else { Tint::new(0x000000, 0.04) }
}

/// Pressed plate: weaker than hover.
pub fn plate_pressed(dark: bool) -> Tint {
    if dark { Tint::new(0xFFFFFF, 0.04) } else { Tint::new(0x000000, 0.025) }
}

/// Active/open app plate behind the focused window's button.
pub fn plate_active(dark: bool) -> Tint {
    if dark { Tint::new(0xFFFFFF, 0.085) } else { Tint::new(0x000000, 0.055) }
}

/// Hairline border around the active/hovered button plate.
pub fn plate_border(dark: bool) -> Tint {
    if dark { Tint::new(0xFFFFFF, 0.07) } else { Tint::new(0x000000, 0.05) }
}

/// Attention plate behind a flashing app's button (warm amber).
pub fn plate_attention(dark: bool) -> Tint {
    if dark { Tint::new(0xC96F12, 0.38) } else { Tint::new(0xE08A1E, 0.28) }
}

/// Primary and secondary foreground text/icon colours.
pub fn text(dark: bool) -> Tint {
    if dark { Tint::new(0xFFFFFF, 0.94) } else { Tint::new(0x000000, 0.895) }
}

pub fn text_secondary(dark: bool) -> Tint {
    if dark { Tint::new(0xFFFFFF, 0.72) } else { Tint::new(0x000000, 0.61) }
}

/// Running indicator line size: 6 × 3 inactive, 16 × 3 active.
pub const fn running_indicator_size(active: bool) -> (f32, f32) {
    if active { (INDICATOR_ACTIVE_W, INDICATOR_H) } else { (INDICATOR_INACTIVE_W, INDICATOR_H) }
}

/// Running indicator line colour: grey inactive, accent colour active.
pub fn running_indicator_color(dark: bool, active: bool, accent: u32) -> Tint {
    if active {
        let rgb = if dark {
            rf_win::accent::from_color(accent).light2()
        } else {
            rf_win::accent::from_color(accent).dark1()
        };
        Tint::new(rgb, 1.0)
    } else if dark {
        Tint::new(0xFFFFFF, 0.50)
    } else {
        Tint::new(0x000000, 0.45)
    }
}

/// Flyout surface fill and outer border hairline.
pub fn flyout_fill(dark: bool, transparency: bool) -> Tint {
    let rgb = if dark { FLYOUT_DARK_RGB } else { FLYOUT_LIGHT_RGB };
    Tint::new(rgb, if transparency { FLYOUT_ACRYLIC_ALPHA } else { 1.0 })
}

pub fn flyout_border(dark: bool) -> Tint {
    if dark { Tint::new(0xFFFFFF, 0.10) } else { Tint::new(0x000000, 0.08) }
}

/// Progress bar track and fill colours (normal / paused / error).
pub fn progress_color(state: ProgressState, dark: bool) -> Tint {
    match (state, dark) {
        (ProgressState::Normal, true) => Tint::new(0x6CCB5F, 1.0),
        (ProgressState::Normal, false) => Tint::new(0x0F7B0F, 1.0),
        (ProgressState::Paused, true) => Tint::new(0xFCE100, 1.0),
        (ProgressState::Paused, false) => Tint::new(0x9D5D00, 1.0),
        (ProgressState::Error, true) => Tint::new(0xFF99A4, 1.0),
        (ProgressState::Error, false) => Tint::new(0xC42B1C, 1.0),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgressState {
    Normal,
    Paused,
    Error,
}

// ---------------------------------------------------------------- fixed settings overlay

/// Returns a working copy of `s` with the Windows 11 look's fixed values laid over the islands' `dock_*` settings.
/// The saved `Settings` is never mutated by this; `dock_autohide` stays as the user's real option.
pub(crate) fn effective_settings(s: &Settings) -> Settings {
    if s.kimpor_dock_look != DockLook::Windows11 {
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

/// Pure width rule for the centred Windows 11 group's middle half (Task View button + apps).
pub fn middle_group_width(app_count: usize, show_task_view: bool) -> f32 {
    let items = app_count + usize::from(show_task_view);
    if items == 0 {
        return 0.0;
    }
    items as f32 * CELL_SIZE + (items - 1) as f32 * CELL_GAP
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bar_and_button_measures_match_design_spec() {
        assert_eq!(BAR_H, 48.0);
        assert_eq!(CELL_SIZE, 44.0);
        assert_eq!(CELL_GAP, 4.0);
        assert_eq!(PLATE_SIZE, 40.0);
        assert_eq!(PLATE_RADIUS, 4.0);
        assert_eq!(ICON_SIZE, 24.0);
        assert_eq!(running_indicator_size(false), (6.0, 3.0));
        assert_eq!(running_indicator_size(true), (16.0, 3.0));
        assert_eq!(INDICATOR_RADIUS, 1.5);
        assert_eq!(START_W, 640.0);
        assert_eq!(START_GAP, 24.0);
        assert_eq!(QUICK_SETTINGS_W, 360.0);
        assert_eq!(FLYOUT_GAP, 12.0);
        assert_eq!(FLYOUT_RADIUS, 8.0);
        assert_eq!(FONT_FAMILY, "Segoe UI Variable Text");
    }

    #[test]
    fn bar_material_switches_to_solid_when_transparency_is_off() {
        assert_eq!(bar_fill(true, true), Tint::new(0x202020, 0.85));
        assert_eq!(bar_fill(false, true), Tint::new(0xF3F3F3, 0.85));
        assert_eq!(bar_fill(true, false), Tint::new(0x202020, 1.0));
        assert_eq!(bar_fill(false, false), Tint::new(0xF3F3F3, 1.0));
        assert_eq!(bar_top_line(true), Tint::new(0xFFFFFF, 0.08));
        assert_eq!(bar_top_line(false), Tint::new(0x000000, 0.06));
        assert_eq!(bar_top_line_rgb(true), 0x323232);
        assert_eq!(bar_top_line_rgb(false), 0xE4E4E4);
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
        assert_eq!(running_indicator_color(true, false, 0x0078D4).rgb, 0xFFFFFF);
        assert_eq!(running_indicator_color(false, false, 0x0078D4).rgb, 0x000000);
        let active_dark = running_indicator_color(true, true, 0xFF0000);
        let active_light = running_indicator_color(false, true, 0xFF0000);
        assert_ne!(active_dark.rgb, 0xFFFFFF);
        assert_ne!(active_light.rgb, 0x000000);
        assert_eq!(active_dark.alpha, 1.0);
        assert_eq!(active_light.alpha, 1.0);
    }

    #[test]
    fn centred_group_widths_keep_exact_44px_cells_and_4px_gaps() {
        use rf_win::dock::monitors::Search;
        assert_eq!(left_group_width(true, None), 44.0);
        assert_eq!(left_group_width(true, Some(Search::Button)), 44.0 + 4.0 + 44.0);
        assert_eq!(left_group_width(true, Some(Search::Field)), 44.0 + 4.0 + SEARCH_FIELD_W);
        assert_eq!(middle_group_width(0, false), 0.0);
        assert_eq!(middle_group_width(0, true), 44.0);
        assert_eq!(middle_group_width(4, true), 5.0 * 44.0 + 4.0 * 4.0);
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
        assert_eq!(effective_settings(&saved), saved);
    }
}
