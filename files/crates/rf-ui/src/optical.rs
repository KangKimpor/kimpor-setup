//! Optical centring helpers for the macOS / Finder look.
//!
//! Geometric centres look low or off-axis to the human eye (especially asymmetrical icons like
//! play triangles, labels whose descender box pushes cap height upward, and empty states).
//! All helpers turn into exact no-ops when [`enabled()`] is false (Windows 11 native look stays
//! within its measured positions).

use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{Font, Pixels, Window};

use crate::icons::IconName;

/// Maximum optical shift applied to any icon, as a fraction of its slot size.
pub const MAX_ICON_SHIFT: f32 = 0.06;

static ENABLED: AtomicBool = AtomicBool::new(true);

/// Enables or disables optical centring process-wide (off in the Windows 11 native look).
#[inline]
pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Relaxed);
}

/// True when optical centring should be applied.
#[inline]
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// Rounds a logical pixel value once to the nearest physical device pixel.
#[inline]
pub fn round_to_device(value: f32, scale: f32) -> f32 {
    if !scale.is_finite() || scale <= 0.0 {
        return value.round();
    }
    (value * scale).round() / scale
}

/// Concentric inner corner radius (`outer - gap`, clamped at `0.0`).
#[inline]
pub fn inner_radius(outer: f32, gap: f32) -> f32 {
    (outer - gap).max(0.0)
}

/// Vertical shift (logical px, +y = down) that puts a font's cap-height middle on the line box's
/// geometric middle.
#[inline]
pub fn cap_center_shift(ascent: f32, descent: f32, cap_height: f32) -> f32 {
    let desc = descent.abs();
    if ascent <= 0.0 || cap_height <= 0.0 {
        return 0.0;
    }
    (cap_height - ascent + desc) * 0.5
}

/// Queries the window's font metrics and returns a device-pixel-rounded vertical shift for
/// centring single-line text by cap height. Returns `0.0` when disabled.
pub fn text_cap_shift(window: &Window, font: &Font, font_size: Pixels) -> f32 {
    if !enabled() {
        return 0.0;
    }
    let ts = window.text_system();
    let font_id = ts.resolve_font(font);
    let ascent = f32::from(ts.ascent(font_id, font_size));
    let descent = f32::from(ts.descent(font_id, font_size));
    let cap_height = f32::from(ts.cap_height(font_id, font_size));
    let limit = f32::from(font_size) * 0.15;
    let shift = cap_center_shift(ascent, descent, cap_height).clamp(-limit, limit);
    round_to_device(shift, window.scale_factor())
}

/// Optical ink-centre shift `(dx, dy)` for a Lucide icon, expressed as a fraction of its box
/// size and strictly clamped to `±MAX_ICON_SHIFT`. Computed from the stroke-length centroid of
/// each embedded 24×24 SVG. Returns `(0.0, 0.0)` when disabled.
pub fn icon_offset(name: IconName) -> (f32, f32) {
    if !enabled() {
        return (0.0, 0.0);
    }
    let (dx, dy): (f32, f32) = match name {
        IconName::Play => (0.042, 0.0),
        IconName::SkipForward => (0.022, 0.0),
        IconName::SkipBack => (-0.022, 0.0),
        IconName::TriangleAlert => (0.0, -0.045),
        IconName::Eject => (0.0, -0.045),
        IconName::Star => (0.0, -0.020),
        IconName::Check => (0.0, -0.018),
        IconName::FolderOpen => (0.032, 0.007),
        IconName::Folder => (0.020, -0.007),
        IconName::House => (0.0, -0.060),
        IconName::Volume => (0.060, 0.0),
        IconName::Volume1 => (0.060, 0.0),
        IconName::Volume2 => (0.026, 0.0),
        IconName::VolumeX => (0.060, 0.0),
        IconName::VolumeOff => (0.037, -0.014),
        IconName::ListFilter => (0.0, 0.060),
        IconName::Terminal => (0.060, -0.060),
        IconName::Scissors => (0.060, 0.0),
        IconName::Send => (-0.060, 0.060),
        IconName::Download => (0.0, -0.060),
        IconName::ArrowDownToLine => (0.0, -0.060),
        IconName::ArrowUpToLine => (0.0, 0.060),
        IconName::ArrowRight => (-0.060, 0.0),
        IconName::ArrowLeft => (0.060, 0.0),
        IconName::ArrowUp => (0.0, 0.060),
        IconName::ArrowDown => (0.0, -0.060),
        IconName::Search => (0.006, 0.006),
        IconName::List => (-0.060, 0.0),
        IconName::MoveRight => (-0.060, 0.0),
        IconName::Power => (0.0, -0.060),
        IconName::Lightbulb => (0.0, 0.060),
        IconName::Trash => (0.0, 0.011),
        _ => (0.0, 0.0),
    };
    (dx.clamp(-MAX_ICON_SHIFT, MAX_ICON_SHIFT), dy.clamp(-MAX_ICON_SHIFT, MAX_ICON_SHIFT))
}

/// Padding pair `(icon_side, text_side)` for icon+label buttons and pills: the icon side is
/// slightly tighter so the pair looks balanced.
#[inline]
pub fn icon_label_padding(base: f32) -> (f32, f32) {
    if enabled() {
        (base * 0.82, base)
    } else {
        (base, base)
    }
}

/// Fraction of an empty state's container height to lift its content above geometric center.
#[inline]
pub fn empty_state_bias() -> f32 {
    if enabled() { 0.06 } else { 0.0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rounds_once_to_device_pixels_across_common_scales() {
        assert_eq!(round_to_device(1.4, 1.0), 1.0);
        assert_eq!(round_to_device(1.4, 1.25), 1.6);
        assert_eq!(round_to_device(1.4, 1.5), 1.3333334);
        assert_eq!(round_to_device(1.4, 2.0), 1.5);
        assert_eq!(round_to_device(1.4, 0.0), 1.0);
    }

    #[test]
    fn inner_radius_subtracts_gap_and_clamps_to_zero() {
        assert_eq!(inner_radius(10.0, 4.0), 6.0);
        assert_eq!(inner_radius(4.0, 6.0), 0.0);
    }

    #[test]
    fn cap_center_shift_lifts_text_above_geometric_descender_midpoint() {
        // Segoe UI-like metrics at 14 px: ascent 15.1, descent 3.6, cap_height 9.8.
        let shift = cap_center_shift(15.1, 3.6, 9.8);
        assert!((shift - (-0.85)).abs() < 1e-4, "got {shift}");
        assert_eq!(cap_center_shift(0.0, 3.6, 9.8), 0.0);
    }

    #[test]
    fn icon_offsets_stay_within_max_shift_and_respect_enable_toggle() {
        let was = enabled();
        set_enabled(true);
        for &name in crate::icons::NAMES {
            let (dx, dy) = icon_offset(name);
            assert!(dx.abs() <= MAX_ICON_SHIFT + 1e-6, "{name:?} dx={dx}");
            assert!(dy.abs() <= MAX_ICON_SHIFT + 1e-6, "{name:?} dy={dy}");
        }
        assert!(icon_offset(IconName::Play).0 > 0.0);
        assert!(icon_offset(IconName::TriangleAlert).1 < 0.0);
        assert_eq!(icon_label_padding(10.0).0, 8.2);
        assert!(empty_state_bias() > 0.0);

        set_enabled(false);
        assert_eq!(icon_offset(IconName::Play), (0.0, 0.0));
        assert_eq!(icon_label_padding(10.0), (10.0, 10.0));
        assert_eq!(empty_state_bias(), 0.0);
        set_enabled(was);
    }
}
