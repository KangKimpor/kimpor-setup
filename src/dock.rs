//! The dock: layout, magnification, dragging and drawing.

use crate::anim::{smooth, Spring};
use crate::apps::AppInfo;
use crate::ctx::Ctx;
use crate::gfx::{alpha, Color, Kind as Quad, Optics, Icon, Shape, Surface, WHITE};
use crate::text::Face;
use crate::wnd::{self, Id};
use std::f32::consts::{FRAC_PI_2, PI};
use std::rc::Rc;
use windows::core::Result;
use windows::Win32::Foundation::*;

pub enum Kind {
    Launcher,
    App(AppInfo),
    Trash,
}

pub struct Item {
    pub kind: Kind,
    pub pinned: bool,
    /// Front to back.
    pub windows: Vec<HWND>,
    pub icon: Option<Rc<Icon>>,
    /// The icon has been requested.
    pub asked: bool,
    /// 0 while entering or leaving the dock, 1 when settled.
    grow: Spring,
    /// Leftover offset after a reorder, so neighbours glide instead of jumping.
    dx: Spring,
    fade: Spring,
    /// Seconds into the bounce, and how many hops to do.
    bounce: Option<(f32, u32)>,
    leaving: bool,
}

const HOP: f32 = 0.46;

impl Item {
    pub fn new(kind: Kind, pinned: bool) -> Self {
        Self { kind, pinned, windows: vec![], icon: None, asked: false, grow: Spring::new(0.0, 22.0, 0.9), dx: Spring::new(0.0, 24.0, 0.85), fade: Spring::new(0.0, 16.0, 1.0), bounce: None, leaving: false }
    }

    pub fn app(&self) -> Option<&AppInfo> {
        match &self.kind {
            Kind::App(a) => Some(a),
            _ => None,
        }
    }

    pub fn name(&self) -> &str {
        match &self.kind {
            Kind::Launcher => "Start",
            Kind::App(a) => &a.name,
            Kind::Trash => "Recycle Bin",
        }
    }

    pub fn start_bounce(&mut self, hops: u32) {
        if self.bounce.is_none() {
            self.bounce = Some((0.0, hops));
        }
    }

    pub fn set_icon(&mut self, t: Rc<Icon>) {
        self.icon = Some(t);
        self.fade.to = 1.0;
    }
}

#[derive(Clone, Copy, Default, Debug)]
struct Cell {
    left: f32,
    width: f32,
    size: f32,
}

#[derive(Default)]
struct Layout {
    cells: Vec<Cell>,
    x0: f32,
    x1: f32,
}

struct Press {
    item: usize,
    x: f32,
    y: f32,
    dragging: bool,
}

pub enum Click {
    Item(usize),
    /// Dragged well off the dock and dropped.
    Removed(usize),
    /// Order or pin state changed.
    Rearranged,
    None,
}

pub struct Dock {
    pub hwnd: HWND,
    pub input: HWND,
    pub surface: Option<Surface>,
    pub items: Vec<Item>,
    /// Surface position on screen.
    pub win: RECT,
    input_rect: RECT,
    icon: f32,
    margin: f32,
    mouse: Option<(f32, f32)>,
    last_x: f32,
    amp: Spring,
    label: Spring,
    label_text: String,
    pub hide: Spring,
    pub hover: Option<usize>,
    press: Option<Press>,
    layout: Layout,
    /// Left and right end of the plate without magnification.
    rest: (f32, f32),
    pub dirty: bool,
    pub suppress_label: bool,
    pub visible: bool,
    /// Whether the window is there at all; it goes once the dock has slid out of sight.
    pub shown: bool,
    /// The same for the window that takes the mouse.
    pub listens: bool,
    /// Accepting input across the magnified area rather than just the plate.
    wide: bool,
}

const MARGIN: f32 = 7.0; // gap below the plate, dips
const SIDE: f32 = 34.0; // room for the shadow, dips

