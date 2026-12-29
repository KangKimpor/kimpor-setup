# Kimpor's Dock

Kimpor's Dock puts app menus, the dock, the tray and Control Center on one full-width bottom strip.
It also provides an app launcher and an `Alt+Tab` switcher.
The Dock runs as a small native Rust executable, either over Windows Explorer or as the taskbar of
Kimpor's own shell (`kimpor-shell`, `kimpor-guard` and the file manager share this repository).

## What it replaces

| Windows | Here |
| --- | --- |
| Taskbar | A magnifying dock with bounce, drag to reorder, running dots and live window previews |
| Start menu and search (`Windows` key) | A launcher with every app, the ones you use most first, and search as you type |
| `Alt+Tab` | A switcher with a big icon per window, the last one used first |
| Notification icons | In the bar, with their own menus |
| Power menu | Lock, sleep, restart, shut down and sign out, on the first button of the bar |
| Clock, battery and network area | On the right, next to Control Center |
| Quick Settings (`Win+A`) | A Control Center that opens like a drop splitting into tiles |
| Volume pop-up | A glass volume pill (volume keys) |

When Explorer is the shell, Task View, notifications, projecting, casting and the Snipping Tool are
still the Windows ones, opened from here. Explorer keeps running underneath, unseen, and quitting
puts its taskbar back the way it was. When running under `kimpor-shell` with no `explorer.exe`, the
dock hosts `Shell_TrayWnd` on its own, updates the monitor work area directly, hides controls that
need Explorer.

## Using it

Run `kimpors-dock.exe`. The first start copies the apps pinned to your taskbar.

- **Apps fill the whole screen**, like full-screen apps on a Mac. An app is maximised the first time
  it comes to the front. If you make it smaller after that, it stays that way. The strip slides away
  when a window covers its space and returns on the empty desktop.
- **Push the pointer against the bottom edge** to reveal the whole strip. With *Full Screen Apps*
  and *Automatically Hide Dock* both off, maximised windows reserve space for the strip.
- **Keeping the Windows taskbar** (*Replace Windows Taskbar* off) puts the strip on top of it.
- **Click** an app to open it, bring it forward, cycle its windows or minimise it.
- **Hover** a running app for previews; scroll to move between them.
- **Drag** to reorder, drag far off the dock to remove, drop a shortcut or `.exe` on it to add.
- **Right-click** an app for its windows, or an empty part of the strip for settings including size,
  style, auto-hide and **Use Kimpor Explorer**. Under
  `kimpor-shell`, **Windows 11 Taskbar** switches `shell.ini` back to the shell's taskbar, notifies
  the shell and quits the dock.
- **`Windows` key**: the launcher. Type to search, arrows and Enter to choose, Esc to leave. Initials
  work ("vsc"), and so do left-out letters ("phtshp"). Right-click an app to keep it in the dock. The
  search actions include Windows file search and web search. Shortcuts such as `Win+E` still work (see *Choosing the file manager*).
- **`Alt+Tab`**: hold Alt and press Tab, `Shift+Tab`, the arrows or use the mouse; Esc stays where you
  are. While a game has the screen, both keys are left to Windows.
- **Control Center** opens above the switches on the right. `Win+A` also opens it. Use *Edit Controls*
  to add or remove tiles.
- **Notification icons** show their names on hover. Use the tray arrow to show or hide them, or
  right-click it for tray options. When apps or notification icons run out of space, click the
  ellipsis for the next page.

| Command | Effect |
| --- | --- |
| `kimpors-dock.exe` | Start, or toggle Control Center if already running |
| `kimpors-dock.exe --autostart` | Start at login (does nothing if already running; under `kimpor-shell`, writes nothing new at sign-in) |
| `kimpors-dock.exe --quit` | Quit and restore the taskbar |
| `kimpors-dock.exe --explorer [folder]` | Open the file manager (also `--new-window`, `--select <path>`) |
| `kimpors-dock.exe --files kimpor` or `windows` | Choose the file manager, as *Use Kimpor Explorer* does |
| `kimpors-dock.exe --restore` | Only restore the taskbar, for example after ending the process in Task Manager |
| `kimpors-dock.exe --self-test` | Exit 0 at once without touching the desktop, registry or config (used by the installer) |

