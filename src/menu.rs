//! Glass context menu with actions, check marks, sliders and separators.

use crate::anim::{lerp, smooth, Spring};
use crate::ctx::Ctx;
use crate::gfx::*;
use crate::panel::{retarget, slider};
use crate::text::{animations_on, concentric, Face};
use crate::wnd::{self, Id};
use std::time::{Duration, Instant};
use windows::core::Result;
use windows::Win32::Foundation::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;

#[derive(Clone, Debug, PartialEq)]
pub enum Do {
    Raise(isize),
    /// These name the app by path: dock positions can shift while the menu is open.
    NewWindow(String),
    Files(String),
    FilesSettings(String),
    Pin(String),
    Unpin(String),
    Options(String),
    ShowInFiles(String),
    ShowAllWindows(String),
    HideApp(String),
    CloseAll(String),
    OpenTrash,
    EmptyTrash,
    AutoHide,
    FullScreen,
    ClearIcons,
    ClickMinimise,
    Replace,
    InCaptures,
    AtLogin,
    Size,
    Magnify,
    SetOutput(String),
    /// Opens something through the shell.
    Open(String),
    /// Notification icons in the bar.
    Tray,
    /// Windows' own, for once.
    Peek,
    Lock,
    Sleep,
    /// Asks before doing the next one.
    Ask(&'static str, &'static str),
    /// Runs `shutdown` with this.
    Leave(&'static str),
    Nothing,
    Quit,
}

pub enum Row {
    Action(String, Do),
    Check(String, bool, Do),
    /// Title, value 0..1, what it controls.
    Slider(&'static str, f32, Do),
    Line,
}

pub enum Out {
    Run(Do),
    Slide(Do, f32),
    /// Left/Right pressed while a menu-bar menu is open (-1 = left, +1 = right).
    Neighbor(i32),
}

const ROW: f32 = 28.0;
const SLIDER: f32 = 44.0;
const LINE: f32 = 9.0;
const PAD: f32 = 6.0;
const SIDE: f32 = 28.0;
const BLINK_DURATION: f32 = 0.08;
const TYPE_AHEAD_RESET: Duration = Duration::from_millis(700);

impl Row {
    fn height(&self) -> f32 {
        match self {
            Row::Line => LINE,
            Row::Slider(..) => SLIDER,
            _ => ROW,
        }
    }
    fn selectable(&self) -> bool {
        matches!(self, Row::Action(..) | Row::Check(..))
    }
    fn label(&self) -> Option<&str> {
        match self {
            Row::Action(t, _) | Row::Check(t, ..) => Some(t.as_str()),
            _ => None,
        }
    }
}

/// Where a menu goes from the point it is opened at.
#[derive(Clone, Copy, PartialEq)]
pub enum At {
    /// Centred above it.
    Above,
    /// Below, and to the left or right of it.
    Left,
    Right,
}

pub struct Menu {
    pub hwnd: HWND,
    pub surface: Option<Surface>,
    pub win: RECT,
    pub open: bool,
    rows: Vec<Row>,
    width: f32,
    vis: Spring,
    hover: Option<usize>,
    drag: Option<usize>,
    /// Subtle rubber-band stretch on an actively dragged slider row.
    stretch: Spring,
    knob: Spring,
    /// Grows from the bottom edge when it opens above its anchor.
    up: bool,
    /// Single ~80 ms confirmation blink on the chosen row while fading begins right after.
    blink: Option<(usize, f32)>,
    /// True when this menu belongs to a menu-bar item (enables Left/Right neighbour switching).
    pub bar_menu: bool,
    type_buf: String,
    type_at: Option<Instant>,
    pub dirty: bool,
}

impl Menu {
    pub fn new() -> Result<Self> {
        Ok(Self {
            hwnd: wnd::create(Id::Menu)?,
            surface: None,
            win: RECT::default(),
            open: false,
            rows: vec![],
            width: 0.0,
            vis: Spring::new(0.0, 56.0, 1.0),
            hover: None,
            drag: None,
            stretch: Spring::new(0.0, 38.0, 0.85),
            knob: Spring::new(0.0, 36.0, 0.85),
            up: true,
            blink: None,
            bar_menu: false,
            type_buf: String::new(),
            type_at: None,
            dirty: false,
        })
    }

