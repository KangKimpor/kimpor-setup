//! Direct2D 1.1 + DirectWrite renderer backed by Direct3D11 + DirectComposition
//! (so real Windows 11 Mica Alt shines through transparent titlebar regions while child native
//! Win32 EDIT controls sit crisply on top via `CreateTargetForHwnd(hwnd, false)`),
//! with automatic fallback to `ID2D1HwndRenderTarget`.

use crate::icons::IconKey;
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use windows::core::{w, Interface, Result, HSTRING};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED,
    D2D1_PIXEL_FORMAT, D2D_RECT_F, D2D_SIZE_F, D2D_SIZE_U,
};
use windows_numerics::Vector2;
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap, ID2D1Bitmap1, ID2D1Device, ID2D1DeviceContext, ID2D1Factory1,
    ID2D1HwndRenderTarget, ID2D1RenderTarget, ID2D1SolidColorBrush, D2D1_ARC_SEGMENT,
    D2D1_ARC_SIZE_SMALL, D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
    D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES, D2D1_BITMAP_PROPERTIES1,
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_HWND_RENDER_TARGET_PROPERTIES,
    D2D1_PRESENT_OPTIONS_NONE, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_ROUNDED_RECT, D2D1_SWEEP_DIRECTION_CLOCKWISE, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteInlineObject, IDWriteTextFormat, IDWriteTextLayout,
    DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TEXT_METRICS,
    DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
    DWRITE_WORD_WRAPPING_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    IDXGIDevice, IDXGIFactory2, IDXGISurface, IDXGISwapChain1, DXGI_SCALING_STRETCH,
    DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextWeight {
    Normal,
    SemiBold,
}

enum Backend {
    DComp {
        _d3d: ID3D11Device,
        _d2d_device: ID2D1Device,
        dc: ID2D1DeviceContext,
        swap_chain: IDXGISwapChain1,
        dcomp: IDCompositionDevice,
        _target: IDCompositionTarget,
        _visual: IDCompositionVisual,
        _back_bmp: Option<ID2D1Bitmap1>,
    },
    Hwnd {
        rt: ID2D1HwndRenderTarget,
    },
}

impl Backend {
    fn render_target(&self) -> Result<ID2D1RenderTarget> {
        match self {
            Backend::DComp { dc, .. } => dc.cast(),
            Backend::Hwnd { rt } => rt.cast(),
        }
    }
}

struct CachedBitmap {
    bmp: ID2D1Bitmap,
    width: u32,
    height: u32,
    last_used: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct FormatKey {
    icons: bool,
    size_bits: u32,
    weight: u8,
    align: u8,
    vcenter: bool,
    wrap: bool,
}

impl FormatKey {
    fn new(icons: bool, size: f32, weight: TextWeight, align: TextAlign, vcenter: bool, wrap: bool) -> Self {
        Self {
            icons,
            size_bits: size.to_bits(),
            weight: match weight {
                TextWeight::Normal => 0,
                TextWeight::SemiBold => 1,
            },
            align: match align {
                TextAlign::Left => 0,
                TextAlign::Center => 1,
                TextAlign::Right => 2,
            },
            vcenter,
            wrap,
        }
    }
}

struct CachedFormat {
    fmt: IDWriteTextFormat,
    ellipsis: Option<IDWriteInlineObject>,
}

/// Process-wide (per UI thread) GPU resources. Creating a hardware D3D11 device costs
/// 100+ ms, so every window shares one device, DXGI factory, D2D device, and D2D factory.
#[derive(Clone)]
struct GpuParts {
    factory: ID2D1Factory1,
    d3d: ID3D11Device,
    dxgi_dev: IDXGIDevice,
    dxgi_factory: IDXGIFactory2,
    d2d_device: ID2D1Device,
}

thread_local! {
    static SHARED_GPU: RefCell<Option<GpuParts>> = const { RefCell::new(None) };
}

impl GpuParts {
    unsafe fn create(factory: Option<ID2D1Factory1>) -> Result<Self> {
        let factory: ID2D1Factory1 = match factory {
            Some(f) => f,
            None => D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?,
        };
        let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT;
        let mut d3d = None;
        let hr = D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            Default::default(),
            flags,
            None,
            D3D11_SDK_VERSION,
            Some(&mut d3d),
            None,
            None,
        );
        if hr.is_err() {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_WARP,
                Default::default(),
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d3d),
                None,
                None,
            )?;
        }
        let d3d = d3d.unwrap();
        let dxgi_dev: IDXGIDevice = d3d.cast()?;
        let adapter = dxgi_dev.GetAdapter()?;
        let dxgi_factory: IDXGIFactory2 = adapter.GetParent()?;
        let d2d_device = factory.CreateDevice(&dxgi_dev)?;
        Ok(Self {
            factory,
            d3d,
            dxgi_dev,
            dxgi_factory,
            d2d_device,
        })
    }
}

