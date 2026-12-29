//! Control Center: a 4-column grid of glass tiles that bud off from one drop when it opens.

use crate::anim::{lerp, smooth, Spring};
use crate::ctx::Ctx;
use crate::gfx::*;
use crate::sys::{Media, MediaKey, Output};
use crate::text::Face;
use crate::wnd::{self, Id};
use std::rc::Rc;
use std::time::{Duration, Instant};
use windows::core::Result;
use windows::Win32::Foundation::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tile {
    Wifi,
    Bluetooth,
    Media,
    Dark,
    Night,
    Windows,
    Project,
    Screenshot,
    Record,
    Focus,
    Display,
    Sound,
    Cast,
    Settings,
    Lock,
}

use Tile::*;

/// Everything the panel offers, in layout order, with its size in cells.
const CATALOG: [(Tile, &str, usize, usize); 15] = [
    (Wifi, "wifi", 2, 1),
    (Media, "media", 2, 2),
    (Bluetooth, "bluetooth", 2, 1),
    (Dark, "dark", 1, 1),
    (Night, "night", 1, 1),
    (Windows, "windows", 1, 1),
    (Project, "project", 1, 1),
    (Screenshot, "screenshot", 1, 1),
    (Record, "record", 1, 1),
    (Focus, "focus", 2, 1),
    (Cast, "cast", 1, 1),
    (Settings, "settings", 1, 1),
    (Lock, "lock", 1, 1),
    (Display, "display", 4, 1),
    (Sound, "sound", 4, 1),
];

const CELL: f32 = 64.0;
const GAP: f32 = 12.0;
const PITCH: f32 = CELL + GAP;
const WIDTH: f32 = 4.0 * CELL + 3.0 * GAP;
const SIDE: f32 = 30.0;
const BLUE: Color = [0.0, 0.48, 1.0, 1.0];
const INDIGO: Color = [0.35, 0.34, 0.84, 1.0];
const INK: Color = [0.08, 0.08, 0.10, 1.0];