impl Dock {
    pub fn new() -> Result<Self> {
        Ok(Self {
            hwnd: wnd::create(Id::Dock)?,
            input: wnd::create(Id::DockInput)?,
            surface: None,
            items: vec![],
            win: RECT::default(),
            input_rect: RECT::default(),
            icon: 48.0,
            margin: 8.0,
            mouse: None,
            last_x: 0.0,
            amp: Spring::new(0.0, 26.0, 0.95),
            label: Spring::new(0.0, 28.0, 1.0),
            label_text: String::new(),
            hide: Spring::new(0.0, 21.0, 0.95),
            hover: None,
            press: None,
            layout: Layout::default(),
            rest: (0.0, 0.0),
            dirty: true,
            suppress_label: false,
            visible: false,
            shown: false,
            listens: false,
            wide: false,
        })
    }

    fn gap(&self) -> f32 {
        self.icon * 0.20
    }
    fn pad(&self) -> f32 {
        self.icon * 0.14
    }
    fn plate_h(&self) -> f32 {
        self.icon * 1.40
    }

    /// Screen space the dock occupies at rest, for the work area.
    pub fn reserved(&self, ctx: &Ctx) -> i32 {
        (self.plate_h() + ctx.px(MARGIN) * 2.0).round() as i32
    }

    /// The plate at rest, in screen coordinates.
    pub fn plate(&self) -> RECT {
        let (h, m) = (self.plate_h(), self.margin);
        RECT {
            left: self.win.left + self.rest.0 as i32,
            right: self.win.left + self.rest.1 as i32,
            top: (self.win.bottom as f32 - m - h) as i32,
            bottom: (self.win.bottom as f32 - m) as i32,
        }
    }

    /// Re-derives sizes from settings and item count, rebuilding the surface when it must change.
    pub fn resize(&mut self, ctx: &mut Ctx) -> Result<()> {
        let mon = ctx.monitor;
        let mw = (mon.right - mon.left) as f32;
        let n = self.items.iter().filter(|i| !i.leaving).count().max(1) as f32;
        // Shrink to fit when there are more apps than screen.
        let fit = (mw - ctx.px(SIDE) * 2.0) / (n * 1.2 + 0.8 + (ctx.cfg.magnify - 1.0) * 2.8);
        self.icon = ctx.px(ctx.cfg.icon).min(fit).round();
        self.margin = ctx.px(MARGIN);
        let rest = n * (self.icon + self.gap()) + self.icon * 0.5 + self.pad() * 2.0;
        let grow = self.icon * (ctx.cfg.magnify - 1.0) * 3.0;
        let need = (rest + grow + ctx.px(SIDE) * 2.0).max(ctx.px(300.0)).min(mw).ceil() as u32; // room for a long name too
        let w = need.next_multiple_of(128).min(mw as u32);
        let hop = self.icon * (ctx.cfg.magnify - 1.0).max(0.6);
        let h = (self.plate_h() + ctx.px(MARGIN) + hop + ctx.px(48.0)).ceil() as u32;
        if self.surface.as_ref().is_none_or(|s| s.h != h || s.w < need || s.w > w + 256) {
            self.surface = None;
            self.surface = Some(Surface::new(&ctx.g, self.hwnd, w, h, true)?);
        }
        let s = self.surface.as_ref().unwrap();
        let left = mon.left + (mw as i32 - s.w as i32) / 2;
        self.win = RECT { left, right: left + s.w as i32, top: mon.bottom - s.h as i32, bottom: mon.bottom };
        wnd::place(self.hwnd, self.win);
        self.layout = self.compute(ctx);
        self.measure_rest();
        self.place_input(ctx, true);
        self.dirty = true;
        Ok(())
    }

