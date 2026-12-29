//! Shared Direct2D 1.1, DirectWrite, and WIC helpers for crisp Windows 11 UI rendering.

use windows::core::{w, Interface, Result, HSTRING, PCWSTR};
use windows::Win32::Foundation::{GENERIC_READ, HWND};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Imaging::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

/// Shared factory objects created once on the UI thread.
pub struct D2d {
    pub factory: ID2D1Factory1,
    pub dwrite: IDWriteFactory,
}

impl D2d {
    pub fn new() -> Result<Self> {
        unsafe {
            let factory: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            Ok(Self { factory, dwrite })
        }
    }

    pub fn create_hwnd_target(&self, hwnd: HWND, width: u32, height: u32) -> Result<ID2D1HwndRenderTarget> {
        create_hwnd_target_from(&self.factory, hwnd, width, height)
    }

    pub fn text_format(
        &self,
        family: PCWSTR,
        weight: DWRITE_FONT_WEIGHT,
        size: f32,
        align: DWRITE_TEXT_ALIGNMENT,
        valign: DWRITE_PARAGRAPH_ALIGNMENT,
        ellipsis: bool,
    ) -> Result<IDWriteTextFormat> {
        unsafe {
            let fmt = self.dwrite.CreateTextFormat(
                family,
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!(""),
            )?;
            fmt.SetTextAlignment(align)?;
            fmt.SetParagraphAlignment(valign)?;
            fmt.SetWordWrapping(if ellipsis {
                DWRITE_WORD_WRAPPING_NO_WRAP
            } else {
                DWRITE_WORD_WRAPPING_WRAP
            })?;
            if ellipsis {
                let sign = self.dwrite.CreateEllipsisTrimmingSign(&fmt)?;
                let trim = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                };
                fmt.SetTrimming(&trim, &sign)?;
            }
            Ok(fmt)
        }
    }

    pub fn ui_font(&self, size: f32, semibold: bool, center: bool) -> Result<IDWriteTextFormat> {
        let weight = if semibold {
            DWRITE_FONT_WEIGHT_SEMI_BOLD
        } else {
            DWRITE_FONT_WEIGHT_REGULAR
        };
        let align = if center {
            DWRITE_TEXT_ALIGNMENT_CENTER
        } else {
            DWRITE_TEXT_ALIGNMENT_LEADING
        };
        self.text_format(
            w!("Segoe UI Variable Text"),
            weight,
            size,
            align,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            true,
        )
        .or_else(|_| {
            self.text_format(
                w!("Segoe UI"),
                weight,
                size,
                align,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                true,
            )
        })
    }

    pub fn ui_font_multiline(&self, size: f32, center: bool) -> Result<IDWriteTextFormat> {
        let align = if center {
            DWRITE_TEXT_ALIGNMENT_CENTER
        } else {
            DWRITE_TEXT_ALIGNMENT_LEADING
        };
        let fmt = self
            .text_format(
                w!("Segoe UI Variable Text"),
                DWRITE_FONT_WEIGHT_REGULAR,
                size,
                align,
                DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
                false,
            )
            .or_else(|_| {
                self.text_format(
                    w!("Segoe UI"),
                    DWRITE_FONT_WEIGHT_REGULAR,
                    size,
                    align,
                    DWRITE_PARAGRAPH_ALIGNMENT_NEAR,
                    false,
                )
            })?;
        unsafe {
            let sign = self.dwrite.CreateEllipsisTrimmingSign(&fmt)?;
            let trim = DWRITE_TRIMMING {
                granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                delimiter: 0,
                delimiterCount: 0,
            };
            fmt.SetTrimming(&trim, &sign)?;
        }
        Ok(fmt)
    }

    pub fn icon_font(&self, size: f32) -> Result<IDWriteTextFormat> {
        self.text_format(
            w!("Segoe Fluent Icons"),
            DWRITE_FONT_WEIGHT_REGULAR,
            size,
            DWRITE_TEXT_ALIGNMENT_CENTER,
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
            false,
        )
        .or_else(|_| {
            self.text_format(
                w!("Segoe MDL2 Assets"),
                DWRITE_FONT_WEIGHT_REGULAR,
                size,
                DWRITE_TEXT_ALIGNMENT_CENTER,
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
                false,
            )
        })
    }

    /// Decodes an image file (JPEG/PNG/BMP/WEBP) to premultiplied 32-bit BGRA pixels.
    /// Can be called on a background thread with its own COM+WIC factory.
    pub fn decode_image_file(path: &str) -> Result<(u32, u32, Vec<u8>)> {
        unsafe {
            let wic: IWICImagingFactory =
                CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)?;
            let decoder = wic.CreateDecoderFromFilename(
                &HSTRING::from(path),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnDemand,
            )?;
            let frame = decoder.GetFrame(0)?;
            let conv = wic.CreateFormatConverter()?;
            conv.Initialize(
                &frame,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )?;
            let (mut w, mut h) = (0u32, 0u32);
            conv.GetSize(&mut w, &mut h)?;
            if w == 0 || h == 0 || (w as u64 * h as u64) > 64_000_000 {
                return Err(windows::Win32::Foundation::E_FAIL.into());
            }
            let stride = w * 4;
            let mut px = vec![0u8; (stride * h) as usize];
            conv.CopyPixels(std::ptr::null(), stride, &mut px)?;
            Ok((w, h, px))
        }
    }
}

