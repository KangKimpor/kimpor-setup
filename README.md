# Kimpor's Dock

A Liquid Glass dock, menu bar, launcher, app switcher and Control Center that take the place of the
Windows 11 taskbar, Start menu, `Alt+Tab` and tray.
The Dock runs as a small native Rust executable. Its optional file manager, Kimpor's Files,
starts on demand and shares this repository.

![The dock with colour icons and with clear glass icons](docs/dock.png)

## What it replaces

| Windows | Here |
| --- | --- |
| Taskbar | A magnifying dock with bounce, drag to reorder, running dots and live window previews |
| Start menu and search (`Windows` key) | A launcher with every app, the ones you use most first, and search as you type |
| `Alt+Tab` | A switcher with a big icon per window, the last one used first |
| Notification icons | In the bar, with their own menus |
| Power menu | Lock, sleep, restart, shut down and sign out, on the first button of the bar |
| Clock, battery and network area | A slim bar along the top |
| Quick Settings (`Win+A`) | A Control Center that opens like a drop splitting into tiles |
| Volume pop-up | A glass volume pill (volume keys) |

Task View, notifications, projecting, casting and the Snipping Tool are still the Windows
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
  size, magnification, full screen apps, auto-hide, clear glass icons, open at login, quit.
- **`Windows` key**: the launcher. Type to search, arrows and Enter to choose, Esc to leave. Initials
  work ("vsc"), and so do left-out letters ("phtshp"). Right-click an app to keep it in the dock. The
  search actions include Windows file search and web search. Shortcuts such as `Win+E` work as before.
- **`Alt+Tab`**: hold Alt and press Tab, `Shift+Tab`, the arrows or use the mouse; Esc stays where you
  are. While a game has the screen, both keys are left to Windows.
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

## Kimpor's Files

Run `dist\kimporfiles.exe`. To use the Dock, turn on **Kimpor's Dock** in
**Settings → Windows → Startup and background**.
The switch is off by default. When enabled, the Dock starts with Files. Turning it off quits the
Dock and restores the Windows taskbar. If you run the Dock separately, place it beside the Files
executable. The first time the Dock finds Files, it
pins it next to the launcher. Existing pins stay in order. Remove it like any other app and it
stays unpinned. To bring it back, search for **Kimpor's Files** and choose **Keep in Dock**.
Right-click its Dock icon to open **This PC** or **Recycle Bin** in Files.

In the launcher, **Search Home** searches your Windows profile in Files. **Search Files** keeps
the wider Windows search. Files uses a Finder-style sidebar and tabs, with the standard Windows buttons.
Its settings live in `%LOCALAPPDATA%\KimporsDock\Files`. It closes with the last window once
file operations finish. Background mode and automatic DirectLook startup are off by default.

Files updates itself: it looks for a new version every two hours, downloads it in the background and installs it the next time
Files starts, or at once with **Restart and update**. If a new version does not start, the old one is put back. Turn it off or
look by hand in **Settings → About**. Versions come from
this repository's [releases](https://github.com/KangKimpor/kimpor-setup/releases).

The [MIT license](files/LICENSE) and [third-party notices](files/THIRD-PARTY-NOTICES.md) are available
in **Settings → About**.

## Building

Needs [Rust](https://rustup.rs) and the *Desktop development with C++* workload of the Visual Studio
Build Tools.

Run `./build-bundle.ps1` from PowerShell to produce `dist\kimporfiles.exe` with the Dock and Open/Save
dialog helper built in. Each successful build clears the other entries in `dist`. Use `-Fast` for the
Files development profile. The Dock executable and optional Open/Save helper are also copied to
`target\bundle` for `set-default-files.ps1`. Pass `-NoDialogs` to skip building and embedding the helper.

To publish a version, raise it in `Cargo.toml` and `files/Cargo.toml`, commit, push, build, and run
`./publish-release.ps1 -Notes notes.md` (`-DryRun` only checks). Every copy of Files finds it from there.

For the Dock alone, run

```
cargo build --release
cargo test
```

`cargo build --features snapshot` builds a test bench that runs the real app against a picture and
writes frames to disk without touching your desktop; see `src/snapshot.rs`.

## How it stays light

- **The graphics device stays warm while the Dock can be reached**, so the first hover answers in
  the same frame instead of recreating the device (which can take 200 to 600 ms on a discrete GPU).
  When idle, unused driver memory is released with `IDXGIDevice3::Trim()`. The device is dropped
  only when the display is off, the PC is locked, or a full-screen program has the screen.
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
| `paper.rs` | Painting the top bar |
| `icons.rs`, `tiles.rs`, `text.rs` | Icon tiles, their cache, and text |
| `catalog.rs` | Installed apps, how often they are used, and search |
| `taskbar.rs`, `tray.rs`, `hooks.rs`, `login.rs` | Standing in for the taskbar, its icons and keys, and instant login |
| `sys/` | Audio, brightness, radios, media, Focus, night light, theme |
