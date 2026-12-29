//! Direct3D 11 + DirectComposition renderer.
//!
//! One device on the adapter that drives the primary display (the iGPU on hybrid laptops, so the
//! discrete GPU can stay asleep), one shader file, no Direct2D. Each window owns a `Surface`.
//!
//! A graphics driver costs far more memory than everything else here together, so the device only
//! exists while something moves. `Gpu::sleep` lets go of it; the compositor keeps showing the last
//! frame of every `Surface`. `Gpu::wake` brings it back in about a frame, which is why nothing
//! outside this file may hold on to a GPU object: `Tex` and `Icon` are places, not textures.

use crate::icons::SIZE as ICON;
use crate::tiles;
use std::cell::{Cell, RefCell};
use std::mem::size_of;
use std::ops::Deref;
use std::rc::{Rc, Weak};
use windows::core::{Interface, Result, PCSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTOPRIMARY};

macro_rules! cso {
    ($n:literal) => {
        include_bytes!(concat!(env!("OUT_DIR"), "/", $n, ".cso"))
    };
}

pub const MAX_SHAPES: usize = 24;
const MAX_CELLS: usize = 256;

#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct Shape {
    pub cx: f32,
    pub cy: f32,
    pub hx: f32,
    pub hy: f32,
    pub radius: f32,
    /// 0 = clear glass, 1 = solid white (an active toggle).
    pub fill: f32,
    /// Brightening for hover / press.
    pub lift: f32,
    pub opacity: f32,
}

/// Optical settings shared by all shapes of one surface.
#[derive(Clone, Copy)]
pub struct Optics {
    pub scale: f32,
    pub goo: f32,
    pub frost: f32,
    pub refraction: f32,
    pub bevel: f32,
    pub tint: f32,
    pub opacity: f32,
    pub shadow: f32,
}

#[repr(C)]
struct GlassCb {
    size: [f32; 2],
    scale: f32,
    goo: f32,
    frost: f32,
    refraction: f32,
    bevel: f32,
    tint: f32,
    opacity: f32,
    shadow: f32,
    luma: f32,
    light: f32,
    shapes: [Shape; MAX_SHAPES],
    cells: [[u32; 4]; MAX_CELLS],
}

pub type Color = [f32; 4];
pub const WHITE: Color = [1.0, 1.0, 1.0, 1.0];

pub fn alpha(c: Color, a: f32) -> Color {
    [c[0], c[1], c[2], c[3] * a]
}

#[derive(Clone, Copy, PartialEq)]
#[repr(u32)]
pub enum Kind {
    Fill = 0,
    Mask = 1,
    Image = 2,
    Stroke = 3,
    Soft = 4,
    /// Downward-pointing triangle (label tail).
    Tip = 5,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Inst {
    a: [f32; 4],
    b: [f32; 4],
    c: [f32; 4],
    d: [f32; 4],
    e: [f32; 4],
}

/// Where a picture sits in one of the two shared textures. Plain data, so it outlives the device.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Tex {
    uv: [f32; 4],
    slice: f32,
    pub w: f32,
    pub h: f32,
}

impl Tex {
    /// Not in a texture, but with the size it will have.
    pub fn sized(w: u32, h: u32) -> Self {
        Self { w: w as f32, h: h as f32, ..Self::default() }
    }
}

/// Where an icon's pixels come from whenever the device has to be filled again.
pub enum Source {
    Tile(String, bool),
    /// Album art: premultiplied BGRA.
    Pixels(Vec<u8>),
}

/// A picture with a slot in the icon array for as long as something refers to it.
pub struct Icon {
    tex: Tex,
    from: Source,
}

impl Deref for Icon {
    type Target = Tex;
    fn deref(&self) -> &Tex {
        &self.tex
    }
}

/// A frame's worth of 2D draws, in painter's order.
#[derive(Default)]
pub struct Quads {
    inst: Vec<Inst>,
}

impl Quads {
    pub fn clear(&mut self) {
        self.inst.clear();
    }

    #[allow(clippy::too_many_arguments)]
    pub fn push(&mut self, kind: Kind, cx: f32, cy: f32, hx: f32, hy: f32, radius: f32, stroke: f32, angle: f32, color: Color, tex: Option<&Tex>) {
        if color[3] <= 0.002 {
            return;
        }
        let (s, c) = if angle == 0.0 { (0.0, 1.0) } else { angle.sin_cos() };
        let t = tex.copied().unwrap_or_default();
        self.inst.push(Inst {
            a: [cx, cy, hx, hy],
            b: [c, s, radius.min(hx).min(hy), stroke],
            c: color,
            d: t.uv,
            e: [kind as u32 as f32, t.slice, 0.0, 0.0],
        });
    }

    pub fn fill(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, color: Color) {
        self.push(Kind::Fill, x + w * 0.5, y + h * 0.5, w * 0.5, h * 0.5, radius, 0.0, 0.0, color, None);
    }

    pub fn disc(&mut self, cx: f32, cy: f32, r: f32, color: Color) {
        self.push(Kind::Fill, cx, cy, r, r, r, 0.0, 0.0, color, None);
    }

    /// The same shape bounds as the glass pass, using ordinary solid quads.
    pub fn flat_background(&mut self, shapes: &[Shape], scale: f32, opacity: f32, base: Color, accent: Color, ink: Color) -> usize {
        let content = self.inst.len();
        for s in shapes {
            let (x, y, w, h) = (s.cx - s.hx, s.cy - s.hy, s.hx * 2.0, s.hy * 2.0);
            let a = opacity * s.opacity;
            self.fill(x, y, w, h, s.radius.min(5.0 * scale), alpha(base, a));
            self.fill(x, y, w, h, s.radius.min(5.0 * scale), alpha(accent, a * s.fill * 0.45));
            self.fill(x, y, w, h, s.radius.min(5.0 * scale), alpha(ink, a * s.lift * 0.12));
            self.push(Kind::Stroke, s.cx, s.cy, s.hx, s.hy, s.radius.min(5.0 * scale), 1.0, 0.0, alpha(ink, a * 0.10), None);
        }
        self.inst.rotate_left(content);
        content
    }

    pub fn remove_background(&mut self, content: usize) {
        self.inst.rotate_right(content);
        self.inst.truncate(content);
    }