    fn compute(&self, ctx: &Ctx) -> Layout {
        let (icon, gap) = (self.icon, self.gap());
        let split = icon * 0.42;
        let rest: Vec<f32> = self
            .items
            .iter()
            .map(|i| ((icon + gap) + if matches!(i.kind, Kind::Trash) { split } else { 0.0 }) * i.grow.x.clamp(0.0, 1.0))
            .collect();
        let total: f32 = rest.iter().sum();
        let mid = (self.win.right - self.win.left) as f32 * 0.5;
        let left0 = mid - total * 0.5;
        let amp = self.amp.x.max(0.0) * (ctx.cfg.magnify - 1.0);
        let reach = (icon + gap) * 2.7;
        let m = self.last_x.clamp(left0, left0 + total);

        let mut cells = Vec::with_capacity(rest.len());
        let (mut x, mut grown, mut anchor) = (left0, 0.0, 0.0);
        for (i, w) in rest.iter().enumerate() {
            let lead = if matches!(self.items[i].kind, Kind::Trash) { split * self.items[i].grow.x } else { 0.0 };
            let centre = x + lead + (w - lead) * 0.5;
            let d = ((m - centre) / reach).abs().min(1.0);
            let k = 1.0 + amp * (d * FRAC_PI_2).cos().powi(2);
            let width = lead + (w - lead) * k;
            // Keep whatever is under the cursor under the cursor while everything else spreads.
            if m >= x && m <= x + w {
                anchor = grown + if *w > 0.0 { (m - x) / w * width } else { 0.0 };
            }
            cells.push(Cell { left: grown + lead, width: width - lead, size: icon * k * self.items[i].grow.x.clamp(0.0, 1.0) });
            grown += width;
            x += w;
        }
        let shift = m - anchor;
        for c in &mut cells {
            c.left += shift;
        }
        Layout { cells, x0: shift - self.pad(), x1: shift + grown + self.pad() }
    }

    fn measure_rest(&mut self) {
        let mid = (self.win.right - self.win.left) as f32 * 0.5;
        let half = self.items.iter().map(|i| (self.icon + self.gap()) * i.grow.to).sum::<f32>() * 0.5 + self.icon * 0.21 + self.pad();
        self.rest = (mid - half, mid + half);
    }

    /// First row of the surface that glass can show up in or look at, refraction included.
    pub fn glass_top(&self, scale: f32) -> u32 {
        let h = (self.win.bottom - self.win.top) as f32;
        let look = (self.plate_h() * 0.6).max(20.0 * scale + 20.0); // refraction, then blur
        (h - self.margin - self.plate_h() - look).max(0.0) as u32
    }

    fn place_input(&mut self, ctx: &Ctx, force: bool) {
        let grow = if self.wide { self.icon * (ctx.cfg.magnify - 1.0) } else { 0.0 };
        // While magnified, room for the widest the dock can get: moving a window on every frame is
        // far more work for Windows than drawing the dock.
        let (x0, x1) = if self.wide { (self.rest.0 - grow * 3.0, self.rest.1 + grow * 3.0) } else { (self.layout.x0, self.layout.x1) };
        let mon = ctx.monitor;
        let r = if self.hide.to > 0.5 {
            // Hidden: only a hair at the screen edge listens.
            RECT { top: mon.bottom - 2, ..mon }
        } else {
            // Down to the very edge, so flinging the cursor to the bottom still lands.
            RECT {
                left: (self.win.left + x0 as i32).max(self.win.left),
                right: (self.win.left + x1 as i32).min(self.win.right),
                top: (self.win.bottom as f32 - self.margin - self.plate_h() - grow) as i32,
                bottom: mon.bottom,
            }
        };
        let moved = |a: i32, b: i32| (a - b).abs() > 1;
        let o = self.input_rect;
        if force || moved(r.left, o.left) || moved(r.right, o.right) || moved(r.top, o.top) {
            self.input_rect = r;
            wnd::place(self.input, r);
        }
    }

    /// Slides out of sight.
    pub fn tuck(&mut self, ctx: &Ctx) {
        self.hide.to = 1.0;
        self.dirty = true;
        self.place_input(ctx, true);
    }

    /// Slid all the way out: nothing to draw, nothing to look at.
    pub fn gone(&self) -> bool {
        self.hide.to > 0.5 && self.hide.resting()
    }

    /// Drawn whenever it changes.
    pub fn seen(&self) -> bool {
        self.visible && !self.gone()
    }

    fn hit(&self, x: f32, y: f32) -> (bool, Option<usize>) {
        let l = &self.layout;
        let base = self.win.bottom as f32 - self.win.top as f32;
        if x < l.x0 || x > l.x1 || y > base {
            return (false, None);
        }
        let i = l.cells.iter().position(|c| x >= c.left && x < c.left + c.width);
        let tall = i.map_or(0.0, |i| l.cells[i].size - self.icon);
        if y < base - self.margin - self.plate_h() - tall {
            return (false, None);
        }
        (true, i.filter(|i| !self.items[*i].leaving))
    }

    fn local(&self, x: f32, y: f32) -> (f32, f32) {
        (x - self.win.left as f32, y - self.win.top as f32)
    }

