//! Control Center: a 4-column grid of glass tiles that bud off from one drop when it opens,
//! with in-place detail views, 1:1 slider tracking, optical centring, and the volume pill.

use crate::anim::{lerp, smooth, Spring};
use crate::ctx::Ctx;
use crate::gfx::*;
use crate::sys::{Media, MediaKey, Output};
use crate::text::{animations_on, concentric, Face};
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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Detail {
    Wifi,
    Bluetooth,
    Focus,
    Sound,
    Display,
}

struct Slot {
    tile: Tile,
    from: R,
    to: R,
    /// Progress from `from` to `to`; may slightly overshoot on open.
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

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Toggle(Tile),
    Media(MediaKey),
    Volume(f32),
    Brightness(f32),
    Mute,
    SetOutput(String),
    OpenUri(&'static str),
    LayoutChanged,
    Close,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Part {
    Tile(usize),
    /// Round icon disc inside a wide tile: switches immediately.
    Icon(usize),
    /// Rest of a wide tile: opens its detail view in place.
    Details(usize),
    Media(usize, MediaKey),
    Slider(usize),
    Mute,
    Edit,
    DetailBack,
    DetailToggle,
    DetailSlider,
    DetailMute,
    DetailNight,
    DetailOutput(usize),
    DetailLink(&'static str),
}

pub struct Panel {
    pub hwnd: HWND,
    pub surface: Option<Surface>,
    pub win: RECT,
    pub open: bool,
    slots: Vec<Slot>,
    edit: bool,
    edit_btn: R,
    edit_p: Spring,
    edit_hover: Spring,
    edit_press: Spring,
    /// In-place detail view expanded out of a wide tile.
    detail: Option<Detail>,
    detail_from: R,
    detail_p: Spring,
    detail_closing: bool,
    /// Whole-panel visibility: contents and glass.
    vis: Spring,
    knob: Spring,
    level: Spring,
    bright: Spring,
    stretch: Spring,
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
            open: false,
            slots: vec![],
            edit: false,
            edit_btn: R::default(),
            edit_p: Spring::new(0.0, 28.0, 0.92),
            edit_hover: Spring::new(0.0, 28.0, 1.0),
            edit_press: Spring::new(0.0, 42.0, 0.85),
            detail: None,
            detail_from: R::default(),
            detail_p: Spring::new(0.0, 34.0, 0.92),
            detail_closing: false,
            vis: Spring::new(0.0, 40.0, 1.0),
            knob: Spring::new(0.0, 34.0, 0.85),
            level: Spring::new(0.0, 36.0, 1.0),
            bright: Spring::new(0.0, 36.0, 1.0),
            stretch: Spring::new(0.0, 38.0, 0.85),
            down: None,
            over: None,
            age: 0.0,
            anchor: (0.0, 0.0),
            dirty: false,
        })
    }

    pub fn visible(&self) -> bool {
        self.surface.is_some()
    }

    #[cfg(feature = "snapshot")]
    pub fn in_detail(&self) -> bool {
        self.detail.is_some() && !self.detail_closing
    }

    /// Closes the in-place detail view back into the main grid.
    pub fn close_detail(&mut self) -> bool {
        if self.detail.is_some() && !self.detail_closing {
            self.detail_closing = true;
            self.detail_p.to = 0.0;
            if !animations_on() {
                self.detail = None;
                self.detail_closing = false;
                self.detail_p.set(0.0);
            }
            self.down = None;
            self.over = None;
            self.dirty = true;
            return true;
        }
        false
    }

    /// Flows visible tiles into the grid, first fit, and returns them with the row count.
    fn flow(ctx: &Ctx, st: &State, edit: bool) -> (Vec<(Tile, R, bool)>, usize) {
        let mut used = [[false; 4]; 16];
        let mut out = vec![];
        let mut rows = 0;
        for (tile, key, w, h) in CATALOG {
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
            let s = ctx.scale;
            let r = R { x: (SIDE + x as f32 * PITCH) * s, y: (SIDE + y as f32 * PITCH) * s, w: (w as f32 * PITCH - GAP) * s, h: (h as f32 * PITCH - GAP) * s };
            out.push((tile, r, on));
        }
        (out, rows)
    }

    /// Prepares an invisible panel hanging from `anchor` (screen px). The caller fills the
    /// backdrop and then calls `reveal`.
    pub fn prepare(&mut self, ctx: &Ctx, st: &State, anchor: (f32, f32)) -> Result<()> {
        let s = ctx.scale;
        let w = ((WIDTH + SIDE * 2.0) * s).ceil() as i32;
        // Tall enough for edit mode, so toggling it never has to rebuild the surface.
        let (_, rows) = Self::flow(ctx, st, true);
        let h = ((rows as f32 * PITCH + 34.0 + SIDE * 2.0) * s).ceil() as i32;
        let right = ctx.monitor.right + ((SIDE - 12.0) * s) as i32;
        let top = (anchor.1 - (SIDE - 10.0) * s) as i32;
        self.win = RECT { left: right - w, right, top, bottom: (top + h).min(ctx.monitor.bottom) };
        self.surface = None; // a window can only have one composition target
        self.surface = Some(Surface::new(&ctx.g, self.hwnd, w as u32, (self.win.bottom - top).max(1) as u32, true)?);
        wnd::place(self.hwnd, self.win);
        self.edit = false;
        self.detail = None;
        self.detail_closing = false;
        self.detail_p.set(0.0);
        self.anchor = (anchor.0 - self.win.left as f32, SIDE * s);
        self.slots.clear();
        self.age = 0.0;
        self.edit_p.set(0.0);
        self.stretch.set(0.0);
        self.level.set(if st.muted { 0.0 } else { st.volume });
        self.bright.set(st.brightness.unwrap_or(0.0));
        self.relayout(ctx, st);
        Ok(())
    }