    /// Alpha mask (text, glyph icons) with its top-left at `x, y`, snapped to whole pixels.
    pub fn mask(&mut self, t: &Tex, x: f32, y: f32, color: Color) {
        let (x, y) = (x.round(), y.round());
        self.push(Kind::Mask, x + t.w * 0.5, y + t.h * 0.5, t.w * 0.5, t.h * 0.5, 0.0, 0.0, 0.0, color, Some(t));
    }

    pub fn mask_centered(&mut self, t: &Tex, cx: f32, cy: f32, color: Color) {
        self.mask(t, cx - t.w * 0.5, cy - t.h * 0.5, color);
    }

    /// Centred mask with a free scale, used while something is animating.
    pub fn mask_scaled(&mut self, t: &Tex, cx: f32, cy: f32, k: f32, color: Color) {
        if (k - 1.0).abs() < 0.004 {
            self.mask_centered(t, cx, cy, color);
        } else {
            self.push(Kind::Mask, cx, cy, t.w * 0.5 * k, t.h * 0.5 * k, 0.0, 0.0, 0.0, color, Some(t));
        }
    }

    pub fn image(&mut self, t: &Tex, cx: f32, cy: f32, hx: f32, hy: f32, radius: f32, a: f32) {
        self.push(Kind::Image, cx, cy, hx, hy, radius, 0.0, 0.0, [1.0, 1.0, 1.0, a], Some(t));
    }
}

pub struct Gpu {
    pub dcomp: IDCompositionDesktopDevice,
    live: Option<Live>,
    slots: RefCell<Vec<Weak<Icon>>>,
    shelf: Cell<Shelf>,
}

/// Everything that goes away with the device.
pub struct Live {
    pub dev: ID3D11Device,
    pub ctx: ID3D11DeviceContext,
    pub output: IDXGIOutput1,
    media: IDXGIFactoryMedia,
    vs_full: ID3D11VertexShader,
    ps_down: ID3D11PixelShader,
    ps_blur: ID3D11PixelShader,
    vs_glass: ID3D11VertexShader,
    ps_glass: ID3D11PixelShader,
    vs_quad: ID3D11VertexShader,
    ps_quad: ID3D11PixelShader,
    layout: ID3D11InputLayout,
    /// Glass settings; blur steps and the view size share the small one.
    cb: ID3D11Buffer,
    small: ID3D11Buffer,
    vb: ID3D11Buffer,
    /// Last values uploaded to `small`, to skip redundant Map/Unmap calls.
    small_val: Cell<[f32; 4]>,
    /// Cached cell list and glass constant buffer state, to skip redundant work when shapes stay put.
    glass_cache: RefCell<GlassCache>,
    /// Reusable staging texture for `Gpu::luma`, avoiding CreateTexture2D/drop churn.
    luma_stage: RefCell<Option<(ID3D11Texture2D, u32, u32)>>,
    /// The icon array and how many slices it has.
    icons: RefCell<Option<(ID3D11Texture2D, ID3D11ShaderResourceView, usize)>>,
    /// Some icon still lacks its smaller versions.
    unshrunk: Cell<bool>,
    masks: RefCell<Option<ID3D11Texture2D>>,
}

struct GlassCache {
    size: [u32; 2],
    optics: [u32; 8],
    luma_light: [u32; 2],
    len: usize,
    shapes: [[u32; 8]; MAX_SHAPES],
    cells: [[u32; 4]; MAX_CELLS],
    n_cells: usize,
    valid: bool,
}

impl Default for GlassCache {
    fn default() -> Self {
        Self { size: [0; 2], optics: [0; 8], luma_light: [0; 2], len: 0, shapes: [[0; 8]; MAX_SHAPES], cells: [[0; 4]; MAX_CELLS], n_cells: 0, valid: false }
    }
}

fn shape_bits(s: &Shape) -> [u32; 8] {
    [s.cx.to_bits(), s.cy.to_bits(), s.hx.to_bits(), s.hy.to_bits(), s.radius.to_bits(), s.fill.to_bits(), s.lift.to_bits(), s.opacity.to_bits()]
}

fn optics_bits(o: &Optics) -> [u32; 8] {
    [o.scale.to_bits(), o.goo.to_bits(), o.frost.to_bits(), o.refraction.to_bits(), o.bevel.to_bits(), o.tint.to_bits(), o.opacity.to_bits(), o.shadow.to_bits()]
}

/// Text and symbols are packed left to right in rows into one texture.
#[derive(Clone, Copy)]
struct Shelf {
    x: u32,
    y: u32,
    row: u32,
    height: u32,
    /// Something did not fit; everything has to be placed afresh.
    full: bool,
    /// Goes up whenever earlier places stop being valid.
    age: u32,
}

const SHELF_W: u32 = 1024;
/// Icon slices are allocated in steps of this many.
const SLICES: usize = 16;

const MAX_QUADS: usize = 512;

impl Gpu {
    /// Needs no graphics device yet; the first `wake` creates it.
    pub fn new() -> Result<Self> {
        // Composition without a device of our own: what is on screen survives losing ours.
        let dcomp = unsafe { DCompositionCreateDevice2(None)? };
        Ok(Self { dcomp, live: None, slots: RefCell::default(), shelf: Cell::new(Shelf { x: 0, y: 0, row: 0, height: 256, full: false, age: 1 }) })
    }

    pub fn live(&self) -> Result<&Live> {
        self.live.as_ref().ok_or_else(|| DXGI_ERROR_DEVICE_REMOVED.into())
    }

    pub fn awake(&self) -> bool {
        self.live.is_some()
    }

    /// Creates the device and puts every icon in use back into it. Returns true if it was asleep.
    pub fn wake(&mut self) -> Result<bool> {
        if self.live.is_some() {
            return Ok(false);
        }
        self.live = Some(Live::new()?);
        self.fresh_shelf(false);
        self.fill_icons()?;
        Ok(true)
    }

    /// Lets go of the device and with it the driver's memory. Surfaces have to go first.
    pub fn sleep(&mut self) {
        if let Some(l) = self.live.take() {
            unsafe {
                l.ctx.ClearState();
                l.ctx.Flush();
            }
        }
    }

    pub fn lost(&self) -> bool {
        self.live.as_ref().is_some_and(|l| unsafe { l.dev.GetDeviceRemovedReason().is_err() })
    }

    // ---------------------------------------------------------------- pictures

