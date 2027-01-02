//! A small software canvas for the top bar. The bar has no glass, and painting it here means that
//! the clock does not have to wake the graphics driver every minute.

use crate::anim::smooth;
use crate::gfx::{alpha, Color};
use crate::text::Mask;
use windows::core::{Error, Result};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// Premultiplied BGRA, top row first.
pub struct Paper<'a> {
    px: &'a mut [[u8; 4]],
    pub w: usize,
    pub h: usize,
}

/// Paints a layered window that covers `at`. Windows keeps the picture; we keep nothing.
pub fn paint(hwnd: HWND, at: RECT, draw: impl FnOnce(&mut Paper)) -> Result<()> {
    let (w, h) = (at.right - at.left, at.bottom - at.top);
    if w <= 0 || h <= 0 {
        return Ok(());
    }
    unsafe {
        let head = BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() };
        let mut bits = std::ptr::null_mut();
        let bmp = CreateDIBSection(None, &BITMAPINFO { bmiHeader: head, ..Default::default() }, DIB_RGB_COLORS, &mut bits, None, 0)?;
        let dc = CreateCompatibleDC(None);
        let old = SelectObject(dc, bmp.into());
        // A new section is all zeros, which is fully transparent.
        let px = std::slice::from_raw_parts_mut(bits.cast::<[u8; 4]>(), (w * h) as usize);
        draw(&mut Paper { px, w: w as usize, h: h as usize });
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
        let (to, size, from) = (POINT { x: at.left, y: at.top }, SIZE { cx: w, cy: h }, POINT::default());
        let ok = UpdateLayeredWindow(hwnd, None, Some(&to), Some(&size), Some(dc), Some(&from), COLORREF(0), Some(&blend), ULW_ALPHA);
        let failed = ok.err().map(|_| Error::from_thread());
        SelectObject(dc, old);
        let _ = DeleteDC(dc);
        let _ = DeleteObject(bmp.into());
        failed.map_or(Ok(()), Err)
    }
}

