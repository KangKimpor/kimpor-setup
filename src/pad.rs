//! The launcher: every app on one sheet of glass, with search. It stands in for the Start menu.

use crate::anim::{lerp, smooth, Spring};
use crate::catalog::{self, Entry};
use crate::ctx::Ctx;
use crate::gfx::*;
use crate::text::Face;
use crate::tiles;
use crate::wnd::{self, Id};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Instant;
use windows::core::Result;
use windows::Win32::Foundation::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;

/// One place in the grid.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Hit {
    App(usize),
    /// Look for what was typed among files, or on the web.
    Files,
    Web,
}

pub enum Out {
    /// An app, by path.
    Launch(String),
    Files(String),
    Web(String),
    /// Right click on an app: path and where.
    Menu(String, f32, f32),
    Close,
}

pub struct Pad {
    pub hwnd: HWND,
    pub surface: Option<Surface>,
    pub win: RECT,
    pub open: bool,
    /// Height of the glass.
    tall: f32,
    since: Instant,
    tries: u8,
    /// The window that had the focus before.
    from: HWND,
    /// Where the pointer happened to be. It has a say once it moves.
    mouse: Option<(f32, f32)>,
    pub dirty: bool,
    all: Vec<Entry>,
    has_explorer: bool,
    show: Vec<Hit>,
    /// How many of them are the ones used most, in a row of their own.
    often: usize,
    typed: String,
    chosen: Option<usize>,
    pressed: Option<usize>,
    icons: HashMap<usize, Rc<Icon>>,
    asked: HashSet<String>,
    /// Apps already checked on disk whose tile was missing or had no icon (until `tile_ready`).
    missing: HashSet<usize>,
    near_buf: Vec<usize>,
    vis: Spring,
    scroll: Spring,
}

// All in dips.
const COLS: usize = 7;
const CELL: (f32, f32) = (102.0, 104.0);
const ICON: f32 = 58.0;
const PAD: f32 = 20.0;
const WIDE: f32 = CELL.0 * COLS as f32 + PAD * 2.0;
const TALL: f32 = 590.0;
const SEARCH: f32 = 60.0;
/// Between the row of frequent apps and the rest.
const GAP: f32 = 17.0;
const SIDE: f32 = 34.0;
/// Rows dissolve over this distance at both ends of the grid.
const FADE: f32 = 22.0;

impl Pad {
    pub fn new() -> Result<Self> {
        Ok(Self {
            hwnd: wnd::create(Id::Pad)?,
            surface: None,
            win: RECT::default(),
            open: false,
            tall: TALL,
            dirty: false,
            all: vec![],
            has_explorer: true,
            show: vec![],
            often: 0,
            typed: String::new(),
            chosen: None,
            pressed: None,
            icons: HashMap::new(),
            asked: HashSet::new(),
            missing: HashSet::new(),
            near_buf: Vec::new(),
            since: Instant::now(),
            tries: 0,
            from: HWND::default(),
            mouse: None,
            vis: Spring::new(0.0, 46.0, 0.92),
            scroll: Spring::new(0.0, 24.0, 1.0),
        })
    }

    pub fn prepare(&mut self, ctx: &Ctx, strip_top: i32) -> Result<()> {
        let (s, m) = (ctx.scale, ctx.monitor);
        self.surface = None; // a window can only have one composition target
        let available = (strip_top - m.top) as f32 / s;
        self.tall = TALL.min((available - SIDE - 8.0).max(SEARCH + 32.0));
        let (w, h) = (((WIDE + SIDE * 2.0) * s).ceil() as i32, ((self.tall + SIDE * 2.0) * s).ceil() as i32);
        let left = (m.left + m.right - w) / 2;
        let top = (strip_top + ctx.px(SIDE - 8.0) as i32 - h).max(m.top - ctx.px(SIDE) as i32);
        self.win = RECT { left, top, right: left + w, bottom: top + h };
        self.surface = Some(Surface::new(&ctx.g, self.hwnd, w as u32, h as u32, ctx.cfg.glass())?);
        wnd::place(self.hwnd, self.win);
        self.typed.clear();
        self.reload();
        Ok(())
    }