    /// Gives a picture a slot; it is freed when the last reference goes.
    pub fn icon(&self, from: Source) -> Rc<Icon> {
        let mut slots = self.slots.borrow_mut();
        let i = slots.iter().position(|s| s.strong_count() == 0).unwrap_or(slots.len());
        let n = ICON as f32;
        let icon = Rc::new(Icon { tex: Tex { uv: [0.0, 0.0, 1.0, 1.0], slice: i as f32, w: n, h: n }, from });
        if i == slots.len() {
            slots.push(Rc::downgrade(&icon));
        } else {
            slots[i] = Rc::downgrade(&icon);
        }
        drop(slots);
        if let Some(l) = &self.live {
            let room = l.icons.borrow().as_ref().map_or(0, |a| a.2);
            if i >= room {
                let _ = self.fill_icons();
            } else {
                l.put_icon(i, &icon.from);
            }
        }
        icon
    }

    /// (Re)creates the icon array with room for every slot and uploads all of them.
    fn fill_icons(&self) -> Result<()> {
        let l = self.live()?;
        let mut slots = self.slots.borrow_mut();
        while slots.last().is_some_and(|s| s.strong_count() == 0) {
            slots.pop();
        }
        let n = slots.len().max(1).next_multiple_of(SLICES);
        l.new_icons(n)?;
        for (i, s) in slots.iter().enumerate() {
            if let Some(icon) = s.upgrade() {
                l.put_icon(i, &icon.from);
            }
        }
        Ok(())
    }

    /// Which generation of places is valid; a `Tex` from an older one has to be placed again.
    pub fn age(&self) -> u32 {
        self.shelf.get().age
    }

    /// True if a mask did not fit since the last `fresh_shelf`, so the frame has to be redone.
    pub fn crowded(&self) -> bool {
        self.shelf.get().full
    }

    /// Forgets all masks, optionally making room for twice as many.
    pub fn fresh_shelf(&self, grow: bool) {
        let s = self.shelf.get();
        let height = if grow { (s.height * 2).min(4096) } else { s.height };
        self.shelf.set(Shelf { x: 0, y: 0, row: 0, height, full: false, age: s.age + 1 });
        if let Some(l) = &self.live {
            l.masks.replace(None); // no leftovers between the new ones
        }
    }

    /// Places an 8-bit coverage mask. `None` when there is no room or no device.
    pub fn mask(&self, w: u32, h: u32, a8: &[u8]) -> Option<Tex> {
        let l = self.live.as_ref()?;
        let mut s = self.shelf.get();
        if s.x + w > SHELF_W {
            (s.x, s.y, s.row) = (0, s.y + s.row, 0);
        }
        if w > SHELF_W || s.y + h > s.height {
            self.shelf.set(Shelf { full: w <= SHELF_W && h <= 4096, ..s });
            return None;
        }
        l.put_mask(s.height, (s.x, s.y, w, h), a8).ok()?;
        let (tw, th) = (SHELF_W as f32, s.height as f32);
        let tex = Tex { uv: [s.x as f32 / tw, s.y as f32 / th, (s.x + w) as f32 / tw, (s.y + h) as f32 / th], slice: 0.0, w: w as f32, h: h as f32 };
        // A pixel of space, so that scaled symbols do not pick up their neighbours.
        s.x += w + 1;
        s.row = s.row.max(h + 1);
        self.shelf.set(s);
        Some(tex)
    }

    // ----------------------------------------------------------------- drawing

    /// Rebuilds the quarter-resolution blur from the sharp backdrop.
    pub fn blur(&self, b: &Panes, passes: u32) -> Result<()> {
        let l = self.live()?;
        unsafe {
            let step = |ps, dst: &Target, src: &Target, dir: [f32; 2]| -> Result<()> {
                l.upload_small([1.0 / src.w as f32, 1.0 / src.h as f32, dir[0], dir[1]])?;
                l.bind_target(&dst.rtv, dst.w, dst.h);
                l.fullscreen(ps, &[Some(src.srv.clone())]);
                Ok(())
            };
            step(&l.ps_down, &b.a, &b.sharp, [0.0; 2])?;
            for i in 0..passes {
                let r = 1.0 + i as f32 * 0.75;
                step(&l.ps_blur, &b.b, &b.a, [r, 0.0])?;
                step(&l.ps_blur, &b.a, &b.b, [0.0, r])?;
            }
        }
        Ok(())
    }

    /// Draws glass shapes and then quads into `rtv`.
    fn paint(&self, rtv: &ID3D11RenderTargetView, w: u32, h: u32, back: Option<&Backdrop>, optics: &Optics, shapes: &[Shape], quads: &Quads) -> Result<()> {
        let l = self.live()?;
        l.shrink_icons();
        unsafe {
            l.bind_target(rtv, w, h);
            l.ctx.ClearRenderTargetView(rtv, &[0.0; 4]);
            if let (Some((b, p)), false) = (back.and_then(|b| Some((b, b.panes.as_ref()?))), shapes.is_empty()) {
                let shapes = &shapes[..shapes.len().min(MAX_SHAPES)];
                let luma_v = (b.luma.0 + b.luma.1) * 0.5;
                let light_v = b.light() as u32 as f32;
                let obits = optics_bits(optics);
                let lbits = [luma_v.to_bits(), light_v.to_bits()];
                let mut cache = l.glass_cache.borrow_mut();
                let same_geom = cache.valid
                    && cache.size == [w, h]
                    && cache.optics == obits
                    && cache.len == shapes.len()
                    && shapes.iter().enumerate().all(|(i, s)| cache.shapes[i] == shape_bits(s));
                let n = if same_geom {
                    cache.n_cells
                } else {
                    let n = cells(shapes, optics, w, h, &mut cache.cells);
                    cache.size = [w, h];
                    cache.optics = obits;
                    cache.len = shapes.len();
                    for (i, s) in shapes.iter().enumerate() {
                        cache.shapes[i] = shape_bits(s);
                    }
                    cache.n_cells = n;
                    n
                };
                if !same_geom || cache.luma_light != lbits {
                    cache.luma_light = lbits;
                    cache.valid = true;
                    let mut cb = GlassCb {
                        size: [w as f32, h as f32],
                        scale: optics.scale,
                        goo: optics.goo,
                        frost: optics.frost,
                        refraction: optics.refraction,
                        bevel: optics.bevel.max(1.0),
                        tint: optics.tint,
                        opacity: optics.opacity,
                        shadow: optics.shadow,
                        luma: luma_v,
                        light: light_v,
                        shapes: [Shape::default(); MAX_SHAPES],
                        cells: [[0; 4]; MAX_CELLS],
                    };
                    cb.shapes[..shapes.len()].copy_from_slice(shapes);
                    cb.cells[..n].copy_from_slice(&cache.cells[..n]);
                    // Cells beyond the last one in use are never read.
                    let used = std::mem::offset_of!(GlassCb, cells) + n * 16;
                    l.upload(&l.cb, std::slice::from_raw_parts((&raw const cb).cast::<u8>(), used))?;
                }
                drop(cache);
                l.ctx.IASetInputLayout(None);
                l.ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
                l.ctx.VSSetShader(&l.vs_glass, None);
                l.ctx.PSSetShader(&l.ps_glass, None);
                l.ctx.PSSetShaderResources(0, Some(&[Some(p.sharp.srv.clone()), Some(p.a.srv.clone())]));
                l.ctx.DrawInstanced(4, n as u32, 0, 0);
            }
            let n = quads.inst.len().min(MAX_QUADS);
            if n > 0 {
                l.upload(&l.vb, &quads.inst[..n])?;
                l.upload_small([w as f32, h as f32, 0.0, 0.0])?;
                l.ctx.IASetInputLayout(&l.layout);
                l.ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
                l.ctx.VSSetShader(&l.vs_quad, None);
                l.ctx.PSSetShader(&l.ps_quad, None);
                l.ctx.DrawInstanced(4, n as u32, 0, 0);
            }
        }
        Ok(())
    }