pub fn create_hwnd_target_from(
    factory: &ID2D1Factory1,
    hwnd: HWND,
    width: u32,
    height: u32,
) -> Result<ID2D1HwndRenderTarget> {
    let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
        r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        ..Default::default()
    };
    let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
        hwnd,
        pixelSize: D2D_SIZE_U {
            width: width.max(1),
            height: height.max(1),
        },
        presentOptions: D2D1_PRESENT_OPTIONS_NONE,
    };
    unsafe {
        let rt = factory.CreateHwndRenderTarget(&rt_props, &hwnd_props)?;
        rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE);
        Ok(rt)
    }
}

pub fn bitmap_from_bgra(
    rt: &ID2D1HwndRenderTarget,
    width: u32,
    height: u32,
    bgra: &[u8],
) -> Result<ID2D1Bitmap> {
    if width == 0 || height == 0 || bgra.len() < (width * height * 4) as usize {
        return Err(windows::Win32::Foundation::E_INVALIDARG.into());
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
        rt.CreateBitmap(
            D2D_SIZE_U { width, height },
            Some(bgra.as_ptr().cast()),
            width * 4,
            &props,
        )
    }
}

pub fn rect_f(l: f32, t: f32, r: f32, b: f32) -> D2D_RECT_F {
    D2D_RECT_F {
        left: l,
        top: t,
        right: r,
        bottom: b,
    }
}

pub fn rounded(rect: D2D_RECT_F, radius: f32) -> D2D1_ROUNDED_RECT {
    D2D1_ROUNDED_RECT {
        rect,
        radiusX: radius,
        radiusY: radius,
    }
}

pub fn fill_rounded(
    rt: &ID2D1HwndRenderTarget,
    rect: D2D_RECT_F,
    radius: f32,
    color: D2D1_COLOR_F,
) {
    unsafe {
        if let Ok(brush) = rt.CreateSolidColorBrush(&color, None) {
            rt.FillRoundedRectangle(&rounded(rect, radius), &brush);
        }
    }
}

pub fn stroke_rounded(
    rt: &ID2D1HwndRenderTarget,
    rect: D2D_RECT_F,
    radius: f32,
    width: f32,
    color: D2D1_COLOR_F,
) {
    unsafe {
        if let Ok(brush) = rt.CreateSolidColorBrush(&color, None) {
            rt.DrawRoundedRectangle(&rounded(rect, radius), &brush, width, None);
        }
    }
}

pub fn fill_rect(rt: &ID2D1HwndRenderTarget, rect: D2D_RECT_F, color: D2D1_COLOR_F) {
    unsafe {
        if let Ok(brush) = rt.CreateSolidColorBrush(&color, None) {
            rt.FillRectangle(&rect, &brush);
        }
    }
}

pub fn draw_text(
    rt: &ID2D1HwndRenderTarget,
    fmt: &IDWriteTextFormat,
    text: &str,
    rect: D2D_RECT_F,
    color: D2D1_COLOR_F,
) {
    let wide: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        if let Ok(brush) = rt.CreateSolidColorBrush(&color, None) {
            let brush_base: ID2D1Brush = brush.cast().unwrap();
            rt.DrawText(
                &wide,
                fmt,
                &rect,
                &brush_base,
                D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT | D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }
}

/// Draws a Windows 11-style 4-pane Fluent Start logo inside `rect`.
pub fn draw_start_logo(rt: &ID2D1HwndRenderTarget, rect: D2D_RECT_F, dark: bool) {
    let gap = 1.6f32;
    let w = ((rect.right - rect.left) - gap) * 0.5;
    let h = ((rect.bottom - rect.top) - gap) * 0.5;
    let r = 1.6f32;
    let (c_tl, c_tr, c_bl, c_br) = if dark {
        (
            D2D1_COLOR_F { r: 0.42, g: 0.84, b: 1.00, a: 1.0 },
            D2D1_COLOR_F { r: 0.25, g: 0.74, b: 0.99, a: 1.0 },
            D2D1_COLOR_F { r: 0.20, g: 0.68, b: 0.96, a: 1.0 },
            D2D1_COLOR_F { r: 0.06, g: 0.54, b: 0.90, a: 1.0 },
        )
    } else {
        (
            D2D1_COLOR_F { r: 0.14, g: 0.68, b: 0.96, a: 1.0 },
            D2D1_COLOR_F { r: 0.04, g: 0.55, b: 0.88, a: 1.0 },
            D2D1_COLOR_F { r: 0.02, g: 0.49, b: 0.84, a: 1.0 },
            D2D1_COLOR_F { r: 0.00, g: 0.40, b: 0.75, a: 1.0 },
        )
    };
    fill_rounded(rt, rect_f(rect.left, rect.top, rect.left + w, rect.top + h), r, c_tl);
    fill_rounded(
        rt,
        rect_f(rect.left + w + gap, rect.top, rect.right, rect.top + h),
        r,
        c_tr,
    );
    fill_rounded(
        rt,
        rect_f(rect.left, rect.top + h + gap, rect.left + w, rect.bottom),
        r,
        c_bl,
    );
    fill_rounded(
        rt,
        rect_f(rect.left + w + gap, rect.top + h + gap, rect.right, rect.bottom),
        r,
        c_br,
    );
}
