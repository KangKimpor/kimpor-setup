# macOS Control Center, Menu Bar, Menus & Volume Pill

Reference notes from Apple Support ("Use Control Center on Mac", "What's in the menu bar on Mac"), Apple Human Interface Guidelines (Menu bar, Menus, Sliders, Toggles), and documented AppKit / macOS Tahoe behavior. Checked 2027-01-02 for Kimpor's Dock (`kimpors-dock.exe`).

## Sources

- Apple Support: *Use Control Center on Mac* — https://support.apple.com/guide/mac-help/use-control-center-mchl50f94f8f/mac
- Apple Support: *What's in the menu bar on Mac* — https://support.apple.com/guide/mac-help/whats-in-the-menu-bar-mchlp1446/mac
- Apple HIG: *The menu bar* — https://developer.apple.com/design/human-interface-guidelines/the-menu-bar
- Apple HIG: *Menus* — https://developer.apple.com/design/human-interface-guidelines/menus
- Apple HIG: *Sliders* — https://developer.apple.com/design/human-interface-guidelines/sliders
- Apple HIG: *Toggles* — https://developer.apple.com/design/human-interface-guidelines/toggles

## Menu bar & tracking

- Top-left: System (Apple) menu, then the bold active app name / app menus. Right side (right to left): Clock, Control Center (two toggle glyphs), status items (battery, Wi-Fi, sound, tray).
- **Button-down activation:** Menus and Control Center open on **button down** (not release), and the owning bar item shows a highlighted pill/capsule while open. Clicking the same bar item again closes it.
- **Drag-to-choose:** Press and hold on a menu bar item, drag down into its open menu, and release on a row to choose that row.
- **Bar scrubbing:** While one menu bar menu is open, moving the pointer along the menu bar across other menu bar items that have menus immediately switches to the neighbour's menu.
- **Dismissal:** `Esc` or clicking outside closes an open menu or Control Center. On macOS, clicking outside on an app window closes the menu (and does not swallow a subsequent click; note: on Windows our `WM_ACTIVATE` deactivation closes the menu and lets Windows deliver the click naturally to the clicked window).
- **Auto-hide:** When hidden, resting at the top edge reveals the bar; leaving hides it again. When a menu or Control Center is open, the bar stays visible.

## Menus (`NSMenu`)

- **Opening / closing:** Menus appear essentially immediately (no slow entrance; <= 100 ms) and fade out cleanly within ~150 ms.
- **Selection blink:** When a row is chosen by click or keyboard, it flashes/blinks once (~80 ms) as visual confirmation while the action begins immediately (never delaying the action until the menu finishes closing).
- **Keyboard navigation:**
  - `Up` / `Down` move selection across selectable rows (wrapping).
  - `Enter` (or `Space` on actions) chooses the highlighted row.
  - `Esc` closes the menu without choosing.
  - **Type-ahead:** Typing printable characters matches row labels by prefix (with a short reset timeout, ~700 ms) and highlights the matching row.
  - **Left / Right:** In menu-bar menus, `Left` / `Right` move to the previous / next menu-bar item that owns a menu.
- **Visuals:** Concentric corner radius (outer radius minus row padding), hairline separator, checkmark gutter aligned across rows when any row is checkable, ellipsis truncation when clipped. No focus outlines around selected rows; filled blue highlight only.

## Control Center

- **Opening / closing:** Anchored to and growing out of the Control Center menu bar item. Interactive from the first frame. Reversible mid-animation without jumping. Any staggered entrance finishes within ~250 ms; closing finishes within ~150 ms.
- **Wide tiles (Wi-Fi, Bluetooth, Focus, Sound, Display):**
  - The round icon button toggles the feature immediately (optimistic state).
  - Clicking the rest of a wide tile opens its detail view in place, growing out of the tile, with a clear back control (header/chevron).
  - Where Windows offers live lists cheaply (audio outputs), show them in place; where not (Wi-Fi scan, Bluetooth pairings, Focus schedules, Display modes), the detail view states what is available and offers a button to open the matching Windows Settings page — no invented data.
- **Optimistic toggles:** Flip UI state in the same frame as the click; roll back quietly if the worker reports a failure/different real state. Avoid flickering when polled state arrives matching the optimistic state (brief grace window).
- **Press feedback:** Tiles scale down gently (~0.97) on button down and spring back on release. Leaving while pressed cancels the press so release doesn't trigger accidentally.
- **Sliders (Sound & Display):**
  - Press takes hold immediately; value jumps to the pointer and tracks 1:1 with **no easing** during drag.
  - Easing applies only to external changes (volume keys, wheel, worker updates).
  - Slight rubber band at 0% and 100% ends during drag.
  - Glyph updates dynamically with level (mute / low / mid / high for Sound; dim / bright for Display).
  - Scroll wheel nudges the value smoothly.
  - Writes are coalesced on the worker thread (last value wins) so dragging never blocks UI frames.
- **Media tile:** Album art, title, artist, previous / play-pause / next buttons. Play/pause flips its symbol optimistically on click. Fixed text slots so track changes (or missing artist) do not cause layout jumps.
- **Edit Controls:** Enters/exits edit mode calmly; allows adding/removing tiles (with existing `hidden=` config storage preserved).

## Volume pill (HUD)

- Top-right (near the menu bar / Control Center in macOS Tahoe) or compact floating pill with glass surface, speaker glyph matching current level/mute, and horizontal level fill.
- Repeated volume key presses update the level and extend the auto-dismiss timeout **without** restarting the entrance animation.
- Click-through and non-activating: never steals clicks or keyboard focus.

## What could not be verified directly

- No physical Mac running macOS Tahoe was available to pixel-measure exact timings, spring damping constants, rubber-band stiffness curves, or exact `NSMenu` blink millisecond duration. Apple does not publish numeric constants for `NSMenu` blink duration, type-ahead timeout, or Control Center tile spring frequencies; our numbers follow the project's binding motion spec (`docs/superpowers/specs/2027-01-02-app-polish-design.md`) and widely documented AppKit behavior.
- Exact SF Symbols ink-center offsets vs. Segoe Fluent Icons glyphs were measured directly from the rendered alpha masks of Segoe Fluent Icons rather than SF Symbols.
