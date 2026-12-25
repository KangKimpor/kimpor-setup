//! The slim bar along the top: active app, status icons, Control Center button and clock.

use crate::ctx::Ctx;
use crate::gfx::*;
use crate::panel::{volume_icon, State};
use crate::sys::power::{self, Power};
use crate::text::Face;
use crate::wnd::{self, Id};
use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Globalization::*;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Spot {
    Start,
    App,
    Tray,
    Volume,
    Wifi,
    Battery,
    Control,
    Clock,
}

pub const HEIGHT: f32 = 28.0;

pub struct Bar {
    pub hwnd: HWND,
    pub surface: Option<Surface>,
    pub win: RECT,
    spots: Vec<(Spot, f32, f32)>,
    hover: Option<Spot>,
    pub down: Option<Spot>,
    pub app: String,
    clock: String,
    pub power: Power,
    pub control_open: bool,
    pub dirty: bool,
    pub visible: bool,
}

impl Bar {
    pub fn new() -> Result<Self> {
        Ok(Self { hwnd: wnd::create(Id::Bar)?, surface: None, win: RECT::default(), spots: vec![], hover: None, down: None, app: String::new(), clock: String::new(), power: power::status(), control_open: false, dirty: true, visible: false })
    }

    pub fn resize(&mut self, ctx: &Ctx) -> Result<()> {
        let m = ctx.monitor;
        self.win = RECT { bottom: m.top + ctx.px(HEIGHT).round() as i32, ..m };
        let (w, h) = ((m.right - m.left) as u32, (self.win.bottom - m.top) as u32);
        if self.surface.as_ref().is_none_or(|s| s.w != w || s.h != h) {
            self.surface = None;
            // The backdrop is only used to pick black or white text.
            self.surface = Some(Surface::new(&ctx.g, self.hwnd, w, h, true)?);
        }
        wnd::place(self.hwnd, self.win);
        self.dirty = true;
        Ok(())
    }

    /// Refreshes the clock and battery. Returns true if something changed.
    pub fn update(&mut self) -> bool {
        let (clock, power) = (clock(), power::status());
        let changed = clock != self.clock || power != self.power;
        (self.clock, self.power) = (clock, power);
        self.dirty |= changed;
        changed
    }

    pub fn spot_at(&self, x: f32) -> Option<Spot> {
        let x = x - self.win.left as f32;
        self.spots.iter().find(|(_, a, b)| x >= *a && x < *b).map(|s| s.0)
    }

    pub fn on_move(&mut self, x: f32) {
        let h = self.spot_at(x);
        if h != self.hover {
            self.hover = h;
            self.dirty = true;
        }
    }

    pub fn on_leave(&mut self) {
        self.hover = None;
        self.dirty = true;
    }

    /// Centre of the Control Center button in screen px: the panel grows out of it.
    pub fn control_anchor(&self) -> (f32, f32) {
        let x = self.spots.iter().find(|s| s.0 == Spot::Control).map_or(self.win.right as f32 - 40.0, |s| (s.1 + s.2) * 0.5);
        (self.win.left as f32 + x, self.win.bottom as f32)
    }

    pub fn draw(&mut self, ctx: &mut Ctx, st: &State) -> Result<()> {
        let Some(surface) = &self.surface else { return Ok(()) };
        let s = ctx.scale;
        let (w, h) = (surface.w as f32, surface.h as f32);
        let cy = h * 0.5;
        let luma = surface.back.as_ref().map_or((0.3, 0.3), |b| b.luma);
        let ink = |l: f32| -> Color { if l > 0.60 { [0.0, 0.0, 0.0, 0.88] } else { [1.0, 1.0, 1.0, 0.96] } };
        let (left, right) = (ink(luma.0), ink(luma.1));
        let mut q = std::mem::take(&mut ctx.quads);
        q.clear();
        self.spots.clear();
        // A whisper of shade keeps text legible over busy wallpapers without looking like a bar.
        let shade = |l: f32| if l > 0.60 { [1.0, 1.0, 1.0, 0.10] } else { [0.0, 0.0, 0.0, 0.12] };
        q.fill(0.0, 0.0, w * 0.5, h, 0.0, shade(luma.0));
        q.fill(w * 0.5, 0.0, w * 0.5, h, 0.0, shade(luma.1));

        let hover = self.hover;
        let open = self.control_open;
        let glow = |q: &mut Quads, spot: Spot, x0: f32, x1: f32, c: Color| {
            let on = if spot == Spot::Control && open { 0.24 } else if hover == Some(spot) { 0.15 } else { 0.0 };
            q.fill(x0, 3.0 * s, x1 - x0, h - 6.0 * s, (h - 6.0 * s) * 0.5, alpha(c, on));
        };

        // Left: Start, then the active app.
        let mut x = 8.0 * s;
        let x1 = x + 32.0 * s;
        glow(&mut q, Spot::Start, x, x1, left);
        let (mx, d) = ((x + x1) * 0.5, 3.6 * s);
        for (i, j) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
            q.push(Kind::Fill, mx + i * d, cy + j * d, 3.0 * s, 3.0 * s, 0.9 * s, 0.0, 0.0, left, None);
        }
        self.spots.push((Spot::Start, x, x1));
        x = x1 + 2.0 * s;
        if !self.app.is_empty() {
            let t = ctx.label(&self.app, Face::Semibold, 13.0, 260.0);
            let x1 = x + t.w + 18.0 * s;
            glow(&mut q, Spot::App, x, x1, left);
            q.mask(&t, x + 9.0 * s, cy - t.h * 0.5 - 0.5 * s, left);
            self.spots.push((Spot::App, x, x1));
        }