Settings are in `%APPDATA%\KimporsDock\config.ini`. The shell taskbar choice (`taskbar=windows11|kimpor`)
lives in `%APPDATA%\KimporsDock\shell.ini`.

## Choosing a style

Right-click the strip and choose **Style: macOS Glass** or **Style: Windows 11**. The choice applies
to both Kimpor's Dock and Kimpor's Explorer. An open Explorer window updates the next time it
becomes active.

- **macOS Glass** uses translucent glass and magnifying icons in the dock, with blurred chrome,
  rounder controls and roomier sidebar rows in Explorer.
- **Windows 11** uses flat surfaces with the system light or dark mode and accent in the dock.
  The dock skips backdrop capture and magnification. Explorer uses its standard Windows 11 style.

Until you choose a style, the dock uses glass and Explorer uses its standard style. Both processes
read `style=macos-glass` or `style=windows11` from the dock's `config.ini`. Set `KIMPOR_CONFIG_DIR`
to override the settings directory for both processes.

## Choosing the file manager

**Use Kimpor Explorer** is in the dock's settings menu and, under `kimpor-shell`, in the Windows 11
taskbar's menu. It starts off.

- **On:** folders, drives, This PC, the Recycle Bin and `Win+E` open in Kimpor's Explorer, for your
  account only. Control Panel, printers and devices still open in Windows.
- **Off:** Windows File Explorer again, with whatever handled folders before put back.
- **`Win+E` needs the dock running** (or `kimpor-shell`). Windows opens that window without asking
  the registered handler, so the dock catches the key. With the dock closed, or while a program
  running as administrator is in front, `Win+E` opens File Explorer.
- *Show in folder* in browsers and other programs still opens File Explorer while Explorer is your
  shell.
- Switch it off before deleting the folder `kimpors-dock.exe` is in, or folders will have nothing to
  open them. (If you only move it, starting the dock from its new place repairs the switch.)

## Inside Kimpor's Explorer

- **Quick access is Windows' own list.** The pinned folders in the sidebar and on Home are the ones
  File Explorer shows, in the same order. Pin or unpin in either one and both change.
- **Dock settings**, at the bottom of the sidebar and in the `...` menu, opens the dock's settings
  menu (and starts the dock if it is not running).
- Not there: Gallery, expanding folders inside the sidebar's drives, and dragging pins to reorder
  them.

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
- **Games and full-screen video** suppress bottom-edge reveal until they are done.
- It lives on the primary monitor. Taskbars on other monitors are hidden too.
- Brightness covers built-in displays only.

## Kimpor shell and Explorer

This workspace also contains the file manager (`explorer/`, built into `kimpors-dock.exe`),
`kimpor-shell`, `kimpor-guard` and the shared `crates/kimpor-common` contract; see [the implementation plan](docs/superpowers/plans/2026-12-29-kimpor-shell.md)
and [the design spec](docs/superpowers/specs/2026-12-29-kimpor-shell-design.md) for how those
programs work and are installed.

From the Dock's side:

- While *Use Kimpor Explorer* is on, folders opened from the dock (including the Recycle Bin) open
  in the built-in file manager, whether the shell is `kimpor-shell` or Explorer. `install.ps1
  -ReplaceShell` switches it on and `-Restore` switches it off. Under `kimpor-shell`, `Win+E/D/R/I`
  stay with the shell.
