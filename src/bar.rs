//! Text and hit targets to either side of the dock on the bottom strip.

use crate::ctx::Ctx;
use crate::gfx::*;
use crate::paper::{self, Paper};
use crate::panel::{volume_icon, State};
use crate::sys::power::{self, Power};
use crate::strip;
use crate::text::{Face, Mask};
use crate::tray;
use crate::wnd::{self, Id};
use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Globalization::*;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Spot {
    Start,
    App,
    Tray,
    MoreTray,
    /// A notification icon.
    Icon(u32),
    Volume,
    Wifi,
    Battery,
    Control,
    Clock,
}

pub struct Bar {
    pub hwnd: HWND,
    pub win: RECT,
    spots: Vec<(Spot, f32, f32)>,
    hover: Option<Spot>,
    pub down: Option<Spot>,
    pub app: String,
    clock: String,
    pub power: Power,
    pub control_open: bool,
    pub dirty: bool,
    pub shown: bool,
    pub ink: Color,
    offset: usize,
    tray_page: usize,
    tray_pages: usize,
    #[cfg(feature = "snapshot")]
    pub shot: Shot,
}

impl Bar {
    pub fn new() -> Result<Self> {
        Ok(Self { hwnd: wnd::create(Id::Bar)?, win: RECT::default(), spots: vec![], hover: None, down: None, app: String::new(), clock: String::new(), power: power::status(), control_open: false, dirty: true, shown: false, ink: WHITE, offset: 0, tray_page: 0, tray_pages: 1, #[cfg(feature = "snapshot")] shot: None })
    }

    pub fn resize(&mut self, rect: RECT) {
        self.win = rect;
        wnd::reshape(self.hwnd, rect);
        self.dirty = true;
    }

    pub fn slide(&mut self, offset: i32) {
        let offset = offset.max(0) as usize;
        self.dirty |= self.offset != offset;
        self.offset = offset;
    }

    pub fn compact_tray(&self) -> bool {
        self.tray_pages > 1 && !self.spots.iter().any(|s| s.0 == Spot::MoreTray)
    }

    pub fn page_tray(&mut self, next: bool) {
        self.tray_page = (self.tray_page + if next { 1 } else { self.tray_pages - 1 }) % self.tray_pages;
        self.dirty = true;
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
        self.dirty |= self.hover.take().is_some();
    }

    /// The notification icon under the pointer, and the point above its middle.
    pub fn pointed(&self) -> Option<(u32, (f32, f32))> {
        let Some(Spot::Icon(key)) = self.hover else { return None };
        let s = self.spots.iter().find(|s| s.0 == Spot::Icon(key))?;
        Some((key, (self.win.left as f32 + (s.1 + s.2) * 0.5, self.win.top as f32)))
    }

    /// Where a button begins, in screen px: its menu lines up with that.
    pub fn left_of(&self, spot: Spot) -> f32 {
        self.win.left as f32 + self.spots.iter().find(|s| s.0 == spot).map_or(0.0, |s| s.1)
    }

    /// Centre of the Control Center button in screen px: the panel grows out of it.
    pub fn control_anchor(&self) -> (f32, f32) {
        let x = self.spots.iter().find(|s| s.0 == Spot::Control).map_or((self.win.right - self.win.left) as f32 - 40.0, |s| (s.1 + s.2) * 0.5);
        (self.win.left as f32 + x, self.win.top as f32)
    }

    pub fn draw(&mut self, ctx: &mut Ctx, st: &State) -> Result<()> {
        self.dirty = false;
        paper::paint(self.hwnd, self.win, |q| {
            self.lay(q, ctx, st);
            q.slide_down(self.offset);
            #[cfg(feature = "snapshot")]
            {
                self.shot = Some((q.bytes(), q.w, q.h));
            }
        })
    }

    fn lay(&mut self, q: &mut Paper, ctx: &mut Ctx, st: &State) {
        let s = ctx.scale;
        let (w, h) = (q.w as f32, q.h as f32);
        let cy = h * 0.5;
        let lane = strip::lanes(w, s);
        let (left, right) = (self.ink, self.ink);
        self.spots.clear();
        // The strip itself is painted in the dock's composition surface. This layer catches
        // clicks on either wing, including the space between buttons.
        q.wash(0, q.w, [0.0, 0.0, 0.0, 1.0 / 255.0]);

        let hover = self.hover;
        let open = self.control_open;
        let glass = ctx.cfg.glass();
        let accent = ctx.accent;
        let glow = |q: &mut Paper, spot: Spot, x0: f32, x1: f32, c: Color| {
            let active = spot == Spot::Control && open;
            let on = if active { 0.20 } else if hover == Some(spot) { 0.12 } else { 0.0 };
            let radius = if glass { 16.0 } else { 5.0 };
            q.fill((x0 + x1) * 0.5, cy, (x1 - x0) * 0.5, 16.0 * s, radius * s, alpha(if active && !glass { accent } else { c }, on));
        };

        // Left: Start, then the active app.
        let mut x = 8.0 * s;
        let x1 = x + 32.0 * s;
        glow(q, Spot::Start, x, x1, left);
        let (mx, d) = ((x + x1) * 0.5, 3.6 * s);
        for (i, j) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
            q.fill(mx + i * d, cy + j * d, 3.0 * s, 3.0 * s, 0.9 * s, left);
        }
        self.spots.push((Spot::Start, x, x1));
        x = x1 + 2.0 * s;
        let name_width = (lane.left - x) / s - 24.0;
        if !self.app.is_empty() && name_width >= 16.0 {
            let t = ctx.text_mask(&self.app, Face::Semibold, 13.0, name_width);
            let x1 = (x + t.w as f32 + 18.0 * s).min(lane.left);
            glow(q, Spot::App, x, x1, left);
            q.mask(&t, x + 9.0 * s, cy - t.h as f32 * 0.5 - 0.5 * s, left);
            self.spots.push((Spot::App, x, x1));
        }

        let has_explorer = crate::taskbar::has_explorer();
        // Right to left: clock, Control Center, battery, Wi-Fi, volume, tray.
        let mut x = w - 8.0 * s;
        let clock_width = ((w - lane.right) / s - 172.0).clamp(42.0, 98.0);
        let (date, time) = self.clock.rsplit_once("  ").unwrap_or(("", self.clock.as_str()));
        let split = !date.is_empty()
            && ctx.text_mask(&self.clock, Face::Regular, 13.0, 0.0).w as f32 > clock_width * s;
        let time_text = if split { time } else { &self.clock };
        let date_width = if split { ctx.text_mask(date, Face::Regular, 10.5, clock_width).w } else { 0 };
        let t = ctx.text_mask(time_text, Face::Regular, 13.0, clock_width);
        let x0 = x - t.w.max(date_width) as f32 - 18.0 * s;
        let mx = (x0 + x) * 0.5;
        if has_explorer {
            glow(q, Spot::Clock, x0, x, right);
        }
        q.mask_centered(&t, mx, cy - if split { 6.0 * s } else { 0.5 * s }, right);
        if split {
            let d = ctx.text_mask(date, Face::Regular, 10.5, clock_width);
            q.mask_centered(&d, mx, cy + 8.0 * s, alpha(right, 0.78));
        }
        self.spots.push((Spot::Clock, x0, x));
        x = x0 - 2.0 * s;

        let x0 = x - 34.0 * s;
        glow(q, Spot::Control, x0, x, right);
        let mx = (x0 + x) * 0.5;
        for (y, side) in [(-3.6, 1.0), (3.6, -1.0)] {
            q.stroke(mx, cy + y * s, 7.2 * s, 2.9 * s, 2.9 * s, 1.2 * s, right);
            q.disc(mx + side * 4.3 * s, cy + y * s, 2.9 * s, right);
        }
        self.spots.push((Spot::Control, x0, x));
        x = x0 - 2.0 * s;

        if let Some(pct) = self.power.battery.filter(|_| x >= lane.right + 66.0 * s) {
            let t = ctx.text_mask(&format!("{pct}%"), Face::Regular, 12.0, 30.0);
            let x0 = x - t.w as f32 - 33.0 * s;
            glow(q, Spot::Battery, x0, x, right);
            q.mask(&t, x0 + 3.0 * s, cy - t.h as f32 * 0.5 - 0.5 * s, right);
            let bx = x - 15.0 * s;
            let (hw, hh) = (8.0 * s, 4.6 * s);
            q.stroke(bx, cy, hw, hh, 3.6 * s, 1.1 * s, alpha(right, 0.55));
            q.fill(bx + hw + 2.0 * s, cy, 0.9 * s, 2.0 * s, 0.9 * s, alpha(right, 0.55));
            let full = (hw - 2.0 * s) * 2.0;
            let level = full * (pct as f32 / 100.0).clamp(0.06, 1.0);
            let c = if self.power.plugged { [0.20, 0.82, 0.36, 1.0] } else if pct <= 20 { [1.0, 0.27, 0.23, 1.0] } else { right };
            q.fill(bx - hw + 2.0 * s + level * 0.5, cy, level * 0.5, hh - 2.0 * s, 2.0 * s, c);
            self.spots.push((Spot::Battery, x0, x));
            x = x0 - 2.0 * s;
        }
        let icons = [(Spot::Wifi, if st.wifi == Some(false) { '\u{EB5E}' } else { '\u{E701}' }), (Spot::Volume, volume_icon(st.volume, st.muted)), (Spot::Tray, if !tray::running() { '\u{E70E}' } else if ctx.cfg.tray { '\u{E76C}' } else { '\u{E76B}' })];
        for (spot, icon) in icons {
            if spot == Spot::Tray && !tray::running() && !has_explorer {
                continue;
            }
            let x0 = x - 30.0 * s;
            if x0 < lane.right + if spot == Spot::Tray { 0.0 } else { 30.0 * s } {
                continue;
            }
            glow(q, spot, x0, x, right);
            let g = ctx.glyph_mask(icon, if spot == Spot::Tray { 10.0 } else { 15.0 });
            q.mask_centered(&g, (x0 + x) * 0.5, cy, right);
            self.spots.push((spot, x0, x));
            x = x0 - 2.0 * s;
        }
        let mut places = vec![];
        self.tray_pages = 1;
        if ctx.cfg.tray {
            let (n, wide) = (tray_icon(s), 26.0 * s);
            let count = ((x - lane.right) / wide).floor().max(0.0) as usize;
            tray::with(|all| {
                let icons: Vec<_> = all.iter().filter(|i| i.seen() && i.px.len() == n * n * 4).collect();
                let overflow = icons.len() > count;
                // With a single slot the existing tray button advances through the icons.
                let per_page = if overflow { count.saturating_sub(1).max(1) } else { count.max(1) };
                self.tray_pages = icons.len().div_ceil(per_page).max(1);
                self.tray_page = self.tray_page.min(self.tray_pages - 1);
                if overflow && count > 1 {
                    let x0 = x - wide;
                    glow(q, Spot::MoreTray, x0, x, right);
                    let g = ctx.glyph_mask('\u{E712}', 12.0);
                    q.mask_centered(&g, (x0 + x) * 0.5, cy, right);
                    self.spots.push((Spot::MoreTray, x0, x));
                    x = x0;
                }
                for i in icons.into_iter().skip(self.tray_page * per_page).take(per_page.min(count)) {
                    let x0 = x - wide;
                    glow(q, Spot::Icon(i.key), x0, x, right);
                    let (px, py) = (((x0 + x - n as f32) * 0.5).round(), ((h - n as f32) * 0.5).round());
                    if i.plain {
                        let a8: Vec<u8> = i.px.iter().skip(3).step_by(4).copied().collect();
                        q.mask(&Mask { w: n as u32, h: n as u32, a8: &a8 }, px, py, right);
                    } else {
                        q.picture(&i.px, n, px as usize, py as usize);
                    }
                    self.spots.push((Spot::Icon(i.key), x0, x));
                    places.push((i.key, RECT { left: self.win.left + x0 as i32, right: self.win.left + x as i32, ..self.win }));
                    x = x0;
                }
            });
        }
        tray::placed(places);
    }
}

/// Size of a notification icon in pixels.
pub fn tray_icon(scale: f32) -> usize {
    (16.0 * scale).round() as usize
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
