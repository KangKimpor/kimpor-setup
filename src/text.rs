//! Text and glyph icons: DirectWrite shapes and rasterises (with font fallback, so any language
//! works), we keep the coverage mask together with cap-height and ink-centroid optical metrics.

use crate::gfx::{Gpu, Tex};

use std::ffi::c_void;
use std::ops::Deref;
use windows::core::{implement, w, Interface, Ref, Result, BOOL, IUnknown, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Gdi::*;
use windows_core::IUnknownImpl;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Face {
    Regular,
    Semibold,
    /// Segoe Fluent Icons.
    Icon,
}

/// Optical nudge (fraction of glyph em size, capped at <= 6 %) for directional glyphs whose
/// visual weight sits behind their pointing tip (play triangle, chevrons, speaker cones).
pub fn optical_nudge(ch: char) -> (f32, f32) {
    match ch {
        '\u{F5B0}' => (0.055, 0.0),  // Play triangle
        '\u{EB9E}' => (-0.025, 0.0), // Previous
        '\u{EB9D}' => (0.025, 0.0),  // Next
        '\u{E72B}' => (-0.03, 0.0),  // Back chevron
        '\u{E76B}' => (-0.03, 0.0),  // Left chevron
        '\u{E76C}' => (0.03, 0.0),   // Right chevron
        '\u{E70E}' => (0.0, -0.02),  // Up chevron
        '\u{E992}' | '\u{E993}' | '\u{E994}' | '\u{E995}' | '\u{E74F}' => (-0.02, 0.0), // Speakers
        '\u{E73E}' => (0.0, 0.02),   // Checkmark
        _ => (0.0, 0.0),
    }
}

/// Snap a resting coordinate once to the nearest whole device pixel.
#[inline]
pub fn snap(v: f32) -> f32 {
    v.round()
}

/// Concentric inner corner radius given an outer radius and the gap between edges.
#[inline]
pub fn concentric(outer: f32, gap: f32) -> f32 {
    (outer - gap).max(0.0)
}

/// Whether Windows client-area animations are enabled (cached briefly to avoid querying per frame).
pub fn animations_on() -> bool {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
    use std::time::{SystemTime, UNIX_EPOCH};
    use windows::Win32::UI::WindowsAndMessaging::{SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS};
    static CACHED: AtomicBool = AtomicBool::new(true);
    static NEXT_MS: AtomicU64 = AtomicU64::new(0);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_millis() as u64;
    if now >= NEXT_MS.load(Relaxed) {
        let mut on = BOOL(1);
        let ok = unsafe { SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, Some((&mut on as *mut BOOL).cast()), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)) }.is_ok();
        CACHED.store(!ok || on.as_bool(), Relaxed);
        NEXT_MS.store(now + 2000, Relaxed);
    }
    CACHED.load(Relaxed)
}

/// A GPU texture paired with its precomputed optical metrics so callers never touch `gfx::Tex`.
#[derive(Clone, Copy, Default, Debug)]
pub struct Placed {
    pub tex: Tex,
    /// Y offset from bitmap top to the midpoint of cap height (px).
    pub cap_center: f32,
    /// Optical centre of mass from bitmap top-left (px), including any directional nudge.
    pub ink_cx: f32,
    pub ink_cy: f32,
}

impl Deref for Placed {
    type Target = Tex;
    fn deref(&self) -> &Tex {
        &self.tex
    }
}

impl Placed {
    /// Top Y coordinate that centres this label's cap height on `cy`.
    #[inline]
    pub fn cap_top(&self, cy: f32) -> f32 {
        cy - self.cap_center
    }

    /// Top-left position that places this glyph's optical centre on `(cx, cy)`.
    #[inline]
    pub fn optical_at(&self, cx: f32, cy: f32) -> (f32, f32) {
        (cx - self.ink_cx, cy - self.ink_cy)
    }
}

/// One rasterised piece of text. The coverage stays here so a new device needs no DirectWrite.
struct Entry {
    text: String,
    face: Face,
    px: u32,
    max: u32,
    used: u32,
    size: (u32, u32),
    cap_center: f32,
    ink_cx: f32,
    ink_cy: f32,
    a8: Vec<u8>,
    /// Where it is in the shared texture, and in which generation of it.
    at: Tex,
    age: u32,
}

pub struct Text {
    factory: Option<Fonts>,
    cache: Vec<Entry>,
    stamp: u32,
}

/// Coverage of a piece of text, for painting without the graphics device.
pub struct Mask<'a> {
    pub w: u32,
    pub h: u32,
    pub cap_center: f32,
    pub ink_cx: f32,
    pub ink_cy: f32,
    pub a8: &'a [u8],
}