/// What is in `slot` while it is still `alive`, and otherwise a new one from `make`.
fn kept<T: Clone>(slot: &mut Option<T>, alive: impl Fn(&T) -> bool, make: impl FnOnce(Option<T>) -> Option<T>) -> Option<T> {
    if !slot.as_ref().is_some_and(&alive) {
        let old = slot.take();
        *slot = make(old);
    }
    slot.clone()
}

fn shared_gpu() -> Option<GpuParts> {
    SHARED_GPU.with(|cell| {
        kept(
            &mut cell.borrow_mut(),
            // A driver reset or update kills the device and everything made from it.
            |gpu| unsafe { gpu.d3d.GetDeviceRemovedReason() }.is_ok(),
            // The factory does not belong to a device, and open windows still draw with theirs.
            |old| unsafe { GpuParts::create(old.map(|gpu| gpu.factory)) }.ok(),
        )
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct LayoutShape {
    fmt: FormatKey,
    max_w_bits: u32,
    max_h_bits: u32,
}

#[derive(Default)]
struct LayoutCache {
    by_shape: HashMap<LayoutShape, HashMap<String, IDWriteTextLayout>>,
    entries: usize,
}

pub struct Renderer {
    hwnd: HWND,
    factory: ID2D1Factory1,
    dwrite: IDWriteFactory,
    /// Empty only while it is being replaced, or when that failed.
    backend: Option<Backend>,
    rt_cache: ID2D1RenderTarget,
    brush: Option<ID2D1SolidColorBrush>,
    formats: RefCell<HashMap<FormatKey, CachedFormat>>,
    layouts: RefCell<LayoutCache>,
    measures: RefCell<HashMap<(u32, u8), HashMap<String, f32>>>,
    measure_entries: std::cell::Cell<usize>,
    utf16_scratch: RefCell<Vec<u16>>,
    /// Bitmaps keyed by (icon size, thumbnail flag) then item id, so drawing can look up an
    /// icon by borrowed `&str` without allocating an owned `IconKey` each frame.
    bitmaps: HashMap<(u32, bool), HashMap<Arc<str>, CachedBitmap>>,
    preview_bmp: Option<(ID2D1Bitmap, u32, u32)>,
    frame_tick: u64,
    /// Incremented whenever bitmaps are evicted or cleared so callers reload visible icons (fixes #25).
    pub eviction_epoch: u64,
    pub dpi: f32,
    pub width_px: u32,
    pub height_px: u32,
    pub transparent_backdrop: bool,
    /// Benchmark-only hook: present with zero vsync interval to time CPU frame work.
    pub skip_present_sync: bool,
}

impl Renderer {
    pub fn new(hwnd: HWND, width_px: u32, height_px: u32, dpi: f32, mica_ok: bool) -> Result<Self> {
        let w = width_px.max(1);
        let h = height_px.max(1);
        unsafe {
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let gpu = shared_gpu();
            let factory: ID2D1Factory1 = match &gpu {
                Some(g) => g.factory.clone(),
                None => D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?,
            };

            let (backend, transparent_backdrop) = match &gpu {
                Some(g) => match Self::create_dcomp(g, hwnd, w, h, dpi) {
                    Ok(b) => (b, mica_ok),
                    Err(_) => (Self::create_hwnd_rt(&factory, hwnd, w, h, dpi)?, false),
                },
                None => (Self::create_hwnd_rt(&factory, hwnd, w, h, dpi)?, false),
            };
            let rt_cache = backend.render_target()?;

            let mut r = Self {
                hwnd,
                factory,
                dwrite,
                backend: Some(backend),
                rt_cache,
                brush: None,
                formats: RefCell::new(HashMap::new()),
                layouts: RefCell::new(LayoutCache::default()),
                measures: RefCell::new(HashMap::new()),
                measure_entries: std::cell::Cell::new(0),
                utf16_scratch: RefCell::new(Vec::with_capacity(64)),
                bitmaps: HashMap::new(),
                preview_bmp: None,
                frame_tick: 0,
                eviction_epoch: 0,
                dpi,
                width_px: w,
                height_px: h,
                transparent_backdrop,
                skip_present_sync: false,
            };
            r.ensure_brush();
            Ok(r)
        }
    }

    unsafe fn create_dcomp(
        gpu: &GpuParts,
        hwnd: HWND,
        w: u32,
        h: u32,
        dpi: f32,
    ) -> Result<Backend> {
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: w,
            Height: h,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: false.into(),
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            Flags: 0,
        };
        let swap_chain =
            gpu.dxgi_factory
                .CreateSwapChainForComposition(&gpu.dxgi_dev, &desc, None)?;

        let dc = gpu.d2d_device.CreateDeviceContext(Default::default())?;
        dc.SetDpi(dpi, dpi);
        dc.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);

        let dcomp: IDCompositionDevice = DCompositionCreateDevice(&gpu.dxgi_dev)?;
        // `topmost = false` keeps our Direct2D surface BEHIND native WS_CHILD EDIT windows!
        let target = dcomp.CreateTargetForHwnd(hwnd, false)?;
        let visual = dcomp.CreateVisual()?;
        visual.SetContent(&swap_chain)?;
        target.SetRoot(&visual)?;
        dcomp.Commit()?;

        let back_bmp = Self::bind_back_buffer(&dc, &swap_chain, dpi)?;
        Ok(Backend::DComp {
            _d3d: gpu.d3d.clone(),
            _d2d_device: gpu.d2d_device.clone(),
            dc,
            swap_chain,
            dcomp,
            _target: target,
            _visual: visual,
            _back_bmp: Some(back_bmp),
        })
    }

    unsafe fn bind_back_buffer(
        dc: &ID2D1DeviceContext,
        swap_chain: &IDXGISwapChain1,
        dpi: f32,
    ) -> Result<ID2D1Bitmap1> {
        let surface: IDXGISurface = swap_chain.GetBuffer(0)?;
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: dpi,
            dpiY: dpi,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
            ..Default::default()
        };
        let bmp = dc.CreateBitmapFromDxgiSurface(&surface, Some(&props))?;
        dc.SetTarget(&bmp);
        Ok(bmp)
    }

    unsafe fn create_hwnd_rt(
        factory: &ID2D1Factory1,
        hwnd: HWND,
        w: u32,
        h: u32,
        dpi: f32,
    ) -> Result<Backend> {
        let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: dpi,
            dpiY: dpi,
            ..Default::default()
        };
        let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd,
            pixelSize: D2D_SIZE_U { width: w, height: h },
            presentOptions: D2D1_PRESENT_OPTIONS_NONE,
        };
        let rt = factory.CreateHwndRenderTarget(&rt_props, &hwnd_props)?;
        rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
        Ok(Backend::Hwnd { rt })
    }

    fn rt(&self) -> &ID2D1RenderTarget {
        &self.rt_cache
    }

    fn ensure_brush(&mut self) {
        if self.brush.is_none() {
            let color = D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
            self.brush = unsafe { self.rt().CreateSolidColorBrush(&color, None).ok() };
        }
    }

    pub fn resize(&mut self, width_px: u32, height_px: u32, dpi: f32) {
        let w = width_px.max(1);
        let h = height_px.max(1);
        if w == self.width_px && h == self.height_px && (dpi - self.dpi).abs() < 0.01 {
            return;
        }
        self.width_px = w;
        self.height_px = h;
        self.dpi = dpi;
        unsafe {
            match &mut self.backend {
                None => {}
                Some(Backend::DComp {
                    dc,
                    swap_chain,
                    dcomp,
                    _back_bmp,
                    ..
                }) => {
                    dc.SetTarget(None);
                    *_back_bmp = None;
                    if swap_chain
                        .ResizeBuffers(2, w, h, DXGI_FORMAT_B8G8R8A8_UNORM, Default::default())
                        .is_ok()
                    {
                        dc.SetDpi(dpi, dpi);
                        if let Ok(bmp) = Self::bind_back_buffer(dc, swap_chain, dpi) {
                            *_back_bmp = Some(bmp);
                            let _ = dcomp.Commit();
                        }
                    }
                }
                Some(Backend::Hwnd { rt }) => {
                    rt.SetDpi(dpi, dpi);
                    let _ = rt.Resize(&D2D_SIZE_U { width: w, height: h });
                }
            }
        }
    }

    /// Asks for Mica behind the window; only a composed surface can show it.
    pub fn set_backdrop(&mut self, mica: bool) {
        self.transparent_backdrop = mica && matches!(self.backend, Some(Backend::DComp { .. }));
    }

    pub fn recreate(&mut self) {
        self.brush = None;
        self.bitmaps.clear();
        self.eviction_epoch = self.eviction_epoch.wrapping_add(1);
        self.preview_bmp = None;
        let w = self.width_px.max(1);
        let h = self.height_px.max(1);
        // A window can only have one composition target: the old one has to go first,
        // and the context must let go of its buffers.
        if let Some(Backend::DComp { dc, .. }) = &self.backend {
            unsafe { dc.SetTarget(None) };
        }
        self.backend = None;
        unsafe {
            let dcomp = shared_gpu().and_then(|g| Self::create_dcomp(&g, self.hwnd, w, h, self.dpi).ok());
            if let Some(b) = dcomp {
                if let Ok(rt) = b.render_target() {
                    self.backend = Some(b);
                    self.rt_cache = rt;
                }
            } else if let Ok(b) = Self::create_hwnd_rt(&self.factory, self.hwnd, w, h, self.dpi) {
                if let Ok(rt) = b.render_target() {
                    self.backend = Some(b);
                    self.rt_cache = rt;
                    self.transparent_backdrop = false;
                }
            }
        }
        self.layouts.borrow_mut().by_shape.clear();
        self.layouts.borrow_mut().entries = 0;
        self.ensure_brush();
    }

    pub fn begin_draw(&mut self) {
        if self.backend.is_none() {
            self.recreate(); // the last attempt failed, and nothing else would try again
        }
        self.frame_tick = self.frame_tick.wrapping_add(1);
        self.ensure_brush();
        unsafe {
            self.rt().BeginDraw();
        }
    }

    pub fn end_draw(&mut self) {
        let hr = unsafe { self.rt().EndDraw(None, None) };
        if hr.is_err() {
            self.recreate();
            return;
        }
        if let Some(Backend::DComp { swap_chain, dcomp, .. }) = &self.backend {
            unsafe {
                let interval = if self.skip_present_sync { 0 } else { 1 };
                let res = swap_chain.Present(interval, Default::default());
                if res.is_err() {
                    self.recreate();
                } else {
                    let _ = dcomp.Commit();
                }
            }
        }
    }

    pub fn clear(&self, color: D2D1_COLOR_F) {
        unsafe {
            self.rt().Clear(Some(&color));
        }
    }

    fn brush_with(&self, color: D2D1_COLOR_F) -> Option<&ID2D1SolidColorBrush> {
        let b = self.brush.as_ref()?;
        unsafe {
            b.SetColor(&color);
        }
        Some(b)
    }

    pub fn fill_rect(&self, r: D2D_RECT_F, color: D2D1_COLOR_F) {
        if let Some(b) = self.brush_with(color) {
            unsafe { self.rt().FillRectangle(&r, b) };
        }
    }

    pub fn stroke_rect(&self, r: D2D_RECT_F, color: D2D1_COLOR_F, width: f32) {
        if let Some(b) = self.brush_with(color) {
            unsafe { self.rt().DrawRectangle(&r, b, width, None) };
        }
    }

    pub fn fill_rounded_rect(&self, r: D2D_RECT_F, radius: f32, color: D2D1_COLOR_F) {
        if let Some(b) = self.brush_with(color) {
            let rr = D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius };
            unsafe { self.rt().FillRoundedRectangle(&rr, b) };
        }
    }

    pub fn stroke_rounded_rect(&self, r: D2D_RECT_F, radius: f32, color: D2D1_COLOR_F, width: f32) {
        if let Some(b) = self.brush_with(color) {
            let rr = D2D1_ROUNDED_RECT { rect: r, radiusX: radius, radiusY: radius };
            unsafe { self.rt().DrawRoundedRectangle(&rr, b, width, None) };
        }
    }

    /// Draws an authentic Windows 11 active tab shape (rounded top corners, square bottom edge).
    pub fn fill_top_rounded_rect(&self, r: D2D_RECT_F, radius: f32, color: D2D1_COLOR_F) {
        let Some(b) = self.brush_with(color) else { return };
        let rad = radius.min((r.right - r.left) * 0.5).min(r.bottom - r.top);
        unsafe {
            let Ok(geo) = self.factory.CreatePathGeometry() else {
                self.fill_rounded_rect(r, rad, color);
                return;
            };
            let Ok(sink) = geo.Open() else { return };
            sink.BeginFigure(Vector2 { X: r.left, Y: r.bottom }, D2D1_FIGURE_BEGIN_FILLED);
            sink.AddLine(Vector2 { X: r.left, Y: r.top + rad });
            sink.AddArc(&D2D1_ARC_SEGMENT {
                point: Vector2 { X: r.left + rad, Y: r.top },
                size: D2D_SIZE_F { width: rad, height: rad },
                rotationAngle: 0.0,
                sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                arcSize: D2D1_ARC_SIZE_SMALL,
            });
            sink.AddLine(Vector2 { X: r.right - rad, Y: r.top });
            sink.AddArc(&D2D1_ARC_SEGMENT {
                point: Vector2 { X: r.right, Y: r.top + rad },
                size: D2D_SIZE_F { width: rad, height: rad },
                rotationAngle: 0.0,
                sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
                arcSize: D2D1_ARC_SIZE_SMALL,
            });
            sink.AddLine(Vector2 { X: r.right, Y: r.bottom });
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            let _ = sink.Close();
            self.rt().FillGeometry(&geo, b, None);
        }
    }

    pub fn draw_line(&self, x0: f32, y0: f32, x1: f32, y1: f32, color: D2D1_COLOR_F, width: f32) {
        if let Some(b) = self.brush_with(color) {
            unsafe {
                self.rt()
                    .DrawLine(Vector2 { X: x0, Y: y0 }, Vector2 { X: x1, Y: y1 }, b, width, None);
            }
        }
    }

    pub fn push_clip(&self, r: D2D_RECT_F) {
        unsafe {
            self.rt()
                .PushAxisAlignedClip(&r, windows::Win32::Graphics::Direct2D::D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }
    }

    pub fn pop_clip(&self) {
        unsafe {
            self.rt().PopAxisAlignedClip();
        }
    }

    fn make_text_format(
        &self,
        family: &HSTRING,
        size: f32,
        weight: DWRITE_FONT_WEIGHT,
        align: DWRITE_TEXT_ALIGNMENT,
        vcenter: bool,
        wrap: bool,
    ) -> Option<IDWriteTextFormat> {
        unsafe {
            let fmt = self
                .dwrite
                .CreateTextFormat(
                    family,
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    size,
                    w!("en-us"),
                )
                .ok()?;
            let _ = fmt.SetTextAlignment(align);
            let _ = fmt.SetParagraphAlignment(if vcenter {
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER
            } else {
                DWRITE_PARAGRAPH_ALIGNMENT_NEAR
            });
            let _ = fmt.SetWordWrapping(if wrap {
                DWRITE_WORD_WRAPPING_WRAP
            } else {
                DWRITE_WORD_WRAPPING_NO_WRAP
            });
            Some(fmt)
        }
    }

    /// Returns a cached DirectWrite text format (and ellipsis sign for UI text).
    fn ensure_format(
        &self,
        key: FormatKey,
        size: f32,
        weight: TextWeight,
        align: TextAlign,
        vcenter: bool,
        wrap: bool,
    ) -> Option<(IDWriteTextFormat, Option<IDWriteInlineObject>)> {
        if let Some(c) = self.formats.borrow().get(&key) {
            return Some((c.fmt.clone(), c.ellipsis.clone()));
        }
        let w_enum = match weight {
            TextWeight::Normal => DWRITE_FONT_WEIGHT_NORMAL,
            TextWeight::SemiBold => DWRITE_FONT_WEIGHT_SEMI_BOLD,
        };
        let a_enum = match align {
            TextAlign::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
            TextAlign::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
            TextAlign::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
        };
        let family = HSTRING::from(if key.icons {
            "Segoe Fluent Icons"
        } else {
            "Segoe UI Variable Text"
        });
        let fmt = self.make_text_format(&family, size, w_enum, a_enum, vcenter, wrap)?;
        let ellipsis = if key.icons {
            None
        } else {
            unsafe { self.dwrite.CreateEllipsisTrimmingSign(&fmt).ok() }
        };
        let cached = CachedFormat { fmt, ellipsis };
        let out = (cached.fmt.clone(), cached.ellipsis.clone());
        self.formats.borrow_mut().insert(key, cached);
        Some(out)
    }

    fn encode_utf16_into(&self, text: &str, out: &mut Vec<u16>) {
        out.clear();
        out.extend(text.encode_utf16());
    }

    /// Returns a cached DirectWrite layout for `text` in the given box, creating and shaping it
    /// on first use. `sign` enables character ellipsis trimming when present.
    fn layout_for(
        &self,
        text: &str,
        shape: LayoutShape,
        fmt: &IDWriteTextFormat,
        sign: Option<&IDWriteInlineObject>,
        max_w: f32,
        max_h: f32,
    ) -> Option<IDWriteTextLayout> {
        if let Some(l) = self
            .layouts
            .borrow()
            .by_shape
            .get(&shape)
            .and_then(|m| m.get(text))
        {
            return Some(l.clone());
        }
        let created = unsafe {
            let mut scratch = self.utf16_scratch.borrow_mut();
            self.encode_utf16_into(text, &mut scratch);
            let layout = self
                .dwrite
                .CreateTextLayout(&scratch, fmt, max_w, max_h)
                .ok()?;
            if let Some(sign) = sign {
                let trim = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                };
                let _ = layout.SetTrimming(&trim, sign);
            }
            layout
        };
        let mut caches = self.layouts.borrow_mut();
        if caches.entries >= 2048 {
            caches.by_shape.clear();
            caches.entries = 0;
        }
        let map = caches.by_shape.entry(shape).or_default();
        let inserted = map.insert(text.to_string(), created.clone());
        if inserted.is_none() {
            caches.entries += 1;
        }
        Some(created)
    }

    /// Draws Unicode text with full DirectWrite complex script shaping (Khmer, Chinese, emoji)
    /// and automatic character-ellipsis trimming. Caches formats, layouts, and trimming signs.
    pub fn draw_text(
        &self,
        text: &str,
        r: D2D_RECT_F,
        size: f32,
        weight: TextWeight,
        color: D2D1_COLOR_F,
        align: TextAlign,
        wrap: bool,
        vcenter: bool,
    ) {
        if text.is_empty() || r.right <= r.left || r.bottom <= r.top {
            return;
        }
        let Some(b) = self.brush_with(color) else { return };
        let key = FormatKey::new(false, size, weight, align, vcenter, wrap);
        let Some((fmt, sign)) = self.ensure_format(key, size, weight, align, vcenter, wrap) else {
            return;
        };
        let max_w = (r.right - r.left).max(1.0);
        let max_h = (r.bottom - r.top).max(1.0);
        let shape = LayoutShape {
            fmt: key,
            max_w_bits: max_w.to_bits(),
            max_h_bits: max_h.to_bits(),
        };
        let Some(layout) = self.layout_for(text, shape, &fmt, sign.as_ref(), max_w, max_h) else {
            return;
        };
        unsafe {
            self.rt().DrawTextLayout(
                Vector2 { X: r.left, Y: r.top },
                &layout,
                b,
                D2D1_DRAW_TEXT_OPTIONS_CLIP | D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
            );
        }
    }

    /// Draws a single Segoe Fluent Icons glyph centered inside `r`.
    pub fn draw_glyph(&self, glyph: char, r: D2D_RECT_F, size: f32, color: D2D1_COLOR_F) {
        if r.right <= r.left || r.bottom <= r.top {
            return;
        }
        let Some(b) = self.brush_with(color) else { return };
        let key = FormatKey::new(true, size, TextWeight::Normal, TextAlign::Center, true, false);
        let Some((fmt, _)) =
            self.ensure_format(key, size, TextWeight::Normal, TextAlign::Center, true, false)
        else {
            return;
        };
        let max_w = r.right - r.left;
        let max_h = r.bottom - r.top;
        let shape = LayoutShape {
            fmt: key,
            max_w_bits: max_w.to_bits(),
            max_h_bits: max_h.to_bits(),
        };
        let mut buf = [0u8; 4];
        let text: &str = glyph.encode_utf8(&mut buf);
        let Some(layout) = self.layout_for(text, shape, &fmt, None, max_w, max_h) else {
            return;
        };
        unsafe {
            self.rt().DrawTextLayout(
                Vector2 { X: r.left, Y: r.top },
                &layout,
                b,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
            );
        }
    }

    pub fn measure_text_width(&self, text: &str, size: f32, weight: TextWeight) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let cache_key = (size.to_bits(), match weight {
            TextWeight::Normal => 0u8,
            TextWeight::SemiBold => 1u8,
        });
        if let Some(w) = self
            .measures
            .borrow()
            .get(&cache_key)
            .and_then(|m| m.get(text))
        {
            return *w;
        }
        let fmt_key = FormatKey::new(false, size, weight, TextAlign::Left, false, false);
        let Some((fmt, _)) =
            self.ensure_format(fmt_key, size, weight, TextAlign::Left, false, false)
        else {
            return text.len() as f32 * size * 0.55;
        };
        let w = unsafe {
            let mut scratch = self.utf16_scratch.borrow_mut();
            self.encode_utf16_into(text, &mut scratch);
            let Ok(layout) = self.dwrite.CreateTextLayout(&scratch, &fmt, 4096.0, 256.0) else {
                return text.len() as f32 * size * 0.55;
            };
            let mut m = DWRITE_TEXT_METRICS::default();
            if layout.GetMetrics(&mut m).is_ok() {
                m.widthIncludingTrailingWhitespace.ceil()
            } else {
                text.len() as f32 * size * 0.55
            }
        };
        if self.measure_entries.get() >= 1024 {
            self.measures.borrow_mut().clear();
            self.measure_entries.set(0);
        }
        self.measures
            .borrow_mut()
            .entry(cache_key)
            .or_default()
            .insert(text.to_string(), w);
        self.measure_entries.set(self.measure_entries.get() + 1);
        w
    }

    pub fn upload_bitmap(&mut self, key: IconKey, width: u32, height: u32, pbgra: &[u8]) {
        if width == 0 || height == 0 || pbgra.len() < (width * height * 4) as usize {
            return;
        }
        let total: usize = self.bitmaps.values().map(|m| m.len()).sum();
        if total >= 600 {
            let cutoff = self.frame_tick.saturating_sub(8);
            for m in self.bitmaps.values_mut() {
                m.retain(|_, v| v.last_used >= cutoff);
            }
            self.bitmaps.retain(|_, m| !m.is_empty());
            let remaining: usize = self.bitmaps.values().map(|m| m.len()).sum();
            if remaining >= 550 {
                self.bitmaps.clear();
            }
            self.eviction_epoch = self.eviction_epoch.wrapping_add(1);
        }
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        unsafe {
            if let Ok(bmp) = self.rt().CreateBitmap(
                D2D_SIZE_U { width, height },
                Some(pbgra.as_ptr().cast()),
                width * 4,
                &props,
            ) {
                self.bitmaps
                    .entry((key.size, key.thumbnail))
                    .or_default()
                    .insert(
                        Arc::from(key.id),
                        CachedBitmap {
                            bmp,
                            width,
                            height,
                            last_used: self.frame_tick,
                        },
                    );
            }
        }
    }

    /// Draws an icon/thumbnail aspect-fitted inside `box_rect`. Returns `true` if drawn.
    pub fn draw_bitmap(&mut self, key: &IconKey, box_rect: D2D_RECT_F, opacity: f32) -> bool {
        self.draw_bitmap_id(&key.id, key.size, key.thumbnail, box_rect, opacity)
    }

    /// Draws an icon/thumbnail by borrowed item id without allocating an `IconKey`.
    pub fn draw_bitmap_id(
        &mut self,
        id: &str,
        size: u32,
        thumbnail: bool,
        box_rect: D2D_RECT_F,
        opacity: f32,
    ) -> bool {
        let tick = self.frame_tick;
        let rt = &self.rt_cache;
        let Some(entry) = self
            .bitmaps
            .get_mut(&(size, thumbnail))
            .and_then(|m| m.get_mut(id))
        else {
            return false;
        };
        entry.last_used = tick;
        let bw = entry.width as f32;
        let bh = entry.height as f32;
        let avail_w = (box_rect.right - box_rect.left).max(1.0);
        let avail_h = (box_rect.bottom - box_rect.top).max(1.0);
        let scale = (avail_w / bw).min(avail_h / bh).min(1.0);
        let dw = bw * scale;
        let dh = bh * scale;
        let dst = D2D_RECT_F {
            left: box_rect.left + (avail_w - dw) * 0.5,
            top: box_rect.top + (avail_h - dh) * 0.5,
            right: box_rect.left + (avail_w + dw) * 0.5,
            bottom: box_rect.top + (avail_h + dh) * 0.5,
        };
        unsafe {
            rt.DrawBitmap(
                &entry.bmp,
                Some(&dst),
                opacity,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                None,
            );
        }
        true
    }

    pub fn set_preview_bitmap(&mut self, width: u32, height: u32, pbgra: &[u8]) {
        self.preview_bmp = None;
        if width == 0 || height == 0 || pbgra.len() < (width * height * 4) as usize {
            return;
        }
        let props = D2D1_BITMAP_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
        };
        unsafe {
            if let Ok(bmp) = self.rt().CreateBitmap(
                D2D_SIZE_U { width, height },
                Some(pbgra.as_ptr().cast()),
                width * 4,
                &props,
            ) {
                self.preview_bmp = Some((bmp, width, height));
            }
        }
    }

    pub fn clear_preview_bitmap(&mut self) {
        self.preview_bmp = None;
    }

    pub fn draw_preview_bitmap(&self, box_rect: D2D_RECT_F) -> bool {
        let Some((bmp, w, h)) = &self.preview_bmp else {
            return false;
        };
        let bw = *w as f32;
        let bh = *h as f32;
        let avail_w = (box_rect.right - box_rect.left).max(1.0);
        let avail_h = (box_rect.bottom - box_rect.top).max(1.0);
        let scale = (avail_w / bw).min(avail_h / bh).min(1.0);
        let dw = bw * scale;
        let dh = bh * scale;
        let dst = D2D_RECT_F {
            left: box_rect.left + (avail_w - dw) * 0.5,
            top: box_rect.top + (avail_h - dh) * 0.5,
            right: box_rect.left + (avail_w + dw) * 0.5,
            bottom: box_rect.top + (avail_h + dh) * 0.5,
        };
        unsafe {
            self.rt().DrawBitmap(
                bmp,
                Some(&dst),
                1.0,
                D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
                None,
            );
        }
        true
    }
}