    pub fn reveal(&mut self) {
        self.open = true;
        if animations_on() {
            self.vis = Spring::new(0.0, 42.0, 1.0);
            self.vis.to = 1.0;
        } else {
            self.vis.set(1.0);
            self.edit_p.set(1.0);
            for slot in &mut self.slots {
                slot.p.set(1.0);
                slot.delay = 0.0;
            }
        }
        self.dirty = true;
    }

    /// Reverses a closing fade-out in place without rebuilding the surface or jumping.
    pub fn reopen(&mut self) {
        self.open = true;
        self.vis = retarget(self.vis, 1.0, 42.0, 1.0);
        self.dirty = true;
    }

    /// Gone at once, with the surface and its backdrop.
    pub fn vanish(&mut self) {
        self.open = false;
        self.detail = None;
        self.detail_closing = false;
        self.surface = None;
        self.slots.clear();
        wnd::show(self.hwnd, false);
    }

    pub fn close(&mut self) {
        self.open = false;
        self.down = None;
        self.stretch.to = 0.0;
        if animations_on() {
            // Fast close well within 150 ms.
            self.vis = retarget(self.vis, 0.0, 46.0, 1.0);
        } else {
            self.vanish();
            return;
        }
        self.dirty = true;
    }

    /// Moves tiles to where they belong now; new ones grow out of the drop at the anchor.
    pub fn relayout(&mut self, ctx: &Ctx, st: &State) {
        let s = ctx.scale;
        let (tiles, rows) = Self::flow(ctx, st, self.edit);
        // Tile numbers are about to change.
        (self.down, self.over) = (None, None);
        let first = self.slots.is_empty();
        let animate = animations_on();
        let mut old = std::mem::take(&mut self.slots);
        for (tile, to, enabled) in tiles {
            let prev = old.iter().position(|o| o.tile == tile).map(|i| old.swap_remove(i));
            let slot = match prev {
                Some(mut o) => {
                    if o.to != to {
                        if animate {
                            o.from = R::mix(o.from, o.to, o.p.x);
                            o.to = to;
                            o.p = Spring::new(0.0, 26.0, 0.92);
                            o.p.to = 1.0;
                            o.delay = 0.0;
                        } else {
                            o.from = to;
                            o.to = to;
                            o.p.set(1.0);
                        }
                    }
                    o.enabled = enabled;
                    o
                }
                None => {
                    let d = 26.0 * s;
                    let from = if first {
                        R { x: self.anchor.0 - d, y: self.anchor.1, w: d * 2.0, h: d * 2.0 }
                    } else {
                        R { x: to.x + to.w * 0.5 - 2.0, y: to.y + to.h * 0.5 - 2.0, w: 4.0, h: 4.0 }
                    };
                    let dist = (to.x + to.w * 0.5 - self.anchor.0).hypot(to.y + to.h * 0.5 - self.anchor.1) / s;
                    // Snappy organic stagger: max 45 ms delay + ~180 ms settle = <= 225 ms total.
                    let mut p = Spring::new(if animate { 0.0 } else { 1.0 }, if first { 28.0 } else { 26.0 }, if first { 0.86 } else { 0.92 });
                    p.to = 1.0;
                    let delay = if first && animate { (dist * 0.00009).min(0.045) } else { 0.0 };
                    let on = Self::is_on(tile, st) as u32 as f32;
                    Slot {
                        tile,
                        from,
                        to,
                        p,
                        delay,
                        fill: Spring::new(on, 28.0, 1.0),
                        hover: Spring::new(0.0, 28.0, 1.0),
                        press: Spring::new(0.0, 42.0, 0.82),
                        enabled,
                    }
                }
            };
            self.slots.push(slot);
        }
        let (w, h) = (150.0 * s, 26.0 * s);
        let to = R { x: SIDE * s + (WIDTH * s - w) * 0.5, y: (SIDE + rows as f32 * PITCH + 4.0) * s, w, h };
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
        if !matches!(self.down, Some(Part::Slider(_) | Part::DetailSlider)) {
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

    fn detail_rect(&self, ctx: &Ctx, st: &State, d: Detail) -> R {
        let s = ctx.scale;
        let h = match d {
            Detail::Sound => 126.0 + st.outputs.len().clamp(1, 5) as f32 * 34.0,
            Detail::Display => 168.0,
            Detail::Wifi => 168.0,
            Detail::Bluetooth | Detail::Focus => 136.0,
        };
        R { x: SIDE * s, y: SIDE * s, w: WIDTH * s, h: h * s }
    }

    fn detail_slider_track(&self, ctx: &Ctx, st: &State, d: Detail) -> (f32, f32, f32) {
        let s = ctx.scale;
        let r = self.detail_rect(ctx, st, d);
        let y = r.y + 72.0 * s;
        (r.x + 44.0 * s, r.x + r.w - 44.0 * s, y)
    }

    fn open_detail(&mut self, i: usize, d: Detail) {
        self.detail = Some(d);
        self.detail_from = self.slots[i].to;
        self.detail_closing = false;
        self.down = None;
        self.over = None;
        if animations_on() {
            self.detail_p = Spring::new(0.0, 34.0, 0.92);
            self.detail_p.to = 1.0;
        } else {
            self.detail_p.set(1.0);
        }
        self.dirty = true;
    }

    fn detail_part_at(&self, ctx: &Ctx, st: &State, d: Detail, x: f32, y: f32) -> Option<Part> {
        let s = ctx.scale;
        let r = self.detail_rect(ctx, st, d);
        if !r.has(x, y) {
            return None;
        }
        let (lx, ly) = ((x - r.x) / s, (y - r.y) / s);
        if ly < 46.0 && lx < 48.0 {
            return Some(Part::DetailBack);
        }
        match d {
            Detail::Wifi => {
                if ly < 46.0 && lx > WIDTH - 64.0 {
                    return Some(Part::DetailToggle);
                }
                if (96.0..130.0).contains(&ly) {
                    return Some(Part::DetailLink("ms-availablenetworks:"));
                }
                if ly >= 130.0 {
                    return Some(Part::DetailLink("ms-settings:network-wifi"));
                }
            }
            Detail::Bluetooth => {
                if ly < 46.0 && lx > WIDTH - 64.0 {
                    return Some(Part::DetailToggle);
                }
                if ly >= 96.0 {
                    return Some(Part::DetailLink("ms-settings:bluetooth"));
                }
            }
            Detail::Focus => {
                if ly < 46.0 && lx > WIDTH - 64.0 {
                    return Some(Part::DetailToggle);
                }
                if ly >= 96.0 {
                    return Some(Part::DetailLink("ms-settings:notifications"));
                }
            }
            Detail::Sound => {
                if (54.0..90.0).contains(&ly) {
                    return if lx < 38.0 { Some(Part::DetailMute) } else { Some(Part::DetailSlider) };
                }
                let list_top = 94.0;
                let count = st.outputs.len().min(5);
                if ly >= list_top && ly < list_top + count as f32 * 34.0 {
                    let idx = ((ly - list_top) / 34.0) as usize;
                    if idx < count {
                        return Some(Part::DetailOutput(idx));
                    }
                }
                if ly >= r.h / s - 36.0 {
                    return Some(Part::DetailLink("ms-settings:sound"));
                }
            }
            Detail::Display => {
                if st.brightness.is_some() && (54.0..90.0).contains(&ly) {
                    return Some(Part::DetailSlider);
                }
                if (96.0..130.0).contains(&ly) && st.night.is_some() {
                    return Some(Part::DetailNight);
                }
                if ly >= 130.0 {
                    return Some(Part::DetailLink("ms-settings:display"));
                }
            }
        }
        Some(Part::DetailBack) // harmless fallback inside header? No, ignore blank body.
    }

    fn part_at(&self, ctx: &Ctx, st: &State, x: f32, y: f32) -> Option<Part> {
        if let Some(d) = self.detail.filter(|_| !self.detail_closing) {
            let r = self.detail_rect(ctx, st, d);
            if !r.has(x, y) {
                return None;
            }
            let p = self.detail_part_at(ctx, st, d, x, y);
            // Ignore clicks on inert whitespace inside the detail card.
            let (lx, ly) = ((x - r.x) / ctx.scale, (y - r.y) / ctx.scale);
            if p == Some(Part::DetailBack) && !(ly < 46.0 && lx < 48.0) {
                return None;
            }
            return p;
        }
        let s = ctx.scale;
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
            Wifi | Bluetooth | Focus => {
                if lx < 54.0 { Part::Icon(i) } else { Part::Details(i) }
            }
            Media if ly > 92.0 => Part::Media(i, if lx < 50.0 { MediaKey::Previous } else if lx < 92.0 { MediaKey::PlayPause } else { MediaKey::Next }),
            Sound if lx > WIDTH - 46.0 || ly <= 26.0 => Part::Details(i),
            Sound if ly > 26.0 && lx < 36.0 => Part::Mute,
            Sound => Part::Slider(i),
            Display if ly <= 26.0 => Part::Details(i),
            Display => Part::Slider(i),
            _ => Part::Tile(i),
        })
    }

