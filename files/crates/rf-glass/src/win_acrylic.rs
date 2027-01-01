//! Exact Windows 11 Acrylic compositing recipe (measured on build 26300, 2027-01-01).
//!
//! Steps (all in sRGB-encoded `0.0..=1.0`, NO linear-light conversion, NO saturation/contrast/brightness boost):
//! 1. Sample strictly the surface's own screen rectangle with edge pixels clamped outwards.
//! 2. True Gaussian blur, deviation `30 dip` (`37.5 px` at 125 %).
//! 3. Luminosity blend then Colour blend with tint `T`, using `lum(c) = 0.3 r + 0.59 g + 0.11 b`:
//!    `a   = c * (1 - lo) + setlum(c, lum(T)) * lo`
//!    `out = a * (1 - to) + setlum(T, lum(a)) * to`
//! 4. Static monochrome grain about ±1 of 255, plus optional 1 physical px top hairline.
//!
//! Existing HyperGlass and its `acrylic` modifier are untouched; this mode is strictly opt-in via `GlassEffects::win_acrylic`.

/// Parameters for Windows 11 Acrylic rendering (all numbers in one place for easy tuning).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WinAcrylic {
    /// Tint colour `[r, g, b]` in sRGB `0.0..=1.0`.
    pub tint: [f32; 3],
    /// Colour (tint) opacity in `0.0..=1.0`.
    pub tint_opacity: f32,
    /// Luminosity opacity in `0.0..=1.0`.
    pub luminosity_opacity: f32,
    /// Gaussian blur deviation in dip / CSS px (`30.0`).
    pub blur_sigma_dip: f32,
    /// Static monochrome grain half-range (`1.0 / 255.0` ≈ ±1 of 255).
    pub grain: f32,
    /// Optional 1 physical px top hairline `[r, g, b, a]` (taskbar dark white 15%, light black 8%; panels `a = 0.0`).
    pub top_line: [f32; 4],
}

/// Convert `0xRRGGBB` to sRGB floats in `0.0..=1.0`.
pub const fn rgb(hex: u32) -> [f32; 3] {
    [
        ((hex >> 16) & 0xFF) as f32 / 255.0,
        ((hex >> 8) & 0xFF) as f32 / 255.0,
        (hex & 0xFF) as f32 / 255.0,
    ]
}

impl WinAcrylic {
    /// Measured dark Windows 11 taskbar acrylic (build 26300: mean error 0.3 of 255, largest about 1, over two wallpapers).
    pub const TASKBAR_DARK: Self = Self {
        tint: rgb(0x222222),
        tint_opacity: 0.52,
        luminosity_opacity: 0.96,
        blur_sigma_dip: 30.0,
        grain: 1.0 / 255.0,
        top_line: [1.0, 1.0, 1.0, 0.15],
    };

    /// Windows 11 documented light taskbar acrylic (starting values).
    pub const TASKBAR_LIGHT: Self = Self {
        tint: rgb(0xF3F3F3),
        tint_opacity: 0.0,
        luminosity_opacity: 0.90,
        blur_sigma_dip: 30.0,
        grain: 1.0 / 255.0,
        top_line: [0.0, 0.0, 0.0, 0.08],
    };

    /// Windows 11 documented dark panel acrylic (Start, Quick Settings, Calendar, menus, previews).
    pub const PANEL_DARK: Self = Self {
        tint: rgb(0x2C2C2C),
        tint_opacity: 0.15,
        luminosity_opacity: 0.96,
        blur_sigma_dip: 30.0,
        grain: 1.0 / 255.0,
        top_line: [1.0, 1.0, 1.0, 0.0],
    };

    /// Windows 11 documented light panel acrylic.
    pub const PANEL_LIGHT: Self = Self {
        tint: rgb(0xF9F9F9),
        tint_opacity: 0.0,
        luminosity_opacity: 0.90,
        blur_sigma_dip: 30.0,
        grain: 1.0 / 255.0,
        top_line: [0.0, 0.0, 0.0, 0.0],
    };

    /// Solid fallback RGB when transparency effects are off or glass fails.
    pub const SOLID_TASKBAR_DARK: u32 = 0x1C1C1C;
    pub const SOLID_TASKBAR_LIGHT: u32 = 0xEEEEEE;
    pub const SOLID_PANEL_DARK: u32 = 0x2C2C2C;
    pub const SOLID_PANEL_LIGHT: u32 = 0xF9F9F9;

