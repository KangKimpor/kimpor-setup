# Traffic Lights Implementation Plan

> **For agentic workers:** executed natively in one session (superpowers:executing-plans).

**Goal:** Mac lights over the caption buttons of every app window.
**Architecture:** `src/lights.rs` runs on a thread of its own with its own window class, so waiting for
another app never holds up the UI. It asks windows with `WM_NCHITTEST` where their buttons are, keeps
one small layered window directly above each, and paints it with `paper.rs`.
**Tech Stack:** Rust, `windows` 0.62, GDI layered windows.
**Spec:** `docs/superpowers/specs/2026-12-25-traffic-lights-design.md`

## Global Constraints
- No new dependencies, no graphics device. Lights 12 dips wide, 20 apart. Default on, `lights=1`.

## Review Focus
- A window that hangs: skipped, and the dock stays responsive.
- A dialog with only a close button: only a red light.
- A window without buttons, or that does not answer: left alone.
- A window that is not maximised: its rounded corner stays round, resizing at the edge still works.
- An always-on-top window: lights above it, but not above everything else.

### Task 1: Canvas (`src/paper.rs`)
- [x] `sdf(cx, cy, r, c, d: impl Fn(f32, f32) -> f32)`, `columns(&[[u8; 3]])` fills every row with its
  colour, `round_corner(right, top, r)` clears outside a top right corner, `fade(v)`. Tests for each.

### Task 2: Finding the buttons (`src/lights.rs`)
- [x] `find(frame: RECT, s: f32, hit: impl FnMut(i32, i32) -> u32) -> Option<Found>` with
  `Found { all: RECT, has: [bool; 3] }`. Tests with fake windows: three buttons, close only, none,
  a resize strip along the top, buttons in the wrong place.
- [x] `calmest(px: &[[u8; 4]], w: usize) -> Vec<[u8; 3]>`: the column to take the colour from. Test: a
  column with text in it is not picked.
- [x] `light_at(...)`: which light a point is on. Test: the corner is none.

### Task 3: Windows, following, clicks (`src/lights.rs`)
- [x] `start()`, `stop()`, `pause(bool)`; thread, events, stacking, painting, commands.

### Task 4: Setting (`config.rs`, `menu.rs`, `app.rs`, `main.rs`, `README.md`)
- [x] `Config::lights`, `Do::Lights`, menu row, start and stop, pause while a game has the screen.
  Extend the config round trip test.

### Task 5: Try it on real apps
- [x] Chrome, Explorer, Settings, Telegram, T3 Code, a dialog; click all three; drag; switch; idle CPU.
