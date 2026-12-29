//! The dock: layout, magnification, dragging and drawing.

use crate::anim::{smooth, Spring};
use crate::apps::AppInfo;
use crate::ctx::Ctx;
use crate::gfx::{alpha, Color, Kind as Quad, Optics, Icon, Shape, Surface, WHITE};
use crate::strip::{self, Strip};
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

impl Cell {
    fn contains(self, x: f32) -> bool {
        x >= self.left && x < self.left + self.width
    }
}

#[derive(Default)]
struct Layout {
    cells: Vec<Cell>,
    overflow: Option<Cell>,
    resting: (f32, f32),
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
    NextPage,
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
    height: f32,
    page: usize,
    per_page: usize,
    overflow_down: bool,
    mouse: Option<(f32, f32)>,
    last_x: f32,
    amp: Spring,
    label: Spring,
    label_text: String,
    pub hide: Spring,
    pub hover: Option<usize>,
    press: Option<Press>,
    layout: Layout,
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
            height: 0.0,
            page: 0,
            per_page: usize::MAX,
            overflow_down: false,
            mouse: None,
            last_x: 0.0,
            amp: Spring::new(0.0, 26.0, 0.95),
            label: Spring::new(0.0, 28.0, 1.0),
            label_text: String::new(),
            hide: Spring::new(0.0, 21.0, 0.95),
            hover: None,
            press: None,
            layout: Layout::default(),
            dirty: true,
            suppress_label: false,
            visible: false,
            shown: false,
            listens: false,
            wide: false,
        })
    }

    fn lane(&self, ctx: &Ctx) -> Strip {
        strip::lanes((ctx.monitor.right - ctx.monitor.left) as f32, ctx.scale)
    }

    /// Screen space reserved for the entire bottom strip.
    pub fn reserved(&self) -> i32 {
        self.height as i32
    }

    pub fn plate(&self) -> RECT {
        RECT { top: self.win.bottom - self.reserved(), ..self.win }
    }

    pub fn offset(&self) -> i32 {
        (self.hide.x.clamp(0.0, 1.0) * self.height).round() as i32
    }

    fn apps(&self) -> usize {
        self.items.len().saturating_sub(2)
    }

    fn pages(&self) -> usize {
        self.apps().div_ceil(self.per_page).max(1)
    }

    pub fn page(&mut self, ctx: &Ctx, next: bool) -> bool {
        let pages = self.pages();
        if pages == 1 || self.dragging() {
            return false;
        }
        self.cancel_press();
        self.on_leave();
        self.page = (self.page + if next { 1 } else { pages - 1 }) % pages;
        self.layout = self.compute(ctx);
        self.place_input(ctx, true);
        self.dirty = true;
        true
    }

    /// Re-derives sizes from settings and item count, rebuilding the surface when it must change.
    pub fn resize(&mut self, ctx: &mut Ctx) -> Result<()> {
        let mon = ctx.monitor;
        let width = (mon.right - mon.left) as u32;
        let lane = self.lane(ctx);
        let preferred = if ctx.cfg.glass() { ctx.cfg.icon } else { ctx.cfg.icon * 0.66 };
        (self.icon, self.per_page) = lane.fit_icons(width as f32, ctx.scale, preferred, ctx.cfg.magnification(), self.items.len());
        self.page = self.page.min(self.pages() - 1);
        self.height = strip::height(ctx.cfg.icon, ctx.scale, ctx.cfg.glass());
        let hop = self.icon * (ctx.cfg.magnification() - 1.0).max(0.6);
        let h = (self.height + hop + ctx.px(48.0)).ceil() as u32;
        if self.surface.as_ref().is_none_or(|s| s.h != h || s.w != width || s.back.is_some() != ctx.cfg.glass()) {
            self.surface = None;
            self.surface = Some(Surface::new(&ctx.g, self.hwnd, width, h, ctx.cfg.glass())?);
        }
        self.win = RECT { top: ctx.floor() - h as i32, bottom: ctx.floor(), ..mon };
        wnd::reshape(self.hwnd, self.win);
        self.layout = self.compute(ctx);
        if self.hover.is_some_and(|i| self.layout.cells.get(i).is_none_or(|c| c.width <= 0.0)) {
            self.on_leave();
        }
        self.place_input(ctx, true);
        self.dirty = true;
        Ok(())
    }

    fn compute(&self, ctx: &Ctx) -> Layout {
        let width = (self.win.right - self.win.left) as f32;
        let lane = self.lane(ctx);
        let icon = self.icon;
        let pitch = icon * 1.20;
        let split = icon * 0.42;
        let pad = icon * 0.14;
        let pages = self.pages();
        let range = if pages > 1 {
            let first = 1 + self.page * self.per_page;
            first..(first + self.per_page).min(self.items.len() - 1)
        } else {
            1..self.items.len().saturating_sub(1)
        };
        let mut entries = Vec::new();
        for i in (0..self.items.len()).filter(|&i| i == 0 || i == self.items.len() - 1 || range.contains(&i)) {
            let item = &self.items[i];
            let grow = item.grow.x.clamp(0.0, 1.0);
            let trash = matches!(item.kind, Kind::Trash);
            if trash && pages > 1 {
                entries.push((None, 1.0, 0.0));
            }
            entries.push((Some(i), grow, if trash { split * grow } else { 0.0 }));
        }
        let total: f32 = entries.iter().map(|(_, grow, lead)| pitch * grow + lead).sum();
        let left = lane.start(width, total + pad * 2.0) + pad;
        let m = self.last_x.clamp(left, left + total);
        let amp = self.amp.x.clamp(0.0, 1.0) * (ctx.cfg.magnification() - 1.0);
        let mut layout = Layout {
            cells: vec![Cell::default(); self.items.len()],
            resting: (left - pad, left + total + pad),
            ..Layout::default()
        };
        let (mut x, mut grown, mut anchor) = (left, 0.0, 0.0);
        for (i, grow, lead) in entries {
            let w = pitch * grow;
            let centre = x + lead + w * 0.5;
            let d = ((m - centre) / (pitch * 2.7)).abs().min(1.0);
            let k = 1.0 + amp * (d * FRAC_PI_2).cos().powi(2);
            let wide = w * k + lead;
            if m >= x && m <= x + w + lead {
                anchor = grown + if w + lead > 0.0 { (m - x) / (w + lead) * wide } else { 0.0 };
            }
            let cell = Cell { left: grown + lead, width: w * k, size: icon * k * grow };
            if let Some(i) = i {
                layout.cells[i] = cell;
            } else {
                layout.overflow = Some(cell);
            }
            grown += wide;
            x += w + lead;
        }
        // Keep the icon under the pointer as its neighbours spread, within the centre lane.
        // A wide animation can be larger than the estimate. Compress it only at the lane limit.
        let room = (lane.right - lane.left - pad * 2.0).max(1.0);
        let fit = if grown > room { room / grown } else { 1.0 };
        let shift = (m - anchor * fit).clamp(lane.left + pad, (lane.right - pad - grown * fit).max(lane.left + pad));
        for c in layout.cells.iter_mut().chain(layout.overflow.iter_mut()) {
            c.left = shift + c.left * fit;
            c.width *= fit;
            c.size *= fit;
        }
        layout.x0 = shift - pad;
        layout.x1 = shift + grown * fit + pad;
        layout
    }

    /// First row of the surface that glass can show up in or look at, refraction included.
    pub fn glass_top(&self, scale: f32) -> u32 {
        let h = (self.win.bottom - self.win.top) as f32;
        let look = (self.height * 0.6).max(20.0 * scale + 20.0); // refraction, then blur
        (h - self.height - look).max(0.0) as u32
    }

    fn place_input(&mut self, ctx: &Ctx, force: bool) {
        let grow = if self.wide { self.icon * (ctx.cfg.magnification() - 1.0) } else { 0.0 };
        // While magnified, room for the widest the dock can get: moving a window on every frame is
        // far more work for Windows than drawing the dock.
        let lane = self.lane(ctx);
        let (x0, x1) = if self.wide {
            ((self.layout.resting.0 - grow * 3.0).max(lane.left), (self.layout.resting.1 + grow * 3.0).min(lane.right))
        } else {
            (self.layout.x0, self.layout.x1)
        };
        let mon = ctx.monitor;
        let r = if self.hide.to > 0.5 {
            // Hidden: only a hair at the screen edge listens.
            RECT { top: ctx.floor() - 2, bottom: ctx.floor(), ..mon }
        } else {
            // Down to the very edge, so flinging the cursor to the bottom still lands.
            RECT {
                left: self.win.left + x0.ceil() as i32,
                right: self.win.left + x1.floor() as i32,
                top: (self.win.bottom as f32 - self.height - grow) as i32,
                bottom: ctx.floor(),
            }
        };
        let moved = |a: i32, b: i32| (a - b).abs() > 1;
        let o = self.input_rect;
        if force || moved(r.left, o.left) || moved(r.right, o.right) || moved(r.top, o.top) {
            self.input_rect = r;
            wnd::reshape(self.input, r);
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
        if x < l.x0 || x >= l.x1 || y > base {
            return (false, None);
        }
        let i = l.cells.iter().position(|c| c.contains(x));
        // Magnified cells stand above the strip; squeezed ones must not shrink what can be clicked.
        let cell = i.map(|i| l.cells[i]).or(l.overflow.filter(|c| c.contains(x)));
        let tall = cell.map_or(0.0, |c| (c.size - self.icon).max(0.0));
        if y < base - self.height - tall {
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
            self.wide = ctx.cfg.magnification() > 1.0;
            self.amp.to = self.wide as u32 as f32;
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
            c.width > 0.0 && *i != from && self.items[*i].app().is_some() && !self.items[*i].leaving && (*i > from && x > centre || *i < from && x < centre)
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
        self.overflow_down = self.over_overflow(x, y);
        if let (true, Some(item)) = self.hit(x, y) {
            self.press = Some(Press { item, x, y, dragging: false });
        }
        self.dirty = true;
    }

    pub fn on_up(&mut self, sx: f32, sy: f32) -> Click {
        self.dirty = true;
        let (x, y) = self.local(sx, sy);
        if std::mem::take(&mut self.overflow_down) && self.over_overflow(x, y) {
            return Click::NextPage;
        }
        let Some(p) = self.press.take() else { return Click::None };
        if p.dragging {
            let top = (self.win.bottom - self.win.top) as f32 - self.height;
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

    fn over_overflow(&self, x: f32, y: f32) -> bool {
        self.hit(x, y).0 && self.layout.overflow.is_some_and(|c| c.contains(x))
    }

    pub fn cancel_press(&mut self) {
        self.overflow_down = false;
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
        let y = self.win.bottom as f32 - self.height - self.icon * (ctx.cfg.magnification() - 1.0).max(0.0);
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
        self.place_input(ctx, false);
        let Some(s) = &self.surface else { return Ok(()) };
        let k = ctx.scale;
        let bottom = s.h as f32 + self.offset() as f32;
        let h = self.height;
        let l = &self.layout;
        let glass = ctx.cfg.glass();
        let ink = ctx.ink(s);
        let light = ink != WHITE;
        // Clear icons are white glass; over something bright they turn into dark glass.
        let base_tint = if light && ctx.cfg.glass_icons() { 0.16 } else { 1.0 };

        ctx.shapes.clear();
        let half_width = s.w as f32 * 0.5;
        ctx.shapes.push(Shape { cx: half_width, cy: bottom - h * 0.5 + 4.0 * k, hx: half_width + 8.0 * k, hy: h * 0.5 + 4.0 * k, radius: 7.0 * k, fill: 0.0, lift: 0.0, opacity: 1.0 });
        let mut q = std::mem::take(&mut ctx.quads);
        q.clear();
        let dragged = self.press.as_ref().filter(|p| p.dragging).map(|p| p.item);
        let base = bottom - h * 0.5 + self.icon * 0.5 - 2.0 * k;
        if let Some(c) = l.overflow {
            let (cx, cy) = (c.left + c.width * 0.5, base - c.size * 0.5);
            let hot = self.mouse.is_some_and(|(x, y)| self.over_overflow(x, y));
            q.fill(cx - c.size * 0.5, cy - c.size * 0.4, c.size, c.size * 0.8, 5.0 * k, alpha(ink, if hot { 0.18 } else { 0.08 }));
            let t = ctx.glyph('\u{E712}', 14.0);
            q.mask_centered(&t, cx, cy, ink);
        }
        let order = (0..self.items.len()).filter(|i| Some(*i) != dragged).chain(dragged);
        for i in order {
            let (it, c) = (&self.items[i], l.cells[i]);
            if c.size < 1.0 {
                continue;
            }
            let lane = self.lane(ctx);
            let half_size = c.size * 0.5;
            let mut cx = (c.left + c.width * 0.5 + it.dx.x).clamp(lane.left + half_size, lane.right - half_size);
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
                    (cx, cy) = (mx.clamp(lane.left + half, lane.right - half), my.min(cy));
                    // Fades as it leaves the dock to say "let go and it is gone".
                    let away = smooth(0.4, 1.4, (bottom - h - my) / self.icon);
                    a *= 1.0 - 0.5 * away;
                }
            } else if self.press.as_ref().is_some_and(|p| p.item == i) && self.hover == Some(i) {
                half *= 0.94;
            }
            if let Some(t) = &it.icon {
                if glass && !matches!(it.kind, Kind::Trash) {
                    q.push(Quad::Soft, cx, cy + half * 0.10, half * 0.86, half * 0.86, half * 0.5, half * 0.16, 0.0, [0.0, 0.0, 0.0, if ctx.cfg.glass_icons() { 0.07 } else { 0.26 } * a], None);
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
                q.push(Quad::Fill, cx, bottom - 4.0 * k, r * wide, r * if glass { 1.0 } else { 0.67 }, r, 0.0, 0.0, alpha(if !glass && active == Some(i) { ctx.accent } else { ink }, on * it.grow.x), None);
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
        let r = ctx.draw_surface(s, &o, &mut q);
        ctx.quads = q;
        self.dirty = false;
        r
    }
}

fn nearest(l: &Layout, x: f32) -> Option<Cell> {
    l.cells.iter().copied().filter(|c| c.width > 0.0).min_by(|a, b| {
        let d = |c: &Cell| (c.left + c.width * 0.5 - x).abs();
        d(a).total_cmp(&d(b))
    })
}


#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hit_bounds_do_not_overlap_at_app_and_overflow_edges() {
        let app = Cell { left: 104.0, width: 30.0, size: 24.0 };
        let overflow = Cell { left: 134.0, ..app };
        let hidden = Cell { left: 134.0, ..Cell::default() };
        assert!(app.contains(104.0));
        assert!(app.contains(133.5));
        assert!(!app.contains(134.0));
        assert!(overflow.contains(134.0));
        assert!(!hidden.contains(134.0));
    }
}