    /// Lays the menu out at `x` (centred when `up`, right-aligned otherwise) next to `y`.
    pub fn prepare(&mut self, ctx: &mut Ctx, rows: Vec<Row>, x: f32, y: f32, at: At) -> Result<()> {
        let up = at == At::Above;
        let s = ctx.scale;
        let mut wide = 170f32;
        for r in &rows {
            if let Row::Action(t, _) | Row::Check(t, ..) = r {
                let gutter = if matches!(r, Row::Check(..)) { 26.0 } else { 0.0 };
                wide = wide.max(ctx.label(t, Face::Regular, 13.0, 300.0).w / s + 32.0 + gutter);
            }
        }
        let tall: f32 = rows.iter().map(Row::height).sum::<f32>() + PAD * 2.0;
        self.surface = None; // a window can only have one composition target
        self.rows = rows;
        self.width = wide;
        self.up = up;
        self.blink = None;
        self.bar_menu = false;
        self.type_buf.clear();
        self.type_at = None;
        let (w, h) = ((wide + SIDE * 2.0) * s, (tall + SIDE * 2.0) * s);
        let mon = ctx.monitor;
        let edge = (SIDE - 8.0) * s;
        let left = match at {
            At::Above => x - w * 0.5,
            At::Left => x + SIDE * s - w,
            At::Right => x - SIDE * s,
        };
        let left = left.min(mon.right as f32 + edge - w).max(mon.left as f32 - edge);
        let top = if up { y - h + SIDE * s } else { y - SIDE * s }.min(mon.bottom as f32 + edge - h).max(mon.top as f32 - edge);
        self.win = RECT { left: left as i32, top: top as i32, right: (left + w).ceil() as i32, bottom: (top + h).ceil() as i32 };
        let (w, h) = (self.win.right - self.win.left, self.win.bottom - self.win.top);
        self.surface = Some(Surface::new(&ctx.g, self.hwnd, w as u32, h as u32, true)?);
        wnd::place(self.hwnd, self.win);
        self.hover = None;
        self.drag = None;
        self.stretch.set(0.0);
        Ok(())
    }

    pub fn reveal(&mut self) {
        self.open = true;
        self.blink = None;
        if animations_on() {
            // Menus appear crisp and readable from frame 1 (settle within ~80 ms).
            self.vis = Spring::new(0.85, 68.0, 1.0);
            self.vis.to = 1.0;
        } else {
            self.vis.set(1.0);
        }
        self.dirty = true;
    }

    /// Gone at once.
    pub fn vanish(&mut self) {
        self.open = false;
        self.blink = None;
        self.bar_menu = false;
        self.surface = None;
        self.rows.clear();
        self.type_buf.clear();
        wnd::show(self.hwnd, false);
    }

    pub fn close(&mut self) {
        self.open = false;
        self.drag = None;
        self.blink = None;
        self.stretch.to = 0.0;
        self.type_buf.clear();
        if animations_on() {
            // Fast fade-out well under 150 ms.
            self.vis = retarget(self.vis, 0.0, 46.0, 1.0);
        } else {
            self.vanish();
            return;
        }
        self.dirty = true;
    }

    pub fn contains_screen(&self, s: f32, sx: f32, sy: f32) -> bool {
        self.surface.is_some() && self.contains(s, sx, sy)
    }

    fn row_at(&self, s: f32, sx: f32, sy: f32) -> Option<usize> {
        let (x, y) = ((sx - self.win.left as f32) / s - SIDE, (sy - self.win.top as f32) / s - SIDE);
        if x < 0.0 || x > self.width {
            return None;
        }
        let mut top = PAD;
        for (i, r) in self.rows.iter().enumerate() {
            if y >= top && y < top + r.height() {
                return Some(i);
            }
            top += r.height();
        }
        None
    }

    fn contains(&self, s: f32, sx: f32, sy: f32) -> bool {
        let (x, y) = ((sx - self.win.left as f32) / s - SIDE, (sy - self.win.top as f32) / s - SIDE);
        let tall: f32 = self.rows.iter().map(Row::height).sum::<f32>() + PAD * 2.0;
        x >= 0.0 && x <= self.width && y >= 0.0 && y <= tall
    }

    fn slide(&mut self, s: f32, i: usize, sx: f32) -> Option<Out> {
        let x = (sx - self.win.left as f32) / s - SIDE;
        let Row::Slider(_, v, d) = &mut self.rows[i] else { return None };
        let t = (x - 16.0) / (self.width - 32.0);
        *v = t.clamp(0.0, 1.0);
        let over = if t < 0.0 {
            -rubber_band(-t)
        } else if t > 1.0 {
            rubber_band(t - 1.0)
        } else {
            0.0
        };
        self.stretch.set(over);
        self.dirty = true;
        Some(Out::Slide(d.clone(), *v))
    }

    pub fn on_move(&mut self, s: f32, x: f32, y: f32) -> Option<Out> {
        if let Some(i) = self.drag {
            return self.slide(s, i, x);
        }
        let h = self.row_at(s, x, y).filter(|i| self.rows[*i].selectable());
        if h != self.hover {
            self.hover = h;
            self.dirty = true;
        }
        None
    }

