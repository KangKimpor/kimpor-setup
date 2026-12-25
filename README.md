# Kimpor's Dock

A Liquid Glass dock, menu bar, launcher, app switcher and Control Center that take the place of the
Windows 11 taskbar, Start menu, `Alt+Tab` and tray.
Native Rust, one small executable, no browser engine and no runtime to install.

![The dock with colour icons and with clear glass icons](docs/dock.png)

## What it replaces

| Windows | Here |
| --- | --- |
| Taskbar | A magnifying dock with bounce, drag to reorder, running dots and live window previews |
| Start menu and search (`Windows` key) | A launcher with every app, the ones you use most first, and search as you type |
| `Alt+Tab` | A switcher with a big icon per window, the last one used first |
| Minimise, maximise and close buttons | Red, yellow and green lights, on nearly every app |
| Notification icons | In the bar, with their own menus |
| Power menu | Lock, sleep, restart, shut down and sign out, on the first button of the bar |
| Clock, battery and network area | A slim bar along the top |
| Quick Settings (`Win+A`) | A Control Center that opens like a drop splitting into tiles |
| Volume pop-up | A glass volume pill (volume keys) |

Task View, notifications, projecting, casting, file search and the Snipping Tool are still the Windows
ones, opened from here. Explorer keeps running underneath, unseen: it draws the desktop, opens folders
and shows notifications, and store apps depend on it. Quitting puts the taskbar back the way it was.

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
  size, magnification, full screen apps, auto-hide, traffic lights, clear glass icons, open at
  login, quit.
- **`Windows` key**: the launcher. Type to search, arrows and Enter to choose, Esc to leave. Initials
  work ("vsc"), and so do left-out letters ("phtshp"). Right-click an app to keep it in the dock. The
  last two results look for files and on the web. Shortcuts such as `Win+E` work as before.
- **`Alt+Tab`**: hold Alt and press Tab, `Shift+Tab`, the arrows or use the mouse; Esc stays where you
  are. While a game has the screen, both keys are left to Windows.
- **Traffic lights** sit where an app has its own three buttons: red closes, yellow minimises, green
  switches between full size and not. They are grey on windows that are not in front. Apps running
  with higher privileges than the dock, or that do not say where their buttons are, keep the ones
  they have. `Win+Z` still opens the snap layouts. *Traffic Lights* in the settings turns the lights off.
- **Control Center**: `Win+A` or the switches in the top bar. *Edit Controls* adds and removes tiles.
- **Notification icons**: rest the pointer on one for its name. The arrow in the top bar puts them away
  and brings them back; right-click it for Windows' own tray.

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
- **Notification icons** come from standing in for the window that apps send them to. Everything is
  passed on to Explorer, so nothing is lost when the dock quits.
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
- Icon tiles and the list of apps are made by a short-lived helper process (`--tiles`, `--apps`) and
  kept in `%LOCALAPPDATA%\KimporsDock`, which can be deleted at any time.
- Over bright windows the glass turns light and its contents dark, decided once per opening.
- At rest nothing is captured or drawn, and nothing at all while the display is off or the PC is
  locked. The dock keeps one small still of the wallpaper and only follows the screen while a window
  is behind it or a panel is open.
- Behind an app the dock and the bar are not only moved out of the way but hidden, so the compositor
  has one window to show and not three. Two invisible strips, one and two pixels high, wait for the
  pointer; no mouse hook runs. Four times a second the dock looks whether the window in front has
  changed shape, which takes microseconds.
- Traffic lights are small windows painted like the bar, one right above each app window. No code goes
  into other programs: they get asked where their buttons are, which takes a few milliseconds, on a
  thread of its own. An app that hangs can keep other lights waiting for a moment, but not the dock.
- The launcher does its work while the key is still going down, so letting go only has to show it.
- Closed panels free their surfaces. The system worker thread exits a few seconds after it is needed.
- Window procedures only queue events and one loop handles them, so there is no locking in the UI.
- Requests to Explorer, which can take seconds, run on their own thread.

Measured on one laptop (Intel graphics, 1920x1200 at 165 Hz, December 2026), against the version
before these measures:

| | Before | Now |
| --- | --- | --- |
| Committed memory at rest | 43.8 MB | 8.8 MB |
| Private memory in use while drawing | 27 MB | 23 MB |
| CPU time to start | 0.62 s | 0.17 s |
| Graphics time per frame, Control Center opening and closing | 2.9 ms | 1.2 ms |
| CPU per frame with nothing to draw | 0.13 M cycles | 0.07 M cycles |

CPU per frame while something moves changed much less: between nothing and a quarter, depending on what
else the PC was doing. Most of it is spent inside the graphics driver.

Against Windows itself, on the same laptop, from letting go of the key to the first changed pixel:

| | Windows | Here |
| --- | --- | --- |
| Start menu / launcher | 52 to 78 ms | 13 to 21 ms |
| The same, finished moving | 217 to 248 ms | 199 to 206 ms |

About half of what remains at rest is address space that Intel's driver reserves and never touches.

| File | Job |
| --- | --- |
| `app.rs` | Decides everything: events in, actions and drawing out |
| `dock.rs`, `bar.rs`, `panel.rs`, `menu.rs`, `preview.rs`, `pad.rs`, `switch.rs`, `tip.rs` | The surfaces |
| `gfx.rs`, `shaders/glass.hlsl`, `capture.rs` | Glass rendering and what is behind it |
| `paper.rs` | Painting the top bar and the traffic lights |
| `lights.rs` | Traffic lights: finding every app's buttons, covering them, passing clicks on |
| `icons.rs`, `tiles.rs`, `text.rs` | Icon tiles, their cache, and text |
| `catalog.rs` | Installed apps, how often they are used, and search |
| `taskbar.rs`, `tray.rs`, `hooks.rs`, `login.rs` | Standing in for the taskbar, its icons and keys, and instant login |
| `sys/` | Audio, brightness, radios, media, Focus, night light, theme |
