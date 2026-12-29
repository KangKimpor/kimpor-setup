# Kimpor Shell Implementation Plan

**Goal:** Replace explorer.exe with a Rust file manager and shell that look and behave like
Windows 11's, with a switch to Kimpor's Dock.

**Architecture:** One workspace. `explorer/` is the file manager, `shell/` holds the shell and the
guard, `src/` stays the dock, `crates/kimpor-common` is the only shared code. The three tasks own
separate folders and run at the same time.

**Tech Stack:** Rust 2021, `windows` 0.62, Direct2D and DirectWrite, Windows shell COM.

**Spec:** `docs/superpowers/specs/2026-12-29-kimpor-shell-design.md`

## Global Constraints

- Each task edits only its own folder (and `Cargo.lock`). `crates/kimpor-common` is fixed.
- Original code. No Microsoft image or font files in the repo; icons come from the system at run
  time and glyphs from the installed Segoe Fluent Icons font.
- Unicode paths everywhere (wide APIs); paths longer than 260 characters work (`longPathAware`).
- Nothing slow (disk, network, shell calls) runs on the UI thread.
- Light and dark follow the system; per-monitor DPI v2.
- **This is the user's own laptop.** While building and testing: never write the Winlogon `Shell`
  value, never end or restart explorer.exe, never register file or folder handlers, never add
  startup entries, never run the dock or the shell in a way that hides the real taskbar. File
  operation tests use a folder they create under the temp directory and nothing else.
- Commit in small steps on the worktree's branch. Do not push.

## Review Focus

- The shell or guard is missing, crashes at start or loops: the user still gets a desktop.
- Delete, move and overwrite never lose a file silently; permanent delete asks first.
- Khmer, Chinese, emoji and very long names display and can be renamed.
- A folder with 100,000 items, a slow network share and a removed USB drive do not freeze the UI.
- Running beside Explorer (not installed as shell) changes nothing on the system.

## Task 1: Kimpor's Explorer (`explorer/`)

**Produces:** `kimpor-explorer.exe [--new-window] [--select <path>] [<folder path | shell: name | ::{CLSID}>]`.
No argument opens Home. A second start opens in the running program. `--select` opens the parent
with the item selected.

**Must do:** tabs in the title bar (Ctrl+T, Ctrl+W, middle click, drag to reorder); back, forward,
up, refresh; breadcrumb address bar that turns into a text field; search in the current folder and
below; command bar (New folder and new file, cut, copy, paste, rename, share, delete, sort, view,
details pane, select all); navigation pane (Home, Desktop, Downloads, Documents, Pictures, Music,
Videos, pinned folders, This PC with drives, Network, Recycle Bin); Home with pinned and recent;
This PC with space bars; views extra large, large, medium, small icons, list, details, tiles,
content; sort and group; resizable columns; selection by click, Ctrl, Shift, rubber band, keyboard
and typing; thumbnails and system icons; inline rename; copy, move, delete, recycle, restore and
empty bin through `IFileOperation`; undo (Ctrl+Z); clipboard and drag and drop that work with other
programs; Windows 11 context menu with "Show more options" hosting the system `IContextMenu`;
properties; open with; zip and device folders through shell items; live refresh when a folder
changes; preview pane for images and text; status bar; Explorer's keyboard shortcuts.

**Tests:** natural sort order; address text to location; selection ranges; history; file
operations on a temp folder including a Khmer and a 300 character path; enumeration of 10,000
files finishes off the UI thread.

## Task 2: Shell and guard (`shell/`)

**Consumes:** `kimpor-common` (all of it), the explorer command line of task 1, and
`kimpors-dock.exe --autostart` / `--quit`.

**Produces:** `kimpor-shell.exe [--preview]`, `kimpor-guard.exe [--restore | --status]`,
`shell/install.ps1 [-ReplaceShell | -Restore]`.

**Must do:** guard as the spec's Safety section says. Shell: signals Winlogon that the shell is
ready; registers as shell window; runs Run, RunOnce and Startup folder entries once per sign-in,
honouring disabled entries, only when it is the real shell; desktop with wallpaper, icons from the
user and public desktop, its right-click menu and drag and drop; Windows 11 style taskbar (centred
Start, search, pinned and running apps with previews of state, tray host for notification icons,
volume, network, battery, clock, show desktop, work area reserved); Start menu with pinned, all
apps, search and power; Win, Win+E, Win+D, Win+R, Win+I, Win+number; minimised windows hidden;
folder windows that a program opens in Microsoft's Explorer are moved to Kimpor's Explorer;
`taskbar=kimpor` starts the dock and removes our taskbar and tray, `windows11` does the reverse,
both while running; taskbar right-click offers "Use Kimpor's Dock" and Task Manager.
`--preview` shows desktop and taskbar in ordinary windows beside Explorer and changes nothing.
`install.ps1` copies the programs to `%LOCALAPPDATA%\KimporsDock\bin`, adds Start menu shortcuts,
and only with `-ReplaceShell` registers folder handlers for Kimpor's Explorer and writes the
`Shell` value after checking every program exists; `-Restore` reverses all of it.

**Tests:** the guard's crash window and way back to Explorer as a pure state machine; which
startup entries run; install script refuses `-ReplaceShell` when a program is missing.

## Task 3: The dock (`src/`, `assets/`, root `Cargo.toml` dependencies)

**Consumes:** `kimpor-common`.

**Must do:** remove every trace of Kimpor's Files; open folders (launcher, dock icons, Win+E) with
`kimpor-explorer.exe` when it is beside the dock and the shell is running, and with Windows
otherwise; a "Windows 11 Taskbar" item in the dock's settings menu that writes
`Taskbar::Windows11`, tells the shell and quits the dock; `--autostart` under the shell writes
nothing new at sign-in; start and work with no explorer.exe (no `Shell_TrayWnd` to forward to or
hide, wallpaper and work area still right, buttons that need Explorer hidden); unchanged behaviour
when Explorer is the shell. Add `kimpor-common = { path = "crates/kimpor-common" }`.

**Tests:** choosing the program that opens a folder; tray forwarding with and without a host.