impl Mask<'_> {
    /// Top Y coordinate that centres this label's cap height on `cy`.
    #[inline]
    pub fn cap_top(&self, cy: f32) -> f32 {
        cy - self.cap_center
    }

    /// Top-left position that places this glyph's optical centre on `(cx, cy)`.
    #[inline]
    pub fn optical_at(&self, cx: f32, cy: f32) -> (f32, f32) {
        (cx - self.ink_cx, cy - self.ink_cy)
    }
}

/// DirectWrite, loaded for the first new piece of text and dropped again when the UI sleeps.
struct Fonts {
    factory: IDWriteFactory,
    interop: IDWriteGdiInterop,
    params: IDWriteRenderingParams,
}

impl Fonts {
    fn new() -> Result<Self> {
        unsafe {
            let factory: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let interop = factory.GetGdiInterop()?;
            let params = factory.CreateCustomRenderingParams(1.4, 0.0, 0.0, DWRITE_PIXEL_GEOMETRY_FLAT, DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC)?;
            Ok(Self { factory, interop, params })
        }
    }
}

impl Text {
    pub fn new() -> Self {
        Self { factory: None, cache: vec![], stamp: 0 }
    }

    /// Rasterises `text` at `px` pixels per em, ellipsised to `max` pixels wide (0 = no limit).
    /// Text that cannot be drawn right now comes back empty.
    pub fn get(&mut self, g: &Gpu, text: &str, face: Face, px: f32, max: f32) -> Tex {
        self.get_placed(g, text, face, px, max).tex
    }

    /// Same as `get`, paired with precomputed cap-height and optical-centroid metrics.
    pub fn get_placed(&mut self, g: &Gpu, text: &str, face: Face, px: f32, max: f32) -> Placed {
        let Some(e) = self.entry(text, face, px, max) else { return Placed::default() };
        let tex = if e.age != g.age() {
            match g.mask(e.size.0, e.size.1, &e.a8) {
                Some(t) => {
                    (e.at, e.age) = (t, g.age());
                    t
                }
                // Still the right size, so that measuring works without a device.
                None => Tex::sized(e.size.0, e.size.1),
            }
        } else {
            e.at
        };
        Placed { tex, cap_center: e.cap_center, ink_cx: e.ink_cx, ink_cy: e.ink_cy }
    }

    /// The same as plain pixels.
    pub fn mask(&mut self, text: &str, face: Face, px: f32, max: f32) -> Mask<'_> {
        self.entry(text, face, px, max).map_or(
            Mask { w: 0, h: 0, cap_center: 0.0, ink_cx: 0.0, ink_cy: 0.0, a8: &[] },
            |e| Mask { w: e.size.0, h: e.size.1, cap_center: e.cap_center, ink_cx: e.ink_cx, ink_cy: e.ink_cy, a8: &e.a8 },
        )
    }

    fn entry(&mut self, text: &str, face: Face, px: f32, max: f32) -> Option<&mut Entry> {
        let (key_px, key_max) = ((px * 16.0) as u32, max as u32);
        self.stamp += 1;
        let hit = self.cache.iter().position(|e| e.px == key_px && e.max == key_max && e.face == face && e.text == text);
        let i = match hit {
            Some(i) => i,
            None => {
                if self.cache.len() >= 160 {
                    // Old window titles and song names; keep the most recently used half.
                    let mut used: Vec<u32> = self.cache.iter().map(|e| e.used).collect();
                    let cut = *used.select_nth_unstable(80).1;
                    self.cache.retain(|e| e.used > cut);
                }
                if self.factory.is_none() {
                    self.factory = Fonts::new().ok();
                }
                let (w, h, cap_center, a8) = self.factory.as_ref().and_then(|f| f.raster(text, face, px, max).ok())?;
                let (mut ink_cx, mut ink_cy) = (w as f32 * 0.5, h as f32 * 0.5);
                if face == Face::Icon {
                    let (cx, cy) = ink_centroid(w, h, &a8);
                    let nudge = text.chars().next().map(optical_nudge).unwrap_or((0.0, 0.0));
                    // Directional glyphs shift opposite to their visual tail so the eye centres them.
                    ink_cx = cx - nudge.0 * px;
                    ink_cy = cy - nudge.1 * px;
                }
                self.cache.push(Entry { text: text.into(), face, px: key_px, max: key_max, used: 0, size: (w, h), cap_center, ink_cx, ink_cy, a8, at: Tex::default(), age: 0 });
                self.cache.len() - 1
            }
        };
        let e = &mut self.cache[i];
        e.used = self.stamp;
        Some(e)
    }

    pub fn clear(&mut self) {
        self.cache.clear();
    }

    /// Lets go of DirectWrite; what has been rasterised stays.
    pub fn sleep(&mut self) {
        self.factory = None;
    }
}