    fn apply_slider_track(&mut self, (a, b, _): (f32, f32, f32), is_sound: bool, x: f32) -> Action {
        let t = (x - a) / (b - a).max(1.0);
        let v = t.clamp(0.0, 1.0);
        let over = if t < 0.0 {
            -rubber_band(-t)
        } else if t > 1.0 {
            rubber_band(t - 1.0)
        } else {
            0.0
        };
        self.stretch.set(over);
        self.dirty = true;
        // 1:1 tracking while dragged — zero easing lag.
        if is_sound {
            self.level.set(v);
            Action::Volume(v)
        } else {
            self.bright.set(v);
            Action::Brightness(v)
        }
    }

    fn slide(&mut self, ctx: &Ctx, i: usize, x: f32) -> Action {
        let track = self.slider_track(i, ctx.scale);
        let is_sound = self.slots[i].tile == Sound;
        self.apply_slider_track(track, is_sound, x)
    }

    pub fn on_move(&mut self, ctx: &Ctx, st: &State, sx: f32, sy: f32) -> Option<Action> {
        let (x, y) = (sx - self.win.left as f32, sy - self.win.top as f32);
        match self.down {
            Some(Part::Slider(i)) => return Some(self.slide(ctx, i, x)),
            Some(Part::DetailSlider) => {
                if let Some(d) = self.detail {
                    let track = self.detail_slider_track(ctx, st, d);
                    return Some(self.apply_slider_track(track, d == Detail::Sound, x));
                }
            }
            _ => {}
        }
        let over = self.part_at(ctx, st, x, y);
        if over != self.over {
            self.over = over;
            self.dirty = true;
        }
        None
    }

    pub fn on_leave(&mut self) {
        self.over = None;
        // Leaving while pressed cancels non-slider clicks cleanly.
        if !matches!(self.down, Some(Part::Slider(_) | Part::DetailSlider)) {
            self.down = None;
        }
        self.dirty = true;
    }

    pub fn on_down(&mut self, ctx: &Ctx, st: &State, sx: f32, sy: f32) -> Option<Action> {
        if !self.open {
            return None;
        }
        let (x, y) = (sx - self.win.left as f32, sy - self.win.top as f32);
        self.dirty = true;
        if let Some(d) = self.detail.filter(|_| !self.detail_closing) {
            let r = self.detail_rect(ctx, st, d);
            if !r.has(x, y) {
                self.close_detail();
                return None;
            }
        }
        self.down = self.part_at(ctx, st, x, y);
        self.over = self.down;
        match self.down {
            None if self.detail.is_none() => Some(Action::Close),
            Some(Part::Slider(i)) => Some(self.slide(ctx, i, x)),
            Some(Part::DetailSlider) => self.detail.map(|d| {
                let track = self.detail_slider_track(ctx, st, d);
                self.apply_slider_track(track, d == Detail::Sound, x)
            }),
            _ => None,
        }
    }

