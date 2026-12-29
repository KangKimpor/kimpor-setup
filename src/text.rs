//! Text and glyph icons: DirectWrite shapes and rasterises (with font fallback, so any language
//! works), we keep the coverage mask.

use crate::gfx::{Gpu, Tex};

use std::cell::RefCell;
use std::ffi::c_void;
use windows::core::{implement, w, Interface, Ref, Result, BOOL, IUnknown, PCWSTR};
use windows::Win32::Foundation::*;
use windows_core::IUnknownImpl;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Gdi::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Face {
    Regular,
    Semibold,
    /// Segoe Fluent Icons.
    Icon,
}

const BUCKETS: usize = 256;

/// One rasterised piece of text. The coverage stays here so a new device needs no DirectWrite.
struct Entry {
    text: String,
    face: Face,
    px: u32,
    max: u32,
    hash: u64,
    next: u16,
    used: u32,
    size: (u32, u32),
    a8: Vec<u8>,
    /// Where it is in the shared texture, and in which generation of it.
    at: Tex,
    age: u32,
}

pub struct Text {
    factory: Option<Fonts>,
    cache: Vec<Entry>,
    /// 1-based head index into `cache` per hash bucket (0 = empty).
    buckets: [u16; BUCKETS],
    stamp: u32,
}

/// Coverage of a piece of text, for painting without the graphics device.
pub struct Mask<'a> {
    pub w: u32,
    pub h: u32,
    pub a8: &'a [u8],
}

/// Cached scratch render target so DirectWrite does not create a DIBSection per string.
struct Scratch {
    brt: IDWriteBitmapRenderTarget,
    dc: HDC,
    bits: *const u8,
    stride: usize,
    w: u32,
    h: u32,
}

/// DirectWrite, loaded for the first new piece of text and dropped again when the UI sleeps.
struct Fonts {
    factory: IDWriteFactory,
    interop: IDWriteGdiInterop,
    params: IDWriteRenderingParams,
    formats: RefCell<Vec<(Face, u32, IDWriteTextFormat, IDWriteInlineObject)>>,
    scratch: RefCell<Option<Scratch>>,
}

impl Fonts {
    fn new() -> Result<Self> {
        unsafe {
            let factory: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let interop = factory.GetGdiInterop()?;
            let params = factory.CreateCustomRenderingParams(1.4, 0.0, 0.0, DWRITE_PIXEL_GEOMETRY_FLAT, DWRITE_RENDERING_MODE_NATURAL_SYMMETRIC)?;
            Ok(Self { factory, interop, params, formats: RefCell::new(vec![]), scratch: RefCell::new(None) })
        }
    }
}

fn entry_hash(text: &str, face: Face, px: u32, max: u32) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let mix = |h: &mut u64, b: u8| *h = (*h ^ b as u64).wrapping_mul(0x100_0000_01b3);
    mix(&mut h, face as u8);
    for b in px.to_le_bytes() {
        mix(&mut h, b);
    }
    for b in max.to_le_bytes() {
        mix(&mut h, b);
    }
    for b in text.bytes() {
        mix(&mut h, b);
    }
    h
}

impl Text {
    pub fn new() -> Self {
        Self { factory: None, cache: vec![], buckets: [0; BUCKETS], stamp: 0 }
    }

    fn rebuild_buckets(&mut self) {
        self.buckets = [0; BUCKETS];
        for (i, e) in self.cache.iter_mut().enumerate() {
            let b = (e.hash as usize) & (BUCKETS - 1);
            e.next = self.buckets[b];
            self.buckets[b] = (i + 1) as u16;
        }
    }

    /// Rasterises `text` at `px` pixels per em, ellipsised to `max` pixels wide (0 = no limit).
    /// Text that cannot be drawn right now comes back empty.
    pub fn get(&mut self, g: &Gpu, text: &str, face: Face, px: f32, max: f32) -> Tex {
        let Some(e) = self.entry(text, face, px, max) else { return Tex::default() };
        if e.age != g.age() {
            match g.mask(e.size.0, e.size.1, &e.a8) {
                Some(t) => (e.at, e.age) = (t, g.age()),
                // Still the right size, so that measuring works without a device.
                None => return Tex::sized(e.size.0, e.size.1),
            }
        }
        e.at
    }

    /// The same as plain pixels.
    pub fn mask(&mut self, text: &str, face: Face, px: f32, max: f32) -> Mask<'_> {
        self.entry(text, face, px, max).map_or(Mask { w: 0, h: 0, a8: &[] }, |e| Mask { w: e.size.0, h: e.size.1, a8: &e.a8 })
    }

    fn entry(&mut self, text: &str, face: Face, px: f32, max: f32) -> Option<&mut Entry> {
        let (key_px, key_max) = ((px * 16.0) as u32, max as u32);
        let hash = entry_hash(text, face, key_px, key_max);
        let b = (hash as usize) & (BUCKETS - 1);
        self.stamp += 1;
        let mut cur = self.buckets[b];
        let mut hit = None;
        while cur != 0 {
            let idx = (cur - 1) as usize;
            let e = &self.cache[idx];
            if e.hash == hash && e.px == key_px && e.max == key_max && e.face == face && e.text == text {
                hit = Some(idx);
                break;
            }
            cur = e.next;
        }
        let i = match hit {
            Some(i) => i,
            None => {
                if self.cache.len() >= 160 {
                    // Old window titles and song names; keep the most recently used half.
                    let mut used: Vec<u32> = self.cache.iter().map(|e| e.used).collect();
                    let cut = *used.select_nth_unstable(80).1;
                    self.cache.retain(|e| e.used > cut);
                    self.rebuild_buckets();
                }
                if self.factory.is_none() {
                    self.factory = Fonts::new().ok();
                }
                let (w, h, a8) = self.factory.as_ref().and_then(|f| f.raster(text, face, px, key_px, max).ok())?;
                let next = self.buckets[b];
                let idx = self.cache.len();
                self.cache.push(Entry { text: text.into(), face, px: key_px, max: key_max, hash, next, used: 0, size: (w, h), a8, at: Tex::default(), age: 0 });
                self.buckets[b] = (idx + 1) as u16;
                idx
            }
        };
        let e = &mut self.cache[i];
        e.used = self.stamp;
        Some(e)
    }

    pub fn clear(&mut self) {
        self.cache.clear();
        self.buckets = [0; BUCKETS];
    }

    /// Lets go of DirectWrite; what has been rasterised stays.
    pub fn sleep(&mut self) {
        self.factory = None;
    }
}

