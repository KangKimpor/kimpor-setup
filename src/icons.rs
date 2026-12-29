//! App icons. Windows icons come in every shape, so each one is rebuilt as the same Liquid Glass
//! tile. Full-bleed art is masked, plain discs grow to fill the tile in their own colour, and
//! everything else becomes a raised layer on a light or dark plate. The Clear look turns the same
//! art into white glass on a see-through tile.

use std::ffi::c_void;
use windows::core::{Interface, Result, HSTRING};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::Shell::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const SIZE: usize = 128;

pub struct Pixels {
    pub w: usize,
    pub h: usize,
    /// Premultiplied BGRA.
    pub px: Vec<u8>,
}

/// Loads and normalises the icon of a file, shortcut or `shell:AppsFolder\...` item.
pub fn load(path: &str, plate: bool, clear: bool) -> Option<Vec<u8>> {
    let raw = shell_image(path).ok()?;
    Some(if plate { tile(&raw, clear) } else { bare(&raw, clear) })
}

/// Fallback for windows whose executable has no usable icon.
pub fn from_window(hwnd: HWND, clear: bool) -> Option<Vec<u8>> {
    unsafe {
        let mut res = 0usize;
        SendMessageTimeoutW(hwnd, WM_GETICON, WPARAM(ICON_BIG as usize), LPARAM(0), SMTO_ABORTIFHUNG, 100, Some(&mut res));
        let icon = if res != 0 { res } else { GetClassLongPtrW(hwnd, GCLP_HICON) };
        if icon == 0 {
            return None;
        }
        let mut info = ICONINFO::default();
        GetIconInfo(HICON(icon as *mut c_void), &mut info).ok()?;
        let raw = bitmap(info.hbmColor);
        let _ = DeleteObject(info.hbmColor.into());
        let _ = DeleteObject(info.hbmMask.into());
        let mut raw = raw.ok()?;
        for p in raw.px.as_chunks_mut::<4>().0 {
            for c in 0..3 {
                p[c] = (p[c] as u32 * p[3] as u32 / 255) as u8;
            }
        }
        Some(tile(&raw, clear))
    }
}

fn shell_image(path: &str) -> Result<Pixels> {
    unsafe {
        // This program's own icon is the dock's. Where it stands for the file manager, use the second.
        if kimpor_common::is_explorer(path) {
            let mut icon = HICON::default();
            SHDefExtractIconW(&HSTRING::from(path), 1, 0, Some(&mut icon), None, 256).ok()?;
            let px = small(icon, 256);
            let _ = DestroyIcon(icon);
            return px.map(|px| Pixels { w: 256, h: 256, px }).ok_or_else(|| E_FAIL.into());
        }
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path), None)?;
        let factory: IShellItemImageFactory = item.cast()?;
        let get = |n| {
            let bmp = factory.GetImage(SIZE { cx: n, cy: n }, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK)?;
            let out = bitmap(bmp);
            let _ = DeleteObject(bmp.into());
            out
        };
        let large = get(256)?;
        if framed(&large) { get(48) } else { Ok(large) }
    }
}