    /// Mean luminance of the left and right halves of a small target. Stalls briefly; call rarely.
    pub fn luma(&self, t: &Target) -> Result<(f32, f32)> {
        let l = self.live()?;
        unsafe {
            let mut stage = l.luma_stage.borrow_mut();
            let need_new = stage.as_ref().is_none_or(|(_, sw, sh)| *sw != t.w || *sh != t.h);
            if need_new {
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                t.tex.GetDesc(&mut desc);
                desc.Usage = D3D11_USAGE_STAGING;
                desc.BindFlags = 0;
                desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                let mut s = None;
                l.dev.CreateTexture2D(&desc, None, Some(&mut s))?;
                *stage = Some((s.unwrap(), t.w, t.h));
            }
            let s = &stage.as_ref().unwrap().0;
            l.ctx.CopyResource(s, &t.tex);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            l.ctx.Map(s, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
            let (w, h) = (t.w as usize, t.h as usize);
            let mid = w.div_ceil(2);
            let mut sum = [0u64; 2];
            let base = m.pData.cast::<u8>();
            let pitch = m.RowPitch as usize;
            // Fixed-point BT.709 weights scaled by 65536 (sum = 65536): avoids float conversions per pixel.
            for y in 0..h {
                let row = std::slice::from_raw_parts(base.add(y * pitch), w * 4);
                let (left, right) = row.split_at(mid * 4);
                let mut sl = 0u64;
                for p in left.as_chunks::<4>().0 {
                    sl += p[2] as u64 * 13933 + p[1] as u64 * 46871 + p[0] as u64 * 4732;
                }
                let mut sr = 0u64;
                for p in right.as_chunks::<4>().0 {
                    sr += p[2] as u64 * 13933 + p[1] as u64 * 46871 + p[0] as u64 * 4732;
                }
                sum[0] += sl;
                sum[1] += sr;
            }
            l.ctx.Unmap(s, 0);
            let n = (w * h) as f64 * 0.5 * 255.0 * 65536.0;
            Ok(((sum[0] as f64 / n) as f32, (sum[1] as f64 / n) as f32))
        }
    }

    /// Reads a render target from row `top` down as tightly packed BGRA.
    pub fn read(&self, t: &Target, top: u32) -> Result<(Vec<u8>, usize, usize)> {
        let l = self.live()?;
        unsafe {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            t.tex.GetDesc(&mut desc);
            desc.Height = t.h - top;
            desc.Usage = D3D11_USAGE_STAGING;
            desc.BindFlags = 0;
            desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            let mut s = None;
            l.dev.CreateTexture2D(&desc, None, Some(&mut s))?;
            let s = s.unwrap();
            l.ctx.CopySubresourceRegion(&s, 0, 0, 0, 0, &t.tex, 0, Some(&D3D11_BOX { left: 0, top, front: 0, right: t.w, bottom: t.h, back: 1 }));
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            l.ctx.Map(&s, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
            let (w, h) = (t.w as usize, desc.Height as usize);
            let mut out = Vec::with_capacity(w * h * 4);
            for y in 0..h {
                out.extend_from_slice(std::slice::from_raw_parts(m.pData.cast::<u8>().add(y * m.RowPitch as usize), w * 4));
            }
            l.ctx.Unmap(&s, 0);
            Ok((out, w, h))
        }
    }
}

/// Splits the area that glass or its shadow can touch into cells and notes which shapes each one
/// has to look at. The shader is the expensive part, so it should do nothing that cannot show.
fn cells(shapes: &[Shape], o: &Optics, w: u32, h: u32, out: &mut [[u32; 4]; MAX_CELLS]) -> usize {
    let blend = o.goo.max(0.0);
    let reach = 26.0 * o.scale + 2.0 * blend + 1.0;
    let mut size = (40.0 * o.scale).ceil(); // whole pixels, or the count below is off
    let all = shapes.iter().filter(|s| s.opacity > 0.001).fold([f32::MAX, f32::MAX, 0.0, 0.0], |r: [f32; 4], s| {
        [r[0].min(s.cx - s.hx - reach), r[1].min(s.cy - s.hy - reach), r[2].max(s.cx + s.hx + reach), r[3].max(s.cy + s.hy + reach)]
    });
    let (l, t, r, b) = (all[0].max(0.0).floor(), all[1].max(0.0).floor(), all[2].min(w as f32).ceil(), all[3].min(h as f32).ceil());
    if r <= l || b <= t {
        return 0;
    }
    // One shape needs no telling apart, and very large surfaces get larger cells.
    if shapes.len() == 1 {
        size = f32::MAX;
    }
    while ((r - l) / size).ceil() * ((b - t) / size).ceil() > MAX_CELLS as f32 {
        size = (size * 1.25).ceil();
    }
    let mut active = [(0u32, 0.0f32, 0.0f32, 0.0f32, 0.0f32); MAX_SHAPES];
    let mut n_active = 0usize;
    for (i, s) in shapes.iter().enumerate() {
        if s.opacity > 0.001 {
            active[n_active] = (1u32 << i, s.cx - s.hx, s.cy - s.hy, s.cx + s.hx, s.cy + s.hy);
            n_active += 1;
        }
    }
    if n_active == 0 {
        return 0;
    }
    let active = &active[..n_active];
    let reach_sq = reach * reach;
    let mut n = 0;
    let mut y = t;
    while y < b {
        let y2 = (y + size).min(b).floor();
        let mut x = l;
        let mut left: Option<usize> = None;
        while x < r {
            let x2 = (x + size).min(r).floor();
            let mut mask = 0u32;
            for &(bit, sl, st, sr, sb) in active {
                let dx = (sl - x2).max(x - sr).max(0.0);
                let dy = (st - y2).max(y - sb).max(0.0);
                if dx * dx + dy * dy <= reach_sq {
                    mask |= bit;
                }
            }
            match left {
                // Neighbours that need the same shapes become one.
                Some(i) if out[i][3] == mask => out[i][2] = x2 as u32 | (y2 as u32) << 16,
                _ if mask != 0 => {
                    out[n] = [x as u32, y as u32, x2 as u32 | (y2 as u32) << 16, mask];
                    left = Some(n);
                    n += 1;
                }
                _ => left = None,
            }
            x = x2;
        }
        y = y2;
    }
    n
}

impl Live {
    fn new() -> Result<Self> {
        unsafe {
            let factory: IDXGIFactory2 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
            let (adapter, output) = primary_output(&factory)?;
            let mut dev = None;
            let mut ctx = None;
            // Everything runs on the UI thread, so skip the driver's worker threads and locks.
            let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT
                | D3D11_CREATE_DEVICE_SINGLETHREADED
                | D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS;
            let levels = [D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0];
            D3D11CreateDevice(&adapter, D3D_DRIVER_TYPE_UNKNOWN, HMODULE::default(), flags, Some(&levels), D3D11_SDK_VERSION, Some(&mut dev), None, Some(&mut ctx))?;
            let (dev, ctx) = (dev.unwrap(), ctx.unwrap());
            dev.cast::<IDXGIDevice1>()?.SetMaximumFrameLatency(1)?;

            let ps = |code: &[u8]| -> Result<ID3D11PixelShader> {
                let mut s = None;
                dev.CreatePixelShader(code, None, Some(&mut s))?;
                Ok(s.unwrap())
            };
            let vs = |code: &[u8]| -> Result<ID3D11VertexShader> {
                let mut s = None;
                dev.CreateVertexShader(code, None, Some(&mut s))?;
                Ok(s.unwrap())
            };
            let elem = |i: u32, n: &std::ffi::CStr| D3D11_INPUT_ELEMENT_DESC {
                SemanticName: PCSTR(n.as_ptr().cast()),
                SemanticIndex: 0,
                Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                InputSlot: 0,
                AlignedByteOffset: i * 16,
                InputSlotClass: D3D11_INPUT_PER_INSTANCE_DATA,
                InstanceDataStepRate: 1,
            };
            let elems = [elem(0, c"A"), elem(1, c"B"), elem(2, c"C"), elem(3, c"D"), elem(4, c"E")];
            let mut layout = None;
            dev.CreateInputLayout(&elems, cso!("vs_quad"), Some(&mut layout))?;

            let buffer = |bytes: usize, bind: D3D11_BIND_FLAG| -> Result<ID3D11Buffer> {
                let desc = D3D11_BUFFER_DESC {
                    ByteWidth: bytes as u32,
                    Usage: D3D11_USAGE_DYNAMIC,
                    BindFlags: bind.0 as u32,
                    CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                    ..Default::default()
                };
                let mut b = None;
                dev.CreateBuffer(&desc, None, Some(&mut b))?;
                Ok(b.unwrap())
            };
            let cb = buffer(size_of::<GlassCb>().next_multiple_of(16), D3D11_BIND_CONSTANT_BUFFER)?;
            let small = buffer(16, D3D11_BIND_CONSTANT_BUFFER)?;
            let vb = buffer(size_of::<Inst>() * MAX_QUADS, D3D11_BIND_VERTEX_BUFFER)?;

            // Everything that never changes is bound once: premultiplied "over" blending, one
            // trilinear clamp sampler, scissoring and the buffers.
            let mut bd = D3D11_BLEND_DESC::default();
            bd.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
                BlendEnable: true.into(),
                SrcBlend: D3D11_BLEND_ONE,
                DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOp: D3D11_BLEND_OP_ADD,
                SrcBlendAlpha: D3D11_BLEND_ONE,
                DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOpAlpha: D3D11_BLEND_OP_ADD,
                RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
            };
            let mut blend = None;
            dev.CreateBlendState(&bd, Some(&mut blend))?;
            ctx.OMSetBlendState(blend.as_ref(), None, u32::MAX);
            let sd = D3D11_SAMPLER_DESC {
                Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                MaxLOD: D3D11_FLOAT32_MAX,
                ..Default::default()
            };
            let mut samp = None;
            dev.CreateSamplerState(&sd, Some(&mut samp))?;
            ctx.PSSetSamplers(0, Some(&[samp]));
            let rd = D3D11_RASTERIZER_DESC { FillMode: D3D11_FILL_SOLID, CullMode: D3D11_CULL_NONE, DepthClipEnable: true.into(), ScissorEnable: true.into(), ..Default::default() };
            let mut raster = None;
            dev.CreateRasterizerState(&rd, Some(&mut raster))?;
            ctx.RSSetState(raster.as_ref());
            ctx.VSSetConstantBuffers(0, Some(&[Some(small.clone()), Some(cb.clone())]));
            ctx.PSSetConstantBuffers(0, Some(&[Some(small.clone()), Some(cb.clone())]));
            let (stride, offset) = (size_of::<Inst>() as u32, 0u32);
            ctx.IASetVertexBuffers(0, 1, Some(&Some(vb.clone())), Some(&stride), Some(&offset));

            Ok(Self {
                vs_full: vs(cso!("vs_full"))?,
                ps_down: ps(cso!("ps_down"))?,
                ps_blur: ps(cso!("ps_blur"))?,
                vs_glass: vs(cso!("vs_glass"))?,
                ps_glass: ps(cso!("ps_glass"))?,
                vs_quad: vs(cso!("vs_quad"))?,
                ps_quad: ps(cso!("ps_quad"))?,
                layout: layout.unwrap(),
                cb,
                small,
                vb,
                small_val: Cell::new([f32::NAN; 4]),
                glass_cache: RefCell::default(),
                luma_stage: RefCell::new(None),
                icons: RefCell::new(None),
                unshrunk: Cell::new(false),
                masks: RefCell::new(None),
                dev,
                ctx,
                media: factory.cast()?,
                output,
            })
        }
    }

    fn upload_small(&self, val: [f32; 4]) -> Result<()> {
        if self.small_val.get() != val {
            self.upload(&self.small, &val)?;
            self.small_val.set(val);
        }
        Ok(())
    }

    fn upload<T>(&self, buf: &ID3D11Buffer, data: &[T]) -> Result<()> {
        unsafe {
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx.Map(buf, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut m))?;
            std::ptr::copy_nonoverlapping(data.as_ptr().cast::<u8>(), m.pData.cast(), std::mem::size_of_val(data));
            self.ctx.Unmap(buf, 0);
        }
        Ok(())
    }

