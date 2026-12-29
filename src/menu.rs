//! Glass context menu with actions, check marks, sliders and separators.

use crate::anim::{lerp, smooth, Spring};
use crate::ctx::Ctx;
use crate::gfx::*;
use crate::panel::slider;
use crate::text::Face;
use crate::wnd::{self, Id};
use windows::core::Result;
use windows::Win32::Foundation::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;

#[derive(Clone, Debug, PartialEq)]
pub enum Do {
    Raise(isize),
    /// These name the app by path: dock positions can shift while the menu is open.
    NewWindow(String),
    Pin(String),
    Unpin(String),
    CloseAll(String),
    OpenTrash,
    EmptyTrash,
    AutoHide,
    FullScreen,
    ClearIcons,
    Style(kimpor_common::Style),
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
    /// Switch Kimpor shell back to its Windows 11 taskbar and quit the dock.
    Windows11Taskbar,
    /// Kimpor's Explorer or Windows File Explorer.
    KimporExplorer,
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
}

const ROW: f32 = 28.0;
const SLIDER: f32 = 44.0;
const LINE: f32 = 9.0;
const PAD: f32 = 6.0;
const SIDE: f32 = 28.0;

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
}

/// Where a menu goes from the point it is opened at.
#[derive(Clone, Copy, PartialEq)]
pub enum At {
    /// Centred above it.
    Above,
    /// Above, aligned to its left or right edge.
    AboveLeft,
    AboveRight,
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
    knob: Spring,
    pub dirty: bool,
}

impl Menu {
    pub fn new() -> Result<Self> {
        Ok(Self { hwnd: wnd::create(Id::Menu)?, surface: None, win: RECT::default(), open: false, rows: vec![], width: 0.0, vis: Spring::new(0.0, 30.0, 0.9), hover: None, drag: None, knob: Spring::new(0.0, 28.0, 0.8), dirty: false })
    }

    /// Lays the menu out above its anchor.
    pub fn prepare(&mut self, ctx: &mut Ctx, rows: Vec<Row>, x: f32, y: f32, at: At) -> Result<()> {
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
        let (w, h) = ((wide + SIDE * 2.0) * s, (tall + SIDE * 2.0) * s);
        let mon = ctx.monitor;
        let edge = (SIDE - 8.0) * s;
        let left = match at {
            At::Above => x - w * 0.5,
            At::AboveLeft => x + SIDE * s - w,
            At::AboveRight => x - SIDE * s,
        };
        let left = left.min(mon.right as f32 + edge - w).max(mon.left as f32 - edge);
        let top = (y - h + SIDE * s).min(mon.bottom as f32 + edge - h).max(mon.top as f32 - edge);
        self.win = RECT { left: left as i32, top: top as i32, right: (left + w).ceil() as i32, bottom: (top + h).ceil() as i32 };
        let (w, h) = (self.win.right - self.win.left, self.win.bottom - self.win.top);
        self.surface = Some(Surface::new(&ctx.g, self.hwnd, w as u32, h as u32, ctx.cfg.glass())?);
        wnd::place(self.hwnd, self.win);
        self.hover = None;
        self.drag = None;
        Ok(())
    }

    pub fn reveal(&mut self) {
        self.open = true;
        self.vis.set(0.0);
        self.vis.to = 1.0;
        self.dirty = true;
    }

    /// Gone at once.
    pub fn vanish(&mut self) {
        self.open = false;
        self.surface = None;
        self.rows.clear();
        wnd::show(self.hwnd, false);
    }

    pub fn close(&mut self) {
        self.open = false;
        self.drag = None;
        self.vis.to = 0.0;
        self.dirty = true;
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
        *v = ((x - 16.0) / (self.width - 32.0)).clamp(0.0, 1.0);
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
        self.hover = None;
        self.dirty = true;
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
        if self.drag.take().is_some() || !self.open {
            return None;
        }
        let i = self.row_at(s, x, y)?;
        self.choose(i)
    }

    pub fn cancel_drag(&mut self) {
        self.drag = None;
        self.dirty = true;
    }