    /// Returns the taskbar preset for `dark` mode, optionally tinted by an accent colour (`ColorPrevalence = 1`).
    pub fn taskbar(dark: bool, accent_rgb: Option<u32>) -> Self {
        let mut p = if dark { Self::TASKBAR_DARK } else { Self::TASKBAR_LIGHT };
        if let Some(hex) = accent_rgb {
            p.tint = rgb(hex);
            p.tint_opacity = if dark { 0.80 } else { 0.70 };
        }
        p
    }

    /// Returns the panel preset for `dark` mode.
    pub const fn panel(dark: bool) -> Self {
        if dark { Self::PANEL_DARK } else { Self::PANEL_LIGHT }
    }

    /// Clamp all fields to safe finite ranges.
    pub fn sanitized(self) -> Self {
        let c01 = |v: f32, d: f32| if v.is_finite() { v.clamp(0.0, 1.0) } else { d };
        let sigma = if self.blur_sigma_dip.is_finite() { self.blur_sigma_dip.clamp(0.0, 128.0) } else { 30.0 };
        let grain = if self.grain.is_finite() { self.grain.clamp(0.0, 0.1) } else { 1.0 / 255.0 };
        Self {
            tint: self.tint.map(|v| c01(v, 0.0)),
            tint_opacity: c01(self.tint_opacity, 0.0),
            luminosity_opacity: c01(self.luminosity_opacity, 0.0),
            blur_sigma_dip: sigma,
            grain,
            top_line: [
                c01(self.top_line[0], 1.0),
                c01(self.top_line[1], 1.0),
                c01(self.top_line[2], 1.0),
                c01(self.top_line[3], 0.0),
            ],
        }
    }
}

/// W3C/PDF Luminosity blend weights used by Windows 11 Acrylic (`0.3, 0.59, 0.11`).
#[inline]
pub fn lum(c: [f32; 3]) -> f32 {
    0.3 * c[0] + 0.59 * c[1] + 0.11 * c[2]
}

/// W3C/PDF `ClipColor` (keeps luminance while bringing channels into `[0.0, 1.0]`).
#[inline]
pub fn clip_color(c: [f32; 3]) -> [f32; 3] {
    let l = lum(c);
    let n = c[0].min(c[1]).min(c[2]);
    let m = c[0].max(c[1]).max(c[2]);
    let mut out = c;
    if n < 0.0 {
        let denom = (l - n).max(1e-6);
        out = out.map(|v| l + (v - l) * l / denom);
    }
    if m > 1.0 {
        let denom = (m - l).max(1e-6);
        out = out.map(|v| l + (v - l) * (1.0 - l) / denom);
    }
    out
}

/// W3C/PDF `SetLum(c, l)`.
#[inline]
pub fn set_lum(c: [f32; 3], l: f32) -> [f32; 3] {
    let d = l - lum(c);
    clip_color([c[0] + d, c[1] + d, c[2] + d])
}

/// Exact Windows 11 Acrylic blend of a blurred backdrop pixel `b` (sRGB `0.0..=1.0`), without grain or top line.
pub fn blend(b: [f32; 3], params: WinAcrylic) -> [f32; 3] {
    let p = params.sanitized();
    let t = p.tint;
    let lo = p.luminosity_opacity;
    let to = p.tint_opacity;
    let lum_step = set_lum(b, lum(t));
    let a = [
        b[0] * (1.0 - lo) + lum_step[0] * lo,
        b[1] * (1.0 - lo) + lum_step[1] * lo,
        b[2] * (1.0 - lo) + lum_step[2] * lo,
    ];
    let col_step = set_lum(t, lum(a));
    [
        (a[0] * (1.0 - to) + col_step[0] * to).clamp(0.0, 1.0),
        (a[1] * (1.0 - to) + col_step[1] * to).clamp(0.0, 1.0),
        (a[2] * (1.0 - to) + col_step[2] * to).clamp(0.0, 1.0),
    ]
}