    fn texture(&self, desc: &D3D11_TEXTURE2D_DESC) -> Result<(ID3D11Texture2D, ID3D11ShaderResourceView)> {
        unsafe {
            let (mut tex, mut srv) = (None, None);
            self.dev.CreateTexture2D(desc, None, Some(&mut tex))?;
            let tex = tex.unwrap();
            self.dev.CreateShaderResourceView(&tex, None, Some(&mut srv))?;
            Ok((tex, srv.unwrap()))
        }
    }

    fn new_icons(&self, slices: usize) -> Result<()> {
        let (tex, srv) = self.texture(&D3D11_TEXTURE2D_DESC {
            Width: ICON as u32,
            Height: ICON as u32,
            MipLevels: 4, // down to 16 px, so magnification stays smooth
            ArraySize: slices as u32,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
            MiscFlags: D3D11_RESOURCE_MISC_GENERATE_MIPS.0 as u32,
            ..Default::default()
        })?;
        unsafe { self.ctx.PSSetShaderResources(2, Some(&[Some(srv.clone())])) };
        self.icons.replace(Some((tex, srv, slices)));
        Ok(())
    }

    fn put_icon(&self, slot: usize, from: &Source) {
        let read;
        let px = match from {
            Source::Pixels(p) => p,
            Source::Tile(path, clear) => {
                read = tiles::pixels(path, *clear).unwrap_or_default();
                &read
            }
        };
        if let (Some((tex, ..)), true) = (&*self.icons.borrow(), px.len() == ICON * ICON * 4) {
            unsafe { self.ctx.UpdateSubresource(tex, slot as u32 * 4, None::<*const D3D11_BOX>, px.as_ptr().cast(), ICON as u32 * 4, 0) };
            self.unshrunk.set(true);
        }
    }