    /// The list of apps was made again. Most of the time nothing has changed.
    pub fn renew(&mut self) {
        if self.surface.is_some() && catalog::load() != self.all {
            self.reload();
        }
    }

    fn reload(&mut self) {
        self.all = catalog::load();
        self.has_explorer = crate::taskbar::has_explorer();
        self.icons.clear();
        self.asked.clear();
        self.missing.clear();
        self.pressed = None;
        self.find();
    }

    pub fn reveal(&mut self, from: HWND) {
        self.open = true;
        self.from = from;
        self.mouse = None;
        self.since = Instant::now();
        self.tries = 0;
        self.dirty = true;
    }

    /// Where the opening starts: just visible, so that the first picture already is an answer.
    pub fn set_out(&mut self) {
        self.vis.set(self.vis.x.max(0.2));
        self.vis.to = 1.0;
        self.dirty = true;
    }

    /// Everything is drawn and only has to be shown.
    pub fn ready(&self) -> bool {
        !self.open && self.surface.is_some() && self.vis.to > 0.5
    }

    /// Called back while still on its way out.
    pub fn again(&mut self) -> bool {
        if self.surface.is_some() {
            self.typed.clear();
            self.find();
        }
        self.surface.is_some()
    }

    /// Windows sometimes gives the focus back to the app that just lost it. That is not somebody
    /// clicking elsewhere.
    pub fn insists(&mut self, front: HWND) -> bool {
        self.tries += 1;
        self.open && (front.is_invalid() || front == self.from) && self.tries < 4 && self.since.elapsed().as_millis() < 400
    }

    /// Gone at once.
    pub fn vanish(&mut self) {
        self.open = false;
        self.surface = None;
        self.vis.set(0.0);
        self.icons = HashMap::new();
        self.asked = HashSet::new();
        self.missing = HashSet::new();
        self.near_buf = Vec::new();
        self.all = vec![];
        self.show = vec![];
        wnd::show(self.hwnd, false);
    }

    pub fn close(&mut self) {
        if self.ready() {
            return self.vanish(); // nobody has seen it
        }
        self.open = false;
        self.pressed = None;
        self.vis.to = 0.0;
        self.dirty = true;
    }

    /// Fills the grid with what answers to the search field.
    fn find(&mut self) {
        self.often = 0;
        if self.typed.trim().is_empty() {
            let mut top: Vec<usize> = (0..self.all.len()).filter(|i| self.all[*i].weight > 0.0).collect();
            top.sort_by(|a, b| self.all[*b].weight.total_cmp(&self.all[*a].weight));
            top.truncate(COLS);
            self.often = top.len();
            self.show = top.into_iter().chain(0..self.all.len()).map(Hit::App).collect();
            self.chosen = None;
        } else {
            self.show = catalog::search(&self.all, &self.typed)
                .into_iter()
                .map(Hit::App)
                .chain(search_actions(self.has_explorer).iter().copied())
                .collect();
            self.chosen = Some(0);
        }
        self.scroll.set(0.0);
        self.mouse = None;
        self.dirty = true;
    }

    // ------------------------------------------------------------------ layout

    /// Column and row of a place, and the top of that row in the sheet of all rows.
    fn at(&self, i: usize) -> (usize, usize, f32) {
        let (col, row) = if i < self.often || self.often == 0 { (i % COLS, i / COLS) } else { ((i - self.often) % COLS, (i - self.often) / COLS + 1) };
        let gap = if self.often > 0 && row > 0 { GAP } else { 0.0 };
        (col, row, row as f32 * CELL.1 + gap)
    }

    /// The place at a column and row, if there is one.
    fn index(&self, col: usize, row: usize) -> Option<usize> {
        let i = match (self.often, row) {
            (0, _) => row * COLS + col,
            (n, 0) => return (col < n).then_some(col),
            (n, _) => n + (row - 1) * COLS + col,
        };
        (i < self.show.len()).then_some(i)
    }