impl Paper<'_> {
    #[cfg(feature = "snapshot")]
    pub fn bytes(&self) -> Vec<u8> {
        self.px.as_flattened().to_vec()
    }

    fn over(&mut self, x: usize, y: usize, c: Color, cover: f32) {
        let a = (c[3] * cover).clamp(0.0, 1.0);
        let d = &mut self.px[y * self.w + x];
        for (d, s) in d.iter_mut().zip([c[2], c[1], c[0], 1.0]) {
            *d = (s * a * 255.0 + *d as f32 * (1.0 - a)).round() as u8;
        }
    }

    /// A flat colour over whole columns, replacing what is there.
    pub fn wash(&mut self, x0: usize, x1: usize, c: Color) {
        let v = [c[2] * c[3], c[1] * c[3], c[0] * c[3], c[3]].map(|v| (v * 255.0).round() as u8);
        for row in self.px.chunks_exact_mut(self.w) {
            row[x0.min(self.w)..x1.min(self.w)].fill(v);
        }
    }

    /// Every pixel of a rounded box and a margin of one, with its signed distance to the edge.
    fn shape(&mut self, cx: f32, cy: f32, hx: f32, hy: f32, radius: f32, c: Color, cover: impl Fn(f32) -> f32) {
        if c[3] <= 0.002 {
            return;
        }
        let r = radius.min(hx).min(hy);
        let span = |c: f32, h: f32, max: usize| ((c - h - 1.0).max(0.0) as usize, ((c + h + 1.0).ceil().max(0.0) as usize).min(max));
        let ((x0, x1), (y0, y1)) = (span(cx, hx, self.w), span(cy, hy, self.h));
        for y in y0..y1 {
            for x in x0..x1 {
                let qx = (x as f32 + 0.5 - cx).abs() - hx + r;
                let qy = (y as f32 + 0.5 - cy).abs() - hy + r;
                let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;
                let k = cover(d).clamp(0.0, 1.0);
                if k > 0.0 {
                    self.over(x, y, c, k);
                }
            }
        }
    }

    /// Centre, half size, corner radius.
    pub fn fill(&mut self, cx: f32, cy: f32, hx: f32, hy: f32, radius: f32, c: Color) {
        self.shape(cx, cy, hx, hy, radius, c, |d| 0.5 - d);
    }

    /// A shadow: a box whose edge is `blur` wide to either side.
    #[allow(clippy::too_many_arguments)]
    pub fn soft(&mut self, cx: f32, cy: f32, hx: f32, hy: f32, radius: f32, blur: f32, c: Color) {
        self.shape(cx, cy, hx + blur, hy + blur, radius + blur, c, |d| smooth(0.0, 2.0 * blur, -d));
    }

    pub fn disc(&mut self, cx: f32, cy: f32, r: f32, c: Color) {
        self.fill(cx, cy, r, r, r, c);
    }

    /// An outline of the given width just inside the edge.
    #[allow(clippy::too_many_arguments)]
    pub fn stroke(&mut self, cx: f32, cy: f32, hx: f32, hy: f32, radius: f32, width: f32, c: Color) {
        self.shape(cx, cy, hx, hy, radius, c, |d| 0.5 + width * 0.5 - (d + width * 0.5).abs());
    }

    /// Text or a symbol with its top left at `x, y`, snapped to whole pixels.
    pub fn mask(&mut self, m: &Mask, x: f32, y: f32, c: Color) {
        let (x, y) = (x.round() as i32, y.round() as i32);
        for (j, row) in m.a8.chunks_exact(m.w.max(1) as usize).enumerate() {
            for (i, a) in row.iter().enumerate().filter(|(_, a)| **a > 0) {
                let (px, py) = (x + i as i32, y + j as i32);
                if px >= 0 && py >= 0 && (px as usize) < self.w && (py as usize) < self.h {
                    self.over(px as usize, py as usize, c, *a as f32 / 255.0);
                }
            }
        }
    }

    /// An `n` x `n` picture, premultiplied BGRA, with its top left at `x, y`.
    pub fn picture(&mut self, px: &[u8], n: usize, x: usize, y: usize) {
        for (j, row) in px.as_chunks::<4>().0.chunks_exact(n.max(1)).enumerate() {
            for (i, s) in row.iter().enumerate().filter(|(i, s)| s[3] > 0 && x + i < self.w && y + j < self.h) {
                let through = 255 - s[3] as u32;
                let d = &mut self.px[(y + j) * self.w + x + i];
                for (d, s) in d.iter_mut().zip(s) {
                    *d = s.saturating_add((*d as u32 * through / 255) as u8);
                }
            }
        }
    }

    pub fn mask_centered(&mut self, m: &Mask, cx: f32, cy: f32, c: Color) {
        let (x, y) = m.optical_at(cx, cy);
        self.mask(m, x, y, c);
    }

    /// Places a label with its cap height centred vertically on `cy`.
    pub fn mask_cap(&mut self, m: &Mask, x: f32, cy: f32, c: Color) {
        self.mask(m, x, m.cap_top(cy), c);
    }

    pub fn pill(&mut self, x0: f32, x1: f32, inset: f32, c: Color, on: f32) {
        let hy = self.h as f32 * 0.5 - inset;
        self.fill((x0 + x1) * 0.5, self.h as f32 * 0.5, (x1 - x0) * 0.5, hy, hy, alpha(c, on));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfx::WHITE;

    #[test]
    fn stays_inside_and_blends() {
        let mut px = vec![[0u8; 4]; 20 * 10];
        let mut p = Paper { px: &mut px, w: 20, h: 10 };
        p.wash(0, 99, [0.0, 0.0, 0.0, 0.5]);
        // Everything hangs over an edge.
        p.fill(0.0, 5.0, 4.0, 40.0, 2.0, WHITE);
        p.stroke(20.0, 10.0, 6.0, 6.0, 3.0, 1.0, WHITE);
        p.mask(&Mask { w: 3, h: 2, cap_center: 1.0, ink_cx: 1.5, ink_cy: 1.0, a8: &[255; 6] }, 18.0, -1.0, alpha(WHITE, 0.5));
        assert_eq!(px[5 * 20], [255; 4]);
        assert_eq!(px[5 * 20 + 8], [0, 0, 0, 128]);
        assert_eq!(px[19], [128, 128, 128, 192]);
    }

    #[test]
    fn repainting_leaves_nothing_behind() {
        use windows::Win32::System::Threading::{GetCurrentProcess, GetGuiResources, GR_GDIOBJECTS};
        use windows::core::w;
        unsafe {
            let hwnd = CreateWindowExW(WS_EX_LAYERED | WS_EX_TOOLWINDOW, w!("STATIC"), None, WS_POPUP, 0, 0, 0, 0, None, None, None, None).unwrap();
            let at = RECT { left: 0, top: 0, right: 600, bottom: 30 };
            let paint = || paint(hwnd, at, |p| p.fill(300.0, 15.0, 100.0, 10.0, 10.0, WHITE)).unwrap();
            paint();
            let before = GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS);
            (0..300).for_each(|_| paint());
            assert_eq!(GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS), before);
            DestroyWindow(hwnd).unwrap();
        }
    }
}
