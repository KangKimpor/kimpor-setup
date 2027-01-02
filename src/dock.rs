//! The dock: layout, magnification, dragging and drawing.

use crate::anim::{smooth, Spring};
use crate::apps::AppInfo;
use crate::ctx::Ctx;
use crate::gfx::{alpha, Color, Kind as Quad, Optics, Icon, Shape, Surface, WHITE};
use crate::text::Face;
use crate::wnd::{self, Id};
use std::cell::RefCell;
use std::f32::consts::FRAC_PI_2;
use std::rc::Rc;
use windows::core::Result;
use windows::Win32::Foundation::*;

/// Vertical offset (in px) to shift a text mask's centre so its cap height—not its line box—sits
/// optically centred on a button, pill, or row. Measured once per `(face, px)` from `'H'`.
pub fn cap_shift(ctx: &mut Ctx, face: Face, size: f32) -> f32 {
    let key_face = match face {
        Face::Regular => 0u8,
        Face::Semibold => 1,
        Face::Icon => 2,
    };
    let key_px = (size * ctx.scale * 16.0) as u32;
    thread_local! {
        static CACHE: RefCell<Vec<(u8, u32, f32)>> = const { RefCell::new(Vec::new()) };
    }
    if let Some((_, _, shift)) = CACHE.with(|c| c.borrow().iter().copied().find(|&(f, p, _)| f == key_face && p == key_px)) {
        return shift;
    }
    let m = ctx.text_mask("H", face, size, 0.0);
    let shift = if m.w == 0 || m.h == 0 || m.a8.is_empty() {
        0.0
    } else {
        let (mut top, mut bot) = (m.h, 0u32);
        for y in 0..m.h {
            let row = &m.a8[(y * m.w) as usize..((y + 1) * m.w) as usize];
            if row.iter().any(|&a| a > 64) {
                top = top.min(y);
                bot = bot.max(y);
            }
        }
        if top <= bot {
            m.h as f32 * 0.5 - (top + bot + 1) as f32 * 0.5
        } else {
            0.0
        }
    };
    CACHE.with(|c| {
        let mut v = c.borrow_mut();
        if v.len() > 32 {
            v.clear();
        }
        v.push((key_face, key_px, shift));
    });
    shift
}