    /// Returns true if an item is being dragged.
    pub fn on_move(&mut self, ctx: &Ctx, sx: f32, sy: f32) -> bool {
        let (x, y) = self.local(sx, sy);
        self.dirty = true;
        if let Some(p) = &mut self.press {
            if !p.dragging && (x - p.x).hypot(y - p.y) > ctx.scale * 7.0 && self.items[p.item].app().is_some() {
                p.dragging = true;
            }
            if p.dragging {
                self.mouse = Some((x, y));
                self.last_x = x;
                self.drag(ctx);
                return true;
            }
        }
        let (over, hover) = self.hit(x, y);
        if over {
            self.mouse = Some((x, y));
            // Entering mid-dock should not sweep the wave across from the old position.
            self.last_x = x;
            self.amp.to = 1.0;
            if !self.wide {
                self.wide = true;
                self.measure_rest();
            }
            self.hover = hover;
        } else if self.press.is_none() {
            self.on_leave();
        }
        self.place_input(ctx, false);
        false
    }

    pub fn on_leave(&mut self) {
        if self.press.as_ref().is_some_and(|p| p.dragging) {
            return;
        }
        self.dirty |= self.mouse.take().is_some() || self.hover.take().is_some() || self.amp.to != 0.0;
        self.hover = None;
        self.amp.to = 0.0;
    }

    fn drag(&mut self, ctx: &Ctx) {
        let Some(from) = self.press.as_ref().map(|p| p.item) else { return };
        let x = self.last_x;
        let l = self.compute(ctx);
        // Slide past a neighbour once the cursor crosses its centre.
        let target = l.cells.iter().enumerate().find(|(i, c)| {
            let centre = c.left + c.width * 0.5;
            *i != from && self.items[*i].app().is_some() && !self.items[*i].leaving && (*i > from && x > centre || *i < from && x < centre)
        });
        if let Some((to, _)) = target {
            // One step at a time towards it, so every item in between glides.
            let next = if to > from { from + 1 } else { from - 1 };
            let before = l.cells[next].left;
            self.items.swap(from, next);
            let after = self.compute(ctx).cells[from].left;
            self.items[from].dx.x += before - after;
            self.items[from].dx.to = 0.0;
            self.press.as_mut().unwrap().item = next;
        }
    }

    pub fn on_down(&mut self, sx: f32, sy: f32) {
        let (x, y) = self.local(sx, sy);
        if let (true, Some(item)) = self.hit(x, y) {
            self.press = Some(Press { item, x, y, dragging: false });
        }
        self.dirty = true;
    }

    pub fn on_up(&mut self, sx: f32, sy: f32) -> Click {
        self.dirty = true;
        let Some(p) = self.press.take() else { return Click::None };
        let (x, y) = self.local(sx, sy);
        if p.dragging {
            let top = (self.win.bottom - self.win.top) as f32 - self.margin - self.plate_h();
            let removed = y < top - self.icon * 1.1;
            let cell = self.layout.cells[p.item];
            self.items[p.item].dx.x = x - (cell.left + cell.width * 0.5);
            self.items[p.item].dx.to = 0.0;
            self.items[p.item].pinned = !removed;
            if !self.hit(x, y).0 {
                self.on_leave();
            }
            return if removed { Click::Removed(p.item) } else { Click::Rearranged };
        }
        match self.hit(x, y).1 {
            Some(i) if i == p.item => Click::Item(i),
            _ => Click::None,
        }
    }

    pub fn cancel_press(&mut self) {
        if let Some(p) = self.press.take() {
            self.dirty = true;
            if p.dragging {
                self.on_leave();
            }
        }
    }

    pub fn dragging(&self) -> bool {
        self.press.as_ref().is_some_and(|p| p.dragging)
    }

    pub fn item_at(&self, sx: f32, sy: f32) -> Option<usize> {
        let (x, y) = self.local(sx, sy);
        self.hit(x, y).1
    }

    /// Screen x of an item's centre and the y just above its magnified icon.
    pub fn anchor(&self, ctx: &Ctx, i: usize) -> (f32, f32) {
        let x = self.layout.cells.get(i).map_or(0.0, |c| c.left + c.width * 0.5);
        let y = self.win.bottom as f32 - self.margin - self.plate_h() - self.icon * (ctx.cfg.magnify - 1.0).max(0.0);
        (self.win.left as f32 + x, y)
    }