    pub fn on_leave(&mut self) {
        if self.blink.is_none() {
            self.hover = None;
            self.dirty = true;
        }
    }

    pub fn on_down(&mut self, s: f32, x: f32, y: f32) -> Option<Out> {
        if !self.open {
            return None;
        }
        if !self.contains(s, x, y) {
            self.close();
            return None;
        }
        let i = self.row_at(s, x, y)?;
        if matches!(self.rows[i], Row::Slider(..)) {
            self.drag = Some(i);
            return self.slide(s, i, x);
        }
        None
    }

    pub fn on_up(&mut self, s: f32, x: f32, y: f32) -> Option<Out> {
        self.dirty = true;
        if self.drag.take().is_some() {
            self.stretch.to = 0.0;
            return None;
        }
        if !self.open {
            return None;
        }
        let i = self.row_at(s, x, y)?;
        self.choose(i)
    }

    pub fn cancel_drag(&mut self) {
        self.drag = None;
        self.stretch.to = 0.0;
        self.dirty = true;
    }

    fn choose(&mut self, i: usize) -> Option<Out> {
        match &self.rows[i] {
            Row::Action(_, d) | Row::Check(_, _, d) => {
                let d = d.clone();
                self.open = false;
                self.drag = None;
                self.type_buf.clear();
                if animations_on() {
                    // Start the action immediately while the chosen row blinks once (~80 ms).
                    self.hover = Some(i);
                    self.blink = Some((i, 0.0));
                    self.dirty = true;
                } else {
                    self.vanish();
                }
                Some(Out::Run(d))
            }
            _ => None,
        }
    }

    pub fn on_char(&mut self, c: char) {
        if !self.open || c.is_control() || (c == ' ' && self.type_buf.is_empty()) {
            return;
        }
        let now = Instant::now();
        if self.type_at.is_none_or(|t| now.duration_since(t) > TYPE_AHEAD_RESET) {
            self.type_buf.clear();
        }
        self.type_at = Some(now);
        for lc in c.to_lowercase() {
            self.type_buf.push(lc);
        }
        if let Some(i) = find_type_ahead(&self.rows, &self.type_buf, self.hover) {
            self.hover = Some(i);
            self.dirty = true;
        }
    }

    pub fn on_key(&mut self, vk: VIRTUAL_KEY) -> Option<Out> {
        let n = self.rows.len();
        if !self.open || n == 0 {
            return None;
        }
        self.dirty = true;
        match vk {
            VK_ESCAPE => self.close(),
            VK_LEFT if self.bar_menu => return Some(Out::Neighbor(-1)),
            VK_RIGHT if self.bar_menu => return Some(Out::Neighbor(1)),
            VK_DOWN | VK_UP => {
                let step = if vk == VK_DOWN { 1 } else { n - 1 };
                let mut i = self.hover.unwrap_or(if vk == VK_DOWN { n - 1 } else { 0 });
                for _ in 0..n {
                    i = (i + step) % n;
                    if self.rows[i].selectable() {
                        self.hover = Some(i);
                        break;
                    }
                }
            }
            VK_HOME => self.hover = self.rows.iter().position(Row::selectable),
            VK_END => self.hover = self.rows.iter().rposition(Row::selectable),
            VK_RETURN | VK_SPACE => return self.hover.and_then(|i| self.choose(i)),
            _ => {}
        }
        None
    }

    pub fn tick(&mut self, dt: f32) -> bool {
        if self.surface.is_none() {
            return false;
        }
        let mut busy = false;
        if let Some((row, elapsed)) = &mut self.blink {
            *elapsed += dt;
            let _ = *row;
            if *elapsed >= BLINK_DURATION {
                self.blink = None;
                self.vis = retarget(self.vis, 0.0, 46.0, 1.0);
            }
            busy = true;
        }
        self.knob.to = self.drag.is_some() as u32 as f32;
        busy |= self.vis.step(dt) | self.knob.step(dt) | self.stretch.step(dt);
        if !self.open && self.blink.is_none() && self.vis.x < 0.02 {
            self.vanish();
            return false;
        }
        busy
    }