impl Fonts {
    fn cap_height(&self, family: PCWSTR, weight: DWRITE_FONT_WEIGHT, px: f32) -> f32 {
        unsafe {
            let mut col = None;
            if self.factory.GetSystemFontCollection(&mut col, false).is_err() {
                return px * 0.70;
            }
            let Some(col) = col else { return px * 0.70 };
            let (mut idx, mut exists) = (0u32, BOOL(0));
            if col.FindFamilyName(family, &mut idx, &mut exists).is_err() || !exists.as_bool() {
                return px * 0.70;
            }
            let Ok(fam) = col.GetFontFamily(idx) else { return px * 0.70 };
            let Ok(font) = fam.GetFirstMatchingFont(weight, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL) else { return px * 0.70 };
            let mut fm = DWRITE_FONT_METRICS::default();
            font.GetMetrics(&mut fm);
            if fm.designUnitsPerEm == 0 || fm.capHeight == 0 {
                return px * 0.70;
            }
            fm.capHeight as f32 / fm.designUnitsPerEm as f32 * px
        }
    }

    fn raster(&self, text: &str, face: Face, px: f32, max: f32) -> Result<(u32, u32, f32, Vec<u8>)> {
        unsafe {
            let (family, weight): (PCWSTR, _) = match face {
                Face::Regular => (w!("Segoe UI Variable Text"), DWRITE_FONT_WEIGHT_MEDIUM),
                Face::Semibold => (w!("Segoe UI Variable Text"), DWRITE_FONT_WEIGHT_SEMI_BOLD),
                Face::Icon => (w!("Segoe Fluent Icons"), DWRITE_FONT_WEIGHT_NORMAL),
            };
            let format = self.factory.CreateTextFormat(family, None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, px, w!("en-us"))?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            let utf16: Vec<u16> = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>().encode_utf16().take(512).collect();
            // Whatever the scale, a piece of text has to fit the shared texture.
            let max = if max > 0.0 { max.min(1000.0) } else { 1000.0 };
            let layout = self.factory.CreateTextLayout(&utf16, &format, max, 512.0)?;
            {
                let sign = self.factory.CreateEllipsisTrimmingSign(&format)?;
                let trim = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 };
                layout.SetTrimming(&trim, &sign)?;
            }
            let mut m = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut m)?;
            let mut lm = [DWRITE_LINE_METRICS::default(); 1];
            let mut line_count = 0u32;
            let _ = layout.GetLineMetrics(Some(&mut lm), &mut line_count);
            // Side bearings may overhang the advance box, so rasterise with a pixel of slack.
            let w = (m.widthIncludingTrailingWhitespace.min(max).ceil() as i32 + 2).max(1);
            let h = (m.height.ceil() as i32).max(1);
            let baseline = if line_count > 0 && lm[0].baseline > 0.0 { lm[0].baseline } else { h as f32 * 0.78 };
            let cap_center = if face == Face::Icon { h as f32 * 0.5 } else { baseline - self.cap_height(family, weight, px) * 0.5 };

            let brt = self.interop.CreateBitmapRenderTarget(None, w as u32, h as u32)?;
            brt.SetPixelsPerDip(1.0)?;
            brt.cast::<IDWriteBitmapRenderTarget1>()?.SetTextAntialiasMode(DWRITE_TEXT_ANTIALIAS_MODE_GRAYSCALE)?;
            let dc = brt.GetMemoryDC();
            let _ = PatBlt(dc, 0, 0, w, h, BLACKNESS);
            let sink: IDWriteTextRenderer = Sink { brt: brt.clone(), params: self.params.clone() }.into();
            layout.Draw(None, &sink, 1.0, 0.0)?;

            let bmp = GetCurrentObject(dc, OBJ_BITMAP);
            let mut ds = DIBSECTION::default();
            if GetObjectW(bmp, size_of::<DIBSECTION>() as i32, Some((&mut ds as *mut DIBSECTION).cast())) == 0 || ds.dsBm.bmBits.is_null() {
                return Err(E_FAIL.into());
            }
            let _ = GdiFlush();
            let stride = ds.dsBm.bmWidthBytes as usize;
            let bits = std::slice::from_raw_parts(ds.dsBm.bmBits.cast::<u8>(), stride * h as usize);
            let mut a8 = Vec::with_capacity((w * h) as usize);
            for y in 0..h as usize {
                a8.extend((0..w as usize).map(|x| bits[y * stride + x * 4 + 1]));
            }
            Ok((w as u32, h as u32, cap_center, a8))
        }
    }
}