    pub fn remove(&mut self, i: usize) {
        self.items[i].leaving = true;
        self.items[i].grow.to = 0.0;
        self.dirty = true;
    }

    pub fn is_leaving(&self, i: usize) -> bool {
        self.items[i].leaving
    }

    pub fn revive(&mut self, i: usize) {
        self.items[i].leaving = false;
        self.items[i].grow.to = 1.0;
        self.dirty = true;
    }

    /// Advances animations. Returns true while anything is still moving.
    pub fn tick(&mut self, ctx: &mut Ctx, dt: f32) -> bool {
        let mut busy = self.amp.step(dt) | self.hide.step(dt);
        let show = self.hover.is_some() && !self.suppress_label && !self.dragging();
        if let (true, Some(i)) = (show, self.hover) {
            if self.items[i].name() != self.label_text {
                self.label_text = self.items[i].name().to_string();
            }
        }
        self.label.to = show as u32 as f32;
        busy |= self.label.step(dt);
        for it in &mut self.items {
            busy |= it.grow.step(dt) | it.dx.step(dt) | it.fade.step(dt);
            if let Some((t, hops)) = &mut it.bounce {
                *t += dt;
                busy = true;
                if *t >= HOP * *hops as f32 {
                    it.bounce = None;
                }
            }
        }
        if !self.dragging() && self.items.iter().any(|i| i.leaving && i.grow.resting()) {
            // Indices held elsewhere refer to the old order.
            self.items.retain(|i| !(i.leaving && i.grow.resting()));
            self.hover = None;
            self.press = None;
            let _ = self.resize(ctx);
            busy = true;
        }
        if self.wide && self.amp.resting() && self.amp.x == 0.0 {
            self.wide = false;
            self.layout = self.compute(ctx);
            self.place_input(ctx, false);
        }
        busy
    }

    /// Landing early feels right when the app's window shows up mid-bounce.
    pub fn settle_bounce(&mut self, i: usize) {
        if let Some((t, hops)) = &mut self.items[i].bounce {
            *hops = (*hops).min((*t / HOP).ceil() as u32);
        }
    }