pub const fn rect(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}

pub fn pt_in_rect(x: f32, y: f32, r: D2D_RECT_F) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

pub fn rects_intersect(a: D2D_RECT_F, b: D2D_RECT_F) -> bool {
    a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top
}

#[cfg(test)]
mod device_tests {
    use super::kept;

    #[test]
    fn a_dead_or_failed_graphics_device_is_made_again() {
        let mut slot = None;
        // A failure is not remembered.
        assert_eq!(kept(&mut slot, |_| true, |_| None::<i32>), None);
        assert_eq!(kept(&mut slot, |_| true, |_| Some(1)), Some(1));
        // A live one is handed out again.
        assert_eq!(kept(&mut slot, |_| true, |_| unreachable!()), Some(1));
        // A dead one is replaced, and what outlives it can be carried over.
        assert_eq!(kept(&mut slot, |_| false, |old| old.map(|n| n + 1)), Some(2));
    }
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WINDOW_EX_STYLE, WS_POPUP};

    #[test]
    fn recreating_keeps_the_composed_backdrop() {
        // Never shown: only its handle is needed.
        let hwnd = unsafe { CreateWindowExW(WINDOW_EX_STYLE(0), w!("STATIC"), w!(""), WS_POPUP, 0, 0, 200, 100, None, None, None, None) }.unwrap();
        let mut r = Renderer::new(hwnd, 200, 100, 96.0, true).unwrap();
        let composed = |r: &Renderer| matches!(r.backend.as_ref(), Some(Backend::DComp { .. })) && r.transparent_backdrop;
        // Without composition (no graphics device) there is nothing to keep.
        if composed(&r) {
            r.recreate();
            assert!(composed(&r));
        }
        // As if making a new surface had just failed: the next frame tries again.
        r.backend = None;
        r.begin_draw();
        r.end_draw();
        assert!(r.backend.is_some());
        drop(r);
        let _ = unsafe { DestroyWindow(hwnd) };
    }
}
