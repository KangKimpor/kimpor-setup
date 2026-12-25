# Kimpor's Dock

A Liquid Glass dock, menu bar and Control Center that stand in for the Windows 11 taskbar.
Native Rust, one small executable, no browser engine and no runtime to install.

![The dock with colour icons and with clear glass icons](docs/dock.png)

## What it replaces

| Windows | Here |
| --- | --- |
| Taskbar | A magnifying dock with bounce, drag to reorder, running dots and live window previews |
| Clock, battery and network area | A slim bar along the top |
| Quick Settings (`Win+A`) | A Control Center that opens like a drop splitting into tiles |
| Volume pop-up | A glass volume pill (volume keys) |

Start, Task View, notifications, projecting, casting and the Snipping Tool are still the Windows
ones, opened from here. Quitting puts the taskbar back the way it was.

## Using it

Run `kimpors-dock.exe`. The first start copies the apps pinned to your taskbar.

- **Apps fill the whole screen**, like full-screen apps on a Mac. An app is maximised the first time
  it comes to the front; if you make it smaller after that, it stays that way. The dock and the top
  bar slide away while a window reaches them, and stay on the empty desktop.
- **Push the pointer against the bottom edge** for the dock, **against the top edge** for the bar.
  Clicks on the topmost row of pixels still reach the tabs and buttons of the app.
- **Click** an app to open it, bring it forward, cycle its windows or minimise it.
- **Hover** a running app for previews; scroll to move between them.
- **Drag** to reorder, drag far off the dock to remove, drop a shortcut or `.exe` on it to add.
- **Right-click** an app for its windows, or an empty part of the dock (or the top bar) for settings:
  size, magnification, full screen apps, auto-hide, clear glass icons, open at login, quit.
- **Control Center**: `Win+A` or the switches in the top bar. *Edit Controls* adds and removes tiles.
- **Tray icons**: the arrow in the top bar brings the real taskbar back for a moment.

| Command | Effect |
| --- | --- |
| `kimpors-dock.exe` | Start, or toggle Control Center if already running |
| `kimpors-dock.exe --autostart` | Start at login (does nothing if already running) |
| `kimpors-dock.exe --quit` | Quit and restore the taskbar |
| `kimpors-dock.exe --restore` | Only restore the taskbar, for example after ending the process in Task Manager |

Settings are in `%APPDATA%\KimporsDock\config.ini`.

## Good to know

- **Screenshots.** Glass that bends moving windows has to read the screen without reading itself, so
  our windows are left out of screenshots and screen sharing while the glass is live. Turn on
  *Show in Screenshots* to always include them; the glass then uses still pictures.
- **If the process is killed** (not quit) the taskbar stays hidden. Start the app again or run
  `--restore`.
- **Undocumented Windows features** are used for Focus, night light, choosing the audio output and
  window previews. A Windows update can break those; each one falls back to its Settings page or is
  left out.
- **Games and full-screen video** are left alone: neither edge reacts until they are done.
- While *Full Screen Apps* is on, the desktop icons are moved down a little to make room for the bar.
- It lives on the primary monitor. Taskbars on other monitors are hidden too.
- Brightness covers built-in displays only.

## Building

Needs [Rust](https://rustup.rs) and the *Desktop development with C++* workload of the Visual Studio
Build Tools.

```
cargo build --release
cargo test
```

`cargo build --features snapshot` builds a test bench that runs the real app against a picture and
writes frames to disk without touching your desktop; see `src/snapshot.rs`.

## How it stays light

- **The graphics driver is only loaded while something moves.** It is by far the largest thing in the
  process, so a few seconds after the last change the Direct3D device is let go. Windows keeps
  showing the last frame, and the next movement brings the device back.
- The top bar has no glass and is painted without the graphics driver, so the clock does not wake it.
- Each surface takes one draw for its glass and one for everything on it. The glass is split into
  cells that only look at the shapes next to them. Shaders are compiled at build time.
- Icon tiles are drawn once by a short-lived helper process (`--tiles`) and kept in
  `%LOCALAPPDATA%\KimporsDock\tiles`, which can be deleted at any time.
- Over bright windows the glass turns light and its contents dark, decided once per opening.
- At rest nothing is captured or drawn, and nothing at all while the display is off or the PC is
  locked. The dock keeps one small still of the wallpaper and only follows the screen while a window
  is behind it or a panel is open.
- Behind an app the dock and the bar are not only moved out of the way but hidden, so the compositor
  has one window to show and not three. Two invisible strips, one and two pixels high, wait for the
  pointer; no mouse hook runs and nothing polls.
- Closed panels free their surfaces. The system worker thread exits a few seconds after it is needed.
- Window procedures only queue events and one loop handles them, so there is no locking in the UI.
- Requests to Explorer, which can take seconds, run on their own thread.

Measured on one laptop (Intel graphics, 1920x1200 at 165 Hz, December 2026), against the version
before these measures:

| | Before | Now |
| --- | --- | --- |
| Committed memory at rest | 43.8 MB | 8.6 MB |
| Private memory in use while drawing | 27 MB | 23 MB |
| CPU time to start | 0.62 s | 0.17 s |
| Graphics time per frame, Control Center opening and closing | 2.9 ms | 1.2 ms |
| CPU per frame with nothing to draw | 0.13 M cycles | 0.07 M cycles |

CPU per frame while something moves changed much less: between nothing and a quarter, depending on what
else the PC was doing. Most of it is spent inside the graphics driver.

About half of what remains at rest is address space that Intel's driver reserves and never touches.

| File | Job |
| --- | --- |
| `app.rs` | Decides everything: events in, actions and drawing out |
| `dock.rs`, `bar.rs`, `panel.rs`, `menu.rs`, `preview.rs` | The surfaces |
| `gfx.rs`, `shaders/glass.hlsl`, `capture.rs` | Glass rendering and what is behind it |
| `paper.rs` | Painting the top bar |
| `icons.rs`, `tiles.rs`, `text.rs` | Icon tiles, their cache, and text |
| `taskbar.rs`, `hooks.rs`, `login.rs` | Standing in for the taskbar, `Win+A`, volume keys and instant login |
| `sys/` | Audio, brightness, radios, media, Focus, night light, theme |
