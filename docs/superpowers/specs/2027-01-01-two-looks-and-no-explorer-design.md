# Two looks, and Windows without Explorer

**Why:** the user wants to use Kimpor's Files and the Dock in place of `explorer.exe`, and to choose how each of them looks.
In their words: "I want 2 skins for both the explorer and the dock. One (default) the current macOS design and another one the Windows 11
native design. I must be able to select the skin for explorer or dock on its own." "I want it to replace explorer completely, but I
should be able to turn that feature on and off similar to Rustyfiles. And not the holding shift thing." "I want everything to work normally."

**Not:** publishing, a version bump, new dependencies, a third look, changing the macOS look of either part.

**Anti-goals:** a PC left without a taskbar or with lost windows; two bars at once; a Windows 11 look that is only "similar".

## Approaches considered

1. **Use what is already in the tree (chosen).** The fork still has Rustyfiles' taskbar, Start, tray, quick settings, desktop, keyboard
   layer and shell guard, switched off. The Windows 11 look is a skin on that taskbar; the macOS look stays `kimpors-dock.exe`.
2. Teach `kimpors-dock.exe` a second look and every shell duty. One program, but all of it would be written again.
3. Hide a running Explorer. Cheap, and Task View keeps working, but it is not what was asked: Explorer must not run.

## What the user sees

**Settings, Appearance**: *Files look* and *Dock look*, each a choice of **macOS** (default) and **Windows 11** with a small picture, each on its own.
They apply at once, without a restart.

