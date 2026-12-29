//! What every surface needs to lay itself out and draw.

use crate::config::Config;
use crate::gfx::*;
use crate::sys::Worker;
use crate::text::{Face, Mask, Text};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::HiDpi::*;

pub struct Ctx {
    pub g: Gpu,
    pub text: Text,
    pub cfg: Config,
    pub worker: Worker,
    /// Pixels per dip on the primary monitor.
    pub scale: f32,
    pub dark: bool,
    pub accent: Color,
    pub monitor: RECT,
    /// Height of a Windows taskbar showing under our bar.
    pub lift: i32,
    pub quads: Quads,
    pub shapes: Vec<Shape>,
}

impl Ctx {
    /// The bottom edge the bar and everything above it stand on.
    pub fn floor(&self) -> i32 {
        self.monitor.bottom - self.lift
    }

    pub fn px(&self, dips: f32) -> f32 {
        dips * self.scale
    }

    pub fn label(&mut self, s: &str, face: Face, size: f32, max: f32) -> Tex {
        let (px, max) = (size * self.scale, max * self.scale);
        self.text.get(&self.g, s, face, px, max)
    }

    pub fn glyph(&mut self, code: char, size: f32) -> Tex {
        let mut b = [0; 4];
        let px = size * self.scale;
        self.text.get(&self.g, code.encode_utf8(&mut b), Face::Icon, px, 0.0)
    }

    /// The same two without the graphics device.
    pub fn text_mask(&mut self, s: &str, face: Face, size: f32, max: f32) -> Mask<'_> {
        self.text.mask(s, face, size * self.scale, max * self.scale)
    }

    pub fn glyph_mask(&mut self, code: char, size: f32) -> Mask<'_> {
        self.text.mask(code.encode_utf8(&mut [0; 4]), Face::Icon, size * self.scale, 0.0)
    }

    pub fn ink(&self, surface: &Surface) -> Color {
        if self.cfg.glass() {
            surface.ink()
        } else if self.dark {
            [0.97, 0.97, 0.97, 1.0]
        } else {
            [0.12, 0.12, 0.12, 1.0]
        }
    }

    pub fn draw_surface(&self, surface: &Surface, optics: &Optics, quads: &mut Quads) -> windows::core::Result<()> {
        if self.cfg.glass() {
            return surface.draw(&self.g, optics, &self.shapes, quads);
        }
        let base = if self.dark { [0.14, 0.14, 0.15, 1.0] } else { [0.96, 0.96, 0.97, 1.0] };
        let content = quads.flat_background(&self.shapes, self.scale, optics.opacity, base, self.accent, self.ink(surface));
        let result = surface.draw(&self.g, optics, &[], quads);
        quads.remove_background(content);
        result
    }

    pub fn optics(&self) -> Optics {
        let s = self.scale;
        Optics { scale: s, goo: 0.0, frost: 0.8, refraction: 20.0 * s, bevel: 15.0 * s, tint: 0.45, opacity: 1.0, shadow: 0.30 }
    }

    pub fn measure_monitor(&mut self) {
        #[cfg(feature = "snapshot")]
        if let Some((monitor, scale)) = crate::snapshot::monitor() {
            (self.monitor, self.scale) = (monitor, scale);
            return;
        }
        (self.monitor, self.scale) = primary_monitor();
    }
}

pub fn primary_monitor() -> (RECT, f32) {
    unsafe {
        let m = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(m, &mut info);
        let (mut dx, mut dy) = (96, 96);
        let _ = GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        (info.rcMonitor, dx as f32 / 96.0)
    }
}
