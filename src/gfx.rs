//! Direct3D 11 + DirectComposition renderer.
//!
//! One device on the adapter that drives the primary display (the iGPU on hybrid laptops, so the
//! discrete GPU can stay asleep), one shader file, no Direct2D. Each window owns a `Surface`.

use std::mem::size_of;
use std::rc::Rc;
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
    count: u32,
    luma: f32,
    light: f32,
    pad: [f32; 3],
    shapes: [Shape; MAX_SHAPES],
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

/// Immutable sampled texture.
pub struct Tex {
    pub srv: ID3D11ShaderResourceView,
    pub w: f32,
    pub h: f32,
}

/// A frame's worth of 2D draws, in painter's order.
#[derive(Default)]
pub struct Quads {
    inst: Vec<Inst>,
    tex: Vec<Option<Rc<Tex>>>,
}

impl Quads {
    pub fn clear(&mut self) {
        self.inst.clear();
        self.tex.clear();
    }

    #[allow(clippy::too_many_arguments)]
    pub fn push(&mut self, kind: Kind, cx: f32, cy: f32, hx: f32, hy: f32, radius: f32, stroke: f32, angle: f32, color: Color, tex: Option<&Rc<Tex>>) {
        if color[3] <= 0.002 {
            return;
        }
        let (s, c) = angle.sin_cos();
        self.inst.push(Inst {
            a: [cx, cy, hx, hy],
            b: [c, s, radius.min(hx).min(hy), stroke],
            c: color,
            d: [0.0, 0.0, 1.0, 1.0],
            e: [kind as u32 as f32, 0.0, 0.0, 0.0],
        });
        self.tex.push(tex.cloned());
    }

    pub fn fill(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, color: Color) {
        self.push(Kind::Fill, x + w * 0.5, y + h * 0.5, w * 0.5, h * 0.5, radius, 0.0, 0.0, color, None);
    }

    pub fn disc(&mut self, cx: f32, cy: f32, r: f32, color: Color) {
        self.push(Kind::Fill, cx, cy, r, r, r, 0.0, 0.0, color, None);
    }

    /// Alpha mask (text, glyph icons) with its top-left at `x, y`, snapped to whole pixels.
    pub fn mask(&mut self, t: &Rc<Tex>, x: f32, y: f32, color: Color) {
        let (x, y) = (x.round(), y.round());
        self.push(Kind::Mask, x + t.w * 0.5, y + t.h * 0.5, t.w * 0.5, t.h * 0.5, 0.0, 0.0, 0.0, color, Some(t));
    }

    pub fn mask_centered(&mut self, t: &Rc<Tex>, cx: f32, cy: f32, color: Color) {
        self.mask(t, cx - t.w * 0.5, cy - t.h * 0.5, color);
    }

    /// Centred mask with a free scale, used while something is animating.
    pub fn mask_scaled(&mut self, t: &Rc<Tex>, cx: f32, cy: f32, k: f32, color: Color) {
        if (k - 1.0).abs() < 0.004 {
            self.mask_centered(t, cx, cy, color);
        } else {
            self.push(Kind::Mask, cx, cy, t.w * 0.5 * k, t.h * 0.5 * k, 0.0, 0.0, 0.0, color, Some(t));
        }
    }

    pub fn image(&mut self, t: &Rc<Tex>, cx: f32, cy: f32, hx: f32, hy: f32, radius: f32, a: f32) {
        self.push(Kind::Image, cx, cy, hx, hy, radius, 0.0, 0.0, [1.0, 1.0, 1.0, a], Some(t));
    }
}

pub struct Gpu {
    pub dev: ID3D11Device,
    pub ctx: ID3D11DeviceContext,
    factory: IDXGIFactory2,
    pub dcomp: IDCompositionDesktopDevice,
    pub output: IDXGIOutput1,
    vs_full: ID3D11VertexShader,
    ps_down: ID3D11PixelShader,
    ps_blur: ID3D11PixelShader,
    ps_glass: ID3D11PixelShader,
    vs_quad: ID3D11VertexShader,
    ps_quad: ID3D11PixelShader,
    layout: ID3D11InputLayout,
    cb: ID3D11Buffer,
    vb: ID3D11Buffer,
}

const MAX_QUADS: usize = 512;

impl Gpu {
    pub fn new() -> Result<Self> {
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
            let dxgi: IDXGIDevice1 = dev.cast()?;
            dxgi.SetMaximumFrameLatency(1)?;
            let dcomp: IDCompositionDesktopDevice = DCompositionCreateDevice2(&dxgi)?;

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
            let names = [c"A", c"B", c"C", c"D", c"E"];
            let elems: Vec<_> = names
                .iter()
                .enumerate()
                .map(|(i, n)| D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR(n.as_ptr().cast()),
                    SemanticIndex: 0,
                    Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                    InputSlot: 0,
                    AlignedByteOffset: i as u32 * 16,
                    InputSlotClass: D3D11_INPUT_PER_INSTANCE_DATA,
                    InstanceDataStepRate: 1,
                })
                .collect();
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
            let vb = buffer(size_of::<Inst>() * MAX_QUADS, D3D11_BIND_VERTEX_BUFFER)?;