    pub fn on_up(&mut self, ctx: &mut Ctx, st: &State, sx: f32, sy: f32) -> Option<Action> {
        let (x, y) = (sx - self.win.left as f32, sy - self.win.top as f32);
        self.dirty = true;
        let down = self.down.take()?;
        if matches!(down, Part::Slider(_) | Part::DetailSlider) {
            self.stretch.to = 0.0;
            return None;
        }
        if self.part_at(ctx, st, x, y) != Some(down) {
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
            Part::Icon(i) => Some(Action::Toggle(self.slots[i].tile)),
            Part::Details(i) => {
                let detail = match self.slots[i].tile {
                    Wifi => Detail::Wifi,
                    Bluetooth => Detail::Bluetooth,
                    Focus => Detail::Focus,
                    Sound => Detail::Sound,
                    Display => Detail::Display,
                    _ => return None,
                };
                self.open_detail(i, detail);
                None
            }
            Part::Tile(i) => match self.slots[i].tile {
                Media | Display | Sound => None,
                t => Some(Action::Toggle(t)),
            },
            Part::Media(_, k) => Some(Action::Media(k)),
            Part::Mute | Part::DetailMute => Some(Action::Mute),
            Part::DetailBack => {
                self.close_detail();
                None
            }
            Part::DetailToggle => match self.detail? {
                Detail::Wifi => Some(Action::Toggle(Wifi)),
                Detail::Bluetooth => Some(Action::Toggle(Bluetooth)),
                Detail::Focus => Some(Action::Toggle(Focus)),
                _ => None,
            },
            Part::DetailNight => Some(Action::Toggle(Night)),
            Part::DetailOutput(idx) => st.outputs.get(idx).map(|o| Action::SetOutput(o.id.clone())),
            Part::DetailLink(uri) => Some(Action::OpenUri(uri)),
            Part::Slider(_) | Part::DetailSlider => None,
        }
    }

    pub fn cancel_press(&mut self) {
        if self.down.take().is_some() {
            self.stretch.to = 0.0;
            self.dirty = true;
        }
    }

