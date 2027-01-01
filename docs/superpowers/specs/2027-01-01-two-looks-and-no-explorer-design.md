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
- **The session and the bar live apart.** Without Explorer the guard starts Files as the shell host (`--shell`). The host lives as long as the session
  and always owns the desktop, the one tray window (`Shell_TrayWnd`), app bars and the work area, the one keyboard hook, start-up programs and Task View.
  The bar can come, go and change look without any of these stopping. While the running session has no Explorer, the Dock cannot be switched off.
- With the Windows 11 look the host draws the bar. With the macOS look it draws none and runs `kimpors-dock.exe --managed`, bound to the host's
  life (a job object, and the end of its pipe). In managed mode that Dock hides no taskbar, makes no tray window and no keyboard hook, registers no app bar,
  changes no auto-hide, desktop or sign-in setting, and has no switches for them. Over the pipe it gets the tray icons and their changes,
  key actions (Start, switcher, Win+A, ...) and the current desktop's windows; it sends clicks and the bands it needs on each monitor.
  Three ends within a minute: the host draws the Windows 11 bar instead, and says so.
- Names of pipes, events, mutexes and window classes are Kimpor's own and per session, so an installed Rustyfiles is never met.

### The guard

- One small program (`kimpors-shellguard.exe`), embedded in the single exe and unpacked to `%LOCALAPPDATA%\KimporsDock\Shell\<hash>\`. Its state is in the folder
  of Files' settings. One function says where the guard is; everything asks it. "Test copy" is `is_test_profile()`, not "a settings folder is set".
- **Turning it on:** unpack; write the absolute path of this Files program into the state; run the guard's `--check`, which really looks (state readable and
  writable, the host there, a program, and answering `--shell-check`; Explorer there). Only then the `Shell` value is written and read back. The value that
  was there before is kept in the state. The setting changes only if all of this worked.
- **Turning it off, falling back, uninstalling:** only a value that is exactly ours is touched, and the one from before (usually none) comes back.
- **Ready** means: desktop shown, tray window answering, the bar on screen. The guard keeps asking the host for a sign of life from its interface thread and
  tray thread, not just for visible windows. Crash loop, host missing, not ready in time or Safe Mode: Explorer comes back, and the next start of Files says why.
- Ctrl+Alt+Shift+E brings Explorer back at any time. The check of the Shift key at sign-in is gone, and every text about it.
- **A second host** never ends the guard: our host asks the other one to quit and takes over. If it cannot, that counts as a failed start.
- **Updates without Explorer:** the program file is swapped as today, then the host ends with the code "restart me" and the guard starts the new one. At sign-in the
  host itself puts a waiting update in place before it shows anything. A new version that cannot run as the shell is a crash loop: Explorer comes back.
- A new guard is unpacked beside the old one; the `Shell` value moves to it only after a start with it was ready. The old one stays until then.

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

The measure of all of this is the real thing: `docs/native/windows-11-taskbar-and-start.md` has the user's own taskbar and Start, measured. Where it differs
from this table, it is right. The bar follows Windows' own taskbar settings (search box, Task View, alignment, seconds). No blue outlines anywhere, in either look.

- **Start**: 641 wide, 12 above the bar, radius 8, one scrolling page: search field, *Pinned* (6 columns), *Recommended*, *All* (category, grid, list), footer with the user and power.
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
- **Nothing may be lost.** Before a window is hidden, it is written to `vdesk.json` (handle, process id and start time, session, class, and a random mark that
  is also put on the window itself). No record, no hiding. All are shown when the host ends, when a new host starts, and by the guard before it starts the host again or Explorer;
  a late hide is looked for again a moment later, and a record goes only when its window is seen or gone. Windows go by family (a program's window and its
  dialogs); a family with a member we cannot hide (one run as administrator) stays visible on every desktop.
- **One model** answers which windows are here: both Docks, Task View, Alt+Tab, Win+D and the full-screen check ask it.
- **Keys:** Win+Tab; Win+Ctrl+D, +F4, +Left, +Right. Activating a window on another desktop (Dock, Alt+Tab, a program asking) goes there first.
- **Task View:** live previews of the current desktop's windows; the row of desktops at the bottom with New desktop, rename, close, drag to order;
  drag a window to a desktop; right click: move to, show on all desktops, close. Arrow keys, Enter, Delete, Esc. Names and order survive a sign-out.
- The Dock and Alt+Tab list the current desktop's windows.

## Everything else Explorer does

App bars of other programs (new, query, set position, remove; several edges and monitors), start-up programs (each one noted when started, so a restart of
the host or a fall-back neither skips nor repeats any), file operations without Explorer (the recycle bin is never silently a permanent delete), and
everything in our own programs that starts `explorer.exe` (first pins, Network, the Dock's bin) go through Files.

Each gets a row in `docs/no-explorer.md` with who does it now and how it was tried: desktop and icons, wallpaper and slide show, start-up
programs (Store apps' too), tray, app bars and the work area, toasts and the notification list, volume and brightness pop-up, Win+E R D M X I A N S V . Space P K L H Z
Home T B comma 1-9 and arrows (snap), Print Screen and Win+Shift+S, Alt+Tab, AutoPlay, safe removal, jump lists, taskbar progress and flashing, Open/Save and Run windows,
Recycle Bin and undo, copy engine without the shell, drag and drop between programs, Store apps and Settings, default programs, `explorer.exe <folder>` started by another
program, touch keyboard, mapped network drives, minimized windows, media and app keys, notification clicks, screen readers, display changes, sleep and lock, remote sign-in, sign-out and shut down. Upstream's fixes since 1.3.4 for its shell
mode are taken over. What Windows makes impossible is said there and in the final report, not hidden.

## Safety while building

Nobody changes the real `Shell` value, ends `explorer.exe`, or touches the user's installed copy or settings. Tests use fakes, a configuration folder of their own
and, for whole-program tries, a separate Win32 desktop object (`CreateDesktop`) where no shell window exists. The first real sign-in without Explorer
happens only with the user's word.