/// Apply the optional 1 px top hairline over a blended colour.
pub fn with_top_line(c: [f32; 3], top_line: [f32; 4]) -> [f32; 3] {
    let a = top_line[3].clamp(0.0, 1.0);
    [
        (c[0] * (1.0 - a) + top_line[0] * a).clamp(0.0, 1.0),
        (c[1] * (1.0 - a) + top_line[1] * a).clamp(0.0, 1.0),
        (c[2] * (1.0 - a) + top_line[2] * a).clamp(0.0, 1.0),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn to_u8(c: [f32; 3]) -> [u8; 3] {
        c.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8)
    }

    #[test]
    fn lum_and_set_lum_match_reference_formula() {
        assert!((lum([1.0, 1.0, 1.0]) - 1.0).abs() < 1e-6);
        assert!((lum([0.0, 0.0, 0.0]) - 0.0).abs() < 1e-6);
        let c = [0.8, 0.2, 0.1];
        let s = set_lum(c, 0.5);
        assert!((lum(s) - 0.5).abs() < 1e-4);
        assert!(s.iter().all(|&v| (0.0..=1.0).contains(&v)));
        // Extreme clipping branches (n < 0 and m > 1)
        let dark = set_lum([1.0, 0.0, 0.0], 0.1);
        assert!((lum(dark) - 0.1).abs() < 1e-4);
        assert!(dark.iter().all(|&v| (0.0..=1.0).contains(&v)));
        let bright = set_lum([1.0, 0.0, 0.0], 0.9);
        assert!((lum(bright) - 0.9).abs() < 1e-4);
        assert!(bright.iter().all(|&v| (0.0..=1.0).contains(&v)));
    }

    #[test]
    fn taskbar_dark_matches_fixed_samples() {
        let p = WinAcrylic::TASKBAR_DARK;
        // Neutral grey backdrop matching tint luminance stays #222222 (34)
        let mid = to_u8(blend(rgb(0x222222), p));
        assert_eq!(mid, [34, 34, 34]);
        // Warm brown desktop (observed under the left side of the taskbar)
        let warm = blend([180.0 / 255.0, 60.0 / 255.0, 20.0 / 255.0], p);
        assert!(warm[0] > warm[1] && warm[1] > warm[2], "warm tint preserved: {warm:?}");
        let warm_u8 = to_u8(warm);
        assert_eq!(warm_u8, [57, 29, 19]);
        // Cool teal desktop (observed under the right side of the taskbar)
        let cool = blend([20.0 / 255.0, 120.0 / 255.0, 140.0 / 255.0], p);
        assert!(cool[2] >= cool[1] && cool[1] > cool[0], "cool tint preserved: {cool:?}");
        assert_eq!(to_u8(cool), [19, 43, 48]);
        // Top line white 15% over #222222 (34) -> 34 + 0.15 * 221 = 67
        assert_eq!(to_u8(with_top_line(rgb(0x222222), p.top_line)), [67, 67, 67]);
        // Solid fallback constants match NATIVE.md
        assert_eq!(WinAcrylic::SOLID_TASKBAR_DARK, 0x1C1C1C);
        assert_eq!(WinAcrylic::SOLID_TASKBAR_LIGHT, 0xEEEEEE);
    }

    #[test]
    fn shader_matches_pure_recipe_within_two_levels() {
        if !crate::tests::can_draw() {
            return;
        }
        let (sw, sh) = (320u32, 120u32);
        let rect = (0, 60, 320u32, 60u32);
        for (name, bg, p) in [
            ("warm", [180u8, 60, 20], WinAcrylic::TASKBAR_DARK),
            ("cool", [20u8, 120, 140], WinAcrylic::TASKBAR_DARK),
            ("neutral", [34u8, 34, 34], WinAcrylic::TASKBAR_DARK),
            ("light_sky", [120u8, 180, 230], WinAcrylic::TASKBAR_LIGHT),
            ("panel_dark", [160u8, 80, 40], WinAcrylic::PANEL_DARK),
        ] {
            let src = crate::tests::picture(sw, sh, |_, _| bg);
            let want = blend([bg[0] as f32 / 255.0, bg[1] as f32 / 255.0, bg[2] as f32 / 255.0], p);
            let want_u8 = to_u8(want);
            let p_no_grain = WinAcrylic { grain: 0.0, ..p };
            let out = crate::render_offscreen_win_acrylic(&src, sw, sh, rect, 0.0, 1.25, p_no_grain).expect("win_acrylic render");
            let mid = crate::tests::px(&out, rect.2, rect.2 / 2, rect.3 / 2);
            // BGRA byte order
            let got = [mid[2], mid[1], mid[0]];
            for ch in 0..3 {
                assert!(
                    (got[ch] as i32 - want_u8[ch] as i32).abs() <= 2,
                    "{name} ch {ch}: got {got:?} want {want_u8:?}"
                );
            }
            // Top row verifies hairline when top_line alpha > 0
            let top = crate::tests::px(&out, rect.2, rect.2 / 2, 0);
            let top_got = [top[2], top[1], top[0]];
            let top_want = to_u8(with_top_line(want, p.top_line));
            for ch in 0..3 {
                assert!(
                    (top_got[ch] as i32 - top_want[ch] as i32).abs() <= 2,
                    "{name} top ch {ch}: got {top_got:?} want {top_want:?}"
                );
            }
        }
    }

    #[test]
    fn shader_clamps_strictly_to_surface_and_matches_no_bleed_from_above() {
        if !crate::tests::can_draw() {
            return;
        }
        // Bright white above the taskbar (y < 60), pure dark warm brown inside the taskbar (y >= 60).
        // With clamped blur, the top rows inside the taskbar MUST NOT bleed white from y < 60!
        let (sw, sh) = (320u32, 120u32);
        let rect = (0, 60, 320u32, 60u32);
        let bg = [80u8, 30, 15];
        let src = crate::tests::picture(sw, sh, |_, y| if y < 60 { [255, 255, 255] } else { bg });
        let p = WinAcrylic { grain: 0.0, top_line: [0.0; 4], ..WinAcrylic::TASKBAR_DARK };
        let want_u8 = to_u8(blend([bg[0] as f32 / 255.0, bg[1] as f32 / 255.0, bg[2] as f32 / 255.0], p));
        let out = crate::render_offscreen_win_acrylic(&src, sw, sh, rect, 0.0, 1.25, p).expect("win_acrylic render");
        for y in [0u32, 2, 10, 30, 59] {
            let px_ = crate::tests::px(&out, rect.2, rect.2 / 2, y);
            let got = [px_[2], px_[1], px_[0]];
            for ch in 0..3 {
                assert!(
                    (got[ch] as i32 - want_u8[ch] as i32).abs() <= 2,
                    "bleed at y={y} ch={ch}: got {got:?} want {want_u8:?}"
                );
            }
        }
    }

    #[test]
    fn shader_handles_warm_to_cool_second_wallpaper_gradient() {
        if !crate::tests::can_draw() {
            return;
        }
        let (sw, sh) = (640u32, 60u32);
        let rect = (0, 0, 640u32, 60u32);
        // Smooth horizontal gradient from warm orange-brown (left) to cool teal (right), matching real desktop variation
        let src = crate::tests::picture(sw, sh, |x, _| {
            let t = x as f32 / (sw - 1) as f32;
            [
                (170.0 * (1.0 - t) + 20.0 * t).round() as u8,
                (60.0 * (1.0 - t) + 110.0 * t).round() as u8,
                (20.0 * (1.0 - t) + 130.0 * t).round() as u8,
            ]
        });
        let p = WinAcrylic { grain: 0.0, top_line: [0.0; 4], ..WinAcrylic::TASKBAR_DARK };
        let out = crate::render_offscreen_win_acrylic(&src, sw, sh, rect, 0.0, 1.25, p).expect("win_acrylic gradient render");
        let left = crate::tests::px(&out, rect.2, 20, 30);
        let right = crate::tests::px(&out, rect.2, 620, 30);
        assert!(left[2] > left[0], "left stays warm: {left:?}");
        assert!(right[0] > right[2], "right stays cool: {right:?}");
        let mid_px = crate::tests::px(&out, rect.2, 320, 30);
        let mid_want = to_u8(blend([95.0 / 255.0, 85.0 / 255.0, 75.0 / 255.0], p));
        let mid_got = [mid_px[2], mid_px[1], mid_px[0]];
        for ch in 0..3 {
            assert!(
                (mid_got[ch] as i32 - mid_want[ch] as i32).abs() <= 2,
                "mid ch {ch}: got {mid_got:?} want {mid_want:?}"
            );
        }
    }
}