    /// Wheel over a slider nudges it smoothly.
    pub fn on_wheel(&mut self, st: &State, notches: f32) -> Option<Action> {
        if let Some(d) = self.detail.filter(|_| !self.detail_closing) {
            return match d {
                Detail::Sound => Some(Action::Volume((st.volume + notches * 0.04).clamp(0.0, 1.0))),
                Detail::Display => st.brightness.map(|b| Action::Brightness((b + notches * 0.05).clamp(0.0, 1.0))),
                _ => None,
            };
        }
        let i = match self.over? {
            Part::Slider(i) | Part::Tile(i) | Part::Details(i) => i,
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
        let mut busy = self.vis.step(dt) | self.level.step(dt) | self.bright.step(dt) | self.stretch.step(dt);
        self.knob.to = matches!(self.down, Some(Part::Slider(_) | Part::DetailSlider)) as u32 as f32;
        busy |= self.knob.step(dt);
        self.edit_hover.to = (self.over == Some(Part::Edit)) as u32 as f32;
        self.edit_press.to = (self.down == Some(Part::Edit) && self.over == Some(Part::Edit)) as u32 as f32;
        busy |= self.edit_hover.step(dt) | self.edit_press.step(dt);
        if self.age > 0.04 {
            busy |= self.edit_p.step(dt);
        } else {
            busy = true;
        }
        if self.detail.is_some() {
            busy |= self.detail_p.step(dt);
            if self.detail_closing && self.detail_p.x < 0.02 {
                self.detail = None;
                self.detail_closing = false;
                self.detail_p.set(0.0);
            }
        }
        for (i, s) in self.slots.iter_mut().enumerate() {
            let on = |p: Option<Part>| matches!(p, Some(Part::Tile(j) | Part::Icon(j) | Part::Details(j) | Part::Media(j, _) | Part::Slider(j)) if j == i);
            let pressed = self.over == self.down && matches!(self.down, Some(Part::Tile(j) | Part::Details(j)) if j == i);
            s.hover.to = on(self.over) as u32 as f32;
            s.press.to = pressed as u32 as f32;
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
        let s = ctx.scale;
        let vis = self.vis.x.clamp(0.0, 1.0);
        ctx.shapes.clear();
        let mut q = std::mem::take(&mut ctx.quads);
        q.clear();

        let dp = if self.detail.is_some() { self.detail_p.x.clamp(0.0, 1.0) } else { 0.0 };
        let grid_fade = 1.0 - smooth(0.0, 0.55, dp);
        let mut loose = 0f32; // how far the least settled tile still has to go
        let closing = if self.open { 1.0 } else { lerp(0.95, 1.0, vis) };
        if grid_fade > 0.01 {
            for (idx, slot) in self.slots.iter().enumerate() {
                let mut r = R::mix(slot.from, slot.to, slot.p.x);
                loose = loose.max((1.0 - slot.p.x).abs());
                // Tactile press feedback: down to 0.97 on button down.
                let k = (1.0 - 0.03 * slot.press.x) * closing;
                let (cx, cy) = (r.x + r.w * 0.5, r.y + r.h * 0.5);
                let (cx, cy) = (lerp(self.anchor.0, cx, closing), lerp(self.anchor.1, cy, closing));
                (r.w, r.h) = (r.w * k, r.h * k);
                (r.x, r.y) = (cx - r.w * 0.5, cy - r.h * 0.5);
                let small = slot.to.w <= CELL * s + 1.0;
                let radius = if matches!(slot.tile, Media) { 24.0 * s } else if matches!(slot.tile, Display | Sound) { 22.0 * s } else { r.h * 0.5 };
                let radius = lerp(r.w.min(r.h) * 0.5, radius.min(r.h * 0.5), slot.p.x.clamp(0.0, 1.0));
                let dim = if slot.enabled { 1.0 } else { 0.45 };
                let fill = if small { slot.fill.x.clamp(0.0, 1.0) * smooth(0.5, 1.0, slot.p.x) } else { 0.0 };
                ctx.shapes.push(Shape { cx, cy, hx: r.w * 0.5, hy: r.h * 0.5, radius, fill, lift: slot.hover.x * 0.5 + slot.press.x * 0.6, opacity: dim * grid_fade });
                let a = smooth(0.65, 1.0, slot.p.x) * dim * grid_fade;
                if a > 0.0 {
                    let is_drag = matches!(self.down, Some(Part::Slider(j)) if j == idx);
                    let knob = if is_drag { self.knob.x } else { 0.0 };
                    let stretch = if is_drag { self.stretch.x } else { 0.0 };
                    content(ctx, &mut q, slot, r, k, surface.ink(), a * vis, fill, st, self.level.x, self.bright.x, knob, stretch, self.over, self.down, idx);
                }
                if self.edit {
                    let inset = if small { 9.0 } else { 5.0 };
                    let (bx, by) = (r.x + inset * s, r.y + inset * s);
                    let (plate, sign) = if surface.ink() == WHITE { ([0.93, 0.93, 0.95, 1.0], INK) } else { ([0.42, 0.42, 0.45, 1.0], WHITE) };
                    q.disc(bx, by, 9.5 * s, alpha(plate, a.max(0.85) * vis));
                    let g = ctx.glyph_placed(if slot.enabled { '\u{E738}' } else { '\u{E710}' }, 9.5);
                    let (gx, gy) = g.optical_at(bx, by);
                    q.mask(&g, gx, gy, alpha(sign, vis * grid_fade));
                }
            }
            // The Edit Controls pill under the grid.
            let e = self.edit_btn;
            let ep = self.edit_p.x;
            let ek = 1.0 - 0.03 * self.edit_press.x;
            let ew = lerp(20.0 * s, e.w, ep) * closing * ek;
            let eh = e.h * closing * ek;
            let (ex, ey) = (lerp(self.anchor.0, e.x + e.w * 0.5, ep), lerp(self.anchor.1, e.y + e.h * 0.5, ep));
            ctx.shapes.push(Shape { cx: ex, cy: ey, hx: ew * 0.5, hy: eh * 0.5, radius: eh * 0.5, fill: 0.0, lift: self.edit_hover.x * 0.6 + self.edit_press.x * 0.5, opacity: ep.clamp(0.0, 1.0) * grid_fade });
            let t = ctx.label_placed(if self.edit { "Done" } else { "Edit Controls" }, Face::Regular, 12.0, 0.0);
            q.mask(&t, ex - t.w * 0.5, t.cap_top(ey), alpha(surface.ink(), smooth(0.65, 1.0, ep) * 0.92 * vis * grid_fade));
        }

        // In-place detail card morphing out of its source tile.
        if let Some(d) = self.detail {
            let target = self.detail_rect(ctx, st, d);
            let r = R::mix(self.detail_from, target, dp);
            let (cx, cy) = (lerp(self.anchor.0, r.x + r.w * 0.5, closing), lerp(self.anchor.1, r.y + r.h * 0.5, closing));
            let (rw, rh) = (r.w * closing, r.h * closing);
            let radius = lerp(self.detail_from.h.min(22.0 * s) * 0.5, 24.0 * s, dp).min(rh * 0.5);
            ctx.shapes.push(Shape { cx, cy, hx: rw * 0.5, hy: rh * 0.5, radius, fill: 0.0, lift: 0.0, opacity: smooth(0.0, 0.25, dp) });
            let da = smooth(0.35, 1.0, dp) * vis;
            if da > 0.01 {
                let dr = R { x: cx - rw * 0.5, y: cy - rh * 0.5, w: rw, h: rh };
                let is_drag = self.down == Some(Part::DetailSlider);
                let knob = if is_drag { self.knob.x } else { 0.0 };
                let stretch = if is_drag { self.stretch.x } else { 0.0 };
                draw_detail(ctx, &mut q, d, dr, surface.ink(), da, st, self.level.x, self.bright.x, knob, stretch, self.over);
            }
        }

        let o = Optics { frost: 0.88, goo: 34.0 * s * smooth(0.02, 0.45, loose) * grid_fade, opacity: smooth(0.0, 0.65, vis), tint: 0.52, ..ctx.optics() };
        let r = surface.draw(&ctx.g, &o, &ctx.shapes, &q);
        ctx.quads = q;
        self.surface = Some(surface);
        self.dirty = false;
        r
    }
}

fn draw_detail(ctx: &mut Ctx, q: &mut Quads, d: Detail, r: R, ink: Color, a: f32, st: &State, level: f32, bright: f32, knob: f32, stretch: f32, over: Option<Part>) {
    let s = ctx.scale;
    let white = alpha(ink, a);
    let soft = alpha(ink, a * 0.72);
    let light = ink != WHITE;
    let (title, toggle_state) = match d {
        Detail::Wifi => ("Wi-Fi", st.wifi),
        Detail::Bluetooth => ("Bluetooth", st.bluetooth),
        Detail::Focus => ("Focus", st.focus),
        Detail::Sound => ("Sound", None),
        Detail::Display => ("Display", None),
    };
    // Back button
    let (bx, by) = (r.x + 24.0 * s, r.y + 24.0 * s);
    let back_hot = over == Some(Part::DetailBack);
    q.disc(bx, by, 13.0 * s, alpha(ink, a * if back_hot { 0.22 } else { 0.10 }));
    let bg = ctx.glyph_placed('\u{E72B}', 12.0);
    let (gx, gy) = bg.optical_at(bx, by);
    q.mask(&bg, gx, gy, white);

    let t = ctx.label_placed(title, Face::Semibold, 13.5, 160.0);
    q.mask(&t, r.x + 46.0 * s, t.cap_top(by), white);

    // Optional toggle pill for Wi-Fi / Bluetooth / Focus.
    if let Some(on) = toggle_state {
        let (pw, ph) = (38.0 * s, 22.0 * s);
        let px = r.x + r.w - 16.0 * s - pw;
        let py = by - ph * 0.5;
        let track = if on { BLUE } else { alpha(ink, if light { 0.16 } else { 0.24 }) };
        q.fill(px, py, pw, ph, ph * 0.5, alpha(track, a));
        let kr = 8.5 * s;
        let kx = if on { px + pw - 2.5 * s - kr } else { px + 2.5 * s + kr };
        q.disc(kx, by, kr, alpha(WHITE, a));
    }

    // Divider line
    q.fill(r.x + 14.0 * s, r.y + 46.0 * s, r.w - 28.0 * s, 1.0, 0.0, alpha(ink, 0.14 * a));

    let draw_row = |ctx: &mut Ctx, q: &mut Quads, y: f32, label: &str, right_glyph: Option<char>, active: bool, hot: bool| {
        let pad = 8.0 * s;
        let row_r = concentric(24.0 * s, pad);
        if hot {
            q.fill(r.x + pad, y, r.w - 2.0 * pad, 32.0 * s, row_r, alpha(ink, a * if light { 0.08 } else { 0.14 }));
        }
        if active {
            let g = ctx.glyph_placed('\u{E73E}', 12.0);
            let (gx, gy) = g.optical_at(r.x + 24.0 * s, y + 16.0 * s);
            q.mask(&g, gx, gy, alpha(BLUE, a));
        }
        let lx = if active { 40.0 } else { 18.0 };
        let l = ctx.label_placed(label, Face::Regular, 12.5, WIDTH - lx - 36.0);
        q.mask(&l, r.x + lx * s, l.cap_top(y + 16.0 * s), white);
        if let Some(ch) = right_glyph {
            let g = ctx.glyph_placed(ch, 11.0);
            let (gx, gy) = g.optical_at(r.x + r.w - 22.0 * s, y + 16.0 * s);
            q.mask(&g, gx, gy, soft);
        }
    };

    match d {
        Detail::Wifi => {
            let status = if st.wifi == Some(true) && !st.network.is_empty() {
                format!("Connected: {}", st.network)
            } else if st.wifi == Some(true) {
                "On — not connected".into()
            } else if st.wifi == Some(false) {
                "Wi-Fi is off".into()
            } else {
                "Unavailable".into()
            };
            let s_lbl = ctx.label_placed(&status, Face::Regular, 12.0, WIDTH - 32.0);
            q.mask(&s_lbl, r.x + 18.0 * s, s_lbl.cap_top(r.y + 72.0 * s), soft);
            draw_row(ctx, q, r.y + 96.0 * s, "Available Networks…", Some('\u{E76C}'), false, over == Some(Part::DetailLink("ms-availablenetworks:")));
            draw_row(ctx, q, r.y + 130.0 * s, "Wi-Fi Settings…", Some('\u{E76C}'), false, over == Some(Part::DetailLink("ms-settings:network-wifi")));
        }
        Detail::Bluetooth => {
            let status = match st.bluetooth {
                Some(true) => "Bluetooth is on",
                Some(false) => "Bluetooth is off",
                None => "Unavailable",
            };
            let s_lbl = ctx.label_placed(status, Face::Regular, 12.0, WIDTH - 32.0);
            q.mask(&s_lbl, r.x + 18.0 * s, s_lbl.cap_top(r.y + 72.0 * s), soft);
            draw_row(ctx, q, r.y + 96.0 * s, "Bluetooth Settings…", Some('\u{E76C}'), false, over == Some(Part::DetailLink("ms-settings:bluetooth")));
        }
        Detail::Focus => {
            let status = match st.focus {
                Some(true) => "Do Not Disturb is on",
                Some(false) => "Do Not Disturb is off",
                None => "Unavailable",
            };
            let s_lbl = ctx.label_placed(status, Face::Regular, 12.0, WIDTH - 32.0);
            q.mask(&s_lbl, r.x + 18.0 * s, s_lbl.cap_top(r.y + 72.0 * s), soft);
            draw_row(ctx, q, r.y + 96.0 * s, "Focus Settings…", Some('\u{E76C}'), false, over == Some(Part::DetailLink("ms-settings:notifications")));
        }
        Detail::Sound => {
            let y = r.y + 72.0 * s;
            let lo = ctx.glyph_placed(volume_icon(level, st.muted), 14.0);
            let (lx, ly) = lo.optical_at(r.x + 24.0 * s, y);
            q.mask(&lo, lx, ly, white);
            let hi = ctx.glyph_placed('\u{E995}', 14.5);
            let (hx, hy) = hi.optical_at(r.x + r.w - 24.0 * s, y);
            q.mask(&hi, hx, hy, white);
            slider(q, s, r.x + 44.0 * s + stretch * 4.0 * s, r.x + r.w - 44.0 * s + stretch * 4.0 * s, y, level, white, knob);
            for (idx, out) in st.outputs.iter().take(5).enumerate() {
                draw_row(ctx, q, r.y + (94.0 + idx as f32 * 34.0) * s, &out.name, None, out.current, over == Some(Part::DetailOutput(idx)));
            }
            if st.outputs.is_empty() {
                let empty = ctx.label_placed("No output devices found", Face::Regular, 12.0, WIDTH - 32.0);
                q.mask(&empty, r.x + 18.0 * s, empty.cap_top(r.y + 110.0 * s), soft);
            }
            draw_row(ctx, q, r.y + r.h - 36.0 * s, "Sound Settings…", Some('\u{E76C}'), false, over == Some(Part::DetailLink("ms-settings:sound")));
        }
        Detail::Display => {
            let y = r.y + 72.0 * s;
            if st.brightness.is_some() {
                let lo = ctx.glyph_placed(if bright >= 0.5 { '\u{E706}' } else { '\u{EC8A}' }, 14.0);
                let (lx, ly) = lo.optical_at(r.x + 24.0 * s, y);
                q.mask(&lo, lx, ly, white);
                let hi = ctx.glyph_placed('\u{E706}', 15.0);
                let (hx, hy) = hi.optical_at(r.x + r.w - 24.0 * s, y);
                q.mask(&hi, hx, hy, white);
                slider(q, s, r.x + 44.0 * s + stretch * 4.0 * s, r.x + r.w - 44.0 * s + stretch * 4.0 * s, y, bright, white, knob);
            } else {
                let msg = ctx.label_placed("Brightness control unavailable", Face::Regular, 12.0, WIDTH - 32.0);
                q.mask(&msg, r.x + 18.0 * s, msg.cap_top(y), soft);
            }
            if let Some(night) = st.night {
                let lbl = if night { "Night Light: On" } else { "Night Light: Off" };
                draw_row(ctx, q, r.y + 96.0 * s, lbl, None, night, over == Some(Part::DetailNight));
            }
            draw_row(ctx, q, r.y + 130.0 * s, "Display Settings…", Some('\u{E76C}'), false, over == Some(Part::DetailLink("ms-settings:display")));
        }
    }
}

fn content(ctx: &mut Ctx, q: &mut Quads, slot: &Slot, r: R, k: f32, ink: Color, a: f32, fill: f32, st: &State, level: f32, bright: f32, knob: f32, stretch: f32, over: Option<Part>, down: Option<Part>, idx: usize) {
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
            let icon_press = if down == Some(Part::Icon(idx)) && over == Some(Part::Icon(idx)) { 0.92 } else { 1.0 };
            let (dx, rad) = (r.x + 32.0 * s * k, 20.0 * s * k * icon_press);
            // Lit: a white disc with a coloured symbol, or the reverse on light glass.
            let (disc, symbol) = if light { (blend(hue, on), blend(WHITE, on)) } else { (white, blend(hue, on)) };
            q.disc(dx, cy, rad, alpha(disc, lerp(if light { 0.10 } else { 0.20 }, 0.97, on)));
            let g = ctx.glyph_placed(icon, 17.0);
            let (gx, gy) = g.optical_at(dx, cy);
            if (k * icon_press - 1.0).abs() < 0.004 {
                q.mask(&g, gx, gy, symbol);
            } else {
                q.mask_scaled(&g, dx + (g.w * 0.5 - g.ink_cx) * k * icon_press, cy + (g.h * 0.5 - g.ink_cy) * k * icon_press, k * icon_press, symbol);
            }
            let tx = r.x + 60.0 * s;
            let t = ctx.label_placed(title, Face::Semibold, 12.5, 72.0);
            if status.is_empty() {
                q.mask(&t, tx, t.cap_top(cy), white);
            } else {
                let d = ctx.label_placed(&status, Face::Regular, 11.0, 72.0);
                q.mask(&t, tx, t.cap_top(cy - 7.5 * s), white);
                q.mask(&d, tx, d.cap_top(cy + 7.5 * s), soft);
            }
        }
        Media => {
            let art = 42.0 * s;
            let (ax, ay) = (r.x + 14.0 * s, r.y + 14.0 * s);
            let art_r = concentric(24.0 * s, 14.0 * s);
            match (&st.art, &st.media) {
                (Some(t), Some(_)) => q.image(t, ax + art * 0.5, ay + art * 0.5, art * 0.5, art * 0.5, art_r, a),
                _ => {
                    q.fill(ax, ay, art, art, art_r, alpha(ink, 0.16 * a));
                    let g = ctx.glyph_placed('\u{E8D6}', 18.0);
                    let (gx, gy) = g.optical_at(ax + art * 0.5, ay + art * 0.5);
                    q.mask(&g, gx, gy, soft);
                }
            }
            let (title, artist, playing) = match &st.media {
                Some(m) => (m.title.as_str(), m.artist.as_str(), m.playing),
                None => ("Not Playing", "", false),
            };
            // Fixed vertical slots so track changes never jump the layout.
            let t = ctx.label_placed(title, Face::Semibold, 12.5, 112.0);
            q.mask(&t, ax, t.cap_top(r.y + 72.0 * s), white);
            if !artist.is_empty() {
                let d = ctx.label_placed(artist, Face::Regular, 11.0, 112.0);
                q.mask(&d, ax, d.cap_top(r.y + 88.0 * s), soft);
            }
            let dim = if st.media.is_some() { 1.0 } else { 0.35 };
            let keys = [
                (MediaKey::Previous, '\u{EB9E}', 30.0, 16.0),
                (MediaKey::PlayPause, if playing { '\u{F8AE}' } else { '\u{F5B0}' }, 70.0, 19.0),
                (MediaKey::Next, '\u{EB9D}', 110.0, 16.0),
            ];
            for (key, icon, x, size) in keys {
                let g = ctx.glyph_placed(icon, size);
                let hot = matches!(over, Some(Part::Media(_, h)) if h == key);
                let pressed = matches!(down, Some(Part::Media(_, h)) if h == key) && hot;
                let pk: f32 = if pressed { 0.90 } else { 1.0 };
                let (gx, gy) = g.optical_at(r.x + x * s, r.y + 116.0 * s);
                if (pk - 1.0).abs() < 0.004 {
                    q.mask(&g, gx, gy, alpha(ink, a * dim * if hot { 1.0 } else { 0.82 }));
                } else {
                    q.mask_scaled(&g, r.x + x * s + (g.w * 0.5 - g.ink_cx) * pk, r.y + 116.0 * s + (g.h * 0.5 - g.ink_cy) * pk, pk, alpha(ink, a * dim));
                }
            }
        }
        Display | Sound => {
            let sound = slot.tile == Sound;
            let t = ctx.label_placed(if sound { "Sound" } else { "Display" }, Face::Semibold, 12.5, 200.0);
            q.mask(&t, r.x + 16.0 * s, t.cap_top(r.y + 18.0 * s), white);
            let y = r.y + 43.0 * s;
            let (lo, hi) = if sound {
                (volume_icon(level, st.muted), '\u{E995}')
            } else {
                (if bright >= 0.5 { '\u{E706}' } else { '\u{EC8A}' }, '\u{E706}')
            };
            let (gl, gh) = (ctx.glyph_placed(lo, 14.0), ctx.glyph_placed(hi, 15.0));
            let (lx, ly) = gl.optical_at(r.x + 23.0 * s, y);
            q.mask(&gl, lx, ly, white);
            let right = if sound { 84.0 } else { 40.0 };
            let (hx, hy) = gh.optical_at(r.x + r.w - (right - 18.0) * s, y);
            q.mask(&gh, hx, hy, white);
            if sound {
                let bx = r.x + r.w - 27.0 * s;
                let by = r.y + r.h * 0.5;
                let hot = matches!(over, Some(Part::Details(j)) if j == idx) as u32 as f32;
                q.disc(bx, by, 16.0 * s, alpha(ink, a * (if light { 0.10 } else { 0.20 } + 0.12 * hot)));
                let g = ctx.glyph_placed('\u{E7F5}', 15.0);
                let (gx, gy) = g.optical_at(bx, by);
                q.mask(&g, gx, gy, white);
            }
            slider(q, s, r.x + 40.0 * s + stretch * 4.0 * s, r.x + r.w - right * s + stretch * 4.0 * s, y, if sound { level } else { bright }, white, knob);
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
            let g = ctx.glyph_placed(icon, size);
            if (k - 1.0).abs() < 0.004 {
                let (gx, gy) = g.optical_at(cx, cy);
                q.mask(&g, gx, gy, blend(if light { BLUE } else { INK }, fill));
            } else {
                q.mask_scaled(&g, cx + (g.w * 0.5 - g.ink_cx) * k, cy + (g.h * 0.5 - g.ink_cy) * k, k, blend(if light { BLUE } else { INK }, fill));
            }
        }
    }
}