/// A notification icon at the size it is shown, premultiplied BGRA.
pub fn small(icon: HICON, n: usize) -> Option<Vec<u8>> {
    if icon.is_invalid() {
        return None;
    }
    unsafe {
        let mut info = ICONINFO::default();
        GetIconInfo(icon, &mut info).ok()?;
        let mut b = BITMAP::default();
        let ok = GetObjectW(info.hbmMask.into(), size_of::<BITMAP>() as i32, Some((&mut b as *mut BITMAP).cast())) != 0;
        // Without colours the mask holds two pictures, one above the other.
        let (w, h) = (b.bmWidth, if info.hbmColor.is_invalid() { b.bmHeight / 2 } else { b.bmHeight });
        let _ = DeleteObject(info.hbmMask.into());
        let _ = DeleteObject(info.hbmColor.into());
        if !ok || !(1..=256).contains(&w) || !(1..=256).contains(&h) {
            return None;
        }
        // Drawn on black and on white, the difference tells how much shines through, whatever kind
        // of icon it is.
        let head = BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() };
        let on = |ground: u8| -> Option<Vec<u8>> {
            let mut bits = std::ptr::null_mut();
            let bmp = CreateDIBSection(None, &BITMAPINFO { bmiHeader: head, ..Default::default() }, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            let px = std::slice::from_raw_parts_mut(bits.cast::<u8>(), (w * h * 4) as usize);
            px.fill(ground);
            let dc = CreateCompatibleDC(None);
            let old = SelectObject(dc, bmp.into());
            let ok = DrawIconEx(dc, 0, 0, icon, w, h, 0, None, DI_NORMAL).is_ok() && GdiFlush().as_bool();
            let out = ok.then(|| px.to_vec());
            SelectObject(dc, old);
            let _ = DeleteDC(dc);
            let _ = DeleteObject(bmp.into());
            out
        };
        let (mut px, white) = (on(0)?, on(255)?);
        for (b, w) in px.as_chunks_mut::<4>().0.iter_mut().zip(white.as_chunks::<4>().0) {
            b[3] = 255 - (0..3).map(|c| w[c].saturating_sub(b[c])).min().unwrap_or(0);
            (0..3).for_each(|c| b[c] = b[c].min(b[3]));
        }
        let p = Pixels { w: w as usize, h: h as usize, px };
        let side = w.max(h) as f32;
        let v = resample(&p, ((w as f32 - side) * 0.5, (h as f32 - side) * 0.5, side), n);
        Some(v.iter().flat_map(|c| c.map(|x| (x * 255.0).round().clamp(0.0, 255.0) as u8)).collect())
    }
}

/// Icons that only come small arrive in the middle of a large empty picture frame.
fn framed(p: &Pixels) -> bool {
    let (mut frame, mut between) = (0, 0);
    for y in 0..p.h {
        for x in 0..p.w {
            if p.px[(y * p.w + x) * 4 + 3] > 24 {
                let edge = x.min(y).min(p.w - 1 - x).min(p.h - 1 - y) * 32 / p.w.max(1);
                frame += (edge == 0) as usize;
                between += (2..11).contains(&edge) as usize;
            }
        }
    }
    p.w >= 128 && frame > 0 && between == 0
}

/// Decodes album art (JPEG/PNG/...) and centre-crops it to a square of `SIZE`.
pub fn decode_square(bytes: &[u8]) -> Result<Vec<u8>> {
    use windows::Win32::Graphics::Imaging::*;
    use windows::Win32::System::Com::*;
    unsafe {
        let wic: IWICImagingFactory = CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
        let stream = wic.CreateStream()?;
        stream.InitializeFromMemory(bytes)?;
        let frame = wic.CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)?.GetFrame(0)?;
        let conv = wic.CreateFormatConverter()?;
        conv.Initialize(&frame, &GUID_WICPixelFormat32bppPBGRA, WICBitmapDitherTypeNone, None, 0.0, WICBitmapPaletteTypeCustom)?;
        let (mut w, mut h) = (0, 0);
        conv.GetSize(&mut w, &mut h)?;
        if w == 0 || h == 0 || w as u64 * h as u64 > 40_000_000 {
            return Err(E_FAIL.into());
        }
        let mut px = vec![0u8; (w * h * 4) as usize];
        conv.CopyPixels(std::ptr::null(), w * 4, &mut px)?;
        let side = w.min(h) as f32;
        let p = Pixels { w: w as usize, h: h as usize, px };
        Ok(pack(&resample(&p, ((w as f32 - side) * 0.5, (h as f32 - side) * 0.5, side), SIZE)))
    }
}