    /// Builds the smaller versions of all icons if any of them is new.
    fn shrink_icons(&self) {
        if let (Some((_, srv, _)), true) = (&*self.icons.borrow(), self.unshrunk.take()) {
            unsafe { self.ctx.GenerateMips(srv) };
        }
    }

    fn put_mask(&self, height: u32, (x, y, w, h): (u32, u32, u32, u32), a8: &[u8]) -> Result<()> {
        let mut masks = self.masks.borrow_mut();
        if masks.is_none() {
            let Target { tex, srv, .. } = self.blank(SHELF_W, height, DXGI_FORMAT_R8_UNORM)?;
            unsafe { self.ctx.PSSetShaderResources(3, Some(&[Some(srv)])) };
            *masks = Some(tex);
        }
        let b = D3D11_BOX { left: x, top: y, front: 0, right: x + w, bottom: y + h, back: 1 };
        unsafe { self.ctx.UpdateSubresource(masks.as_ref().unwrap(), 0, Some(&b), a8.as_ptr().cast(), w, 0) };
        Ok(())
    }

    pub fn target(&self, w: u32, h: u32) -> Result<Target> {
        self.blank(w, h, DXGI_FORMAT_B8G8R8A8_UNORM)
    }

    /// A texture of zeros. Without the clearing it could show whatever was in that memory before.
    fn blank(&self, w: u32, h: u32, format: DXGI_FORMAT) -> Result<Target> {
        let (w, h) = (w.max(1), h.max(1));
        let (tex, srv) = self.texture(&D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
            ..Default::default()
        })?;
        let mut rtv = None;
        unsafe { self.dev.CreateRenderTargetView(&tex, None, Some(&mut rtv))? };
        let rtv = rtv.unwrap();
        unsafe { self.ctx.ClearRenderTargetView(&rtv, &[0.0; 4]) };
        Ok(Target { tex, srv, rtv, w, h })
    }

    unsafe fn scissor(&self, w: u32, h: u32) {
        self.ctx.RSSetScissorRects(Some(&[RECT { left: 0, top: 0, right: w as i32, bottom: h as i32 }]));
    }

    unsafe fn bind_target(&self, rtv: &ID3D11RenderTargetView, w: u32, h: u32) {
        // Unbind inputs first: the previous pass may have been writing to them.
        self.ctx.PSSetShaderResources(0, Some(&[None, None]));
        self.ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
        self.ctx.RSSetViewports(Some(&[D3D11_VIEWPORT { Width: w as f32, Height: h as f32, MaxDepth: 1.0, ..Default::default() }]));
        self.scissor(w, h);
    }

    unsafe fn fullscreen(&self, ps: &ID3D11PixelShader, srvs: &[Option<ID3D11ShaderResourceView>]) {
        self.ctx.IASetInputLayout(None);
        self.ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        self.ctx.VSSetShader(&self.vs_full, None);
        self.ctx.PSSetShader(ps, None);
        self.ctx.PSSetShaderResources(0, Some(srvs));
        self.ctx.Draw(3, 0);
    }
}

