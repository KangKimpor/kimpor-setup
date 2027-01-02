//! The slim bar along the top: active app, status icons, Control Center button and clock.

use crate::anim::Spring;
use crate::ctx::Ctx;
use crate::gfx::*;
use crate::paper::{self, Paper};
use crate::panel::{volume_icon, State};
use crate::sys::power::{self, Power};
use crate::text::{concentric, snap, Face, Mask};
use crate::tray;
use crate::wnd::{self, Id};
use windows::core::{w, Result, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Globalization::*;
use windows::Win32::Graphics::Gdi::{MonitorFromRect, MONITOR_DEFAULTTONULL};

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Spot {
    Start,
    App,
    Tray,
    /// A notification icon.
    Icon(u32),
    Volume,
    Wifi,
    Battery,
    Control,
    Clock,
}

pub const HEIGHT: f32 = 28.0;

pub struct Bar {
    pub hwnd: HWND,
    /// Never shown: it only tells how bright the wallpaper is, to pick black or white text.
    pub back: Backdrop,
    pub win: RECT,
    spots: Vec<(Spot, f32, f32)>,
    hover: Option<Spot>,
    /// Notification icon focused by Win+B keyboard navigation.
    pub tray_focus: Option<u32>,
    pub down: Option<Spot>,
    pub app: String,
    clock: String,
    pub power: Power,
    /// Currently open menu-bar item (shows the active highlight capsule).
    pub active_spot: Option<Spot>,
    pub control_open: bool,
    pub dirty: bool,
    pub visible: bool,
    /// Whether the window is there at all; it goes once the bar has slid out of sight.
    pub shown: bool,
    /// 0 in place, 1 above the top of the screen.
    pub slide: Spring,
    /// Over an app rather than the wallpaper, so it brings its own background.
    pub solid: bool,
    /// Another display sits on top of this one, and the bar must not slide through it.
    roof: bool,
    #[cfg(feature = "snapshot")]
    pub shot: Shot,
}

impl Bar {
    pub fn new() -> Result<Self> {
        Ok(Self { hwnd: wnd::create(Id::Bar)?, back: Backdrop::new(1, 1), win: RECT::default(), spots: vec![], hover: None, tray_focus: None, down: None, app: String::new(), clock: String::new(), power: power::status(), active_spot: None, control_open: false, dirty: true, visible: false, shown: false, slide: Spring::new(0.0, 30.0, 1.0), solid: false, roof: false, #[cfg(feature = "snapshot")] shot: None })
    }

    pub fn resize(&mut self, ctx: &Ctx) {
        let m = ctx.monitor;
        self.win = RECT { bottom: m.top + ctx.px(HEIGHT).round() as i32, ..m };
        let (w, h) = ((m.right - m.left) as u32, (self.win.bottom - m.top) as u32);
        if (self.back.w, self.back.h) != (w, h) {
            self.back = Backdrop::new(w, h);
        }
        let above = RECT { top: 2 * m.top - self.win.bottom, bottom: m.top, ..m };
        self.roof = !unsafe { MonitorFromRect(&above, MONITOR_DEFAULTTONULL) }.is_invalid();
        wnd::place(self.hwnd, self.at());
        self.dirty = true;
    }

    /// Where it is right now, on its way in or out.
    pub fn at(&self) -> RECT {
        if self.roof {
            return self.win; // there is another display to slide onto
        }
        let up = ((self.win.bottom - self.win.top) as f32 * self.slide.x.clamp(0.0, 1.0)).round() as i32;
        RECT { top: self.win.top - up, bottom: self.win.bottom - up, ..self.win }
    }

    /// Slid all the way out.
    pub fn gone(&self) -> bool {
        self.slide.to > 0.5 && self.slide.resting()
    }

    /// Drawn whenever it changes.
    pub fn seen(&self) -> bool {
        self.visible && !self.gone()
    }

    /// Advances the slide. Returns true while still moving.
    pub fn tick(&mut self, dt: f32) -> bool {
        if self.slide.resting() {
            return false;
        }
        let was = self.at().top;
        if self.roof {
            self.slide.set(self.slide.to);
        }
        self.slide.step(dt);
        let at = self.at();
        if at.top != was {
            wnd::shift(self.hwnd, at.left, at.top);
        }
        true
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

    /// The notification icon under the pointer, and the point below its middle.
    pub fn pointed(&self) -> Option<(u32, (f32, f32))> {
        let Some(Spot::Icon(key)) = self.hover else { return None };
        let s = self.spots.iter().find(|s| s.0 == Spot::Icon(key))?;
        Some((key, (self.win.left as f32 + (s.1 + s.2) * 0.5, self.win.bottom as f32)))
    }

    /// Puts keyboard focus on the menu bar's notification icons. Returns `false` if none are shown.
    pub fn focus_tray(&mut self) -> bool {
        let keys = icon_keys_lr(&self.spots);
        let next = match self.tray_focus {
            Some(k) if keys.contains(&k) => Some(k),
            _ => keys.last().copied(),
        };
        if next != self.tray_focus {
            self.tray_focus = next;
            self.dirty = true;
        }
        next.is_some()
    }

    pub fn clear_tray_focus(&mut self) {
        if self.tray_focus.take().is_some() {
            self.dirty = true;
        }
    }

    pub fn move_tray_focus(&mut self, dir: i32) {
        let keys = icon_keys_lr(&self.spots);
        let next = step_tray_key(&keys, self.tray_focus, dir);
        if next != self.tray_focus {
            self.tray_focus = next;
            self.dirty = true;
        }
    }

    pub fn sync_tray_focus(&mut self) {
        if let Some(cur) = self.tray_focus {
            let keys = icon_keys_lr(&self.spots);
            if !keys.contains(&cur) {
                self.tray_focus = keys.last().copied();
                self.dirty = true;
            }
        }
    }

    /// The keyboard-focused notification icon, and the point below its middle.
    pub fn focused_tray_spot(&self) -> Option<(u32, (f32, f32))> {
        let key = self.tray_focus?;
        let s = self.spots.iter().find(|s| s.0 == Spot::Icon(key))?;
        Some((key, (self.win.left as f32 + (s.1 + s.2) * 0.5, self.win.bottom as f32)))
    }

    /// Where a button begins, in screen px: its menu lines up with that.
    pub fn left_of(&self, spot: Spot) -> f32 {
        self.win.left as f32 + self.spots.iter().find(|s| s.0 == spot).map_or(0.0, |s| s.1)
    }

    /// Sets the highlighted menu-bar item (or clears it).
    pub fn set_active(&mut self, spot: Option<Spot>) {
        let control = spot == Some(Spot::Control);
        if self.active_spot != spot || self.control_open != control {
            self.active_spot = spot;
            self.control_open = control;
            self.dirty = true;
        }
    }

    /// Menu-owning bar spots ordered left to right on screen (for scrubbing and Left/Right keys).
    pub fn menu_spots(&self) -> Vec<Spot> {
        let mut out: Vec<(f32, Spot)> = self
            .spots
            .iter()
            .filter(|(s, ..)| matches!(s, Spot::Start | Spot::App | Spot::Volume | Spot::Control))
            .map(|(s, x0, _)| (*x0, *s))
            .collect();
        out.sort_by(|a, b| a.0.total_cmp(&b.0));
        out.into_iter().map(|(_, s)| s).collect()
    }

    /// Returns the neighbouring menu-owning spot (`dir` = -1 left, +1 right), wrapping around.
    pub fn neighbor_menu_spot(&self, current: Spot, dir: i32) -> Option<Spot> {
        let spots = self.menu_spots();
        if spots.is_empty() {
            return None;
        }
        let idx = spots.iter().position(|s| *s == current)?;
        let next = (idx as i32 + dir).rem_euclid(spots.len() as i32) as usize;
        Some(spots[next])
    }

    /// Centre of the Control Center button in screen px: the panel grows out of it.
    pub fn control_anchor(&self) -> (f32, f32) {
        let x = self.spots.iter().find(|s| s.0 == Spot::Control).map_or(self.win.right as f32 - 40.0, |s| (s.1 + s.2) * 0.5);
        (self.win.left as f32 + x, self.win.bottom as f32)
    }

    pub fn draw(&mut self, ctx: &mut Ctx, st: &State) -> Result<()> {
        self.dirty = false;
        paper::paint(self.hwnd, self.at(), |q| {
            self.lay(q, ctx, st);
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
        // Over an app: the colour of the system, near enough solid, for whatever is behind it.
        let luma = match (self.solid, st.dark) {
            (false, _) => self.back.luma,
            (true, true) => (0.1, 0.1),
            (true, false) => (0.9, 0.9),
        };
        let ink = |l: f32| -> Color { if l > 0.60 { [0.0, 0.0, 0.0, 0.88] } else { [1.0, 1.0, 1.0, 0.96] } };
        let (left, right) = (ink(luma.0), ink(luma.1));
        self.spots.clear();
        // A whisper of shade keeps text legible over busy wallpapers without looking like a bar.
        let shade = |l: f32| if l > 0.60 { [1.0, 1.0, 1.0, 0.10] } else { [0.0, 0.0, 0.0, 0.12] };
        q.wash(0, q.w / 2, shade(luma.0));
        q.wash(q.w / 2, q.w, shade(luma.1));
        if self.solid {
            q.wash(0, q.w, if st.dark { [0.10, 0.10, 0.11, 0.94] } else { [0.96, 0.96, 0.97, 0.94] });
            q.fill(w * 0.5, h, w * 0.5, 0.5 * s, 0.0, alpha(left, 0.16));
        }

        let hover = self.hover;
        let tray_focus = self.tray_focus;
        let active = self.active_spot.or_else(|| self.control_open.then_some(Spot::Control));
        let glow = |q: &mut Paper, spot: Spot, x0: f32, x1: f32, c: Color| {
            let focused = matches!(spot, Spot::Icon(k) if tray_focus == Some(k));
            let on = if active == Some(spot) || focused { 0.24 } else if hover == Some(spot) { 0.15 } else { 0.0 };
            q.pill(snap(x0), snap(x1), snap(3.0 * s), c, on);
        };

        // Left: Start, then the active app.
        let mut x = snap(8.0 * s);
        let x1 = snap(x + 32.0 * s);
        glow(q, Spot::Start, x, x1, left);
        let (mx, d) = ((x + x1) * 0.5, 3.6 * s);
        for (i, j) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
            q.fill(mx + i * d, cy + j * d, 3.0 * s, 3.0 * s, 0.9 * s, left);
        }
        self.spots.push((Spot::Start, x, x1));
        x = x1 + snap(2.0 * s);
        if !self.app.is_empty() {
            let t = ctx.text_mask(&self.app, Face::Semibold, 13.0, 260.0);
            let x1 = snap(x + t.w as f32 + 18.0 * s);
            glow(q, Spot::App, x, x1, left);
            q.mask_cap(&t, x + 9.0 * s, cy, left);
            self.spots.push((Spot::App, x, x1));
        }

        // Right to left: clock, Control Center, battery, Wi-Fi, volume, tray.
        let mut x = snap(w - 8.0 * s);
        let t = ctx.text_mask(&self.clock, Face::Regular, 13.0, 0.0);
        let x0 = snap(x - t.w as f32 - 18.0 * s);
        glow(q, Spot::Clock, x0, x, right);
        q.mask_cap(&t, x0 + 9.0 * s, cy, right);
        self.spots.push((Spot::Clock, x0, x));
        x = x0 - snap(2.0 * s);

        let x0 = snap(x - 34.0 * s);
        glow(q, Spot::Control, x0, x, right);
        let mx = (x0 + x) * 0.5;
        for (y, side) in [(-3.6, 1.0), (3.6, -1.0)] {
            q.stroke(mx, cy + y * s, 7.2 * s, 2.9 * s, 2.9 * s, 1.2 * s, right);
            q.disc(mx + side * 4.3 * s, cy + y * s, 2.9 * s, right);
        }
        self.spots.push((Spot::Control, x0, x));
        x = x0 - snap(2.0 * s);

        if let Some(pct) = self.power.battery {
            let t = ctx.text_mask(&format!("{pct}%"), Face::Regular, 12.0, 0.0);
            // Icon side gets slightly less padding (4 px inner gap vs 8 px outer).
            let x0 = snap(x - t.w as f32 - 44.0 * s);
            glow(q, Spot::Battery, x0, x, right);
            q.mask_cap(&t, x0 + 8.0 * s, cy, right);
            let bx = x - 21.0 * s;
            let (hw, hh) = (11.0 * s, 5.6 * s);
            let outer_r = 3.5 * s;
            let inset = 2.0 * s;
            q.stroke(bx, cy, hw, hh, outer_r, 1.1 * s, alpha(right, 0.55));
            q.fill(bx + hw + 2.0 * s, cy, 0.9 * s, 2.0 * s, 0.9 * s, alpha(right, 0.55));
            let full = (hw - inset) * 2.0;
            let level = full * (pct as f32 / 100.0).clamp(0.06, 1.0);
            let c = if self.power.plugged { [0.20, 0.82, 0.36, 1.0] } else if pct <= 20 { [1.0, 0.27, 0.23, 1.0] } else { right };
            q.fill(bx - hw + inset + level * 0.5, cy, level * 0.5, hh - inset, concentric(outer_r, inset), c);
            self.spots.push((Spot::Battery, x0, x));
            x = x0 - snap(2.0 * s);
        }
        let icons = [(Spot::Wifi, if st.wifi == Some(false) { '\u{EB5E}' } else { '\u{E701}' }), (Spot::Volume, volume_icon(st.volume, st.muted)), (Spot::Tray, if !tray::running() { '\u{E70E}' } else if ctx.cfg.tray { '\u{E76C}' } else { '\u{E76B}' })];
        for (spot, icon) in icons {
            let x0 = snap(x - 30.0 * s);
            glow(q, spot, x0, x, right);
            let g = ctx.glyph_mask(icon, if spot == Spot::Tray { 10.0 } else { 15.0 });
            q.mask_centered(&g, (x0 + x) * 0.5, cy, right);
            self.spots.push((spot, x0, x));
            x = x0 - snap(2.0 * s);
        }
        let mut places = vec![];
        if ctx.cfg.tray {
            // Never into the name of the app.
            let stop = self.spots.iter().find(|p| p.0 == Spot::App).map_or(44.0 * s, |p| p.2) + 12.0 * s;
            let (n, wide) = (tray_icon(s), 26.0 * s);
            tray::with(|all| {
                for i in all.iter().filter(|i| i.seen() && i.px.len() == n * n * 4) {
                    let x0 = x - wide;
                    if x0 < stop {
                        break;
                    }
                    glow(q, Spot::Icon(i.key), x0, x, right);
                    let (px, py) = (((x0 + x - n as f32) * 0.5).round(), ((h - n as f32) * 0.5).round());
                    if i.plain {
                        let a8: Vec<u8> = i.px.iter().skip(3).step_by(4).copied().collect();
                        q.mask(&Mask { w: n as u32, h: n as u32, cap_center: n as f32 * 0.5, ink_cx: n as f32 * 0.5, ink_cy: n as f32 * 0.5, a8: &a8 }, px, py, right);
                    } else {
                        q.picture(&i.px, n, px as usize, py as usize);
                    }
                    self.spots.push((Spot::Icon(i.key), x0, x));
                    let at = self.win;
                    places.push((i.key, RECT { left: at.left + x0 as i32, right: at.left + x as i32, ..at }));
                    x = x0;
                }
            });
        }
        tray::placed(places);
        if let Some(cur) = self.tray_focus {
            let keys = icon_keys_lr(&self.spots);
            if !keys.contains(&cur) {
                self.tray_focus = keys.last().copied();
            }
        }
    }
}

/// Notification icon keys ordered left-to-right on screen.
fn icon_keys_lr(spots: &[(Spot, f32, f32)]) -> Vec<u32> {
    let mut icons: Vec<(f32, u32)> = spots
        .iter()
        .filter_map(|(s, x0, _)| match s {
            Spot::Icon(k) => Some((*x0, *k)),
            _ => None,
        })
        .collect();
    icons.sort_by(|a, b| a.0.total_cmp(&b.0));
    icons.into_iter().map(|(_, k)| k).collect()
}

/// Steps keyboard focus across `keys` (wrapping around). Returns `None` if `keys` is empty.
fn step_tray_key(keys: &[u32], current: Option<u32>, dir: i32) -> Option<u32> {
    if keys.is_empty() {
        return None;
    }
    let idx = current.and_then(|k| keys.iter().position(|x| *x == k)).unwrap_or(keys.len() - 1);
    let next = (idx as i32 + dir).rem_euclid(keys.len() as i32) as usize;
    Some(keys[next])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tray_focus_orders_left_to_right_and_wraps() {
        let spots = vec![
            (Spot::Clock, 900.0, 960.0),
            (Spot::Icon(3), 800.0, 826.0),
            (Spot::Icon(1), 748.0, 774.0),
            (Spot::Icon(2), 774.0, 800.0),
        ];
        let keys = icon_keys_lr(&spots);
        assert_eq!(keys, vec![1, 2, 3]);
        assert_eq!(step_tray_key(&keys, None, -1), Some(2));
        assert_eq!(step_tray_key(&keys, Some(1), -1), Some(3));
        assert_eq!(step_tray_key(&keys, Some(3), 1), Some(1));
        assert_eq!(step_tray_key(&[], Some(1), 1), None);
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