**Settings, General, Windows**:
- *Kimpor's Dock*: on or off, as today. It starts the Dock in the chosen look.
- *Replace Windows Explorer*: off by default. On: one question ("Kimpor's Files takes over the desktop, taskbar and Start the next time you
  sign in."), then *Sign out now* or *Later*. Turning it on turns the Dock on. Off: the same, Explorer is back at the next sign-in. While the
  switch and the running session differ, the row says so and keeps the *Sign out now* button. There is no key to hold at sign-in.
- If our shell cannot start, Explorer comes back by itself and a notice says why.

## Settings and processes

- `kimpor_dock_look: DockLook { MacOs, Windows11 }` in `rf-settings`, next to `kimpor_dock_enabled` (the one on/off switch for both looks).
  Files' look is the existing `windows_file_explorer_theme`.
- `dock_enabled` (upstream's switch) is derived and never shown: on when `kimpor_dock_enabled` and the look is Windows 11.
- **Exactly one Dock runs.** Changing the look stops the old one, waits until it has given back the taskbar, tray and keys, then starts the new one.
  If the new one does not start within its limit, the old one is started again and a notice says so.
- Without Explorer the guard starts Files as the shell host (`--shell`). It always owns the desktop, tray window, app bars, keys, start-up
  programs and Task View. With the Windows 11 look it draws the bar too. With the macOS look it draws no bar: it starts `kimpors-dock.exe`, restarts
  it if it ends, and leaves it the Windows key, Alt+Tab, Win+A and the tray icons. `kimpors-dock` treats the host's `Shell_TrayWnd` as it treats
  Explorer's (it stands in front of it and passes everything on).
- The guard is embedded in the single exe like the Dock and unpacked to `%LOCALAPPDATA%\KimporsDock\Shell\`. The per-user Winlogon `Shell` value names
  it. It is unpacked and checked (`--check`) before the value is written. Updating, moving or deleting Files must never leave the value
  pointing at nothing useful: the guard falls back to Explorer when the host is missing.
- The Shift check at sign-in is removed from the guard, and every text that mentions it. Kept: Safe Mode, crash loop and "host missing" give Explorer back.

## The Windows 11 Dock

The bar is the existing "one bar" (`band_backdrop`, `dock_left_centre`) under `dock::skin::win11()`. With the skin on, the following is fixed
by the skin and not by the saved `dock_*` settings, so the macOS-like island settings are neither used nor overwritten. Logical px at 100 %:

| Part | Value |
| --- | --- |
| Bar | full width, 48 high, flush with the bottom edge, no margins or round corners, 1 px top line (white 8 % dark, black 6 % light) |
| Material | Mica-like acrylic: dark #202020 at 85 % over blur, light #F3F3F3 at 85 %; solid with transparency effects off |
| Buttons | 44 × 44 cells 4 apart, 40 × 40 plate, radius 4; hover white 6 % / black 4 %; pressed weaker; no magnification, no bounce |
| Icons | 24, centred; Start, Search, Task View, pinned and running apps in one centred group |
| Running | line under the icon 6 × 3, radius 1.5, grey; the app in front 16 × 3 in the accent, its plate shown; attention: amber plate |
| Right side | chevron for hidden icons, tray icons 16, language, one button for network + volume + battery, clock in two lines 12 px right-aligned, bell |
| Font | Segoe UI Variable Text |

- **Start**: 640 wide, 24 above the bar, radius 8: search field, *Pinned* (6 columns, "All"), *Recommended*, footer with the user and power.
- **Quick Settings**: 360 wide, bottom right, 12 from the edges: tiles 3 per row, brightness, volume, battery, settings button.
- **Clock / bell**: notifications above, calendar under it, as Windows 11.
- App right-click menu (jump list, pin, close), hover previews (live, with close), drag to reorder, middle click for a new window, tooltips, badges,
  progress, several monitors, full-screen programs in front, light and dark, auto-hide, right-to-left: as on Windows.
- The Task View button and Win+Tab open Windows' own Task View beside Explorer, and ours without it.

## The Windows 11 Files look

`windows_file_explorer_theme` is upstream's, and close. It is brought to File Explorer of Windows 11 24H2: Mica title bar with tabs, address row
(back, forward, up, refresh; breadcrumb; search box at the right), command bar (New; cut, copy, paste, rename, share, delete; Sort, View, …; Details at the
right), navigation pane (Home, Gallery, pinned, This PC, Network), coloured Windows icons, Segoe UI Variable, rows, selection and menus with Windows 11's
measures. The Open/Save window follows the look. The macOS look must not change by a pixel.

## Task View and virtual desktops without Explorer

Windows' virtual desktops live inside `explorer.exe`; without it no program can reach them. So the host has its own (`rf-win/src/vdesk`, drawn in
`rf-app/src/shell/task_view`), used only while Explorer is not the shell.

- **Model** (pure, tested): desktops with id, name, order; each top-level window on one desktop or on all; the current one. Windows belong to the
  desktop where they appeared; owned windows go with their owner. Closing a desktop moves its windows to the one before it. There is always one.
- **Effect:** windows of other desktops are hidden with `ShowWindowAsync(SW_HIDE)` and shown again without being activated or moved; minimised
  and maximised state and z-order stay. Only windows that were visible and that we hid are ever shown again.
- **Nothing may be lost.** Before a window is hidden, it is written (handle, process id and start time) to `vdesk.json`. All are shown when
  the host ends, when a new host starts, and by the guard before it starts Explorer. A window we cannot hide (one run as administrator) stays visible on every desktop.
- **Keys:** Win+Tab; Win+Ctrl+D, +F4, +Left, +Right. Activating a window on another desktop (Dock, Alt+Tab, a program asking) goes there first.
- **Task View:** live previews of the current desktop's windows; the row of desktops at the bottom with New desktop, rename, close, drag to order;
  drag a window to a desktop; right click: move to, show on all desktops, close. Arrow keys, Enter, Delete, Esc. Names and order survive a sign-out.
- The Dock and Alt+Tab list the current desktop's windows.

## Everything else Explorer does

Each gets a row in `docs/no-explorer.md` with who does it now and how it was tried: desktop and icons, wallpaper and slide show, start-up
programs (Store apps' too), tray, app bars and the work area, toasts and the notification list, volume and brightness pop-up, Win+E R D M X I A N S V . Space P K L H Z
Home T B comma 1-9 and arrows (snap), Print Screen and Win+Shift+S, Alt+Tab, AutoPlay, safe removal, jump lists, taskbar progress and flashing, Open/Save and Run windows,
Recycle Bin and undo, copy engine without the shell, drag and drop between programs, Store apps and Settings, default programs, `explorer.exe <folder>` started by another
program, touch keyboard, display changes, sleep and lock, remote sign-in, sign-out and shut down. Upstream's fixes since 1.3.4 for its shell
mode are taken over. What Windows makes impossible is said there and in the final report, not hidden.

## Safety while building

Nobody changes the real `Shell` value, ends `explorer.exe`, or touches the user's installed copy or settings. Tests use fakes, a configuration folder of their own
and, for whole-program tries, a separate Win32 desktop object (`CreateDesktop`) where no shell window exists. The first real sign-in without Explorer
happens only with the user's word.