fn bitmap(bmp: HBITMAP) -> Result<Pixels> {
    unsafe {
        let mut b = BITMAP::default();
        if GetObjectW(bmp.into(), size_of::<BITMAP>() as i32, Some((&mut b as *mut BITMAP).cast())) == 0 {
            return Err(E_FAIL.into());
        }
        let (w, h) = (b.bmWidth, b.bmHeight.abs());
        let mut bi = BITMAPINFO::default();
        bi.bmiHeader = BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() };
        let mut px = vec![0u8; (w * h * 4) as usize];
        let dc = GetDC(None);
        let ok = GetDIBits(dc, bmp, 0, h as u32, Some(px.as_mut_ptr().cast()), &mut bi, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        if ok == 0 {
            return Err(E_FAIL.into());
        }
        if px.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
            px.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[3] = 255); // legacy icon without alpha
        }
        Ok(Pixels { w: w as usize, h: h as usize, px })
    }
}

/// Square crop around the visible pixels: (x, y, side), possibly extending past the image.
fn bounds(p: &Pixels) -> (f32, f32, f32) {
    let (mut l, mut t, mut r, mut b) = (p.w, p.h, 0, 0);
    for y in 0..p.h {
        for x in 0..p.w {
            if p.px[(y * p.w + x) * 4 + 3] > 24 {
                l = l.min(x);
                r = r.max(x + 1);
                t = t.min(y);
                b = b.max(y + 1);
            }
        }
    }
    if r <= l || b <= t {
        return (0.0, 0.0, p.w.max(1) as f32);
    }
    let side = (r - l).max(b - t) as f32;
    ((l + r) as f32 * 0.5 - side * 0.5, (t + b) as f32 * 0.5 - side * 0.5, side)
}

/// Resamples a square region to `n`x`n` premultiplied floats (box filter down, bilinear up).
fn resample(p: &Pixels, (x0, y0, side): (f32, f32, f32), n: usize) -> Vec<[f32; 4]> {
    let (pw, ph) = (p.w as i32, p.h as i32);
    let px = &p.px;
    let step = side / n as f32;
    let taps = (step.ceil() as usize).clamp(2, 8); // each tap already blends four pixels
    let inv_taps = 1.0 / taps as f32;
    let norm = 1.0 / ((taps * taps) as f32 * 255.0);
    // Precompute horizontal tap coordinates and bilinear weights once.
    let mut x_taps = Vec::with_capacity(n * taps);
    for x in 0..n {
        let bx = x0 + x as f32 * step - 0.5;
        for i in 0..taps {
            let sx = bx + (i as f32 + 0.5) * inv_taps * step;
            let fx = sx.floor();
            x_taps.push((fx as i32, sx - fx));
        }
    }
    let at = |x: i32, y: i32| -> [f32; 4] {
        if x < 0 || y < 0 || x >= pw || y >= ph {
            return [0.0; 4];
        }
        let i = (y as usize * p.w + x as usize) * 4;
        [px[i] as f32, px[i + 1] as f32, px[i + 2] as f32, px[i + 3] as f32]
    };
    let mut out = vec![[0f32; 4]; n * n];
    let mut y_taps = [(0i32, 0.0f32); 8];
    for y in 0..n {
        let by = y0 + y as f32 * step - 0.5;
        for j in 0..taps {
            let sy = by + (j as f32 + 0.5) * inv_taps * step;
            let fy = sy.floor();
            y_taps[j] = (fy as i32, sy - fy);
        }
        let row_out = &mut out[y * n..(y + 1) * n];
        for x in 0..n {
            let xt = &x_taps[x * taps..(x + 1) * taps];
            let mut acc = [0f32; 4];
            for &(iy, ay) in &y_taps[..taps] {
                let wy0 = 1.0 - ay;
                let y_in = iy >= 0 && iy + 1 < ph;
                if y_in {
                    let r0 = iy as usize * p.w * 4;
                    let r1 = r0 + p.w * 4;
                    for &(ix, ax) in xt {
                        let wx0 = 1.0 - ax;
                        if ix >= 0 && ix + 1 < pw {
                            let o0 = r0 + ix as usize * 4;
                            let o1 = r1 + ix as usize * 4;
                            for k in 0..4 {
                                let top = px[o0 + k] as f32 * wx0 + px[o0 + 4 + k] as f32 * ax;
                                let bot = px[o1 + k] as f32 * wx0 + px[o1 + 4 + k] as f32 * ax;
                                acc[k] += top * wy0 + bot * ay;
                            }
                        } else {
                            let (a, b, c, d) = (at(ix, iy), at(ix + 1, iy), at(ix, iy + 1), at(ix + 1, iy + 1));
                            for k in 0..4 {
                                acc[k] += (a[k] * wx0 + b[k] * ax) * wy0 + (c[k] * wx0 + d[k] * ax) * ay;
                            }
                        }
                    }
                } else {
                    for &(ix, ax) in xt {
                        let wx0 = 1.0 - ax;
                        let (a, b, c, d) = (at(ix, iy), at(ix + 1, iy), at(ix, iy + 1), at(ix + 1, iy + 1));
                        for k in 0..4 {
                            acc[k] += (a[k] * wx0 + b[k] * ax) * wy0 + (c[k] * wx0 + d[k] * ax) * ay;
                        }
                    }
                }
            }
            row_out[x] = [acc[0] * norm, acc[1] * norm, acc[2] * norm, acc[3] * norm];
        }
    }
    out
}