        // Right to left: clock, Control Center, battery, Wi-Fi, volume, tray.
        let mut x = w - 8.0 * s;
        let t = ctx.label(&self.clock, Face::Regular, 13.0, 0.0);
        let x0 = x - t.w - 18.0 * s;
        glow(&mut q, Spot::Clock, x0, x, right);
        q.mask(&t, x0 + 9.0 * s, cy - t.h * 0.5 - 0.5 * s, right);
        self.spots.push((Spot::Clock, x0, x));
        x = x0 - 2.0 * s;

        let x0 = x - 34.0 * s;
        glow(&mut q, Spot::Control, x0, x, right);
        let mx = (x0 + x) * 0.5;
        for (y, side) in [(-3.6, 1.0), (3.6, -1.0)] {
            q.push(Kind::Stroke, mx, cy + y * s, 7.2 * s, 2.9 * s, 2.9 * s, 1.2 * s, 0.0, right, None);
            q.disc(mx + side * 4.3 * s, cy + y * s, 2.9 * s, right);
        }
        self.spots.push((Spot::Control, x0, x));
        x = x0 - 2.0 * s;

        if let Some(pct) = self.power.battery {
            let t = ctx.label(&format!("{pct}%"), Face::Regular, 12.0, 0.0);
            let x0 = x - t.w - 45.0 * s;
            glow(&mut q, Spot::Battery, x0, x, right);
            q.mask(&t, x0 + 8.0 * s, cy - t.h * 0.5 - 0.5 * s, right);
            let bx = x - 21.0 * s;
            let (hw, hh) = (11.0 * s, 5.8 * s);
            q.push(Kind::Stroke, bx, cy, hw, hh, 3.6 * s, 1.1 * s, 0.0, alpha(right, 0.55), None);
            q.push(Kind::Fill, bx + hw + 2.0 * s, cy, 0.9 * s, 2.0 * s, 0.9 * s, 0.0, 0.0, alpha(right, 0.55), None);
            let full = (hw - 2.0 * s) * 2.0;
            let level = full * (pct as f32 / 100.0).clamp(0.06, 1.0);
            let c = if self.power.plugged { [0.20, 0.82, 0.36, 1.0] } else if pct <= 20 { [1.0, 0.27, 0.23, 1.0] } else { right };
            q.fill(bx - hw + 2.0 * s, cy - hh + 2.0 * s, level, (hh - 2.0 * s) * 2.0, 2.0 * s, c);
            self.spots.push((Spot::Battery, x0, x));
            x = x0 - 2.0 * s;
        }
        let icons = [(Spot::Wifi, if st.wifi == Some(false) { '\u{EB5E}' } else { '\u{E701}' }), (Spot::Volume, volume_icon(st.volume, st.muted)), (Spot::Tray, '\u{E70E}')];
        for (spot, icon) in icons {
            let x0 = x - 30.0 * s;
            glow(&mut q, spot, x0, x, right);
            let g = ctx.glyph(icon, if spot == Spot::Tray { 10.0 } else { 15.0 });
            q.mask_centered(&g, (x0 + x) * 0.5, cy, right);
            self.spots.push((spot, x0, x));
            x = x0 - 2.0 * s;
        }

        let r = surface.draw(&ctx.g, &ctx.optics(), &[], &q);
        ctx.quads = q;
        self.dirty = false;
        r
    }
}

fn clock() -> String {
    let mut buf = [0u16; 64];
    unsafe {
        let n = GetDateFormatEx(PCWSTR::null(), ENUM_DATE_FORMATS_FLAGS(0), None, w!("ddd MMM d"), Some(&mut buf), PCWSTR::null());
        let date = String::from_utf16_lossy(&buf[..(n as usize).saturating_sub(1)]);
        let n = GetTimeFormatEx(PCWSTR::null(), TIME_NOSECONDS, None, PCWSTR::null(), Some(&mut buf));
        let time = String::from_utf16_lossy(&buf[..(n as usize).saturating_sub(1)]);
        format!("{date}  {time}")
    }
}