    fn view(&self) -> f32 {
        self.tall - SEARCH - 1.0
    }

    /// How far the grid can move.
    fn reach(&self) -> f32 {
        let end = self.show.len().checked_sub(1).map_or(0.0, |i| self.at(i).2 + CELL.1);
        (end + PAD + FADE * 0.5 - self.view()).max(0.0)
    }

    /// Range of indices in `self.show` that fall within the current or target scroll view.
    fn near_ranges(&self) -> (std::ops::Range<usize>, std::ops::Range<usize>) {
        let (a, b) = (self.scroll.x.min(self.scroll.to), self.scroll.x.max(self.scroll.to) + self.view());
        let len = self.show.len();
        if len == 0 {
            return (0..0, 0..0);
        }
        let first = if self.often > 0 && 10.0 + CELL.1 > a && 10.0 < b { 0..self.often } else { 0..0 };
        let gap = if self.often > 0 { GAP } else { 0.0 };
        let row_offset = if self.often > 0 { 1usize } else { 0 };
        let rest_len = len - self.often;
        if rest_len == 0 {
            return (first, 0..0);
        }
        let max_row = (rest_len - 1) / COLS;
        let lo_f = ((a - gap - 10.0 - CELL.1) / CELL.1).floor() as isize;
        let hi_f = ((b - gap - 10.0) / CELL.1).ceil() as isize;
        let r0 = (lo_f + 1).max(row_offset as isize) as usize - row_offset;
        let r1 = (hi_f - 1).max(-1) + 1;
        if r1 <= row_offset as isize || r0 > max_row {
            return (first, 0..0);
        }
        let r1 = ((r1 as usize) - row_offset).min(max_row + 1);
        if r0 >= r1 {
            return (first, 0..0);
        }
        let start = self.often + r0 * COLS;
        let end = (self.often + r1 * COLS).min(len);
        (first, start..end)
    }

