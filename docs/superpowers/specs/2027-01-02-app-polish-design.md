# App polish: smooth, optically centred, Apple-like

**Why.** The owner, 2027-01-02, after a real session without Explorer: "Replace windows explorer still doesnt feel polished and stable,
it feels glitchy and laggy. The animations are not smooth." "Use optical center for centering element and alignments." "I want better
feedback animations but dont make the app feel slow." "For macOS dock, study actual macOS docks and control panel behaviors and
implement it to make it better and apple like." Also a new logo (made apart from the four parts below).

**Not:** publishing, a version bump, new dependencies, new pages, blue outlines or rings, new always-on effects. The Windows 11 look was
measured against the real one (`docs/native`): its positions stay as they are, only its motion and stability change.

## What was found (the owner's PC: 1920x1200 at 165 Hz, 125 %, NVIDIA RTX 4050 drives the screen)

- Several movements are stepped by `background_executor().timer(8 to 33 ms)`. A Windows timer wakes about every 15.6 ms, so they run at 30
  to 60 uneven steps a second on a 165 Hz screen: Task View's opening (`shell/task_view/view.rs` `run_motion`, which also counts steps and
  so gets longer when the PC is busy), the carried Dock icon (`dock/left.rs`, `dock/middle.rs` `watch_drag`), the tray drag
  (`dock/tray_strip.rs`), the language hint, `dock/grow_host.rs` arming.
- Making a graphics device takes 203 to 617 ms here (`%LOCALAPPDATA%\KimporsDock\Files\kimporfiles.log`, "the card's device took").
  `kimpors-dock.exe` lets its device go after a short rest (`src/app.rs` `sleep`, `REST`) and makes it again inside `draw`, on the UI
  thread, at the next hover. It was measured on Intel graphics only. This is the suspected first-hover hitch: measure it, then fix it.
- The desktop shows icons late: 3 of 35 had no picture after 1.5 s, the last came at 2.5 s (`shell-timing.log`).

## Rules for motion (all parts)

1. **Answer in the same frame.** Press feedback starts on button down. Nothing delays an action until an animation is over.
2. **Time, not steps.** A movement is a function of the time since it began, sampled once per display refresh. No sleep or timer paces it.
   A late frame lands where it should be by then. Timers stay only for looking at something slowly (polls) and for delays.
3. **Interruptible.** A reversed movement starts from where it is now, with its speed. Never a jump, never a queue of animations.
4. **Short.** Press 80 to 120 ms. Hover in at once or within 80 ms, out within 150. Menus and panels in within 200 ms, out within 150. Larger
   movements within 300 ms. Critically damped springs; a small overshoot only for what the user threw, dragged or launched.
5. **Cheap.** Move, scale and fade what is drawn already; no layout, disk, shell or device work inside a frame. No frames while nothing moves.
6. **Nothing flashes:** no empty, black, white or unplaced frame when a window opens; show it when its first frame is ready.
7. Keyboard-driven actions used a hundred times a day (moving the selection, opening a folder) do not animate.
8. With animations off (our setting or Windows') everything is at its end at once; press fills stay.

## Optical centring

Centre what the eye sees, not the box. One small helper per program, no scattered magic numbers:
- Text beside an icon or in a button: centre the cap height (text with capitals or digits) on the middle of the icon or control, using the
  font's own metrics; not the line box.
- An icon: centre its ink's centre of mass, not its view box. Pointing shapes (play, chevron, a speaker, the magnifier) move toward their point.
  Computed from the picture, or one table beside the icons, at most about 6 % of the size.
- A label with an icon: the side with the icon gets slightly less padding. A pill's text looks centred between its round ends.
- Inner corner radius = outer radius - the distance between them.
- Round to whole device pixels at the end, once, at 100, 125, 150 and 200 %; something moving is not rounded.

## The four parts

Each works in its own checkout and keeps to its files, so that the results merge.

- **A. macOS Dock** (`src/dock.rs`, `gfx.rs`, `main.rs`, `anim.rs`, `preview.rs`, `tip.rs`, `switch.rs`, `pad.rs`, and the Dock's parts of `app.rs`).
- **B. macOS Control Center, menu bar, menus, volume pill** (`src/panel.rs`, `bar.rs`, `menu.rs`, `paper.rs`, `text.rs`, `src/sys/`, and their parts of `app.rs`).
- **C. Windows without Explorer and the Windows 11 bar** (`files/crates/rf-app/src/shell/`, `files/crates/rf-app/src/dock/`, and what they need in `rf-win`, `rf-glass`).
- **D. Files' windows** (`files/crates/rf-ui`, and `rf-app` outside `shell/` and `dock/`).

## How it is checked

A cause is measured before the fix and after it, and both numbers are reported. Motion: the time between frames during the movement
(median, 95th, worst) on the real machine. Pictures before and after, looked at enlarged. Tests for the logic.