    fn choose(&mut self, i: usize) -> Option<Out> {
        match &self.rows[i] {
            Row::Action(_, d) | Row::Check(_, _, d) => {
                let d = d.clone();
                self.close();
                Some(Out::Run(d))
            }
            _ => None,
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
            VK_RETURN | VK_SPACE => return self.hover.and_then(|i| self.choose(i)),
            _ => {}
        }
        None
    }

    pub fn tick(&mut self, dt: f32) -> bool {
        if self.surface.is_none() {
            return false;
        }
        self.knob.to = self.drag.is_some() as u32 as f32;
        let busy = self.vis.step(dt) | self.knob.step(dt);
        if !self.open && self.vis.x < 0.02 {
            self.vanish();
            return false;
        }
        busy
    }

    pub fn draw(&mut self, ctx: &mut Ctx) -> Result<()> {
        let Some(surface) = &self.surface else { return Ok(()) };
        let s = ctx.scale;
        let v = self.vis.x;
        let k = lerp(0.90, 1.0, v);
        let (w, h) = (surface.w as f32 - 2.0 * SIDE * s, surface.h as f32 - 2.0 * SIDE * s);
        let cx = surface.w as f32 * 0.5;
        let cy = surface.h as f32 - SIDE * s - h * 0.5 * k;
        ctx.shapes.clear();
        ctx.shapes.push(Shape { cx, cy, hx: w * 0.5 * k, hy: h * 0.5 * k, radius: 15.0 * s, fill: 0.0, lift: 0.0, opacity: 1.0 });
        let mut q = std::mem::take(&mut ctx.quads);
        q.clear();
        let ink = ctx.ink(&surface);
        let a = smooth(0.35, 1.0, v);
        let x = SIDE * s;
        let mut y = (SIDE + PAD) * s;
        let checks = self.rows.iter().any(|r| matches!(r, Row::Check(..)));
        for (i, r) in self.rows.iter().enumerate() {
            let rh = r.height() * s;
            let hot = self.hover == Some(i);
            if hot {
                let (radius, color) = if ctx.cfg.glass() {
                    (9.0, [0.04, 0.48, 1.0, 0.92 * a])
                } else {
                    (4.0, alpha(ctx.accent, 0.20 * a))
                };
                q.fill(x + PAD * s, y, w - 2.0 * PAD * s, rh, radius * s, color);
            }
            match r {
                Row::Line => q.fill(x + 16.0 * s, y + rh * 0.5 - 0.5, w - 32.0 * s, 1.0, 0.0, alpha(ink, 0.20 * a)),
                Row::Action(t, _) | Row::Check(t, ..) => {
                    let t = ctx.label(t, Face::Regular, 13.0, 300.0);
                    let gutter = if checks { 20.0 } else { 0.0 };
                    q.mask(&t, x + (16.0 + gutter) * s, y + (rh - t.h) * 0.5 - 0.5 * s, alpha(if hot && ctx.cfg.glass() { WHITE } else { ink }, a));
                    if matches!(r, Row::Check(_, true, _)) {
                        let g = ctx.glyph('\u{E73E}', 12.0);
                        q.mask_centered(&g, x + 21.0 * s, y + rh * 0.5, alpha(if hot && ctx.cfg.glass() { WHITE } else { ink }, a));
                    }
                }
                Row::Slider(t, val, _) => {
                    let t = ctx.label(t, Face::Regular, 12.0, 300.0);
                    q.mask(&t, x + 16.0 * s, y + 4.0 * s, alpha(ink, 0.8 * a));
                    let knob = if self.drag == Some(i) { self.knob.x } else { 0.0 };
                    slider(&mut q, s, x + 16.0 * s, x + w - 16.0 * s, y + 31.0 * s, *val, alpha(ink, a), knob.max(0.35));
                }
            }
            y += rh;
        }
        let o = Optics { frost: 0.97, refraction: 14.0 * s, bevel: 11.0 * s, tint: 0.72, opacity: v.clamp(0.0, 1.0), ..ctx.optics() };
        let r = ctx.draw_surface(&surface, &o, &mut q);
        ctx.quads = q;
        self.dirty = false;
        r
    }
}