/// Alpha-weighted centre of mass of an icon bitmap (px from top-left).
fn ink_centroid(w: u32, h: u32, a8: &[u8]) -> (f32, f32) {
    let (mut sx, mut sy, mut sum) = (0.0f64, 0.0f64, 0.0f64);
    for y in 0..h {
        let row = y as usize * w as usize;
        for x in 0..w {
            let a = a8[row + x as usize] as f64;
            if a > 0.0 {
                sx += (x as f64 + 0.5) * a;
                sy += (y as f64 + 0.5) * a;
                sum += a;
            }
        }
    }
    if sum <= 0.0 {
        (w as f32 * 0.5, h as f32 * 0.5)
    } else {
        // Blend slightly with box centre (65/35) so very asymmetric glyphs never drift out of bounds.
        let (cx, cy) = ((sx / sum) as f32, (sy / sum) as f32);
        let (bx, by) = (w as f32 * 0.5, h as f32 * 0.5);
        (bx + (cx - bx) * 0.65, by + (cy - by) * 0.65)
    }
}

#[implement(IDWriteTextRenderer)]
struct Sink {
    brt: IDWriteBitmapRenderTarget,
    params: IDWriteRenderingParams,
}

#[allow(non_snake_case)]
impl IDWritePixelSnapping_Impl for Sink_Impl {
    fn IsPixelSnappingDisabled(&self, _: *const c_void) -> Result<BOOL> {
        Ok(false.into())
    }
    fn GetCurrentTransform(&self, _: *const c_void, t: *mut DWRITE_MATRIX) -> Result<()> {
        unsafe { *t = DWRITE_MATRIX { m11: 1.0, m22: 1.0, ..Default::default() } };
        Ok(())
    }
    fn GetPixelsPerDip(&self, _: *const c_void) -> Result<f32> {
        Ok(1.0)
    }
}

#[allow(non_snake_case)]
impl IDWriteTextRenderer_Impl for Sink_Impl {
    fn DrawGlyphRun(&self, _: *const c_void, x: f32, y: f32, mode: DWRITE_MEASURING_MODE, run: *const DWRITE_GLYPH_RUN, _: *const DWRITE_GLYPH_RUN_DESCRIPTION, _: Ref<IUnknown>) -> Result<()> {
        unsafe { self.brt.DrawGlyphRun(x, y, mode, run, &self.params, COLORREF(0x00ff_ffff), None) }
    }
    fn DrawUnderline(&self, _: *const c_void, _: f32, _: f32, _: *const DWRITE_UNDERLINE, _: Ref<IUnknown>) -> Result<()> {
        Ok(())
    }
    fn DrawStrikethrough(&self, _: *const c_void, _: f32, _: f32, _: *const DWRITE_STRIKETHROUGH, _: Ref<IUnknown>) -> Result<()> {
        Ok(())
    }
    fn DrawInlineObject(&self, ctx: *const c_void, x: f32, y: f32, obj: Ref<IDWriteInlineObject>, _: BOOL, _: BOOL, _: Ref<IUnknown>) -> Result<()> {
        // Only the ellipsis arrives here.
        let me: IDWriteTextRenderer = self.to_interface();
        match obj.as_ref() {
            Some(o) => unsafe { o.Draw(Some(ctx), &me, x, y, false, false, None) },
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn optical_helpers_stay_bounded() {
        for ch in ['\u{F5B0}', '\u{EB9E}', '\u{EB9D}', '\u{E72B}', '\u{E995}', '\u{E74F}', '\u{E701}'] {
            let (dx, dy) = optical_nudge(ch);
            assert!(dx.abs() <= 0.06 && dy.abs() <= 0.06, "nudge out of range for {ch:?}: ({dx}, {dy})");
        }
        assert_eq!(concentric(24.0, 14.0), 10.0);
        assert_eq!(concentric(6.0, 10.0), 0.0);
        assert_eq!(snap(12.4), 12.0);
        assert_eq!(snap(12.6), 13.0);
    }

    #[test]
    fn ink_centroid_shifts_toward_ink() {
        // Ink only on the left half of a 10x10 bitmap.
        let mut a8 = vec![0u8; 100];
        for y in 0..10 {
            for x in 0..4 {
                a8[y * 10 + x] = 255;
            }
        }
        let (cx, cy) = ink_centroid(10, 10, &a8);
        assert!(cx < 5.0, "expected centroid left of box centre, got {cx}");
        assert!((cy - 5.0).abs() < 0.01, "expected vertical centre 5.0, got {cy}");
    }
}

