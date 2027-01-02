//! The app switcher on Alt+Tab: every window as its app's icon, the last one used first.

use crate::anim::{lerp, smooth, Spring};
use crate::ctx::Ctx;
use crate::gfx::*;
use crate::text::Face;
use crate::wnd::{self, Id};
use std::rc::Rc;
use windows::core::Result;
use windows::Win32::Foundation::*;

pub struct Card {
    pub window: HWND,
    pub title: String,
    pub icon: Option<Rc<Icon>>,
}

pub struct Switch {
    pub hwnd: HWND,
    pub surface: Option<Surface>,
    pub win: RECT,
    /// Alt is down and a window is being chosen, whether or not that can be seen yet.
    pub open: bool,
    shown: bool,
    pub dirty: bool,
    cards: Vec<Card>,
    chosen: usize,
    cols: usize,
    /// Side of a cell; smaller when there are very many windows.
    side: f32,
    /// Column and row of the highlight.
    pick: (Spring, Spring),
    vis: Spring,
    /// Where the pointer happened to be. It has a say once it moves.
    mouse: Option<(f32, f32)>,
}

/// Measures in dips.
const CELL: f32 = 96.0;
const ICON: f32 = 74.0;
const PAD: f32 = 16.0;
const TITLE: f32 = 34.0;
const SIDE: f32 = 30.0;

/// The largest cells, and how many next to each other, with which `n` windows fit on the display.
fn fit(n: usize, wide: f32, high: f32) -> (f32, usize) {
    let mut side = CELL;
    loop {
        let cols = n.clamp(1, ((wide / side) as usize).max(1));
        if n.div_ceil(cols) as f32 * side <= high || side < 24.0 {
            return (side, cols);
        }
        side *= 0.9;
    }
}

impl Switch {
    pub fn new() -> Result<Self> {
        Ok(Self {
            hwnd: wnd::create(Id::Switch)?,
            surface: None,
            win: RECT::default(),
            open: false,
            shown: false,
            dirty: false,
            cards: vec![],
            chosen: 0,
            cols: 1,
            side: CELL,
            pick: (Spring::new(0.0, 48.0, 0.95), Spring::new(0.0, 48.0, 0.95)),
            vis: Spring::new(0.0, 46.0, 0.95),
            mouse: None,
        })
    }

    /// Starts choosing. A quick press and release never gets to see any of it.
    pub fn start(&mut self, cards: Vec<Card>, chosen: usize) {
        self.vanish();
        self.open = true;
        self.chosen = chosen.min(cards.len().saturating_sub(1));
        self.cards = cards;
    }

    pub fn prepare(&mut self, ctx: &Ctx) -> Result<()> {
        self.relayout(ctx, true)
    }

    pub fn relayout(&mut self, ctx: &Ctx, animate_in: bool) -> Result<()> {
        let (s, m) = (ctx.scale, ctx.monitor);
        let (wide, high) = ((m.right - m.left) as f32 / s - (PAD + SIDE) * 2.0, (m.bottom - m.top) as f32 / s - (PAD + SIDE) * 2.0 - TITLE);
        (self.side, self.cols) = fit(self.cards.len(), wide, high);
        let rows = self.cards.len().div_ceil(self.cols);
        let (w, h) = (self.cols as f32 * self.side + (PAD + SIDE) * 2.0, rows as f32 * self.side + TITLE + (PAD + SIDE) * 2.0 - 6.0);
        let (w, h) = ((w * s).ceil() as i32, (h * s).ceil() as i32);
        let (left, top) = ((m.left + m.right - w) / 2, (m.top + m.bottom - h) / 2);
        let next_win = RECT { left, top, right: left + w, bottom: top + h };
        let same_size = self.surface.as_ref().is_some_and(|sf| sf.w == w as u32 && sf.h == h as u32);
        self.win = next_win;
        if animate_in || !same_size {
            self.surface = None; // a window can only have one composition target
            self.surface = Some(Surface::new(&ctx.g, self.hwnd, w as u32, h as u32, true)?);
            wnd::place(self.hwnd, self.win);
        }
        let (x, y) = self.cell(self.chosen);
        if animate_in {
            self.pick.0.set(x);
            self.pick.1.set(y);
            self.vis.set(0.3);
        } else {
            self.pick.0.to = x;
            self.pick.1.to = y;
        }
        self.vis.to = 1.0;
        self.dirty = true;
        Ok(())
    }