pub enum Kind {
    Launcher,
    App(AppInfo),
    Trash,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum BounceMode {
    /// Launch bounce: keeps hopping until the app's window appears (or safety timeout).
    UntilReady { max_time: f32 },
    /// Fixed number of hops (e.g. 1 for informational attention request, or finishing a launch).
    Hops(u32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Bounce {
    t: f32,
    mode: BounceMode,
}

const HOP: f32 = 0.50;
const LAND: f32 = 0.16;

impl Bounce {
    /// Height fraction in `0..=1`: true gravity parabola for each hop plus a soft landing settle.
    fn height(&self) -> f32 {
        match self.mode {
            BounceMode::UntilReady { .. } => {
                let u = (self.t % HOP) / HOP;
                4.0 * u * (1.0 - u)
            }
            BounceMode::Hops(n) => {
                let end = HOP * n as f32;
                if self.t < end {
                    let u = (self.t % HOP) / HOP;
                    4.0 * u * (1.0 - u)
                } else {
                    let v = ((self.t - end) / LAND).clamp(0.0, 1.0);
                    0.14 * 4.0 * v * (1.0 - v)
                }
            }
        }
    }

    fn advance(&mut self, dt: f32) -> bool {
        self.t += dt;
        match self.mode {
            BounceMode::UntilReady { max_time } => {
                if self.t >= max_time {
                    let n = (self.t / HOP).ceil().max(1.0) as u32;
                    self.mode = BounceMode::Hops(n);
                }
                true
            }
            BounceMode::Hops(n) => self.t < HOP * n as f32 + LAND,
        }
    }

    fn settle(&mut self) {
        if matches!(self.mode, BounceMode::UntilReady { .. }) {
            let n = (self.t / HOP).floor() as u32 + 1;
            self.mode = BounceMode::Hops(n);
        }
    }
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
    /// Leftover offset after a reorder or drag release, so icons glide instead of jumping.
    dx: Spring,
    dy: Spring,
    fade: Spring,
    bounce: Option<Bounce>,
    leaving: bool,
}

impl Item {
    pub fn new(kind: Kind, pinned: bool) -> Self {
        Self { kind, pinned, windows: vec![], icon: None, asked: false, grow: Spring::new(0.0, 26.0, 0.95), dx: Spring::new(0.0, 26.0, 0.88), dy: Spring::new(0.0, 26.0, 0.88), fade: Spring::new(0.0, 18.0, 1.0), bounce: None, leaving: false }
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

    /// Bounces a fixed number of parabolic hops (1 for informational attention requests).
    pub fn start_bounce(&mut self, hops: u32) {
        if self.bounce.is_none() && hops > 0 {
            self.bounce = Some(Bounce { t: 0.0, mode: BounceMode::Hops(hops) });
        }
    }

    /// Bounces continuously until the app's window appears (or safety timeout), then lands.
    pub fn start_launch_bounce(&mut self) {
        self.bounce = Some(Bounce { t: 0.0, mode: BounceMode::UntilReady { max_time: 15.0 } });
    }

    pub fn stop_bounce(&mut self) {
        if let Some(b) = &mut self.bounce {
            b.settle();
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
    /// Divider drag finished; caller saves config and updates reserved space.
    Resized,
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
    pub hide: Spring,
    pub hover: Option<usize>,
    /// Item highlighted during an external file drag over the Dock.
    pub drop_hover: Option<usize>,
    press: Option<Press>,
    /// Live vertical resize by dragging the divider: `(start_screen_y, start_icon_dip)`.
    resizing: Option<(f32, f32)>,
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
            amp: Spring::new(0.0, 32.0, 1.0),
            hide: Spring::new(0.0, 21.0, 0.95),
            hover: None,
            drop_hover: None,
            press: None,
            resizing: None,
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
        let need_h = (self.plate_h() + ctx.px(MARGIN) + hop + ctx.px(48.0)).ceil() as u32;
        let h = need_h.next_multiple_of(32);
        if self.surface.as_ref().is_none_or(|s| s.h < need_h || s.h > h + 64 || s.w < need || s.w > w + 256) {
            self.surface = None;
            self.surface = Some(Surface::new(&ctx.g, self.hwnd, w, h, true)?);
        }
        let s = self.surface.as_ref().unwrap();
        let left = mon.left + (mw as i32 - s.w as i32) / 2;
        let next_win = RECT { left, right: left + s.w as i32, top: mon.bottom - s.h as i32, bottom: mon.bottom };
        if next_win != self.win {
            self.win = next_win;
            wnd::place(self.hwnd, self.win);
        }
        self.layout = self.compute(ctx);
        self.measure_rest();
        self.place_input(ctx, false);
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

    /// Local x coordinate of the divider separating apps from Trash.
    fn divider_local_x(&self) -> Option<f32> {
        let i = self.items.iter().position(|it| matches!(it.kind, Kind::Trash))?;
        let c = self.layout.cells.get(i)?;
        Some(c.left - self.icon * 0.21)
    }

    /// True when screen point `(sx, sy)` sits over the divider line.
    pub fn on_divider(&self, sx: f32, sy: f32, scale: f32) -> bool {
        if self.dragging() || self.hide.to > 0.5 {
            return false;
        }
        let Some(dx) = self.divider_local_x() else { return false };
        let (x, y) = self.local(sx, sy);
        let base = (self.win.bottom - self.win.top) as f32;
        let top = base - self.margin - self.plate_h();
        (x - dx).abs() <= 8.0 * scale && y >= top && y <= base
    }

    /// Updates hover highlight for an external file drag. Returns true when changed.
    pub fn on_drop_hover(&mut self, pos: Option<(f32, f32)>) -> bool {
        let next = pos.and_then(|(sx, sy)| self.item_at(sx, sy)).filter(|&i| matches!(self.items[i].kind, Kind::App(_) | Kind::Trash));
        // Without Explorer the bin takes nothing from here (`apps::move_to_trash`): say so while the files are still in the hand.
        let refused = crate::managed::active() && next.is_some_and(|i| matches!(self.items[i].kind, Kind::Trash));
        wnd::refuse_drop(refused);
        let next = next.filter(|_| !refused);
        if next != self.drop_hover {
            self.drop_hover = next;
            self.dirty = true;
            return true;
        }
        false
    }

    /// Returns `(dragging_item, resized_icon_dip)`.
    pub fn on_move(&mut self, ctx: &Ctx, sx: f32, sy: f32) -> (bool, Option<f32>) {
        if let Some((start_y, start_icon)) = self.resizing {
            let icon = (start_icon + (start_y - sy) / ctx.scale).clamp(28.0, 80.0).round();
            wnd::set_dock_resize_cursor(true);
            self.dirty = true;
            return (false, Some(icon));
        }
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
                wnd::set_dock_resize_cursor(false);
                return (true, None);
            }
        }
        if self.on_divider(sx, sy, ctx.scale) {
            wnd::set_dock_resize_cursor(true);
            self.hover = None;
            return (false, None);
        }
        wnd::set_dock_resize_cursor(false);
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
        (false, None)
    }

    pub fn on_leave(&mut self) {
        if self.press.as_ref().is_some_and(|p| p.dragging) || self.resizing.is_some() {
            return;
        }
        wnd::set_dock_resize_cursor(false);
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

    pub fn on_down(&mut self, sx: f32, sy: f32, scale: f32, current_icon_dip: f32) {
        if self.on_divider(sx, sy, scale) {
            self.resizing = Some((sy, current_icon_dip));
            wnd::set_dock_resize_cursor(true);
            self.dirty = true;
            return;
        }
        let (x, y) = self.local(sx, sy);
        if let (true, Some(item)) = self.hit(x, y) {
            self.press = Some(Press { item, x, y, dragging: false });
        }
        self.dirty = true;
    }

    pub fn on_up(&mut self, sx: f32, sy: f32) -> Click {
        self.dirty = true;
        if self.resizing.take().is_some() {
            wnd::set_dock_resize_cursor(false);
            return Click::Resized;
        }
        let Some(p) = self.press.take() else { return Click::None };
        let (x, y) = self.local(sx, sy);
        if p.dragging {
            let base_h = (self.win.bottom - self.win.top) as f32;
            let top = base_h - self.margin - self.plate_h();
            let removed = y < top - self.icon * 1.1;
            let cell = self.layout.cells[p.item];
            let rest_cy = base_h - self.margin - self.icon * 0.225 - cell.size * 0.5;
            self.items[p.item].dx.x = x - (cell.left + cell.width * 0.5);
            self.items[p.item].dx.to = 0.0;
            self.items[p.item].dy.x = (y.min(rest_cy)) - rest_cy;
            self.items[p.item].dy.to = 0.0;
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
        if self.resizing.take().is_some() {
            wnd::set_dock_resize_cursor(false);
            self.dirty = true;
        }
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
        for it in &mut self.items {
            busy |= it.grow.step(dt) | it.dx.step(dt) | it.dy.step(dt) | it.fade.step(dt);
            if let Some(b) = &mut it.bounce {
                busy = true;
                if !b.advance(dt) {
                    it.bounce = None;
                }
            }
        }
        if !self.dragging() && self.items.iter().any(|i| i.leaving && i.grow.resting()) {
            // Indices held elsewhere refer to the old order.
            self.items.retain(|i| !(i.leaving && i.grow.resting()));
            self.hover = None;
            self.drop_hover = None;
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
        if let Some(it) = self.items.get_mut(i) {
            it.stop_bounce();
        }
    }

    pub fn draw(&mut self, ctx: &mut Ctx, active: Option<usize>) -> Result<()> {
        self.layout = self.compute(ctx);
        let growing = self.items.iter().any(|it| !it.grow.resting() || it.leaving);
        if !self.wide && !growing && self.resizing.is_none() {
            self.place_input(ctx, false);
        }
        let Some(s) = &self.surface else { return Ok(()) };
        let k = ctx.scale;
        let dragged = self.press.as_ref().filter(|p| p.dragging).map(|p| p.item);
        let moving = !self.amp.resting()
            || !self.hide.resting()
            || dragged.is_some()
            || self.resizing.is_some()
            || self.items.iter().any(|it| !it.dx.resting() || !it.dy.resting() || !it.grow.resting() || it.bounce.is_some());
        let snap = |v: f32| if moving { v } else { v.round() };

        let slide = self.hide.x.max(0.0) * (self.plate_h() + self.margin * 2.0 + 24.0 * k);
        let bottom = snap(s.h as f32 - self.margin + slide);
        let h = snap(self.plate_h());
        let l = &self.layout;
        let ink = s.ink();
        let light = ink != WHITE;
        // Clear icons are white glass; over something bright they turn into dark glass.
        let base_tint = if light && ctx.cfg.clear_icons { 0.16 } else { 1.0 };

        // Concentric outer corner radius = icon squircle visual radius + average edge padding.
        let avg_pad = ((self.pad() + self.gap() * 0.5) + self.icon * 0.175) * 0.5;
        let plate_r = (self.icon * 0.225 + avg_pad).min(h * 0.5);
        let px0 = snap(l.x0);
        let px1 = snap(l.x1);

        ctx.shapes.clear();
        ctx.shapes.push(Shape { cx: (px0 + px1) * 0.5, cy: bottom - h * 0.5, hx: (px1 - px0) * 0.5, hy: h * 0.5, radius: plate_r, fill: 0.0, lift: 0.0, opacity: 1.0 });
        let mut q = std::mem::take(&mut ctx.quads);
        q.clear();
        let base = bottom - self.icon * 0.225;
        let order = (0..self.items.len()).filter(|i| Some(*i) != dragged).chain(dragged);
        let mut removing_label_pos: Option<(f32, f32)> = None;
        for i in order {
            let (it, c) = (&self.items[i], l.cells[i]);
            if c.size < 1.0 {
                continue;
            }
            let mut cx = snap(c.left + c.width * 0.5 + it.dx.x);
            let mut cy = snap(base - c.size * 0.5 + it.dy.x);
            if matches!(it.kind, Kind::Trash) {
                let div_w = if moving { k.max(1.0) } else { k.round().max(1.0) };
                let div_h = snap(self.icon * 0.84);
                let icon_mid_y = base - self.icon * 0.5;
                let x = snap(c.left - self.icon * 0.21 - div_w * 0.5);
                q.fill(x, snap(icon_mid_y - div_h * 0.5), div_w, div_h, div_w * 0.5, alpha(ink, 0.28 * it.grow.x));
            }
            if let Some(b) = it.bounce {
                cy -= b.height() * self.icon * 0.52;
            }
            let mut a = it.fade.x.clamp(0.0, 1.0) * it.grow.x.clamp(0.0, 1.0);
            let half = if moving { c.size * 0.5 } else { (c.size * 0.5).round() };
            if dragged == Some(i) {
                if let Some((mx, my)) = self.mouse {
                    (cx, cy) = (mx, my.min(cy));
                    // Fades as it leaves the dock to say "let go and it is gone".
                    let away = smooth(0.4, 1.4, (bottom - h - my) / self.icon);
                    a *= 1.0 - 0.5 * away;
                    if my < bottom - h - self.icon * 1.1 {
                        removing_label_pos = Some((cx, cy - half));
                    }
                }
            }
            let drop_lit = self.drop_hover == Some(i);
            if drop_lit {
                q.push(Quad::Fill, cx, cy, half * 1.14, half * 1.14, half * 0.42, 0.0, 0.0, alpha(ink, 0.22), None);
            }
            if let Some(t) = &it.icon {
                if !matches!(it.kind, Kind::Trash) {
                    q.push(Quad::Soft, cx, cy + half * 0.10, half * 0.86, half * 0.86, half * 0.5, half * 0.16, 0.0, [0.0, 0.0, 0.0, if ctx.cfg.clear_icons { 0.07 } else { 0.26 } * a], None);
                }
                let pressed = self.press.as_ref().is_some_and(|p| p.item == i && !p.dragging) && self.hover == Some(i);
                let m = base_tint * if pressed { 0.72 } else if drop_lit { 1.18 } else { 1.0 };
                q.push(Quad::Image, cx, cy, half, half, 0.0, 0.0, 0.0, [m, m, m, a], Some(t));
            } else {
                q.push(Quad::Fill, cx, cy, half, half, half * 0.56, 0.0, 0.0, alpha(WHITE, 0.10 * it.grow.x), None);
            }
            if !it.windows.is_empty() && dragged != Some(i) {
                let r = if moving { 2.0 * k } else { (2.0 * k).round().max(2.0) };
                let on = if active == Some(i) { 1.0 } else { 0.62 };
                let wide = if active == Some(i) { 2.2 } else { 1.0 };
                let rx = if moving { r * wide } else { (r * wide).round() };
                // Vertically centred in the space between icon foot and plate bottom, slightly clear of the rim highlight.
                let dot_y = snap(bottom - self.icon * 0.118);
                q.push(Quad::Fill, snap(c.left + c.width * 0.5 + it.dx.x), dot_y, rx, r, r, 0.0, 0.0, alpha(ink, on * it.grow.x), None);
            }
        }
        // Labels appear immediately without fading and move directly from icon to icon.
        let label_info = if let Some((lx, ltop)) = removing_label_pos {
            Some(("Remove", lx, ltop))
        } else if !self.suppress_label && !self.dragging() && self.resizing.is_none() {
            self.hover.and_then(|i| {
                let c = l.cells.get(i)?;
                Some((self.items[i].name(), c.left + c.width * 0.5, base - c.size))
            })
        } else {
            None
        };
        if let Some((text, target_x, top_y)) = label_info {
            let cap = cap_shift(ctx, Face::Semibold, 12.5);
            let t = ctx.label(text, Face::Semibold, 12.5, 260.0);
            let (hw, hh) = (snap(t.w * 0.5 + 11.0 * k), snap(13.0 * k));
            let cx = snap(target_x.min(s.w as f32 - hw - 2.0).max(hw + 2.0));
            let cy = snap((top_y - 13.0 * k - hh).max(hh + 2.0));
            let pill_ink: Color = [0.10, 0.11, 0.13, 0.82];
            q.push(Quad::Soft, cx, cy + 2.0 * k, hw, hh, hh, 5.0 * k, 0.0, [0.0, 0.0, 0.0, 0.28], None);
            q.push(Quad::Fill, cx, cy, hw, hh, 9.0 * k, 0.0, 0.0, pill_ink, None);
            let tip = 4.6 * k;
            q.push(Quad::Tip, target_x, cy + hh + tip * 0.5, tip * 1.5, tip * 0.5, 0.0, 0.0, 0.0, pill_ink, None);
            q.push(Quad::Stroke, cx, cy, hw, hh, 9.0 * k, 1.0, 0.0, alpha(WHITE, 0.14), None);
            q.mask_centered(&t, cx, cy + cap, WHITE);
        }
        let o = Optics { frost: if light { 0.85 } else { 0.42 }, refraction: 17.0 * k, bevel: 12.0 * k, tint: 0.34, shadow: 0.34, ..ctx.optics() };
        let r = s.draw(&ctx.g, &o, &ctx.shapes, &q);
        ctx.quads = q;
        self.dirty = false;
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounce_parabola_and_launch_settle() {
        let mut b = Bounce { t: 0.0, mode: BounceMode::UntilReady { max_time: 10.0 } };
        assert_eq!(b.height(), 0.0);
        b.t = HOP * 0.5;
        assert!((b.height() - 1.0).abs() < 1e-4, "peak must be 1.0, got {}", b.height());
        b.t = HOP * 1.25;
        assert!((b.height() - 0.75).abs() < 1e-4, "parabola at 0.25 must be 0.75, got {}", b.height());
        // Settling mid-hop finishes the current hop and lands with soft settle.
        b.settle();
        assert_eq!(b.mode, BounceMode::Hops(2));
        while b.advance(1.0 / 60.0) {
            assert!(b.t < HOP * 3.0);
        }
        assert!(b.t >= HOP * 2.0 + LAND);
    }

    #[test]
    fn single_hop_attention_bounce_ends_cleanly() {
        let mut b = Bounce { t: 0.0, mode: BounceMode::Hops(1) };
        let mut max_h = 0.0f32;
        while b.advance(1.0 / 120.0) {
            max_h = max_h.max(b.height());
        }
        assert!((max_h - 1.0).abs() < 0.01);
        assert_eq!(b.height(), 0.0);
    }
}
