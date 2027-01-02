//! What every surface needs to lay itself out and draw.

use crate::config::Config;
use crate::gfx::*;
use crate::sys::Worker;
use crate::text::{Face, Mask, Placed, Text};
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
    pub monitor: RECT,
    pub monitor_name: String,
    pub quads: Quads,
    pub shapes: Vec<Shape>,
}

impl Ctx {
    pub fn px(&self, dips: f32) -> f32 {
        dips * self.scale
    }

    pub fn label(&mut self, s: &str, face: Face, size: f32, max: f32) -> Tex {
        let (px, max) = (size * self.scale, max * self.scale);
        self.text.get(&self.g, s, face, px, max)
    }

    pub fn label_placed(&mut self, s: &str, face: Face, size: f32, max: f32) -> Placed {
        let (px, max) = (size * self.scale, max * self.scale);
        self.text.get_placed(&self.g, s, face, px, max)
    }

    pub fn glyph(&mut self, code: char, size: f32) -> Tex {
        let mut b = [0; 4];
        let px = size * self.scale;
        self.text.get(&self.g, code.encode_utf8(&mut b), Face::Icon, px, 0.0)
    }

    pub fn glyph_placed(&mut self, code: char, size: f32) -> Placed {
        let mut b = [0; 4];
        let px = size * self.scale;
        self.text.get_placed(&self.g, code.encode_utf8(&mut b), Face::Icon, px, 0.0)
    }

    /// The same two without the graphics device.
    pub fn text_mask(&mut self, s: &str, face: Face, size: f32, max: f32) -> Mask<'_> {
        self.text.mask(s, face, size * self.scale, max * self.scale)
    }

    pub fn glyph_mask(&mut self, code: char, size: f32) -> Mask<'_> {
        self.text.mask(code.encode_utf8(&mut [0; 4]), Face::Icon, size * self.scale, 0.0)
    }

    pub fn optics(&self) -> Optics {
        let s = self.scale;
        Optics { scale: s, goo: 0.0, frost: 0.8, refraction: 20.0 * s, bevel: 15.0 * s, tint: 0.45, opacity: 1.0, shadow: 0.30 }
    }

    pub fn measure_monitor(&mut self) {
        (self.monitor, self.scale, self.monitor_name) = primary_monitor();
    }
}

pub fn primary_monitor() -> (RECT, f32, String) {
    unsafe {
        let m = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        let _ = GetMonitorInfoW(m, std::ptr::addr_of_mut!(info).cast());
        let name = String::from_utf16_lossy(&info.szDevice).trim_end_matches('\0').to_string();
        let (mut dx, mut dy) = (96, 96);
        let _ = GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        (info.monitorInfo.rcMonitor, dx as f32 / 96.0, name)
    }
}