    pub fn show(&mut self) {
        self.shown = true;
        self.mouse = None;
        wnd::show(self.hwnd, true);
    }

    fn cell(&self, i: usize) -> (f32, f32) {
        ((i % self.cols) as f32, (i / self.cols) as f32)
    }

    /// The next one, or the one before, around and around.
    pub fn step(&mut self, back: bool) {
        let n = self.cards.len().max(1);
        self.choose((self.chosen + if back { n - 1 } else { 1 }) % n);
    }

    fn choose(&mut self, i: usize) {
        self.chosen = i;
        (self.pick.0.to, self.pick.1.to) = self.cell(i);
        self.dirty = true;
    }

    fn hit(&self, s: f32, x: f32, y: f32) -> Option<usize> {
        let (x, y) = ((x - self.win.left as f32) / s - SIDE - PAD, (y - self.win.top as f32) / s - SIDE - PAD);
        let (col, row) = ((x / self.side).floor(), (y / self.side).floor());
        let i = row * self.cols as f32 + col;
        (x >= 0.0 && y >= 0.0 && col < self.cols as f32 && i < self.cards.len() as f32).then_some(i as usize)
    }

    pub fn on_move(&mut self, s: f32, x: f32, y: f32) {
        let from = *self.mouse.get_or_insert((x, y));
        if from.0.is_finite() && (x - from.0).abs() + (y - from.1).abs() < 4.0 {
            return;
        }
        self.mouse = Some((f32::INFINITY, 0.0)); // from now on every move counts
        if let Some(i) = self.hit(s, x, y).filter(|i| *i != self.chosen) {
            self.choose(i);
        }
    }

    /// Whether a click was on one of the windows, which then is the chosen one.
    pub fn on_up(&mut self, s: f32, x: f32, y: f32) -> bool {
        let hit = self.hit(s, x, y);
        if let Some(i) = hit {
            self.choose(i);
        }
        hit.is_some()
    }

    /// The currently chosen window while the switcher is open.
    pub fn chosen_window(&self) -> Option<HWND> {
        self.cards.get(self.chosen).map(|c| c.window).filter(|_| self.open)
    }

    /// Removes `hwnd` from the open switcher, choosing the next remaining window (or closing if none remain).
    /// Returns `true` if the switcher stays open.
    pub fn remove_window(&mut self, hwnd: HWND) -> bool {
        let Some(pos) = self.cards.iter().position(|c| c.window == hwnd) else {
            return self.open;
        };
        self.cards.remove(pos);
        if self.cards.is_empty() {
            self.close();
            return false;
        }
        self.chosen = next_chosen_after_remove(self.chosen, pos, self.cards.len());
        (self.pick.0.to, self.pick.1.to) = self.cell(self.chosen);
        self.dirty = true;
        true
    }

    /// Replaces the open switcher's cards with the live window list while keeping the chosen window selected.
    /// Returns `true` if the switcher changed and stayed open.
    pub fn sync_cards(&mut self, cards: Vec<Card>) -> bool {
        if !self.open {
            return false;
        }
        let same = self.cards.len() == cards.len()
            && self.cards.iter().zip(&cards).all(|(a, b)| a.window == b.window && a.title == b.title);
        if same {
            return false;
        }
        if cards.is_empty() {
            self.cards.clear();
            self.close();
            return false;
        }
        let cur = self.cards.get(self.chosen).map(|c| c.window);
        self.chosen = cur
            .and_then(|h| cards.iter().position(|c| c.window == h))
            .unwrap_or_else(|| self.chosen.min(cards.len() - 1));
        self.cards = cards;
        (self.pick.0.to, self.pick.1.to) = self.cell(self.chosen);
        self.dirty = true;
        true
    }

    /// Ends the choosing; what to switch to.
    pub fn finish(&mut self) -> Option<HWND> {
        let to = self.cards.get(self.chosen).map(|c| c.window).filter(|_| self.open);
        self.close();
        to
    }

    pub fn close(&mut self) {
        self.open = false;
        if self.shown {
            self.vis.to = 0.0;
            self.dirty = true;
        } else {
            self.vanish();
        }
    }

    pub fn vanish(&mut self) {
        (self.open, self.shown, self.surface) = (false, false, None);
        self.cards = vec![];
        wnd::show(self.hwnd, false);
    }

