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

- **Click** an app to open it, bring it forward, cycle its windows or minimise it.
- **Hover** a running app for previews; scroll to move between them.
- **Drag** to reorder, drag far off the dock to remove, drop a shortcut or `.exe` on it to add.
- **Right-click** an app for its windows, or an empty part of the dock (or the top bar) for settings:
  size, magnification, auto-hide, clear glass icons, open at login, quit.
- **Control Center**: `Win+A` or the switches in the top bar. *Edit Controls* adds and removes tiles.
- **Tray icons**: the arrow in the top bar brings the real taskbar back for a moment.

| Command | Effect |
| --- | --- |
| `kimpors-dock.exe` | Start, or toggle Control Center if already running |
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

- One Direct3D 11 pass per surface draws the glass, and DirectComposition puts it on screen.
  Shaders are compiled at build time.
- Over bright windows the glass turns light and its contents dark, decided once per opening.
- At rest nothing is captured or drawn. The dock keeps one still of the wallpaper and only follows
  the screen while a window is behind it or a panel is open.
- Closed panels free their surfaces. The system worker thread exits a few seconds after it is needed.
- Window procedures only queue events and one loop handles them, so there is no locking in the UI.
- Requests to Explorer, which can take seconds, run on their own thread.

Measured on one laptop (Intel graphics, 1920x1200 at 165 Hz, December 2026): 0 % CPU at rest, about
1.5 % of one core with live glass open, first window 0.4 s after launch, `Win+A` on screen in about
30 ms. Resident memory falls to a few MB when idle and is about 26 MB private while in use; committed
memory is about 45 MB, most of it the graphics driver's.

| File | Job |
| --- | --- |
| `app.rs` | Decides everything: events in, actions and drawing out |
| `dock.rs`, `bar.rs`, `panel.rs`, `menu.rs`, `preview.rs` | The surfaces |
| `gfx.rs`, `shaders/glass.hlsl`, `capture.rs` | Glass rendering and what is behind it |
| `icons.rs`, `text.rs` | Icon tiles and text |
| `taskbar.rs`, `hooks.rs` | Standing in for the taskbar, `Win+A` and the volume keys |
| `sys/` | Audio, brightness, radios, media, Focus, night light, theme |