/// Signed distance to Apple's continuous-corner shape (a superellipse blend), in pixels.
fn squircle(x: f32, y: f32, n: f32) -> f32 {
    let h = n * 0.5;
    let r = n * 0.29;
    let (qx, qy) = ((x - h).abs() - h + r, (y - h).abs() - h + r);
    let (mx, my) = (qx.max(0.0) / r, qy.max(0.0) / r);
    let e = 2.7f32;
    (mx.powf(e) + my.powf(e)).powf(1.0 / e) * r + qx.max(qy).min(0.0) - r
}

/// Free-standing art without a tile: the Recycle Bin.
fn bare(p: &Pixels, clear: bool) -> Vec<u8> {
    let mut v = resample(p, bounds(p), SIZE);
    if clear {
        let range = luma_range(&v);
        v.iter_mut().for_each(|c| *c = frosted(*c, range));
    }
    pack(&v)
}

fn pack(v: &[[f32; 4]]) -> Vec<u8> {
    let mut out = vec![0u8; v.len() * 4];
    for (dst, c) in out.as_chunks_mut::<4>().0.iter_mut().zip(v) {
        dst[0] = (c[0] * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
        dst[1] = (c[1] * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
        dst[2] = (c[2] * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
        dst[3] = (c[3] * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
    }
    out
}

fn luma(c: &[f32; 4]) -> f32 {
    (c[2] * 0.2126 + c[1] * 0.7152 + c[0] * 0.0722) / c[3].max(1e-3)
}

/// Darkest and brightest parts, ignoring the odd stray pixel.
fn luma_range(v: &[[f32; 4]]) -> (f32, f32) {
    let mut l: Vec<f32> = v.iter().filter(|c| c[3] > 0.5).map(luma).collect();
    l.sort_unstable_by(f32::total_cmp);
    let at = |p: usize| l.get(l.len() * p / 100).copied().unwrap_or(0.0);
    (at(5), at(95))
}

/// Turns coloured art into white frosted glass that keeps its inner shapes.
fn frosted(c: [f32; 4], (lo, hi): (f32, f32)) -> [f32; 4] {
    // Flat single-colour art has no inner shapes to keep, so it simply becomes white.
    let t = if hi - lo < 0.12 { 1.0 } else { ((luma(&c) - lo) / (hi - lo)).clamp(0.0, 1.0) };
    let a = c[3] * (0.58 + 0.40 * t);
    let v = a * (0.86 + 0.14 * t);
    [v, v, v, a]
}

/// What a piece of artwork is, which decides how it becomes a tile.
struct Art {
    /// Already fills the squircle.
    bleed: bool,
    /// A disc, like Spotify or Steam.
    disc: bool,
    /// Edge colour for each row (BGR), when the edge is plain enough to continue outwards.
    edge: Option<Vec<[f32; 3]>>,
    luma: f32,
}

/// Distance to the squircle and how much light its rim catches, per pixel. The same for every tile.
fn shape() -> &'static [(f32, f32)] {
    static SHAPE: std::sync::OnceLock<Vec<(f32, f32)>> = std::sync::OnceLock::new();
    SHAPE.get_or_init(|| {
        let nf = SIZE as f32;
        (0..SIZE * SIZE)
            .map(|i| {
                let (x, y) = ((i % SIZE) as f32 + 0.5, (i / SIZE) as f32 + 0.5);
                let d = squircle(x, y, nf);
                let rim = (1.0 - (d + 1.7).abs() / 1.7).max(0.0);
                if rim == 0.0 {
                    return (d, 0.0);
                }
                // Light from the upper left catches the near rim and, through the glass, the far one.
                let (gx, gy) = (squircle(x + 0.5, y, nf) - squircle(x - 0.5, y, nf), squircle(x, y + 0.5, nf) - squircle(x, y - 0.5, nf));
                let facing = -(gx * 0.45 + gy * 0.89);
                (d, rim * if facing > 0.0 { 0.12 + 0.55 * facing } else { 0.12 + 0.26 * -facing })
            })
            .collect()
    })
}

fn study(full: &[[f32; 4]]) -> Art {
    let n = SIZE;
    let h = n as f32 * 0.5;
    let sh = shape();
    let (mut band, mut band_solid, mut ring, mut ring_solid, mut outside, mut outside_solid) = (0f32, 0f32, 0f32, 0f32, 0f32, 0f32);
    let (mut lum, mut mass) = (0f32, 0f32);
    let at = |i: usize| (((i % n) as f32 + 0.5), ((i / n) as f32 + 0.5));
    let in_band = |i: usize| (-9.0..-3.0).contains(&sh[i].0);
    let radius = |i: usize| (at(i).0 - h).hypot(at(i).1 - h) / h;
    for (i, c) in full.iter().enumerate() {
        let solid = (c[3] > 0.9) as u32 as f32;
        lum += luma(c) * c[3];
        mass += c[3];
        // Only the outermost band counts: that is where a cube or a disc gives itself away.
        if in_band(i) {
            (band, band_solid) = (band + 1.0, band_solid + solid);
        }
        match radius(i) {
            r if (0.88..0.95).contains(&r) => (ring, ring_solid) = (ring + 1.0, ring_solid + solid),
            r if r > 1.05 => (outside, outside_solid) = (outside + 1.0, outside_solid + (c[3] > 0.2) as u32 as f32),
            _ => {}
        }
    }
    let bleed = band_solid / band > 0.97;
    let disc = !bleed && ring_solid / ring > 0.97 && outside_solid / outside < 0.05;

    let mut edge = None;
    if bleed || disc {
        let on_edge = |i: usize| if bleed { in_band(i) } else { (0.88..0.95).contains(&radius(i)) };
        let mut rows = vec![([0f32; 3], 0f32); n];
        for (i, c) in full.iter().enumerate().filter(|(i, c)| c[3] > 0.9 && on_edge(*i)) {
            let (sum, count) = &mut rows[i / n];
            (0..3).for_each(|k| sum[k] += c[k] / c[3]);
            *count += 1.0;
        }
        let mut colors: Vec<Option<[f32; 3]>> = rows.iter().map(|(s, m)| (*m > 0.0).then(|| s.map(|v| v / m))).collect();
        // Top to bottom may be a gradient, left to right may not. A few odd rows are fine: that is
        // a logo reaching the rim, as in Steam's.
        let mut off = vec![0f32; n];
        for (i, p) in full.iter().enumerate().filter(|(i, p)| p[3] > 0.9 && on_edge(*i)) {
            if let Some(c) = &colors[i / n] {
                off[i / n] = off[i / n].max(differs(p, c));
            }
        }
        let known = colors.iter().flatten().count();
        let odd = off.iter().filter(|o| **o > 0.10).count();
        if known > 0 && odd * 10 < known * 3 {
            (0..n).filter(|i| off[*i] > 0.10).for_each(|i| colors[i] = None);
            // Rows without a colour of their own repeat the nearest one that has it.
            for i in 1..n {
                colors[i] = colors[i].or(colors[i - 1]);
            }
            for i in (0..n - 1).rev() {
                colors[i] = colors[i].or(colors[i + 1]);
            }
            edge = colors.into_iter().collect();
        }
    }
    Art { bleed, disc, edge, luma: lum / mass.max(1.0) }
}

/// Largest channel difference between a premultiplied pixel and a colour.
fn differs(c: &[f32; 4], to: &[f32; 3]) -> f32 {
    (0..3).map(|k| (c[k] / c[3].max(1e-3) - to[k]).abs()).fold(0.0, f32::max)
}

/// Blurred, slightly lowered coverage: the shadow a layer casts on the one below.
fn shade(art: &[[f32; 4]]) -> Vec<f32> {
    const R: usize = 4;
    const INV: f32 = 1.0 / (2 * R + 1) as f32;
    let n = SIZE;
    let mut a = vec![0f32; n * n];
    for i in 3 * n..n * n {
        a[i] = art[i - 3 * n][3];
    }
    // Horizontal sliding-window box blur.
    let mut h = vec![0f32; n * n];
    for y in 0..n {
        let src = &a[y * n..(y + 1) * n];
        let dst = &mut h[y * n..(y + 1) * n];
        let mut acc: f32 = src[..=R.min(n - 1)].iter().sum();
        for x in 0..n {
            dst[x] = acc * INV;
            if x + R + 1 < n {
                acc += src[x + R + 1];
            }
            if x >= R {
                acc -= src[x - R];
            }
        }
    }
    // Vertical sliding-window box blur.
    let mut out = vec![0f32; n * n];
    for x in 0..n {
        let mut acc = 0f32;
        for y in 0..=R.min(n - 1) {
            acc += h[y * n + x];
        }
        for y in 0..n {
            out[y * n + x] = acc * INV;
            if y + R + 1 < n {
                acc += h[(y + R + 1) * n + x];
            }
            if y >= R {
                acc -= h[(y - R) * n + x];
            }
        }
    }
    out
}

/// Builds the glass tile: a plate, the art as a layer above it, and light along the rim.
fn tile(p: &Pixels, clear: bool) -> Vec<u8> {
    let n = SIZE;
    let nf = n as f32;
    let (bx, by, side) = bounds(p);
    let full = resample(p, (bx, by, side), n);
    let info = study(&full);
    // Art size relative to the tile. Full-bleed art overscans a touch so that its own rounded
    // corners do not peek through; discs run almost to the rim, continued by their edge colour.
    let k = match &info {
        Art { bleed: true, .. } => 1.04,
        Art { disc: true, edge: Some(_), .. } => 0.94,
        _ => 0.72,
    };
    let s = side / k;
    let mut art = resample(p, (bx - (s - side) * 0.5, by - (s - side) * 0.5, s), n);
    if info.disc && info.edge.is_some() {
        // Carry whatever is at the disc's rim straight out to the corners.
        let (h, r) = (nf * 0.5, nf * 0.5 * k * 0.93);
        let inner = art.clone();
        for (i, c) in art.iter_mut().enumerate() {
            let (x, y) = ((i % n) as f32 + 0.5 - h, (i / n) as f32 + 0.5 - h);
            let l = x.hypot(y);
            if l > r {
                *c = inner[(h + y / l * r) as usize * n + (h + x / l * r) as usize];
            }
        }
    }
    let row = |y: usize| (((y as f32 + 0.5 - nf * 0.5) / k + nf * 0.5) as usize).min(n - 1);
    let layered = !info.bleed && info.edge.is_none();
    let shadow = if layered && !clear { shade(&art) } else { vec![] };
    let range = luma_range(&art);
    // BGR plates, top to bottom.
    let (top, bottom) = if info.luma > 0.80 { ([0.27, 0.23, 0.22], [0.13, 0.11, 0.11]) } else { ([1.0, 1.0, 1.0], [0.91, 0.87, 0.86]) };

    let sh = shape();
    let mut out = Vec::with_capacity(n * n);
    for y in 0..n {
        for x in 0..n {
            let i = y * n + x;
            let (d, rim) = sh[i];
            let cover = (0.5 - d).clamp(0.0, 1.0);
            if cover == 0.0 {
                out.push([0.0; 4]);
                continue;
            }
            let v = (y as f32 + 0.5) / nf;
            let c = art[i];
            let mut o = if clear {
                let glyph = match &info.edge {
                    // On a plain background only what stands out from it is the logo.
                    Some(e) => {
                        let t = ((differs(&c, &e[row(y)]) - 0.08) / 0.30).clamp(0.0, 1.0);
                        let a = t * t * (3.0 - 2.0 * t) * c[3];
                        [a, a, a, a]
                    }
                    None if info.bleed => frosted(c, range).map(|v| v * 0.8),
                    None => frosted(c, range),
                };
                let soft = 1.0 - 0.14 * v;
                let (pa, pc) = (0.26, 0.20 - 0.08 * v);
                let mix = |g: f32, base: f32| g + base * (1.0 - glyph[3]);
                [mix(glyph[0] * soft, pc), mix(glyph[1] * soft, pc), mix(glyph[2] * soft, pc), mix(glyph[3], pa)]
            } else {
                let mut o = [0.0, 0.0, 0.0, 1.0];
                for j in 0..3 {
                    let base = match &info.edge {
                        Some(e) => e[row(y)][j],
                        None => (top[j] + (bottom[j] - top[j]) * v) * (1.0 - shadow.get(i).unwrap_or(&0.0) * 0.26),
                    };
                    o[j] = c[j] + base * (1.0 - c[3]);
                }
                // Upper edges of the raised layer catch the light, and the whole tile has a sheen.
                let lit = if layered && y > 1 { (c[3] - art[i - 2 * n][3]).max(0.0) * 0.30 } else { 0.0 };
                let sheen = (0.07 * (1.0 - v * 2.0).max(0.0) + lit).min(1.0);
                (0..3).for_each(|j| o[j] += (1.0 - o[j]) * sheen);
                o
            };
            o[3] += (1.0 - o[3]) * rim;
            (0..3).for_each(|j| o[j] += (1.0 - o[j]) * rim);
            out.push(o.map(|v| v * cover));
        }
    }
    pack(&out)
}

/// The launcher tile: a 3x3 grid of coloured rounded dots on the light plate.
pub fn launcher(clear: bool) -> Vec<u8> {
    let n = 256usize;
    let mut px = vec![0u8; n * n * 4];
    let colors: [[u8; 3]; 9] = [
        [88, 86, 255], [0, 149, 255], [0, 204, 255], [89, 199, 52], [190, 199, 0], [255, 122, 0], [222, 82, 175], [85, 45, 255], [147, 142, 142],
    ];
    for y in 0..n {
        for x in 0..n {
            let (cx, cy) = (x * 3 / n, y * 3 / n);
            let cell = n as f32 / 3.0;
            let (lx, ly) = (x as f32 + 0.5 - (cx as f32 + 0.5) * cell, y as f32 + 0.5 - (cy as f32 + 0.5) * cell);
            let (h, r) = (cell * 0.36, cell * 0.13);
            let (qx, qy) = (lx.abs() - h + r, ly.abs() - h + r);
            let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;
            let a = (0.5 - d).clamp(0.0, 1.0);
            let c = colors[cy * 3 + cx];
            let i = (y * n + x) * 4;
            for k in 0..3 {
                px[i + k] = (c[k] as f32 * a) as u8;
            }
            px[i + 3] = (a * 255.0) as u8;
        }
    }
    tile(&Pixels { w: n, h: n, px }, clear)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn full_bleed_art_is_masked_not_plated() {
        let red = Pixels { w: 64, h: 64, px: [0, 0, 255, 255].repeat(64 * 64) };
        let t = tile(&red, false);
        let mid = (SIZE / 2 * SIZE + SIZE / 2) * 4;
        assert_eq!(&t[mid..mid + 4], &[0, 0, 255, 255]);
        assert_eq!(t[3], 0, "corner must be transparent");
    }

    #[test]
    fn small_icon_in_a_frame_is_noticed() {
        let shot = |frame: bool, art: usize| {
            let at = |x: usize, y: usize| {
                let edge = x.min(y).min(255 - x).min(255 - y);
                255 * (frame && edge == 2 || edge >= 128 - art / 2) as u8
            };
            Pixels { w: 256, h: 256, px: (0..256 * 256).flat_map(|i| [at(i % 256, i / 256); 4]).collect() }
        };
        assert!(framed(&shot(true, 48)));
        assert!(!framed(&shot(false, 48)) && !framed(&shot(false, 256)) && !framed(&shot(true, 200)));
    }

    fn draw(color: impl Fn(f32, f32) -> Option<[u8; 3]>) -> Pixels {
        let n = 64;
        let mut px = vec![0u8; n * n * 4];
        for i in 0..n * n {
            if let Some(c) = color((i % n) as f32 - 31.5, (i / n) as f32 - 31.5) {
                px[i * 4..][..4].copy_from_slice(&[c[0], c[1], c[2], 255]);
            }
        }
        Pixels { w: n, h: n, px }
    }

    /// Straight-alpha BGRA somewhere inside a tile.
    fn pixel(t: &[u8], x: usize, y: usize) -> &[u8] {
        &t[(y * SIZE + x) * 4..][..4]
    }

    #[test]
    fn plain_disc_fills_the_tile_with_its_own_color() {
        let t = tile(&draw(|x, y| (x.hypot(y) < 30.0).then_some([200, 0, 0])), false);
        // Far outside the disc but inside the tile.
        assert_eq!(pixel(&t, 16, 112), [200, 0, 0, 255]);
    }

    #[test]
    fn multicolored_and_odd_shapes_get_a_plate() {
        let chrome = draw(|x, y| (x.hypot(y) < 30.0).then_some(if x < 0.0 { [40, 160, 40] } else { [0, 190, 250] }));
        let cube = draw(|x, y| (x.abs() + y.abs() < 46.0 && x.abs() < 30.0 && y.abs() < 30.0).then_some([20, 20, 20]));
        for art in [chrome, cube] {
            let t = tile(&art, false);
            let p = pixel(&t, 8, SIZE / 2);
            assert!(p.iter().all(|v| *v > 200), "{p:?}");
        }
    }

    #[test]
    fn clear_look_keeps_only_the_logo() {
        let logo = draw(|x, y| Some(if x.hypot(y) < 12.0 { [255, 255, 255] } else { [30, 30, 220] }));
        let t = tile(&logo, true);
        let (mid, side) = (pixel(&t, 64, 64), pixel(&t, 20, 64));
        assert!(mid[3] > 240 && side[3] < 90, "{mid:?} {side:?}");
        assert!(side[0] == side[1] && side[1] == side[2], "no colour may remain");
    }

    #[test]
    fn empty_icon_does_not_panic() {
        assert_eq!(tile(&Pixels { w: 1, h: 1, px: vec![0; 4] }, false).len(), SIZE * SIZE * 4);
    }
}