fn primary_output(factory: &IDXGIFactory2) -> Result<(IDXGIAdapter1, IDXGIOutput1)> {
    unsafe {
        let primary = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY);
        let mut first = None;
        for i in 0.. {
            let Ok(adapter) = factory.EnumAdapters1(i) else { break };
            for j in 0.. {
                let Ok(output) = adapter.EnumOutputs(j) else { break };
                let output: IDXGIOutput1 = output.cast()?;
                if output.GetDesc()?.Monitor == primary {
                    return Ok((adapter, output));
                }
                first.get_or_insert((adapter.clone(), output));
            }
        }
        first.ok_or_else(|| DXGI_ERROR_NOT_FOUND.into())
    }
}

pub struct Target {
    pub tex: ID3D11Texture2D,
    pub srv: ID3D11ShaderResourceView,
    pub rtv: ID3D11RenderTargetView,
    pub w: u32,
    pub h: u32,
}

/// A sharp copy of the screen plus a quarter-resolution blur of it.
pub struct Panes {
    pub sharp: Target,
    pub a: Target,
    b: Target,
}

/// What is behind a surface.
pub struct Backdrop {
    pub w: u32,
    pub h: u32,
    pub panes: Option<Panes>,
    /// Mean brightness of the left and right halves, 0..1.
    pub luma: (f32, f32),
    /// The sharp picture from some row down for when the device is gone, until there is a new one.
    pub rest: Option<(u32, u32, Vec<u8>)>,
}

impl Backdrop {
    pub fn new(w: u32, h: u32) -> Self {
        Self { w, h, panes: None, luma: (0.3, 0.3), rest: None }
    }

    /// Bright enough that the glass turns light and its contents dark.
    pub fn light(&self) -> bool {
        self.luma.0 + self.luma.1 > 1.24
    }

    /// The textures, created on first use.
    pub fn panes(&mut self, g: &Gpu) -> Result<&Panes> {
        if self.panes.is_none() {
            let (l, qw, qh) = (g.live()?, self.w.div_ceil(4), self.h.div_ceil(4));
            self.panes = Some(Panes { sharp: l.target(self.w, self.h)?, a: l.target(qw, qh)?, b: l.target(qw, qh)? });
        }
        Ok(self.panes.as_ref().unwrap())
    }

    /// Moves the picture out of the device. Only rows from `top` down will be needed again.
    fn stash(&mut self, g: &Gpu, top: u32, blur: u32) {
        if let (Some(p), None) = (self.panes.take(), &self.rest) {
            let top = top.min(self.h - 1);
            self.rest = g.read(&p.sharp, top).ok().map(|(px, w, h)| (top, blur, thin(&px, w, h)));
        }
    }

    /// Puts the picture back. Returns false if there is none, so a new one has to be taken.
    fn unstash(&mut self, g: &Gpu) -> bool {
        let Some((top, blur, px)) = &self.rest else { return false };
        let (w, h, top, blur) = (self.w, self.h, *top, *blur);
        let px = thicken(px, w as usize, (h - top) as usize);
        (|| -> Result<()> {
            let p = self.panes(g)?;
            let b = D3D11_BOX { left: 0, top, front: 0, right: w, bottom: h, back: 1 };
            unsafe { g.live()?.ctx.UpdateSubresource(&p.sharp.tex, 0, Some(&b), px.as_ptr().cast(), w * 4, 0) };
            g.blur(p, blur)
        })()
        .is_ok()
    }
}

/// Shrinks opaque BGRA to 3/8: full brightness, one colour for every 2x2 pixels.
fn thin(px: &[u8], w: usize, h: usize) -> Vec<u8> {
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let luma_len = w * h;
    let mut out = vec![0u8; luma_len + cw * ch * 2];
    let (luma_out, col_out) = out.split_at_mut(luma_len);
    for (dst, p) in luma_out.iter_mut().zip(px.as_chunks::<4>().0) {
        *dst = ((p[2] as u32 * 77 + p[1] as u32 * 150 + p[0] as u32 * 29 + 128) >> 8) as u8;
    }
    for y in 0..ch {
        let y0 = y * 2;
        let y1 = (y0 + 1).min(h - 1);
        let row0 = y0 * w;
        let row1 = y1 * w;
        let crow = &mut col_out[y * cw * 2..(y + 1) * cw * 2];
        for x in 0..cw {
            let x0 = x * 2;
            let x1 = (x0 + 1).min(w - 1);
            let a = (row0 + x0) * 4;
            let b = (row0 + x1) * 4;
            let c = (row1 + x0) * 4;
            let d = (row1 + x1) * 4;
            let sb = px[a] as i32 + px[b] as i32 + px[c] as i32 + px[d] as i32;
            let sg = px[a + 1] as i32 + px[b + 1] as i32 + px[c + 1] as i32 + px[d + 1] as i32;
            let sr = px[a + 2] as i32 + px[b + 2] as i32 + px[c + 2] as i32 + px[d + 2] as i32;
            let luma = (sr * 77 + sg * 150 + sb * 29) >> 8;
            crow[x * 2] = ((sb - luma) / 8 + 128).clamp(0, 255) as u8;
            crow[x * 2 + 1] = ((sr - luma) / 8 + 128).clamp(0, 255) as u8;
        }
    }
    out
}

/// The way back from `thin`.
fn thicken(v: &[u8], w: usize, h: usize) -> Vec<u8> {
    let (cw, (luma, colour)) = (w.div_ceil(2), v.split_at(w * h));
    let mut out = vec![0u8; w * h * 4];
    for y in 0..h {
        let lrow = &luma[y * w..(y + 1) * w];
        let crow = &colour[(y / 2 * cw) * 2..];
        let drow = &mut out[y * w * 4..(y + 1) * w * 4];
        for x in 0..w {
            let l = lrow[x] as i32;
            let c = (x / 2) * 2;
            let b = (crow[c] as i32 - 128) * 2;
            let r = (crow[c + 1] as i32 - 128) * 2;
            let g = -(r * 77 + b * 29) / 150;
            let d = &mut drow[x * 4..x * 4 + 4];
            d[0] = (l + b).clamp(0, 255) as u8;
            d[1] = (l + g).clamp(0, 255) as u8;
            d[2] = (l + r).clamp(0, 255) as u8;
            d[3] = 255;
        }
    }
    out
}

/// A copy of what was drawn: BGRA, width, height.
#[cfg(feature = "snapshot")]
pub type Shot = Option<(Vec<u8>, usize, usize)>;