#[derive(Clone, Copy, Default, Debug, PartialEq)]
struct R {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl R {
    fn has(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
    fn mix(a: R, b: R, t: f32) -> R {
        R { x: lerp(a.x, b.x, t), y: lerp(a.y, b.y, t), w: lerp(a.w, b.w, t).max(1.0), h: lerp(a.h, b.h, t).max(1.0) }
    }
}

struct Slot {
    tile: Tile,
    from: R,
    to: R,
    /// Progress from `from` to `to`; may overshoot.
    p: Spring,
    delay: f32,
    fill: Spring,
    hover: Spring,
    press: Spring,
    enabled: bool,
}

/// Mirrors the machine's current state; `None` means the feature is not available.
#[derive(Default)]
pub struct State {
    pub volume: f32,
    pub muted: bool,
    pub outputs: Vec<Output>,
    pub brightness: Option<f32>,
    pub bluetooth: Option<bool>,
    pub wifi: Option<bool>,
    pub network: String,
    pub dark: bool,
    pub night: Option<bool>,
    pub focus: Option<bool>,
    pub media: Option<Media>,
    pub art: Option<Rc<Icon>>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Action {
    Toggle(Tile),
    Media(MediaKey),
    Volume(f32),
    Brightness(f32),
    Mute,
    /// Open the output device list next to this screen position.
    Outputs(f32, f32),
    LayoutChanged,
    Close,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Part {
    Tile(usize),
    Media(usize, MediaKey),
    Slider(usize),
    Mute,
    Outputs(usize),
    Edit,
}

pub struct Panel {
    pub hwnd: HWND,
    pub surface: Option<Surface>,
    pub win: RECT,
    scale: f32,
    max_rows: usize,
    pub open: bool,
    slots: Vec<Slot>,
    edit: bool,
    edit_btn: R,
    edit_p: Spring,
    edit_hover: Spring,
    /// Whole-panel visibility: contents and glass.
    vis: Spring,
    knob: Spring,
    level: Spring,
    bright: Spring,
    down: Option<Part>,
    over: Option<Part>,
    age: f32,
    anchor: (f32, f32),
    pub dirty: bool,
}

impl Panel {
    pub fn new() -> Result<Self> {
        Ok(Self {
            hwnd: wnd::create(Id::Panel)?,
            surface: None,
            win: RECT::default(),
            scale: 1.0,
            max_rows: 0,
            open: false,
            slots: vec![],
            edit: false,
            edit_btn: R::default(),
            edit_p: Spring::new(0.0, 17.0, 0.8),
            edit_hover: Spring::new(0.0, 24.0, 1.0),
            vis: Spring::new(0.0, 26.0, 1.0),
            knob: Spring::new(0.0, 26.0, 0.8),
            level: Spring::new(0.0, 30.0, 1.0),
            bright: Spring::new(0.0, 30.0, 1.0),
            down: None,
            over: None,
            age: 0.0,
            anchor: (0.0, 0.0),
            dirty: false,
        })
    }

    #[cfg(feature = "snapshot")]
    pub fn sound_point(&self, fraction: f32) -> (f32, f32) {
        let i = self.slots.iter().position(|slot| slot.tile == Sound).expect("sound test tile");
        let (start, end, y) = self.slider_track(i, self.scale);
        (self.win.left as f32 + lerp(start, end, fraction), self.win.top as f32 + y)
    }

    #[cfg(feature = "snapshot")]
    pub fn edit_point(&self) -> (f32, f32) {
        let e = self.edit_btn;
        (self.win.left as f32 + e.x + e.w * 0.5, self.win.top as f32 + e.y + e.h * 0.5)
    }

    pub fn visible(&self) -> bool {
        self.surface.is_some()
    }

    /// Flows visible tiles into the grid, first fit, and returns them with the row count.
    fn flow(ctx: &Ctx, st: &State, edit: bool, s: f32) -> (Vec<(Tile, R, bool)>, usize) {
        let has_explorer = crate::taskbar::has_explorer();
        let mut used = [[false; 4]; 16];
        let mut out = vec![];
        let mut rows = 0;
        for (tile, key, w, h) in CATALOG {
            if !tile_available(tile, has_explorer) {
                continue;
            }
            let on = !ctx.cfg.hidden.iter().any(|x| x == key) && !(tile == Display && st.brightness.is_none() && !edit);
            if !on && !edit {
                continue;
            }
            let spot = (0..16 - h).flat_map(|y| (0..=4 - w).map(move |x| (x, y))).find(|&(x, y)| (y..y + h).all(|j| (x..x + w).all(|i| !used[j][i])));
            let Some((x, y)) = spot else { continue };
            for row in &mut used[y..y + h] {
                row[x..x + w].fill(true);
            }
            rows = rows.max(y + h);
            let r = R { x: (SIDE + x as f32 * PITCH) * s, y: (SIDE + y as f32 * PITCH) * s, w: (w as f32 * PITCH - GAP) * s, h: (h as f32 * PITCH - GAP) * s };
            out.push((tile, r, on));
        }
        (out, rows)
    }

    /// Prepares an invisible panel opening above `anchor` (screen px). The caller fills the
    /// backdrop and then calls `reveal`.
    pub fn prepare(&mut self, ctx: &Ctx, st: &State, anchor: (f32, f32)) -> Result<()> {
        // Keep the edit grid on screen even at high scale, including the button below it.
        let (_, rows) = Self::flow(ctx, st, true, 1.0);
        let tall = rows as f32 * PITCH + 34.0 + SIDE * 2.0;
        let available = anchor.1 - ctx.monitor.top as f32;
        let s = ctx.scale.min(available / (tall - SIDE + 8.0));
        self.scale = s;
        self.max_rows = rows;
        let w = ((WIDTH + SIDE * 2.0) * s).ceil() as i32;
        let h = (tall * s).floor() as i32;
        let right = ctx.monitor.right + ((SIDE - 12.0) * s) as i32;
        let bottom = (anchor.1 + (SIDE - 8.0) * s) as i32;
        let top = bottom - h;
        self.win = RECT { left: right - w, right, top, bottom };
        self.surface = None; // a window can only have one composition target
        self.surface = Some(Surface::new(&ctx.g, self.hwnd, w as u32, (self.win.bottom - top).max(1) as u32, ctx.cfg.glass())?);
        wnd::place(self.hwnd, self.win);
        self.edit = false;
        self.anchor = (anchor.0 - self.win.left as f32, anchor.1 - top as f32);
        self.slots.clear();
        self.age = 0.0;
        self.edit_p.set(0.0);
        self.level.set(if st.muted { 0.0 } else { st.volume });
        self.bright.set(st.brightness.unwrap_or(0.0));
        self.relayout(ctx, st);
        Ok(())
    }

    pub fn reveal(&mut self) {
        self.open = true;
        self.vis.set(0.0);
        self.vis.to = 1.0;
        self.dirty = true;
    }

    /// Gone at once, with the surface and its backdrop.
    pub fn vanish(&mut self) {
        self.open = false;
        self.surface = None;
        self.slots.clear();
        wnd::show(self.hwnd, false);
    }

    pub fn close(&mut self) {
        self.open = false;
        self.vis.to = 0.0;
        self.down = None;
        self.dirty = true;
    }

    /// Moves tiles to where they belong now; new ones grow out of the drop at the anchor.
    pub fn relayout(&mut self, ctx: &Ctx, st: &State) {
        let s = self.scale;
        let (tiles, rows) = Self::flow(ctx, st, self.edit, s);
        let offset = self.max_rows.saturating_sub(rows) as f32 * PITCH * s;
        // Tile numbers are about to change.
        (self.down, self.over) = (None, None);
        let first = self.slots.is_empty();
        let mut old = std::mem::take(&mut self.slots);
        for (tile, mut to, enabled) in tiles {
            to.y += offset;
            let prev = old.iter().position(|o| o.tile == tile).map(|i| old.swap_remove(i));
            let slot = match prev {
                Some(mut o) => {
                    if o.to != to {
                        o.from = R::mix(o.from, o.to, o.p.x);
                        o.to = to;
                        o.p.set(0.0);
                        o.p.to = 1.0;
                        o.delay = 0.0;
                    }
                    o.enabled = enabled;
                    o
                }
                None => {
                    let d = 26.0 * s;
                    let from = if first { R { x: self.anchor.0 - d, y: self.anchor.1, w: d * 2.0, h: d * 2.0 } } else { R { x: to.x + to.w * 0.5 - 2.0, y: to.y + to.h * 0.5 - 2.0, w: 4.0, h: 4.0 } };
                    let dist = (to.x + to.w * 0.5 - self.anchor.0).hypot(to.y + to.h * 0.5 - self.anchor.1) / s;
                    let mut p = Spring::new(0.0, 15.5, 0.78);
                    p.to = 1.0;
                    let hover = Spring::new(0.0, 24.0, 1.0);
                    let on = Self::is_on(tile, st) as u32 as f32;
                    Slot { tile, from, to, p, delay: if first { dist * 0.00022 } else { 0.0 }, fill: Spring::new(on, 22.0, 1.0), hover, press: Spring::new(0.0, 34.0, 0.7), enabled }
                }
            };
            self.slots.push(slot);
        }
        let (w, h) = (150.0 * s, 26.0 * s);
        let to = R { x: SIDE * s + (WIDTH * s - w) * 0.5, y: (SIDE + rows as f32 * PITCH + 4.0) * s + offset, w, h };
        self.edit_btn = to;
        self.edit_p.to = 1.0;
        self.dirty = true;
    }

    fn is_on(t: Tile, st: &State) -> bool {
        match t {
            Wifi => st.wifi == Some(true),
            Bluetooth => st.bluetooth == Some(true),
            Dark => st.dark,
            Night => st.night == Some(true),
            Focus => st.focus == Some(true),
            _ => false,
        }
    }

    /// Pulls in state that arrived from the worker.
    pub fn sync(&mut self, st: &State) {
        for s in &mut self.slots {
            s.fill.to = Self::is_on(s.tile, st) as u32 as f32;
        }
        if !matches!(self.down, Some(Part::Slider(_))) {
            self.level.to = if st.muted { 0.0 } else { st.volume };
            self.bright.to = st.brightness.unwrap_or(0.0);
        }
        self.dirty = true;
    }

    fn slider_track(&self, i: usize, s: f32) -> (f32, f32, f32) {
        let r = self.slots[i].to;
        let right = if self.slots[i].tile == Sound { 84.0 } else { 40.0 };
        (r.x + 40.0 * s, r.x + r.w - right * s, r.y + 43.0 * s)
    }

    fn part_at(&self, x: f32, y: f32) -> Option<Part> {
        let s = self.scale;
        if self.edit_btn.has(x, y) {
            return Some(Part::Edit);
        }
        let i = self.slots.iter().position(|t| t.to.has(x, y))?;
        if self.edit {
            return Some(Part::Tile(i));
        }
        let r = self.slots[i].to;
        let (lx, ly) = ((x - r.x) / s, (y - r.y) / s);
        Some(match self.slots[i].tile {
            Media if ly > 92.0 => Part::Media(i, if lx < 50.0 { MediaKey::Previous } else if lx < 92.0 { MediaKey::PlayPause } else { MediaKey::Next }),
            Sound if lx > WIDTH - 46.0 => Part::Outputs(i),
            Sound if ly > 26.0 && lx < 34.0 => Part::Mute,
            Sound | Display if ly > 24.0 => Part::Slider(i),
            _ => Part::Tile(i),
        })
    }

    fn slide(&mut self, i: usize, x: f32) -> Action {
        let (a, b, _) = self.slider_track(i, self.scale);
        let v = ((x - a) / (b - a)).clamp(0.0, 1.0);
        self.dirty = true;
        if self.slots[i].tile == Sound {
            self.level.to = v;
            Action::Volume(v)
        } else {
            self.bright.to = v;
            Action::Brightness(v)
        }
    }

    pub fn on_move(&mut self, sx: f32, sy: f32) -> Option<Action> {
        let (x, y) = (sx - self.win.left as f32, sy - self.win.top as f32);
        if let Some(Part::Slider(i)) = self.down {
            return Some(self.slide(i, x));
        }
        let over = self.part_at(x, y);
        if over != self.over {
            self.over = over;
            self.dirty = true;
        }
        None
    }

    pub fn on_leave(&mut self) {
        self.over = None;
        self.dirty = true;
    }

    pub fn on_down(&mut self, sx: f32, sy: f32) -> Option<Action> {
        if !self.open {
            return None;
        }
        let (x, y) = (sx - self.win.left as f32, sy - self.win.top as f32);
        self.dirty = true;
        self.down = self.part_at(x, y);
        self.over = self.down;
        match self.down {
            None => Some(Action::Close),
            Some(Part::Slider(i)) => Some(self.slide(i, x)),
            _ => None,
        }
    }

    pub fn on_up(&mut self, ctx: &mut Ctx, st: &State, sx: f32, sy: f32) -> Option<Action> {
        let (x, y) = (sx - self.win.left as f32, sy - self.win.top as f32);
        self.dirty = true;
        let down = self.down.take()?;
        if self.part_at(x, y) != Some(down) {
            return None;
        }
        match down {
            Part::Edit => {
                self.edit = !self.edit;
                self.relayout(ctx, st);
                None
            }
            Part::Tile(i) if self.edit => {
                let tile = self.slots[i].tile;
                let key = CATALOG.iter().find(|c| c.0 == tile).unwrap().1;
                match ctx.cfg.hidden.iter().position(|h| h == key) {
                    Some(p) => drop(ctx.cfg.hidden.remove(p)),
                    None => ctx.cfg.hidden.push(key.into()),
                }
                self.relayout(ctx, st);
                Some(Action::LayoutChanged)
            }
            Part::Tile(i) => match self.slots[i].tile {
                Media | Display | Sound => None,
                t => Some(Action::Toggle(t)),
            },
            Part::Media(_, k) => Some(Action::Media(k)),
            Part::Mute => Some(Action::Mute),
            Part::Outputs(i) => {
                let r = self.slots[i].to;
                Some(Action::Outputs(self.win.left as f32 + r.x, self.win.top as f32 + r.y + r.h))
            }
            Part::Slider(_) => None,
        }
    }

    pub fn cancel_press(&mut self) {
        if self.down.take().is_some() {
            self.dirty = true;
        }
    }

    /// Wheel over a slider nudges it.
    pub fn on_wheel(&mut self, st: &State, notches: f32) -> Option<Action> {
        let i = match self.over? {
            Part::Slider(i) | Part::Tile(i) | Part::Outputs(i) => i,
            Part::Mute => return Some(Action::Volume((st.volume + notches * 0.04).clamp(0.0, 1.0))),
            _ => return None,
        };
        match self.slots.get(i)?.tile {
            Sound => Some(Action::Volume((st.volume + notches * 0.04).clamp(0.0, 1.0))),
            Display => st.brightness.map(|b| Action::Brightness((b + notches * 0.05).clamp(0.0, 1.0))),
            _ => None,
        }
    }

    pub fn tick(&mut self, dt: f32) -> bool {
        if !self.visible() {
            return false;
        }
        self.age += dt;
        let mut busy = self.vis.step(dt) | self.level.step(dt) | self.bright.step(dt);
        self.knob.to = matches!(self.down, Some(Part::Slider(_))) as u32 as f32;
        busy |= self.knob.step(dt);
        self.edit_hover.to = (self.over == Some(Part::Edit)) as u32 as f32;
        busy |= self.edit_hover.step(dt);
        if self.age > 0.10 {
            busy |= self.edit_p.step(dt);
        } else {
            busy = true;
        }
        for (i, s) in self.slots.iter_mut().enumerate() {
            let on = |p: Option<Part>| matches!(p, Some(Part::Tile(j) | Part::Media(j, _) | Part::Outputs(j) | Part::Slider(j)) if j == i);
            s.hover.to = on(self.over) as u32 as f32;
            s.press.to = matches!(self.down, Some(Part::Tile(j)) if j == i) as u32 as f32;
            busy |= s.fill.step(dt) | s.hover.step(dt) | s.press.step(dt);
            if self.age >= s.delay {
                busy |= s.p.step(dt);
            } else {
                busy = true;
            }
        }
        if !self.open && self.vis.x < 0.02 {
            self.vanish();
            return false;
        }
        busy
    }

    pub fn draw(&mut self, ctx: &mut Ctx, st: &State) -> Result<()> {
        let Some(surface) = self.surface.take() else { return Ok(()) };
        let s = self.scale;
        let monitor_scale = std::mem::replace(&mut ctx.scale, s);
        let vis = self.vis.x.clamp(0.0, 1.0);
        ctx.shapes.clear();
        let mut q = std::mem::take(&mut ctx.quads);
        q.clear();

        let mut loose = 0f32; // how far the least settled tile still has to go
        let closing = if self.open { 1.0 } else { lerp(0.94, 1.0, vis) };
        for slot in &self.slots {
            let mut r = R::mix(slot.from, slot.to, slot.p.x);
            loose = loose.max((1.0 - slot.p.x).abs());
            let k = (1.0 - 0.045 * slot.press.x) * closing;
            let (cx, cy) = (r.x + r.w * 0.5, r.y + r.h * 0.5);
            let (cx, cy) = (lerp(self.anchor.0, cx, closing), lerp(self.anchor.1, cy, closing));
            (r.w, r.h) = (r.w * k, r.h * k);
            (r.x, r.y) = (cx - r.w * 0.5, cy - r.h * 0.5);
            let small = slot.to.w <= CELL * s + 1.0;
            let radius = if matches!(slot.tile, Media) { 24.0 * s } else if matches!(slot.tile, Display | Sound) { 22.0 * s } else { r.h * 0.5 };
            let radius = lerp(r.w.min(r.h) * 0.5, radius.min(r.h * 0.5), slot.p.x.clamp(0.0, 1.0));
            let dim = if slot.enabled { 1.0 } else { 0.45 };
            let fill = if small { slot.fill.x.clamp(0.0, 1.0) * smooth(0.5, 1.0, slot.p.x) } else { 0.0 };
            ctx.shapes.push(Shape { cx, cy, hx: r.w * 0.5, hy: r.h * 0.5, radius, fill, lift: slot.hover.x * 0.5 + slot.press.x * 0.6, opacity: dim });
            let a = smooth(0.80, 1.0, slot.p.x) * dim;
            if a > 0.0 {
                let knob = if matches!(self.down, Some(Part::Slider(j)) if std::ptr::eq(&self.slots[j], slot)) { self.knob.x } else { 0.0 };
                content(ctx, &mut q, slot, r, k, ctx.ink(&surface), a * vis, fill, st, self.level.x, self.bright.x, knob, self.over);
            }
            if self.edit {
                let inset = if small { 9.0 } else { 5.0 };
                let (bx, by) = (r.x + inset * s, r.y + inset * s);
                let (plate, sign) = if ctx.ink(&surface) == WHITE { ([0.93, 0.93, 0.95, 1.0], INK) } else { ([0.42, 0.42, 0.45, 1.0], WHITE) };
                q.disc(bx, by, 9.0 * s, alpha(plate, a.max(0.8) * vis));
                let g = ctx.glyph(if slot.enabled { '\u{E738}' } else { '\u{E710}' }, 9.0);
                q.mask_centered(&g, bx, by, alpha(sign, vis));
            }
        }
        // The pill under the grid.
        let e = self.edit_btn;
        let ep = self.edit_p.x;
        let ew = lerp(20.0 * s, e.w, ep) * closing;
        let (ex, ey) = (lerp(self.anchor.0, e.x + e.w * 0.5, ep), lerp(self.anchor.1, e.y + e.h * 0.5, ep));
        ctx.shapes.push(Shape { cx: ex, cy: ey, hx: ew * 0.5, hy: e.h * 0.5 * closing, radius: e.h * 0.5, fill: 0.0, lift: self.edit_hover.x * 0.6, opacity: ep.clamp(0.0, 1.0) });
        let t = ctx.label(if self.edit { "Done" } else { "Edit Controls" }, Face::Regular, 12.0, 0.0);
        q.mask_centered(&t, ex, ey - 0.5 * s, alpha(ctx.ink(&surface), smooth(0.7, 1.0, ep) * 0.92 * vis));

        let o = Optics { frost: 0.88, goo: 34.0 * s * smooth(0.02, 0.45, loose), opacity: smooth(0.0, 0.7, vis), tint: 0.52, ..ctx.optics() };
        let r = ctx.draw_surface(&surface, &o, &mut q);
        ctx.quads = q;
        ctx.scale = monitor_scale;
        self.surface = Some(surface);
        self.dirty = false;
        r
    }
}

fn content(ctx: &mut Ctx, q: &mut Quads, slot: &Slot, r: R, k: f32, ink: Color, a: f32, fill: f32, st: &State, level: f32, bright: f32, knob: f32, over: Option<Part>) {
    let s = ctx.scale;
    let white = alpha(ink, a);
    let soft = alpha(ink, a * 0.72);
    let light = ink != WHITE;
    let blend = |to: Color, t: f32| -> Color { [lerp(ink[0], to[0], t), lerp(ink[1], to[1], t), lerp(ink[2], to[2], t), a] };
    let (cx, cy) = (r.x + r.w * 0.5, r.y + r.h * 0.5);
    let state = |v: Option<bool>| match v {
        Some(true) => "On",
        Some(false) => "Off",
        None => "Unavailable",
    };
    match slot.tile {
        Wifi | Bluetooth | Focus => {
            let on = slot.fill.x.clamp(0.0, 1.0);
            let (icon, hue, title, status): (char, Color, &str, String) = match slot.tile {
                Wifi if st.wifi == Some(true) && !st.network.is_empty() => ('\u{E701}', BLUE, "Wi-Fi", st.network.clone()),
                Wifi => ('\u{E701}', BLUE, "Wi-Fi", state(st.wifi).into()),
                Bluetooth => ('\u{E702}', BLUE, "Bluetooth", state(st.bluetooth).into()),
                _ => ('\u{E708}', INDIGO, "Focus", if st.focus == Some(true) { "On".into() } else { String::new() }),
            };
            let (dx, rad) = (r.x + 32.0 * s * k, 20.0 * s * k);
            // Lit: a white disc with a coloured symbol, or the reverse on light glass.
            let (disc, symbol) = if light { (blend(hue, on), blend(WHITE, on)) } else { (white, blend(hue, on)) };
            q.disc(dx, cy, rad, alpha(disc, lerp(if light { 0.10 } else { 0.20 }, 0.97, on)));
            let g = ctx.glyph(icon, 17.0);
            q.mask_scaled(&g, dx, cy, k, symbol);
            let tx = r.x + 60.0 * s;
            let t = ctx.label(title, Face::Semibold, 12.5, 74.0);
            if status.is_empty() {
                q.mask(&t, tx, cy - t.h * 0.5 - 0.5 * s, white);
            } else {
                let d = ctx.label(&status, Face::Regular, 11.0, 74.0);
                q.mask(&t, tx, cy - t.h + 1.5 * s, white);
                q.mask(&d, tx, cy + 0.5 * s, soft);
            }
        }
        Media => {
            let art = 42.0 * s;
            let (ax, ay) = (r.x + 14.0 * s, r.y + 14.0 * s);
            match (&st.art, &st.media) {
                (Some(t), Some(_)) => q.image(t, ax + art * 0.5, ay + art * 0.5, art * 0.5, art * 0.5, 9.0 * s, a),
                _ => {
                    q.fill(ax, ay, art, art, 9.0 * s, alpha(ink, 0.16 * a));
                    let g = ctx.glyph('\u{E8D6}', 18.0);
                    q.mask_centered(&g, ax + art * 0.5, ay + art * 0.5, soft);
                }
            }
            let (title, artist, playing) = match &st.media {
                Some(m) => (m.title.as_str(), m.artist.as_str(), m.playing),
                None => ("Not Playing", "", false),
            };
            let t = ctx.label(title, Face::Semibold, 12.5, 112.0);
            q.mask(&t, ax, r.y + 63.0 * s, white);
            if !artist.is_empty() {
                let d = ctx.label(artist, Face::Regular, 11.0, 112.0);
                q.mask(&d, ax, r.y + 79.0 * s, soft);
            }
            let dim = if st.media.is_some() { 1.0 } else { 0.35 };
            let keys = [(MediaKey::Previous, '\u{EB9E}', 30.0, 16.0), (MediaKey::PlayPause, if playing { '\u{F8AE}' } else { '\u{F5B0}' }, 70.0, 19.0), (MediaKey::Next, '\u{EB9D}', 110.0, 16.0)];
            for (key, icon, x, size) in keys {
                let g = ctx.glyph(icon, size);
                let hot = matches!(over, Some(Part::Media(_, h)) if h == key);
                q.mask_centered(&g, r.x + x * s, r.y + 115.0 * s, alpha(ink, a * dim * if hot { 1.0 } else { 0.82 }));
            }
        }
        Display | Sound => {
            let sound = slot.tile == Sound;
            let t = ctx.label(if sound { "Sound" } else { "Display" }, Face::Semibold, 12.5, 200.0);
            q.mask(&t, r.x + 16.0 * s, r.y + 9.0 * s, white);
            let y = r.y + 43.0 * s;
            let (lo, hi) = if sound { (if st.muted { '\u{E74F}' } else { '\u{E992}' }, '\u{E995}') } else { ('\u{EC8A}', '\u{E706}') };
            let (gl, gh) = (ctx.glyph(lo, 14.0), ctx.glyph(hi, 15.0));
            q.mask_centered(&gl, r.x + 23.0 * s, y, white);
            let right = if sound { 84.0 } else { 40.0 };
            q.mask_centered(&gh, r.x + r.w - (right - 18.0) * s, y, white);
            if sound {
                let bx = r.x + r.w - 27.0 * s;
                let hot = matches!(over, Some(Part::Outputs(_))) as u32 as f32;
                q.disc(bx, y - 6.0 * s, 15.0 * s, alpha(ink, a * (if light { 0.10 } else { 0.20 } + 0.12 * hot)));
                let g = ctx.glyph('\u{E7F5}', 15.0);
                q.mask_centered(&g, bx, y - 6.0 * s, white);
            }
            slider(q, s, r.x + 40.0 * s, r.x + r.w - right * s, y, if sound { level } else { bright }, white, knob);
        }
        _ => {
            let (icon, size) = match slot.tile {
                Dark => ('\u{E7A1}', 24.0),
                Night => ('\u{F08C}', 25.0),
                Windows => ('\u{E7C4}', 23.0),
                Project => ('\u{EBC6}', 24.0),
                Screenshot => ('\u{EF20}', 23.0),
                Record => ('\u{E7C8}', 24.0),
                Cast => ('\u{EC15}', 23.0),
                Settings => ('\u{E713}', 23.0),
                _ => ('\u{E72E}', 22.0),
            };
            let g = ctx.glyph(icon, size);
            q.mask_scaled(&g, cx, cy, k, blend(if light { BLUE } else { INK }, fill));
        }
    }
}

/// A thin track; the thumb appears while dragging and turns to glass, as on macOS.
pub fn slider(q: &mut Quads, s: f32, x0: f32, x1: f32, y: f32, v: f32, ink: Color, knob: f32) {
    let a = ink[3];
    let h = 4.0 * s;
    let x = lerp(x0, x1, v.clamp(0.0, 1.0));
    q.fill(x0, y - h * 0.5, x1 - x0, h, h * 0.5, alpha(ink, 0.24));
    if x - x0 > 0.5 {
        q.fill(x0, y - h * 0.5, (x - x0).max(h), h, h * 0.5, alpha(ink, 0.97));
    }
    if knob > 0.01 {
        let (hw, hh) = (lerp(5.0, 12.5, knob) * s, lerp(4.0, 8.5, knob) * s);
        q.push(Kind::Soft, x, y + 1.5 * s, hw, hh, hh, 3.0 * s, 0.0, [0.0, 0.0, 0.0, 0.25 * a * knob], None);
        q.push(Kind::Fill, x, y, hw, hh, hh, 0.0, 0.0, alpha(WHITE, 0.94 * a * knob.min(1.0)), None);
    }
}

/// The transient volume pill.
pub struct Hud {
    pub hwnd: HWND,
    pub surface: Option<Surface>,
    pub win: RECT,
    vis: Spring,
    level: Spring,
    muted: bool,
    until: Instant,
    pub dirty: bool,
}

const HUD_W: f32 = 236.0;
const HUD_H: f32 = 44.0;

impl Hud {
    pub fn new() -> Result<Self> {
        Ok(Self { hwnd: wnd::create(Id::Hud)?, surface: None, win: RECT::default(), vis: Spring::new(0.0, 22.0, 0.85), level: Spring::new(0.0, 32.0, 1.0), muted: false, until: Instant::now(), dirty: false })
    }

    pub fn prepare(&mut self, ctx: &Ctx, top: i32, level: f32) -> Result<()> {
        let s = ctx.scale;
        let (w, h) = (((HUD_W + 2.0 * SIDE) * s) as i32, ((HUD_H + 2.0 * SIDE) * s) as i32);
        let right = ctx.monitor.right + ((SIDE - 12.0) * s) as i32;
        let bottom = top + ((SIDE - 8.0) * s) as i32;
        self.win = RECT { left: right - w, right, top: bottom - h, bottom };
        self.surface = None;
        self.surface = Some(Surface::new(&ctx.g, self.hwnd, w as u32, h as u32, ctx.cfg.glass())?);
        wnd::place(self.hwnd, self.win);
        self.vis.set(0.0);
        self.level.set(level);
        Ok(())
    }

    pub fn show(&mut self, level: f32, muted: bool) {
        self.vis.to = 1.0;
        self.level.to = if muted { 0.0 } else { level };
        self.muted = muted;
        self.until = Instant::now() + Duration::from_millis(1500);
        self.dirty = true;
    }

    pub fn vanish(&mut self) {
        self.surface = None;
        wnd::show(self.hwnd, false);
    }

    pub fn dismiss(&mut self) {
        self.until = Instant::now();
    }

    pub fn waiting(&self) -> Option<Duration> {
        (self.surface.is_some() && self.vis.to > 0.5).then(|| self.until.saturating_duration_since(Instant::now()))
    }

    pub fn tick(&mut self, dt: f32) -> bool {
        if self.surface.is_none() {
            return false;
        }
        if Instant::now() >= self.until {
            self.vis.to = 0.0;
        }
        let busy = self.vis.step(dt) | self.level.step(dt);
        if self.vis.to == 0.0 && self.vis.x < 0.02 {
            self.vanish();
            return false;
        }
        busy
    }

    pub fn draw(&mut self, ctx: &mut Ctx) -> Result<()> {
        let Some(surface) = &self.surface else { return Ok(()) };
        let s = ctx.scale;
        let v = self.vis.x;
        let k = lerp(0.72, 1.0, v);
        let (cx, cy) = ((SIDE + HUD_W * 0.5) * s, (SIDE + HUD_H * 0.5) * s);
        let (hx, hy) = (HUD_W * 0.5 * s * k, HUD_H * 0.5 * s * k);
        ctx.shapes.clear();
        ctx.shapes.push(Shape { cx, cy, hx, hy, radius: hy, fill: 0.0, lift: 0.0, opacity: 1.0 });
        let mut q = std::mem::take(&mut ctx.quads);
        q.clear();
        let a = smooth(0.4, 1.0, v);
        let g = ctx.glyph(volume_icon(self.level.to, self.muted), 17.0);
        q.mask_centered(&g, cx - hx + 24.0 * s, cy, alpha(ctx.ink(&surface), a));
        slider(&mut q, s, cx - hx + 46.0 * s, cx + hx - 20.0 * s, cy, self.level.x, alpha(ctx.ink(&surface), a), 0.0);
        let o = Optics { frost: 0.8, opacity: v.clamp(0.0, 1.0), tint: 0.5, ..ctx.optics() };
        let r = ctx.draw_surface(&surface, &o, &mut q);
        ctx.quads = q;
        self.dirty = false;
        r
    }
}

pub fn tile_available(tile: Tile, has_explorer: bool) -> bool {
    has_explorer || !matches!(tile, Windows | Project | Cast | Screenshot | Record)
}

pub fn volume_icon(level: f32, muted: bool) -> char {
    match level {
        _ if muted => '\u{E74F}',
        v if v < 0.01 => '\u{E992}',
        v if v < 0.34 => '\u{E993}',
        v if v < 0.67 => '\u{E994}',
        _ => '\u{E995}',
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hides_explorer_only_tiles_without_explorer() {
        for (tile, _, _, _) in CATALOG {
            assert!(tile_available(tile, true));
        }
        for hidden in [Windows, Project, Cast, Screenshot, Record] {
            assert!(!tile_available(hidden, false));
        }
        for kept in [Wifi, Bluetooth, Media, Dark, Night, Focus, Display, Sound, Settings, Lock] {
            assert!(tile_available(kept, false));
        }
    }
}