    pub fn draw(&mut self, ctx: &mut Ctx) -> Result<()> {
        let Some(surface) = &self.surface else { return Ok(()) };
        let s = ctx.scale;
        let v = self.vis.x.clamp(0.0, 1.0);
        let k = lerp(0.97, 1.0, v);
        let (w, h) = (surface.w as f32 - 2.0 * SIDE * s, surface.h as f32 - 2.0 * SIDE * s);
        let cx = surface.w as f32 * 0.5;
        let cy = if self.up { surface.h as f32 - SIDE * s - h * 0.5 * k } else { SIDE * s + h * 0.5 * k };
        let outer_r = 15.0 * s;
        let inner_r = concentric(outer_r, PAD * s);
        ctx.shapes.clear();
        ctx.shapes.push(Shape { cx, cy, hx: w * 0.5 * k, hy: h * 0.5 * k, radius: outer_r, fill: 0.0, lift: 0.0, opacity: 1.0 });
        let mut q = std::mem::take(&mut ctx.quads);
        q.clear();
        let ink = surface.ink();
        let a = smooth(0.15, 1.0, v);
        let x = SIDE * s;
        let mut y = (SIDE + PAD) * s;
        let checks = self.rows.iter().any(|r| matches!(r, Row::Check(..)));
        for (i, r) in self.rows.iter().enumerate() {
            let rh = r.height() * s;
            // Single blink: off for first half of BLINK_DURATION, on for second half.
            let hot = match self.blink {
                Some((bi, t)) if bi == i => t >= BLINK_DURATION * 0.5,
                Some(_) => false,
                None => self.hover == Some(i),
            };
            if hot {
                q.fill(x + PAD * s, y, w - 2.0 * PAD * s, rh, inner_r, [0.04, 0.48, 1.0, 0.92 * a]);
            }
            match r {
                Row::Line => q.fill(x + 16.0 * s, y + rh * 0.5 - 0.5, w - 32.0 * s, 1.0, 0.0, alpha(ink, 0.20 * a)),
                Row::Action(t, _) | Row::Check(t, ..) => {
                    let t = ctx.label_placed(t, Face::Regular, 13.0, 300.0);
                    let gutter = if checks { 20.0 } else { 0.0 };
                    q.mask(&t, x + (16.0 + gutter) * s, t.cap_top(y + rh * 0.5), alpha(if hot { WHITE } else { ink }, a));
                    if matches!(r, Row::Check(_, true, _)) {
                        let g = ctx.glyph_placed('\u{E73E}', 12.0);
                        let (gx, gy) = g.optical_at(x + 21.0 * s, y + rh * 0.5);
                        q.mask(&g, gx, gy, alpha(if hot { WHITE } else { ink }, a));
                    }
                }
                Row::Slider(t, val, _) => {
                    let t = ctx.label_placed(t, Face::Regular, 12.0, 300.0);
                    q.mask(&t, x + 16.0 * s, t.cap_top(y + 13.0 * s), alpha(ink, 0.8 * a));
                    let (knob, st) = if self.drag == Some(i) { (self.knob.x, self.stretch.x) } else { (0.0, 0.0) };
                    slider(&mut q, s, x + 16.0 * s + st * 4.0 * s, x + w - 16.0 * s + st * 4.0 * s, y + 31.0 * s, *val, alpha(ink, a), knob.max(0.35));
                }
            }
            y += rh;
        }
        let o = Optics { frost: 0.97, refraction: 14.0 * s, bevel: 11.0 * s, tint: 0.72, opacity: v, ..ctx.optics() };
        let r = surface.draw(&ctx.g, &o, &ctx.shapes, &q);
        ctx.quads = q;
        self.dirty = false;
        r
    }
}

fn rubber_band(overshoot: f32) -> f32 {
    let x = overshoot.max(0.0);
    (x * 0.55) / (1.0 + x * 2.2)
}

fn find_type_ahead(rows: &[Row], query: &str, current: Option<usize>) -> Option<usize> {
    if query.is_empty() || rows.is_empty() {
        return None;
    }
    let q = query.to_lowercase();
    let start = if q.chars().count() == 1 { current.map_or(0, |i| (i + 1) % rows.len()) } else { current.unwrap_or(0) };
    for offset in 0..rows.len() {
        let i = (start + offset) % rows.len();
        if let Some(label) = rows[i].label() {
            if label.to_lowercase().starts_with(&q) {
                return Some(i);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn type_ahead_matches_prefix_and_wraps() {
        let rows = vec![
            Row::Action("System Settings".into(), Do::Nothing),
            Row::Line,
            Row::Action("Sleep".into(), Do::Nothing),
            Row::Action("Shut Down...".into(), Do::Nothing),
        ];
        assert_eq!(find_type_ahead(&rows, "s", None), Some(0));
        assert_eq!(find_type_ahead(&rows, "s", Some(0)), Some(2));
        assert_eq!(find_type_ahead(&rows, "sh", Some(2)), Some(3));
        assert_eq!(find_type_ahead(&rows, "zzz", None), None);
    }

    #[test]
    fn rubber_band_is_monotonic_and_bounded() {
        assert_eq!(rubber_band(0.0), 0.0);
        let a = rubber_band(0.2);
        let b = rubber_band(1.0);
        let c = rubber_band(10.0);
        assert!(0.0 < a && a < b && b < c && c < 0.30);
    }
}