    /// Places that can be seen now, or will be a moment from now.
    fn near(&self) -> impl Iterator<Item = usize> + '_ {
        let (a, b) = (self.scroll.x.min(self.scroll.to), self.scroll.x.max(self.scroll.to) + self.view());
        let (r0, r1) = self.near_ranges();
        r0.chain(r1).filter(move |i| {
            let y = self.at(*i).2 + 10.0;
            y + CELL.1 > a && y < b
        })
    }

    fn hit(&self, s: f32, sx: f32, sy: f32) -> Option<usize> {
        let (x, y) = ((sx - self.win.left as f32) / s - SIDE - PAD, (sy - self.win.top as f32) / s - SIDE - SEARCH);
        if x < 0.0 || y < 0.0 || y > self.view() || x >= CELL.0 * COLS as f32 {
            return None;
        }
        let y = y + self.scroll.x - 10.0;
        self.near().find(|i| {
            let (col, _, top) = self.at(*i);
            col == (x / CELL.0) as usize && y >= top && y < top + CELL.1
        })
    }

    fn inside(&self, s: f32, sx: f32, sy: f32) -> bool {
        let (x, y) = ((sx - self.win.left as f32) / s - SIDE, (sy - self.win.top as f32) / s - SIDE);
        (0.0..WIDE).contains(&x) && (0.0..self.tall).contains(&y)
    }

    // ------------------------------------------------------------------- input

    pub fn on_move(&mut self, s: f32, x: f32, y: f32) {
        // Windows reports a pointer that rests where the launcher appears, too.
        let from = *self.mouse.get_or_insert((x, y));
        if from.0.is_finite() && (x - from.0).abs() + (y - from.1).abs() < 4.0 {
            return;
        }
        self.mouse = Some((f32::INFINITY, 0.0)); // from now on every move counts
        let h = self.hit(s, x, y);
        // Leaving the icons does not take the choice of the keyboard away.
        if h.is_some() && h != self.chosen {
            self.chosen = h;
            self.dirty = true;
        }
    }

    pub fn on_down(&mut self, s: f32, x: f32, y: f32) -> Option<Out> {
        self.pressed = self.hit(s, x, y);
        self.dirty = true;
        (!self.inside(s, x, y)).then_some(Out::Close)
    }

    pub fn on_up(&mut self, s: f32, x: f32, y: f32) -> Option<Out> {
        self.dirty = true;
        let i = self.pressed.take().filter(|i| self.hit(s, x, y) == Some(*i))?;
        self.go(i)
    }

    pub fn on_right(&mut self, s: f32, x: f32, y: f32) -> Option<Out> {
        match self.show.get(self.hit(s, x, y)?)? {
            Hit::App(a) => Some(Out::Menu(self.all[*a].path.clone(), x, y)),
            _ => None,
        }
    }

    pub fn cancel_press(&mut self) {
        self.dirty |= self.pressed.take().is_some();
    }

    pub fn on_wheel(&mut self, notches: f32) {
        self.scroll.to = (self.scroll.to - notches * CELL.1).clamp(0.0, self.reach());
        self.dirty = true;
    }

    pub fn on_char(&mut self, c: char) {
        if !self.open {
            return;
        }
        match c {
            '\u{8}' => _ = self.typed.pop(),
            // Ctrl+Backspace: the last word.
            '\u{7f}' => {
                let keep = self.typed.trim_end().rfind(' ').map_or(0, |i| i + 1);
                self.typed.truncate(keep);
            }
            '\u{1}' => self.typed.clear(), // Ctrl+A, and what comes next replaces it all
            '\u{16}' => {
                let more = wnd::pasted();
                self.typed.extend(more.trim().chars().filter(|c| !c.is_control()).take(60));
            }
            c if !c.is_control() && self.typed.chars().count() < 60 => self.typed.push(c),
            _ => return,
        }
        self.find();
    }

    pub fn on_key(&mut self, vk: VIRTUAL_KEY) -> Option<Out> {
        if !self.open {
            return None;
        }
        match vk {
            VK_ESCAPE if self.typed.is_empty() => return Some(Out::Close),
            VK_ESCAPE => {
                self.typed.clear();
                self.find();
            }
            VK_RETURN => return self.go(self.chosen?),
            VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_TAB | VK_HOME | VK_END | VK_PRIOR | VK_NEXT => self.step(vk),
            _ => {}
        }
        None
    }

    fn step(&mut self, vk: VIRTUAL_KEY) {
        let n = self.show.len();
        if n == 0 {
            return;
        }
        let page = (self.view() / CELL.1) as usize;
        let to = match (self.chosen, vk) {
            (_, VK_HOME) => 0,
            (_, VK_END) => n - 1,
            (None, _) => 0,
            (Some(i), VK_LEFT) => i.saturating_sub(1),
            (Some(i), VK_TAB) if unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0 => i.saturating_sub(1),
            (Some(i), VK_RIGHT | VK_TAB) => (i + 1).min(n - 1),
            (Some(i), _) => {
                let (col, row, _) = self.at(i);
                let last = self.at(n - 1).1;
                let row = match vk {
                    VK_UP => row.saturating_sub(1),
                    VK_DOWN => row + 1,
                    VK_PRIOR => row.saturating_sub(page),
                    _ => (row + page).min(last),
                };
                // The last row, and the one of frequent apps, may be short.
                if row > last { i } else { (0..=col).rev().find_map(|c| self.index(c, row)).unwrap_or(i) }
            }
        };
        self.chosen = Some(to);
        let top = self.at(to).2;
        let (low, high) = (top + CELL.1 + 10.0 + FADE - self.view(), top - FADE + 10.0);
        self.scroll.to = self.scroll.to.max(low).min(high).clamp(0.0, self.reach());
        self.dirty = true;
    }

    fn go(&mut self, i: usize) -> Option<Out> {
        Some(match self.show.get(i)? {
            Hit::App(a) => Out::Launch(self.all[*a].path.clone()),
            Hit::Files => Out::Files(self.typed.trim().into()),
            Hit::Web => Out::Web(self.typed.trim().into()),
        })
    }

    // ------------------------------------------------------------------- icons

    /// Finds pictures for what is in view. Returns the paths of those that have to be made first.
    pub fn load(&mut self, ctx: &Ctx) -> Vec<(String, Option<isize>)> {
        let clear = ctx.cfg.glass_icons();
        self.near_buf.clear();
        let (a, b) = (self.scroll.x.min(self.scroll.to), self.scroll.x.max(self.scroll.to) + self.view());
        let (r0, r1) = self.near_ranges();
        for i in r0.chain(r1) {
            let y = self.at(i).2 + 10.0;
            if y + CELL.1 > a && y < b {
                if let Hit::App(e) = self.show[i] {
                    self.near_buf.push(e);
                }
            }
        }
        let near = &self.near_buf;
        // Every one of them takes up room on the graphics device.
        self.icons.retain(|e, _| near.contains(e));
        let mut want = vec![];
        for &e in near {
            if self.icons.contains_key(&e) || self.missing.contains(&e) {
                continue;
            }
            let path = &self.all[e].path;
            let seen = tiles::find(path, clear);
            if seen.as_ref().is_some_and(|s| s.icon) {
                self.icons.insert(e, ctx.g.icon(Source::Tile(path.clone(), clear)));
            } else {
                self.missing.insert(e);
            }
            if seen.is_none_or(|s| s.stale) && self.asked.insert(path.clone()) {
                want.push((path.clone(), None));
            }
        }
        want
    }

    /// A tile was made; if it is one of ours it has to be drawn.
    pub fn tile_ready(&mut self, path: &str) {
        if let Some(a) = self.all.iter().position(|e| e.path == path) {
            self.icons.remove(&a);
            self.missing.remove(&a);
            self.dirty = true;
        }
    }

    // ----------------------------------------------------------------- drawing

    pub fn tick(&mut self, dt: f32) -> bool {
        if self.surface.is_none() {
            return false;
        }
        if !self.open && self.vis.to > 0.5 {
            return false; // ready, and waiting for the word
        }
        let busy = self.vis.step(dt) | self.scroll.step(dt);
        if !self.open && self.vis.x < 0.02 && self.vis.to < 0.5 {
            self.vanish();
            return false;
        }
        busy
    }

    pub fn draw(&mut self, ctx: &mut Ctx) -> Result<()> {
        let Some(surface) = &self.surface else { return Ok(()) };
        let s = ctx.scale;
        let v = self.vis.x;
        let k = lerp(0.95, 1.0, v);
        let (cx, cy) = (surface.w as f32 * 0.5, surface.h as f32 * 0.5);
        ctx.shapes.clear();
        ctx.shapes.push(Shape { cx, cy, hx: WIDE * 0.5 * s * k, hy: self.tall * 0.5 * s * k, radius: 30.0 * s, fill: 0.0, lift: 0.0, opacity: 1.0 });
        let mut q = std::mem::take(&mut ctx.quads);
        q.clear();
        let (ink, a) = (ctx.ink(&surface), smooth(0.25, 0.95, v));
        // From dips on the glass to pixels on the surface.
        let px = |x: f32, y: f32| (cx + ((x + SIDE) * s - cx) * k, cy + ((y + SIDE) * s - cy) * k);

        let (gx, gy) = px(PAD + 16.0, SEARCH * 0.5);
        let g = ctx.glyph('\u{E721}', 17.0);
        q.mask_scaled(&g, gx, gy, k, alpha(ink, 0.7 * a));
        let hint = self.typed.is_empty();
        let t = ctx.label(if hint { "Search Apps" } else { &self.typed }, Face::Regular, 20.0, WIDE - PAD * 2.0 - 60.0);
        let (tx, ty) = px(PAD + 40.0, SEARCH * 0.5);
        q.mask_scaled(&t, tx + t.w * 0.5 * k, ty - s, k, alpha(ink, if hint { 0.45 } else { 1.0 } * a));
        let caret = tx + if hint { -2.0 * s } else { (t.w + 1.5 * s) * k };
        let accent = if ctx.cfg.glass() { [0.04, 0.48, 1.0, 1.0] } else { ctx.accent };
        q.fill(caret, ty - 11.0 * s, 1.6 * s, 22.0 * s, 0.8 * s, alpha(accent, a));
        let (lx, ly) = px(0.0, SEARCH);
        q.fill(lx, ly, WIDE * s * k, 1.0, 0.0, alpha(ink, 0.14 * a));

        let view = self.view();
        let fade = |y: f32| smooth(-FADE * 0.3, FADE, y) * smooth(-FADE * 0.3, FADE, view - y);
        if self.often > 0 {
            let y = CELL.1 + GAP * 0.5 + 8.0 - self.scroll.x;
            let (lx, ly) = px(PAD + 8.0, SEARCH + y);
            q.fill(lx, ly, (WIDE - PAD * 2.0 - 16.0) * s * k, 1.0, 0.0, alpha(ink, 0.14 * a * fade(y)));
        }
        for i in self.near() {
            let (col, _, top) = self.at(i);
            let y = top + 10.0 - self.scroll.x;
            let (x, mid) = (PAD + (col as f32 + 0.5) * CELL.0, y + 10.0 + ICON * 0.5);
            if y > view || y + CELL.1 < 0.0 {
                continue;
            }
            if self.chosen == Some(i) {
                let (hx, hy) = px(x, SEARCH + y + CELL.1 * 0.5);
                let on = fade(y + 14.0).min(fade(y + CELL.1 - 14.0));
                q.push(Kind::Fill, hx, hy, (CELL.0 * 0.5 - 2.0) * s * k, (CELL.1 * 0.5 - 1.0) * s * k, (if ctx.cfg.glass() { 17.0 } else { 5.0 }) * s, 0.0, 0.0, alpha(if ctx.cfg.glass() { ink } else { accent }, 0.13 * a * on), None);
            }
            let (ix, iy) = px(x, SEARCH + mid);
            let half = ICON * 0.5 * s * k * if self.pressed == Some(i) { 0.92 } else { 1.0 };
            let on = a * fade(mid - ICON * 0.35).min(fade(mid + ICON * 0.35));
            let name = match self.show[i] {
                Hit::App(e) => {
                    match self.icons.get(&e) {
                        Some(t) => q.image(t, ix, iy, half, half, 0.0, on),
                        None => q.push(Kind::Fill, ix, iy, half * 0.9, half * 0.9, half * 0.5, 0.0, 0.0, alpha(ink, 0.08 * on), None),
                    }
                    &self.all[e].name
                }
                other => {
                    let (glyph, name) = match other {
                        Hit::Files => ('\u{E838}', "Search Files"),
                        _ => ('\u{E774}', "Search the Web"),
                    };
                    q.push(Kind::Fill, ix, iy, half * 0.86, half * 0.86, half * 0.46, 0.0, 0.0, alpha(ink, 0.12 * on), None);
                    let g = ctx.glyph(glyph, 24.0);
                    q.mask_scaled(&g, ix, iy, k, alpha(ink, 0.9 * on));
                    name
                }
            };
            let t = ctx.label(name, Face::Regular, 12.0, CELL.0 - 10.0);
            let low = mid + ICON * 0.5 + 15.0;
            let (nx, ny) = px(x, SEARCH + low);
            q.mask_scaled(&t, nx, ny, k, alpha(ink, 0.95 * a * fade(low)));
        }
        let o = Optics { frost: 0.98, refraction: 20.0 * s, bevel: 15.0 * s, tint: 0.74, opacity: v.clamp(0.0, 1.0), ..ctx.optics() };
        let r = ctx.draw_surface(&surface, &o, &mut q);
        ctx.quads = q;
        self.dirty = false;
        r
    }
}

fn search_actions(has_explorer: bool) -> &'static [Hit] {
    if has_explorer { &[Hit::Files, Hit::Web] } else { &[Hit::Web] }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn omits_windows_file_search_without_explorer() {
        assert_eq!(search_actions(true), &[Hit::Files, Hit::Web]);
        assert_eq!(search_actions(false), &[Hit::Web]);
    }
}