impl Fonts {
    fn format(&self, face: Face, px: f32, key_px: u32) -> Result<(IDWriteTextFormat, IDWriteInlineObject)> {
        if let Some((_, _, fmt, sign)) = self.formats.borrow().iter().find(|(f, k, _, _)| *f == face && *k == key_px) {
            return Ok((fmt.clone(), sign.clone()));
        }
        unsafe {
            let (family, weight): (PCWSTR, _) = match face {
                Face::Regular => (w!("Segoe UI Variable Text"), DWRITE_FONT_WEIGHT_MEDIUM),
                Face::Semibold => (w!("Segoe UI Variable Text"), DWRITE_FONT_WEIGHT_SEMI_BOLD),
                Face::Icon => (w!("Segoe Fluent Icons"), DWRITE_FONT_WEIGHT_NORMAL),
            };
            let format = self.factory.CreateTextFormat(family, None, weight, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_STRETCH_NORMAL, px, w!("en-us"))?;
            format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            let sign = self.factory.CreateEllipsisTrimmingSign(&format)?;
            let mut formats = self.formats.borrow_mut();
            if formats.len() >= 32 {
                formats.remove(0);
            }
            formats.push((face, key_px, format.clone(), sign.clone()));
            Ok((format, sign))
        }
    }

    fn raster(&self, text: &str, face: Face, px: f32, key_px: u32, max: f32) -> Result<(u32, u32, Vec<u8>)> {
        unsafe {
            let (format, sign) = self.format(face, px, key_px)?;
            let mut utf16 = [0u16; 512];
            let mut n16 = 0usize;
            for c in text.chars() {
                let c = if c.is_control() { ' ' } else { c };
                let mut tmp = [0u16; 2];
                let enc = c.encode_utf16(&mut tmp);
                if n16 + enc.len() > utf16.len() {
                    break;
                }
                utf16[n16..n16 + enc.len()].copy_from_slice(enc);
                n16 += enc.len();
            }
            // Whatever the scale, a piece of text has to fit the shared texture.
            let max = if max > 0.0 { max.min(1000.0) } else { 1000.0 };
            let layout = self.factory.CreateTextLayout(&utf16[..n16], &format, max, 512.0)?;
            let trim = DWRITE_TRIMMING { granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER, delimiter: 0, delimiterCount: 0 };
            layout.SetTrimming(&trim, &sign)?;
            let mut m = DWRITE_TEXT_METRICS::default();
            layout.GetMetrics(&mut m)?;
            // Side bearings may overhang the advance box, so rasterise with a pixel of slack.
            let w = (m.widthIncludingTrailingWhitespace.min(max).ceil() as i32 + 2).max(1) as u32;
            let h = (m.height.ceil() as i32).max(1) as u32;

            let mut scratch = self.scratch.borrow_mut();
            let need_new = scratch.as_ref().is_none_or(|s| s.w < w || s.h < h);
            if need_new {
                let bw = scratch.as_ref().map_or(256, |s| s.w).max(w.next_power_of_two()).min(1024).max(w);
                let bh = scratch.as_ref().map_or(64, |s| s.h).max(h.next_power_of_two()).min(512).max(h);
                let brt = self.interop.CreateBitmapRenderTarget(None, bw, bh)?;
                brt.SetPixelsPerDip(1.0)?;
                brt.cast::<IDWriteBitmapRenderTarget1>()?.SetTextAntialiasMode(DWRITE_TEXT_ANTIALIAS_MODE_GRAYSCALE)?;
                let dc = brt.GetMemoryDC();
                let bmp = GetCurrentObject(dc, OBJ_BITMAP);
                let mut ds = DIBSECTION::default();
                if GetObjectW(bmp, size_of::<DIBSECTION>() as i32, Some((&mut ds as *mut DIBSECTION).cast())) == 0 || ds.dsBm.bmBits.is_null() {
                    return Err(E_FAIL.into());
                }
                *scratch = Some(Scratch { brt, dc, bits: ds.dsBm.bmBits.cast::<u8>(), stride: ds.dsBm.bmWidthBytes as usize, w: bw, h: bh });
            }
            let sc = scratch.as_ref().unwrap();
            let _ = PatBlt(sc.dc, 0, 0, w as i32, h as i32, BLACKNESS);
            let sink: IDWriteTextRenderer = Sink { brt: sc.brt.clone(), params: self.params.clone() }.into();
            layout.Draw(None, &sink, 1.0, 0.0)?;
            let _ = GdiFlush();

            let (wu, hu) = (w as usize, h as usize);
            let mut a8 = vec![0u8; wu * hu];
            for y in 0..hu {
                let row = std::slice::from_raw_parts(sc.bits.add(y * sc.stride), wu * 4);
                let dst = &mut a8[y * wu..(y + 1) * wu];
                for x in 0..wu {
                    dst[x] = row[x * 4 + 1];
                }
            }
            Ok((w, h, a8))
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