    pub fn draw(&mut self, ctx: &mut Ctx, active: Option<usize>) -> Result<()> {
        self.layout = self.compute(ctx);
        if !self.wide {
            self.place_input(ctx, false);
        }
        let Some(s) = &self.surface else { return Ok(()) };
        let k = ctx.scale;
        let slide = self.hide.x.max(0.0) * (self.plate_h() + self.margin * 2.0 + 24.0 * k);
        let bottom = s.h as f32 - self.margin + slide;
        let h = self.plate_h();
        let l = &self.layout;
        let ink = s.ink();
        let light = ink != WHITE;
        // Clear icons are white glass; over something bright they turn into dark glass.
        let base_tint = if light && ctx.cfg.clear_icons { 0.16 } else { 1.0 };

        ctx.shapes.clear();
        ctx.shapes.push(Shape { cx: (l.x0 + l.x1) * 0.5, cy: bottom - h * 0.5, hx: (l.x1 - l.x0) * 0.5, hy: h * 0.5, radius: self.icon * 0.42, fill: 0.0, lift: 0.0, opacity: 1.0 });
        let mut q = std::mem::take(&mut ctx.quads);
        q.clear();
        let dragged = self.press.as_ref().filter(|p| p.dragging).map(|p| p.item);
        let base = bottom - self.icon * 0.225;
        let order = (0..self.items.len()).filter(|i| Some(*i) != dragged).chain(dragged);
        for i in order {
            let (it, c) = (&self.items[i], l.cells[i]);
            if c.size < 1.0 {
                continue;
            }
            let mut cx = c.left + c.width * 0.5 + it.dx.x;
            let mut cy = base - c.size * 0.5;
            if matches!(it.kind, Kind::Trash) {
                let x = c.left - self.icon * 0.21;
                q.fill(x - 0.5 * k, bottom - h * 0.80, k.max(1.0), h * 0.60, 0.5, alpha(ink, 0.28 * it.grow.x));
            }
            if let Some((t, _)) = it.bounce {
                cy -= (t / HOP * PI).sin().abs() * self.icon * 0.52;
            }
            let mut a = it.fade.x.clamp(0.0, 1.0) * it.grow.x.clamp(0.0, 1.0);
            let mut half = c.size * 0.5;
            if dragged == Some(i) {
                if let Some((mx, my)) = self.mouse {
                    (cx, cy) = (mx, my.min(cy));
                    // Fades as it leaves the dock to say "let go and it is gone".
                    let away = smooth(0.4, 1.4, (bottom - h - my) / self.icon);
                    a *= 1.0 - 0.5 * away;
                }
            } else if self.press.as_ref().is_some_and(|p| p.item == i) && self.hover == Some(i) {
                half *= 0.94;
            }
            if let Some(t) = &it.icon {
                if !matches!(it.kind, Kind::Trash) {
                    q.push(Quad::Soft, cx, cy + half * 0.10, half * 0.86, half * 0.86, half * 0.5, half * 0.16, 0.0, [0.0, 0.0, 0.0, if ctx.cfg.clear_icons { 0.07 } else { 0.26 } * a], None);
                }
                let pressed = self.press.as_ref().is_some_and(|p| p.item == i && !p.dragging) && self.hover == Some(i);
                let m = base_tint * if pressed { 0.72 } else { 1.0 };
                q.push(Quad::Image, cx, cy, half, half, 0.0, 0.0, 0.0, [m, m, m, a], Some(t));
            } else {
                q.push(Quad::Fill, cx, cy, half, half, half * 0.56, 0.0, 0.0, alpha(WHITE, 0.10 * it.grow.x), None);
            }
            if !it.windows.is_empty() && dragged != Some(i) {
                let r = 2.0 * k;
                let on = if active == Some(i) { 1.0 } else { 0.62 };
                let wide = if active == Some(i) { 2.2 } else { 1.0 };
                q.push(Quad::Fill, c.left + c.width * 0.5 + it.dx.x, bottom - self.icon * 0.115, r * wide, r, r, 0.0, 0.0, alpha(ink, on * it.grow.x), None);
            }
        }
        if self.label.x > 0.01 {
            let t = ctx.label(&self.label_text, Face::Semibold, 12.5, 260.0);
            if let Some(c) = self.hover.and_then(|i| l.cells.get(i)).copied().or_else(|| nearest(l, self.last_x)) {
                let a = self.label.x.clamp(0.0, 1.0);
                let (hw, hh) = (t.w * 0.5 + 11.0 * k, 13.0 * k);
                let cx = (c.left + c.width * 0.5).min(s.w as f32 - hw - 2.0).max(hw + 2.0);
                let cy = base - c.size - 13.0 * k - hh + (1.0 - a) * 4.0 * k;
                let ink: Color = [0.10, 0.11, 0.13, 0.80 * a];
                q.push(Quad::Soft, cx, cy + 2.0 * k, hw, hh, hh, 5.0 * k, 0.0, [0.0, 0.0, 0.0, 0.28 * a], None);
                q.push(Quad::Fill, cx, cy, hw, hh, 9.0 * k, 0.0, 0.0, ink, None);
                let tip = 4.6 * k;
                q.push(Quad::Tip, c.left + c.width * 0.5, cy + hh + tip * 0.5, tip * 1.5, tip * 0.5, 0.0, 0.0, 0.0, ink, None);
                q.push(Quad::Stroke, cx, cy, hw, hh, 9.0 * k, 1.0, 0.0, alpha(WHITE, 0.14 * a), None);
                q.mask_centered(&t, cx, cy - 0.5 * k, alpha(WHITE, a));
            }
        }
        let o = Optics { frost: if light { 0.85 } else { 0.42 }, refraction: 17.0 * k, bevel: 12.0 * k, tint: 0.34, shadow: 0.34, ..ctx.optics() };
        let r = s.draw(&ctx.g, &o, &ctx.shapes, &q);
        ctx.quads = q;
        self.dirty = false;
        r
    }
}

fn nearest(l: &Layout, x: f32) -> Option<Cell> {
    l.cells.iter().copied().min_by(|a, b| {
        let d = |c: &Cell| (c.left + c.width * 0.5 - x).abs();
        d(a).total_cmp(&d(b))
    })
}