- Choosing **Windows 11 Taskbar** or **Quit** in the dock's settings menu under `kimpor-shell`
  writes `taskbar=windows11` to `shell.ini` and notifies `KimporShellHost` before quitting (staying
  running with an error if either fails). Starting `kimpors-dock.exe` by hand while the stored
  choice is `windows11` switches `shell.ini` to `kimpor` and notifies the shell.

### Trying it

The replacement has **not been tested at a real Windows sign-in**. Test it first in a virtual
machine with a snapshot you can roll back to.

```powershell
./build-bundle.ps1
# Install and add Start menu shortcuts. Explorer stays your shell.
powershell -ExecutionPolicy Bypass -File .\dist\install.ps1
# Replace Explorer for this account, then sign out and back in.
powershell -ExecutionPolicy Bypass -File .\dist\install.ps1 -ReplaceShell
# Put Explorer back, then sign out and back in.
powershell -ExecutionPolicy Bypass -File .\dist\install.ps1 -Restore
```

If the screen is unusable: hold Shift while signing in, or press `Ctrl+Shift+Esc`, choose
**Run new task**, open `cmd`, and run

```
reg delete "HKCU\Software\Microsoft\Windows NT\CurrentVersion\Winlogon" /v Shell /f
explorer.exe
```

Then run `install.ps1 -Restore` to also put folder opening back to Explorer.

## Building

Needs [Rust](https://rustup.rs) and the *Desktop development with C++* workload of the Visual Studio
Build Tools.

Run `./build-bundle.ps1` from PowerShell to build `kimpors-dock`, `kimpor-shell` and `kimpor-guard`
into `dist\` along with `shell\install.ps1` and a **Kimpor Explorer** shortcut (pass `-Target aarch64-pc-windows-msvc`
for ARM64). For the Dock alone, run

```
cargo build --release -p kimpors-dock
cargo test -p kimpors-dock
```

The offscreen bench renders both styles against a raw BGRA desktop and saves raw BGRA frames under
`macos-glass` and `windows11`. Point `KIMPOR_CONFIG_DIR` at a scratch folder with `replace=0` in
`config.ini`, set `KIMPOR_SHOT_IN` to the raw image path, `KIMPOR_SHOT_SIZE` to its dimensions
(such as `1920x1200`), and `KIMPOR_SHOT_OUT` to the output folder. Set `KIMPOR_SHOT_SCALE` to
`1` or `1.5` and `KIMPOR_SHOT_DARK` to `0` or `1` to exercise the two scales and themes.

    cargo run --bin kimpors-dock --features snapshot

## How it stays light

- **The graphics driver is only loaded while something moves.** It is by far the largest thing in the
  process, so a few seconds after the last change the Direct3D device is let go. Windows keeps
  showing the last frame, and the next movement brings the device back.
- The clock and other strip labels are painted on a software layer, so the clock does not wake the
  graphics driver.
- Each surface takes one draw for its glass and one for everything on it. The glass is split into
  cells that only look at the shapes next to them. Shaders are compiled at build time.
- Icon tiles and the list of apps are made by a short-lived helper process (`--tiles`, `--apps`) and
  kept in `%LOCALAPPDATA%\KimporsDock`, which can be deleted at any time.
- Over bright windows the glass turns light and its contents dark, decided once per opening.
- At rest nothing is captured or drawn, and nothing at all while the display is off or the PC is
  locked. The dock keeps one small still of the wallpaper and only follows the screen while a window
  is behind it or a panel is open.
- The strip's visual layers disappear together when it hides. A two-pixel input strip at the
  bottom waits for the pointer without a mouse hook.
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
| `paper.rs` | Painting strip labels and tray tooltips |
| `icons.rs`, `tiles.rs`, `text.rs` | Icon tiles, their cache, and text |
| `catalog.rs` | Installed apps, how often they are used, and search |
| `taskbar.rs`, `tray.rs`, `hooks.rs`, `login.rs` | Standing in for the taskbar, its icons and keys, and instant login |
| `sys/` | Audio, brightness, radios, media, Focus, night light, theme |