fn rubber_band(overshoot: f32) -> f32 {
    let x = overshoot.max(0.0);
    (x * 0.55) / (1.0 + x * 2.2)
}

pub(crate) fn retarget(cur: Spring, to: f32, w: f32, z: f32) -> Spring {
    let mut s = Spring::new(cur.x, w, z);
    s.v = cur.v;
    s.to = to;
    s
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

/// The transient volume pill. Non-activating and click-through.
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
        Ok(Self {
            hwnd: wnd::create(Id::Hud)?,
            surface: None,
            win: RECT::default(),
            vis: Spring::new(0.0, 36.0, 0.90),
            level: Spring::new(0.0, 36.0, 1.0),
            muted: false,
            until: Instant::now(),
            dirty: false,
        })
    }

    pub fn prepare(&mut self, ctx: &Ctx, top: i32, level: f32) -> Result<()> {
        let s = ctx.scale;
        let (w, h) = (((HUD_W + 2.0 * SIDE) * s) as i32, ((HUD_H + 2.0 * SIDE) * s) as i32);
        let right = ctx.monitor.right + ((SIDE - 12.0) * s) as i32;
        let top = top - ((SIDE - 10.0) * s) as i32;
        self.win = RECT { left: right - w, right, top, bottom: top + h };
        self.surface = None;
        self.surface = Some(Surface::new(&ctx.g, self.hwnd, w as u32, h as u32, true)?);
        wnd::place(self.hwnd, self.win);
        if animations_on() {
            self.vis.set(0.0);
        } else {
            self.vis.set(1.0);
        }
        self.level.set(level);
        Ok(())
    }

    pub fn show(&mut self, level: f32, muted: bool) {
        if animations_on() {
            self.vis = retarget(self.vis, 1.0, 36.0, 0.90);
        } else {
            self.vis.set(1.0);
        }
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
        if Instant::now() >= self.until && self.vis.to > 0.5 {
            if animations_on() {
                self.vis = retarget(self.vis, 0.0, 46.0, 1.0);
            } else {
                self.vanish();
                return false;
            }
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
        let v = self.vis.x.clamp(0.0, 1.0);
        let k = lerp(0.84, 1.0, v);
        let (cx, cy) = ((SIDE + HUD_W * 0.5) * s, (SIDE + HUD_H * 0.5) * s);
        let (hx, hy) = (HUD_W * 0.5 * s * k, HUD_H * 0.5 * s * k);
        ctx.shapes.clear();
        ctx.shapes.push(Shape { cx, cy, hx, hy, radius: hy, fill: 0.0, lift: 0.0, opacity: 1.0 });
        let mut q = std::mem::take(&mut ctx.quads);
        q.clear();
        let a = smooth(0.25, 1.0, v);
        let g = ctx.glyph_placed(volume_icon(self.level.to, self.muted), 17.0);
        let (gx, gy) = g.optical_at(cx - hx + 24.0 * s, cy);
        q.mask(&g, gx, gy, alpha(surface.ink(), a));
        slider(&mut q, s, cx - hx + 46.0 * s, cx + hx - 20.0 * s, cy, self.level.x, alpha(surface.ink(), a), 0.0);
        let o = Optics { frost: 0.8, opacity: v, tint: 0.5, ..ctx.optics() };
        let r = surface.draw(&ctx.g, &o, &ctx.shapes, &q);
        ctx.quads = q;
        self.dirty = false;
        r
    }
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
    fn volume_icon_tracks_level_and_mute() {
        assert_eq!(volume_icon(0.8, true), '\u{E74F}');
        assert_eq!(volume_icon(0.0, false), '\u{E992}');
        assert_eq!(volume_icon(0.2, false), '\u{E993}');
        assert_eq!(volume_icon(0.5, false), '\u{E994}');
        assert_eq!(volume_icon(0.9, false), '\u{E995}');
    }

    #[test]
    fn rubber_band_is_smooth_and_bounded() {
        assert_eq!(rubber_band(0.0), 0.0);
        assert!(rubber_band(0.1) > 0.0);
        assert!(rubber_band(5.0) < 0.30);
    }
}