            // Fixed state: premultiplied "over" blending and one trilinear clamp sampler.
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

            Ok(Self {
                vs_full: vs(cso!("vs_full"))?,
                ps_down: ps(cso!("ps_down"))?,
                ps_blur: ps(cso!("ps_blur"))?,
                ps_glass: ps(cso!("ps_glass"))?,
                vs_quad: vs(cso!("vs_quad"))?,
                ps_quad: ps(cso!("ps_quad"))?,
                layout: layout.unwrap(),
                cb,
                vb,
                dev,
                ctx,
                factory,
                dcomp,
                output,
            })
        }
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

    pub fn target(&self, w: u32, h: u32) -> Result<Target> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w.max(1),
            Height: h.max(1),
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
            ..Default::default()
        };
        unsafe {
            let (mut tex, mut srv, mut rtv) = (None, None, None);
            self.dev.CreateTexture2D(&desc, None, Some(&mut tex))?;
            let tex = tex.unwrap();
            self.dev.CreateShaderResourceView(&tex, None, Some(&mut srv))?;
            self.dev.CreateRenderTargetView(&tex, None, Some(&mut rtv))?;
            Ok(Target { tex, srv: srv.unwrap(), rtv: rtv.unwrap(), w: desc.Width, h: desc.Height })
        }
    }

    /// Uploads premultiplied BGRA pixels, building mips so magnification stays smooth.
    pub fn image(&self, w: u32, h: u32, bgra: &[u8]) -> Result<Rc<Tex>> {
        debug_assert_eq!(bgra.len(), (w * h * 4) as usize);
        let mut levels: Vec<Vec<u8>> = vec![];
        let (mut lw, mut lh) = (w as usize, h as usize);
        while lw > 16 && lh > 16 && lw % 2 == 0 && lh % 2 == 0 {
            let src = levels.last().map(|v| v.as_slice()).unwrap_or(bgra);
            let (nw, nh) = (lw / 2, lh / 2);
            let mut out = vec![0u8; nw * nh * 4];
            for y in 0..nh {
                for x in 0..nw {
                    for c in 0..4 {
                        let at = |xx: usize, yy: usize| src[(yy * lw + xx) * 4 + c] as u32;
                        let s = at(x * 2, y * 2) + at(x * 2 + 1, y * 2) + at(x * 2, y * 2 + 1) + at(x * 2 + 1, y * 2 + 1);
                        out[(y * nw + x) * 4 + c] = ((s + 2) / 4) as u8;
                    }
                }
            }
            levels.push(out);
            (lw, lh) = (nw, nh);
        }
        let mut data = vec![(bgra, w)];
        for (i, l) in levels.iter().enumerate() {
            data.push((l.as_slice(), w >> (i + 1)));
        }
        self.texture(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, 4, &data)
    }

    /// Uploads an 8-bit coverage mask.
    pub fn mask(&self, w: u32, h: u32, a8: &[u8]) -> Result<Rc<Tex>> {
        self.texture(w, h, DXGI_FORMAT_R8_UNORM, 1, &[(a8, w)])
    }

    fn texture(&self, w: u32, h: u32, format: DXGI_FORMAT, bpp: u32, levels: &[(&[u8], u32)]) -> Result<Rc<Tex>> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: levels.len() as u32,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_IMMUTABLE,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            ..Default::default()
        };
        let init: Vec<_> = levels
            .iter()
            .map(|(d, lw)| D3D11_SUBRESOURCE_DATA { pSysMem: d.as_ptr().cast(), SysMemPitch: lw * bpp, SysMemSlicePitch: 0 })
            .collect();
        unsafe {
            let (mut tex, mut srv) = (None, None);
            self.dev.CreateTexture2D(&desc, Some(init.as_ptr()), Some(&mut tex))?;
            self.dev.CreateShaderResourceView(&tex.unwrap(), None, Some(&mut srv))?;
            Ok(Rc::new(Tex { srv: srv.unwrap(), w: w as f32, h: h as f32 }))
        }
    }

    unsafe fn bind_target(&self, rtv: &ID3D11RenderTargetView, w: u32, h: u32) {
        // Unbind inputs first: the previous pass may have been writing to them.
        self.ctx.PSSetShaderResources(0, Some(&[None, None]));
        self.ctx.OMSetRenderTargets(Some(&[Some(rtv.clone())]), None);
        self.ctx.RSSetViewports(Some(&[D3D11_VIEWPORT { Width: w as f32, Height: h as f32, MaxDepth: 1.0, ..Default::default() }]));
    }

    unsafe fn fullscreen(&self, ps: &ID3D11PixelShader, srvs: &[Option<ID3D11ShaderResourceView>]) {
        self.ctx.IASetInputLayout(None);
        self.ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        self.ctx.VSSetShader(&self.vs_full, None);
        self.ctx.PSSetShader(ps, None);
        self.ctx.PSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
        self.ctx.PSSetShaderResources(0, Some(srvs));
        self.ctx.Draw(3, 0);
    }

    /// Rebuilds the quarter-resolution blur from the sharp backdrop.
    pub fn blur(&self, b: &Backdrop, passes: u32) -> Result<()> {
        unsafe {
            let step = |ps, dst: &Target, src: &Target, dir: [f32; 2]| -> Result<()> {
                self.upload(&self.cb, &[1.0 / src.w as f32, 1.0 / src.h as f32, dir[0], dir[1]])?;
                self.bind_target(&dst.rtv, dst.w, dst.h);
                self.fullscreen(ps, &[Some(src.srv.clone())]);
                Ok(())
            };
            step(&self.ps_down, &b.a, &b.sharp, [0.0; 2])?;
            for i in 0..passes {
                let r = 1.0 + i as f32 * 0.75;
                step(&self.ps_blur, &b.b, &b.a, [r, 0.0])?;
                step(&self.ps_blur, &b.a, &b.b, [0.0, r])?;
            }
        }
        Ok(())
    }

    /// Draws glass shapes and then quads into `rtv`.
    pub fn paint(&self, rtv: &ID3D11RenderTargetView, w: u32, h: u32, back: Option<&Backdrop>, optics: &Optics, shapes: &[Shape], quads: &Quads) -> Result<()> {
        unsafe {
            self.bind_target(rtv, w, h);
            self.ctx.ClearRenderTargetView(rtv, &[0.0; 4]);
            if let (Some(b), false) = (back, shapes.is_empty()) {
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
                    count: shapes.len().min(MAX_SHAPES) as u32,
                    luma: (b.luma.0 + b.luma.1) * 0.5,
                    light: b.light() as u32 as f32,
                    pad: [0.0; 3],
                    shapes: [Shape::default(); MAX_SHAPES],
                };
                for (d, s) in cb.shapes.iter_mut().zip(shapes) {
                    *d = *s;
                }
                self.upload(&self.cb, std::slice::from_ref(&cb))?;
                self.fullscreen(&self.ps_glass, &[Some(b.sharp.srv.clone()), Some(b.a.srv.clone())]);
            }
            let n = quads.inst.len().min(MAX_QUADS);
            if n > 0 {
                self.upload(&self.vb, &quads.inst[..n])?;
                self.upload(&self.cb, &[w as f32, h as f32, 0.0, 0.0])?;
                let (stride, offset) = (size_of::<Inst>() as u32, 0u32);
                self.ctx.IASetInputLayout(&self.layout);
                self.ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
                self.ctx.IASetVertexBuffers(0, 1, Some(&Some(self.vb.clone())), Some(&stride), Some(&offset));
                self.ctx.VSSetShader(&self.vs_quad, None);
                self.ctx.PSSetShader(&self.ps_quad, None);
                self.ctx.VSSetConstantBuffers(0, Some(&[Some(self.cb.clone())]));
                let mut i = 0;
                while i < n {
                    // Untextured quads never sample, so they can join any batch.
                    let mut tex = quads.tex[i].as_ref();
                    let mut j = i + 1;
                    while j < n {
                        match (tex, quads.tex[j].as_ref()) {
                            (_, None) => {}
                            (None, Some(t)) => tex = Some(t),
                            (Some(a), Some(b)) if Rc::ptr_eq(a, b) => {}
                            _ => break,
                        }
                        j += 1;
                    }
                    if let Some(t) = tex {
                        self.ctx.PSSetShaderResources(0, Some(&[Some(t.srv.clone())]));
                    }
                    self.ctx.DrawInstanced(4, (j - i) as u32, 0, i as u32);
                    i = j;
                }
            }
        }
        Ok(())
    }

    /// Mean luminance of the left and right halves of a small target. Stalls briefly; call rarely.
    pub fn luma(&self, t: &Target) -> Result<(f32, f32)> {
        let (px, w, h) = self.read(t)?;
        let mut sum = [0f64; 2];
        for y in 0..h {
            for x in 0..w {
                let p = &px[(y * w + x) * 4..];
                sum[(x * 2 / w).min(1)] += p[2] as f64 * 0.2126 + p[1] as f64 * 0.7152 + p[0] as f64 * 0.0722;
            }
        }
        let n = (w * h) as f64 * 0.5 * 255.0;
        Ok(((sum[0] / n) as f32, (sum[1] / n) as f32))
    }

    /// Reads a render target back as tightly packed BGRA.
    pub fn read(&self, t: &Target) -> Result<(Vec<u8>, usize, usize)> {
        unsafe {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            t.tex.GetDesc(&mut desc);
            desc.Usage = D3D11_USAGE_STAGING;
            desc.BindFlags = 0;
            desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            let mut s = None;
            self.dev.CreateTexture2D(&desc, None, Some(&mut s))?;
            let s = s.unwrap();
            self.ctx.CopyResource(&s, &t.tex);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx.Map(&s, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
            let (w, h) = (t.w as usize, t.h as usize);
            let mut out = Vec::with_capacity(w * h * 4);
            for y in 0..h {
                out.extend_from_slice(std::slice::from_raw_parts(m.pData.cast::<u8>().add(y * m.RowPitch as usize), w * 4));
            }
            self.ctx.Unmap(&s, 0);
            Ok((out, w, h))
        }
    }

    pub fn lost(&self) -> bool {
        unsafe { self.dev.GetDeviceRemovedReason().is_err() }
    }

    /// True if the primary monitor is no longer the output this device was created for.
    pub fn primary_moved(&self) -> bool {
        unsafe {
            let primary = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY);
            self.output.GetDesc().map_or(true, |d| d.Monitor != primary)
        }
    }

    /// Hands cached driver allocations back to the OS once the UI has gone quiet.
    pub fn trim(&self) {
        unsafe {
            self.ctx.PSSetShaderResources(0, Some(&[None, None]));
            self.ctx.OMSetRenderTargets(None, None);
            self.ctx.Flush();
            if let Ok(d) = self.dev.cast::<IDXGIDevice3>() {
                d.Trim();
            }
        }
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

/// What is behind a surface: a sharp copy plus a quarter-resolution blur of it.
pub struct Backdrop {
    pub sharp: Target,
    pub a: Target,
    b: Target,
    pub luma: (f32, f32),
}

impl Backdrop {
    /// Bright enough that the glass turns light and its contents dark.
    pub fn light(&self) -> bool {
        self.luma.0 + self.luma.1 > 1.24
    }

    pub fn new(g: &Gpu, w: u32, h: u32) -> Result<Self> {
        let (qw, qh) = (w.div_ceil(4), h.div_ceil(4));
        Ok(Self { sharp: g.target(w, h)?, a: g.target(qw, qh)?, b: g.target(qw, qh)?, luma: (0.3, 0.3) })
    }
}

/// Swap chain bound to a window through DirectComposition.
pub struct Surface {
    swap: IDXGISwapChain1,
    rtv: ID3D11RenderTargetView,
    _target: IDCompositionTarget,
    pub root: IDCompositionVisual2,
    pub back: Option<Backdrop>,
    pub w: u32,
    pub h: u32,
    #[cfg(feature = "snapshot")]
    pub shot: std::cell::RefCell<Option<Target>>,
}

impl Surface {
    /// The colour for text and symbols on this surface's glass.
    pub fn ink(&self) -> Color {
        if self.back.as_ref().is_some_and(Backdrop::light) { [0.07, 0.07, 0.09, 1.0] } else { WHITE }
    }

    pub fn new(g: &Gpu, hwnd: HWND, w: u32, h: u32, glass: bool) -> Result<Self> {
        unsafe {
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: w,
                Height: h,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                ..Default::default()
            };
            let swap = g.factory.CreateSwapChainForComposition(&g.dev, &desc, None)?;
            let buf: ID3D11Texture2D = swap.GetBuffer(0)?;
            let mut rtv = None;
            g.dev.CreateRenderTargetView(&buf, None, Some(&mut rtv))?;
            let target = g.dcomp.CreateTargetForHwnd(hwnd, true)?;
            let root = g.dcomp.CreateVisual()?;
            root.SetContent(&swap)?;
            target.SetRoot(&root)?;
            g.dcomp.Commit()?;
            let back = if glass { Some(Backdrop::new(g, w, h)?) } else { None };
            Ok(Self { swap, rtv: rtv.unwrap(), _target: target, root, back, w, h, #[cfg(feature = "snapshot")] shot: Default::default() })
        }
    }

    pub fn draw(&self, g: &Gpu, optics: &Optics, shapes: &[Shape], quads: &Quads) -> Result<()> {
        g.paint(&self.rtv, self.w, self.h, self.back.as_ref(), optics, shapes, quads)?;
        #[cfg(feature = "snapshot")]
        unsafe {
            let t = g.target(self.w, self.h)?;
            g.ctx.CopyResource(&t.tex, &self.swap.GetBuffer::<ID3D11Texture2D>(0)?);
            self.shot.replace(Some(t));
        }
        unsafe { self.swap.Present(0, DXGI_PRESENT(0)).ok() }
    }
}