    pub fn tick(&mut self, dt: f32) -> bool {
        if self.surface.is_none() || !self.shown {
            return false;
        }
        let busy = self.vis.step(dt) | self.pick.0.step(dt) | self.pick.1.step(dt);
        if !self.open && self.vis.x < 0.03 {
            self.vanish();
            return false;
        }
        busy
    }

    pub fn draw(&mut self, ctx: &mut Ctx) -> Result<()> {
        let Some(surface) = &self.surface else { return Ok(()) };
        let (s, v) = (ctx.scale, self.vis.x);
        let k = lerp(0.96, 1.0, v);
        let (cx, cy) = (surface.w as f32 * 0.5, surface.h as f32 * 0.5);
        ctx.shapes.clear();
        ctx.shapes.push(Shape { cx, cy, hx: (cx - SIDE * s) * k, hy: (cy - SIDE * s) * k, radius: 28.0 * s, fill: 0.0, lift: 0.0, opacity: 1.0 });
        let mut q = std::mem::take(&mut ctx.quads);
        q.clear();
        let (ink, a) = (surface.ink(), smooth(0.2, 0.9, v));
        let mid = |col: f32, row: f32| {
            let at = |n: f32| (SIDE + PAD + (n + 0.5) * self.side) * s;
            (cx + (at(col) - cx) * k, cy + (at(row) - cy) * k)
        };
        let (px, py) = mid(self.pick.0.x, self.pick.1.x);
        let half = (self.side * 0.5 - 1.0) * s * k;
        // Concentric with the outer glass radius minus PAD (28 - 16 = 12 dips).
        q.push(Kind::Fill, px, py, half, half, 12.0 * s * k, 0.0, 0.0, alpha(ink, 0.17 * a), None);
        for (i, c) in self.cards.iter().enumerate() {
            let (col, row) = self.cell(i);
            let ((x, y), half) = (mid(col, row), ICON / CELL * self.side * 0.5 * s * k);
            match &c.icon {
                Some(t) => q.image(t, x, y, half, half, 0.0, a),
                None => q.push(Kind::Fill, x, y, half * 0.9, half * 0.9, half * 0.5, 0.0, 0.0, alpha(ink, 0.10 * a), None),
            }
        }
        if let Some(c) = self.cards.get(self.chosen) {
            let wide = self.cols as f32 * self.side + PAD;
            let cap = crate::dock::cap_shift(ctx, Face::Regular, 14.0);
            let t = ctx.label(&c.title, Face::Regular, 14.0, wide);
            let y = surface.h as f32 - (SIDE + PAD * 0.5 + TITLE * 0.5) * s + cap;
            q.mask_scaled(&t, cx, cy + (y - cy) * k, k, alpha(ink, 0.92 * a));
        }
        let o = Optics { frost: 0.96, tint: 0.68, opacity: v.clamp(0.0, 1.0), ..ctx.optics() };
        let r = surface.draw(&ctx.g, &o, &ctx.shapes, &q);
        ctx.quads = q;
        self.dirty = false;
        r
    }
}

fn next_chosen_after_remove(chosen: usize, removed: usize, remaining: usize) -> usize {
    if remaining == 0 {
        return 0;
    }
    if removed < chosen {
        chosen - 1
    } else {
        chosen.min(remaining - 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn any_number_of_windows_fits() {
        assert_eq!(fit(5, 1400.0, 800.0), (CELL, 5));
        for n in [1, 14, 15, 60, 200, 400] {
            let (side, cols) = fit(n, 930.0, 450.0);
            assert!(cols as f32 * side <= 930.0 && n.div_ceil(cols) as f32 * side <= 450.0, "{n}: {side} {cols}");
        }
    }

    #[test]
    fn closing_the_chosen_window_picks_the_next_one() {
        // Removing middle keeps the same index (which is now the next window).
        assert_eq!(next_chosen_after_remove(1, 1, 2), 1);
        // Removing the last window clamps to the new last window.
        assert_eq!(next_chosen_after_remove(2, 2, 2), 1);
        // Removing an earlier window shifts selection left to keep the same window.
        assert_eq!(next_chosen_after_remove(2, 0, 2), 1);
        // Removing a later window leaves selection unchanged.
        assert_eq!(next_chosen_after_remove(0, 2, 2), 0);
    }
}