/// A composition surface: the compositor holds on to its last frame whether or not we do.
struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// What a window shows, bound to it through DirectComposition.
pub struct Surface {
    live: RefCell<Option<(IDXGISwapChain1, ID3D11RenderTargetView)>>,
    handle: Handle,
    _target: IDCompositionTarget,
    pub root: IDCompositionVisual2,
    pub back: Option<Backdrop>,
    pub w: u32,
    pub h: u32,
    #[cfg(feature = "snapshot")]
    pub shot: RefCell<Shot>,
}

impl Surface {
    /// The colour for text and symbols on this surface's glass.
    pub fn ink(&self) -> Color {
        if self.back.as_ref().is_some_and(Backdrop::light) { [0.07, 0.07, 0.09, 1.0] } else { WHITE }
    }

    pub fn new(g: &Gpu, hwnd: HWND, w: u32, h: u32, glass: bool) -> Result<Self> {
        unsafe {
            const ALL_ACCESS: u32 = 3;
            let handle = Handle(DCompositionCreateSurfaceHandle(ALL_ACCESS, None)?);
            let target = g.dcomp.CreateTargetForHwnd(hwnd, true)?;
            let root = g.dcomp.CreateVisual()?;
            root.SetContent(&g.dcomp.CreateSurfaceFromHandle(handle.0)?)?;
            target.SetRoot(&root)?;
            g.dcomp.Commit()?;
            let back = glass.then(|| Backdrop::new(w, h));
            Ok(Self { live: RefCell::default(), handle, _target: target, root, back, w, h, #[cfg(feature = "snapshot")] shot: Default::default() })
        }
    }

    /// Prepares for the device going away. Glass is only ever drawn from row `top` down.
    pub fn sleep(&mut self, g: &Gpu, top: u32, blur: u32) {
        self.live.replace(None);
        if let Some(b) = &mut self.back {
            b.stash(g, top, blur);
        }
    }

    /// Drops everything that belongs to a device that is gone.
    pub fn forget(&mut self) {
        self.live.replace(None);
        if let Some(b) = &mut self.back {
            (b.panes, b.rest) = (None, None);
        }
    }

    /// Restores the backdrop on a new device. False if it needs a new picture of the screen.
    pub fn wake(&mut self, g: &Gpu) -> bool {
        self.back.as_mut().is_none_or(|b| b.unstash(g))
    }

    fn swap_chain(&self, l: &Live) -> Result<(IDXGISwapChain1, ID3D11RenderTargetView)> {
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: self.w,
            Height: self.h,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            ..Default::default()
        };
        unsafe {
            let swap = l.media.CreateSwapChainForCompositionSurfaceHandle(&l.dev, Some(self.handle.0), &desc, None)?;
            let buf: ID3D11Texture2D = swap.GetBuffer(0)?;
            let mut rtv = None;
            l.dev.CreateRenderTargetView(&buf, None, Some(&mut rtv))?;
            Ok((swap, rtv.unwrap()))
        }
    }

    pub fn draw(&self, g: &Gpu, optics: &Optics, shapes: &[Shape], quads: &Quads) -> Result<()> {
        let l = g.live()?;
        let mut live = self.live.borrow_mut();
        if live.is_none() {
            *live = Some(self.swap_chain(l)?);
        }
        let (swap, rtv) = live.as_ref().unwrap();
        g.paint(rtv, self.w, self.h, self.back.as_ref(), optics, shapes, quads)?;
        #[cfg(feature = "snapshot")]
        if !crate::snapshot::benching() {
            let t = l.target(self.w, self.h)?;
            unsafe { l.ctx.CopyResource(&t.tex, &swap.GetBuffer::<ID3D11Texture2D>(0)?) };
            self.shot.replace(Some(g.read(&t, 0)?));
        }
        unsafe { swap.Present(0, DXGI_PRESENT(0)).ok() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cells_cover_every_pixel_near_a_shape_once() {
        for scale in [1.0, 1.1, 1.25, 1.33, 1.75, 2.5] {
            cells_at(scale);
        }
    }

    fn cells_at(scale: f32) {
        let o = Optics { scale, goo: 20.0, frost: 0.0, refraction: 0.0, bevel: 1.0, tint: 0.0, opacity: 1.0, shadow: 0.0 };
        let shape = |cx, cy, hx, hy| Shape { cx, cy, hx, hy, opacity: 1.0, ..Default::default() };
        let shapes = [shape(100.3, 90.0, 40.0, 40.0), shape(330.0, 80.5, 95.0, 40.0), shape(260.0, 700.0, 250.0, 38.0), Shape { opacity: 0.0, ..shape(50.0, 400.0, 20.0, 20.0) }];
        let (w, h) = ((420.0 * scale) as u32, (720.0 * scale) as u32);
        for shapes in [&shapes[..], &shapes[..1], &shapes[3..]] {
            let mut out = [[0; 4]; MAX_CELLS];
            let n = cells(shapes, &o, w, h, &mut out);
            for y in (0..h).step_by(3) {
                for x in (0..w).step_by(3) {
                    let hit: Vec<_> = out[..n].iter().filter(|c| x >= c[0] && y >= c[1] && x < c[2] & 0xffff && y < c[2] >> 16).collect();
                    assert!(hit.len() < 2, "{x},{y} is drawn twice");
                    let mask = hit.first().map_or(0, |c| c[3]);
                    for (i, s) in shapes.iter().enumerate() {
                        let d = ((x as f32 - s.cx).abs() - s.hx).max(0.0).hypot(((y as f32 - s.cy).abs() - s.hy).max(0.0));
                        assert!(d > 26.0 * o.scale + 2.0 * o.goo || s.opacity == 0.0 || mask >> i & 1 == 1, "{x},{y} misses shape {i}");
                    }
                }
            }
        }
    }

    #[test]
    fn stashed_backdrops_come_back_nearly_the_same() {
        // Odd sizes on purpose; a smooth picture, as wallpapers are.
        let (w, h) = (63, 37);
        let px: Vec<u8> = (0..w * h).flat_map(|i| [(i % w * 4) as u8, (i / w * 6) as u8, (200 - i % w * 2) as u8, 255]).collect();
        let small = thin(&px, w, h);
        assert!(small.len() * 2 < px.len());
        let back = thicken(&small, w, h);
        assert_eq!(back.len(), px.len());
        let worst = px.iter().zip(&back).map(|(a, b)| a.abs_diff(*b)).max();
        assert!(worst <= Some(9), "{worst:?}");
    }
}
