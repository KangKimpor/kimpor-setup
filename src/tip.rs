//! The name of a notification icon, above it while the pointer rests there. Painted like the bar, so
//! that it does not wake the graphics driver either.

use crate::anim::Spring;
use crate::ctx::Ctx;
use crate::gfx::{alpha, Color, WHITE};
use crate::paper;
use crate::text::Face;
use crate::wnd::{self, Id};
use windows::core::Result;
use windows::Win32::Foundation::*;

pub struct Tip {
    pub hwnd: HWND,
    /// The icon that the pointer is on.
    pub aim: Option<u32>,
    /// The one that was clicked. Its name has been read, and its menu needs the room.
    pub quiet: Option<u32>,
    pub open: bool,
    shown: bool,
    text: String,
    /// Centre and bottom in screen px.
    at: (f32, f32),
    vis: Spring,
    dirty: bool,
}

// All in dips.
const WIDEST: f32 = 340.0;
const PAD: (f32, f32) = (11.0, 5.0);
/// Room for the shadow.
const SIDE: f32 = 8.0;
/// From the bar to the box.
const GAP: f32 = 5.0;

impl Tip {
    pub fn new() -> Result<Self> {
        Ok(Self { hwnd: wnd::create(Id::Tip)?, aim: None, quiet: None, open: false, shown: false, text: String::new(), at: (0.0, 0.0), vis: Spring::new(0.0, 42.0, 1.0), dirty: false })
    }

    /// Still there to be read, so the next one need not wait.
    pub fn warm(&self) -> bool {
        self.vis.x > 0.1
    }

    pub fn show(&mut self, text: String, at: (f32, f32)) {
        self.dirty |= !self.open || text != self.text || at != self.at;
        (self.open, self.text, self.at) = (true, text, at);
        self.vis.to = 1.0;
    }

    pub fn close(&mut self) {
        self.open = false;
        self.vis.to = 0.0;
    }

    pub fn tick(&mut self, dt: f32) -> bool {
        let busy = self.vis.step(dt);
        self.dirty |= busy;
        if self.shown && !self.open && self.vis.x < 0.03 {
            self.vis.set(0.0);
            self.shown = false;
            wnd::show(self.hwnd, false);
        }
        busy
    }

    /// True if there was anything to paint.
    pub fn draw(&mut self, ctx: &mut Ctx) -> bool {
        if !std::mem::take(&mut self.dirty) || self.vis.x <= 0.0 {
            return false;
        }
        let s = ctx.scale;
        let lines: Vec<&str> = lines(&self.text).collect();
        let size = |l: &&str| {
            let t = ctx.text_mask(l, Face::Semibold, 12.5, WIDEST);
            (t.w as f32, t.h as f32)
        };
        let sizes: Vec<(f32, f32)> = lines.iter().map(size).collect();
        let (wide, high) = (sizes.iter().fold(0.0f32, |a, t| a.max(t.0)), sizes.iter().map(|t| t.1).sum::<f32>());
        let (hw, hh) = (wide * 0.5 + PAD.0 * s, high * 0.5 + PAD.1 * s);
        let (w, h) = (((hw + SIDE * s) * 2.0).ceil(), ((hh + SIDE * s) * 2.0).ceil());
        let m = ctx.monitor;
        // The shadow may leave the display, the box may not.
        let edge = (SIDE - 6.0) * s;
        let left = (self.at.0 - w * 0.5).min(m.right as f32 + edge - w).max(m.left as f32 - edge).round() as i32;
        let top = (self.at.1 + (SIDE - GAP) * s - h).round() as i32;
        let v = self.vis.x.clamp(0.0, 1.0);
        let painted = paper::paint(self.hwnd, RECT { left, top, right: left + w as i32, bottom: top + h as i32 }, |q| {
            let (cx, cy) = (w * 0.5, h * 0.5 + (1.0 - v) * 4.0 * s);
            let glass = ctx.cfg.glass();
            let (ink, fill): (Color, Color) = if !glass && !ctx.dark {
                ([0.12, 0.12, 0.12, 1.0], [0.96, 0.96, 0.97, 1.0])
            } else {
                (WHITE, [0.10, 0.11, 0.13, 1.0])
            };
            let radius = (if glass { 9.0 } else { 4.0 }) * s;
            q.soft(cx, cy + 1.5 * s, hw, hh, radius, 5.0 * s, [0.0, 0.0, 0.0, 0.28 * v]);
            q.fill(cx, cy, hw, hh, radius, alpha(fill, if glass { 0.94 * v } else { v }));
            q.stroke(cx, cy, hw, hh, radius, 1.0, alpha(ink, 0.16 * v));
            let mut y = cy - high * 0.5 - 0.5 * s;
            for (l, t) in lines.iter().zip(&sizes) {
                q.mask(&ctx.text_mask(l, Face::Semibold, 12.5, WIDEST), cx - t.0 * 0.5, y, alpha(ink, v));
                y += t.1;
            }
        });
        if painted.is_ok() && !self.shown {
            self.shown = true;
            wnd::raise_topmost(self.hwnd);
            wnd::show(self.hwnd, true);
        }
        true
    }
}

/// Apps like to put readings into theirs, one per line.
fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines().map(str::trim).filter(|l| !l.is_empty()).take(6)
}

#[cfg(test)]
mod tests {
    #[test]
    fn keeps_lines_apart() {
        assert_eq!(super::lines("GPU: 46\r\n\n  Fan: 0 \n").collect::<Vec<_>>(), ["GPU: 46", "Fan: 0"]);
        assert_eq!(super::lines(&"x\n".repeat(20)).count(), 6);
    }
}
