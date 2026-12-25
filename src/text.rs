//! Text and glyph icons: DirectWrite shapes and rasterises (with font fallback, so any language
//! works), we keep the coverage mask as a small texture.

use crate::gfx::{Gpu, Tex};

use std::collections::HashMap;
use std::ffi::c_void;
use std::rc::Rc;
use windows::core::{implement, w, Interface, Ref, Result, BOOL, IUnknown, PCWSTR};
use windows::Win32::Foundation::*;
use windows_core::IUnknownImpl;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Gdi::*;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum Face {
    Regular,
    Semibold,
    /// Segoe Fluent Icons.
    Icon,
}

#[derive(PartialEq, Eq, Hash)]
struct Key {
    text: String,
    face: Face,
    px: u32,
    max: u32,
}

pub struct Text {
    factory: IDWriteFactory,
    interop: IDWriteGdiInterop,
    params: IDWriteRenderingParams,
    cache: HashMap<Key, (Rc<Tex>, u32)>,
    stamp: u32,
    /// Stands in for text that could not be drawn, for example because the GPU was just reset.
    blank: Rc<Tex>,
}

impl Text {
    pub fn new(g: &Gpu) -> Result<Self> {
        unsafe {
            let factory: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_ISOLATED)?;
            let interop = factory.GetGdiInterop()?;
            let params = factory.CreateCustomRenderingParams(1.4, 0.0, 0.0, DWRITE_PIXEL_GEOMETRY_FLAT, DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC)?;
            Ok(Self { factory, interop, params, cache: HashMap::new(), stamp: 0, blank: g.mask(1, 1, &[0])? })
        }
    }

    /// Rasterises `text` at `px` pixels per em, ellipsised to `max` pixels wide (0 = no limit).
    pub fn get(&mut self, g: &Gpu, text: &str, face: Face, px: f32, max: f32) -> Rc<Tex> {
        let key = Key { text: text.into(), face, px: (px * 16.0) as u32, max: max as u32 };
        self.stamp += 1;
        if let Some((t, used)) = self.cache.get_mut(&key) {
            *used = self.stamp;
            return t.clone();
        }
        if self.cache.len() >= 160 {
            // Old window titles and song names; keep the most recently used half.
            let cut = self.stamp.saturating_sub(600);
            self.cache.retain(|_, (t, used)| *used > cut || Rc::strong_count(t) > 1);
        }
        let Ok(tex) = self.raster(g, text, face, px, max) else { return self.blank.clone() };
        self.cache.insert(key, (tex.clone(), self.stamp));
        tex
    }

    pub fn clear(&mut self) {
        self.cache.clear();
    }

    fn raster(&self, g: &Gpu, text: &str, face: Face, px: f32, max: f32) -> Result<Rc<Tex>> {
        unsafe {
            let (family, weight): (PCWSTR, _) = match face {
                Face::Regular => (w!("Segoe UI Variable Text"), DWRITE_FONT_WEIGHT_MEDIUM),
                Face::Semibold => (w!("Segoe UI Variable Text"), DWRITE_FONT_WEIGHT_SEMI_BOLD),
                Face::Icon => (w!("Segoe Fluent Icons"), DWRITE_FONT_WEIGHT_NORMAL),
            };
            let format = self.factory.CreateTextFormat(family, None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, px, w!("en-us"))?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            let utf16: Vec<u16> = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect::<String>().encode_utf16().take(512).collect();
            let limit = if max > 0.0 { max } else { 4096.0 };
            let layout = self.factory.CreateTextLayout(&utf16, &format, limit, 512.0)?;
            if max > 0.0 {
                let sign = self.factory.CreateEllipsisTrimmingSign(&format)?;
                let trim = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 };
                layout.SetTrimming(&trim, &sign)?;
            }
            let mut m = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut m)?;
            // Side bearings may overhang the advance box, so rasterise with a pixel of slack.
            let w = (m.widthIncludingTrailingWhitespace.min(limit).ceil() as i32 + 2).max(1);
            let h = (m.height.ceil() as i32).max(1);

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
            g.mask(w as u32, h as u32, &a8)
        }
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

