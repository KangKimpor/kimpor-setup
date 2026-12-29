# Kimpor shell: replace explorer.exe with our own Rust programs

## Intent

The laptop signs in to Kimpor's own desktop, taskbar and file manager, all written in Rust, and
`explorer.exe` does not start. The look and the behaviour follow Windows 11. Nothing is copied
from rustyfiles; it is inspiration only, and the old copy of it in `files/` is deleted.

## Goals

- A file manager with the look and the everyday functions of Windows 11 File Explorer.
- A shell that takes explorer.exe's place: desktop, taskbar, Start, tray, hotkeys, startup apps.
- A switch between a Windows 11 style taskbar and Kimpor's Dock.
- A way back that always works: the guard, Shift at sign-in, and one restore command.

## Non-goals (first version)

Notification toasts and the notification centre, Quick Settings in the Windows 11 taskbar, widgets,
Task View and virtual desktops, taskbars on other monitors, OneDrive status overlays. These are
listed for the user as missing.

## Anti-goals

- A machine that signs in to a black screen.
- Turning the replacement on without the user running the command for it.

## Approaches

1. **True replacement** (chosen): the Winlogon `Shell` value of this user names our guard.
   Explorer does not start. Some Windows features that live inside Explorer are lost.
2. **Explorer unseen underneath**, as the dock does today: nothing is lost, switching is instant,
   but explorer.exe still runs. The user turned this down.

For drawing: Direct2D and DirectWrite through the `windows` crate, as the dock does, chosen over
egui (no complex text shaping, so Khmer file names would break) and Slint (a second UI stack and
its own licence). Windows' shell interfaces do the file work, so progress and conflict dialogs,
thumbnails, third-party context menu entries, zip folders and phones come from Windows.

## The taskbar switch

The real Windows 11 taskbar is part of explorer.exe. So:

- Kimpor shell installed: "Windows 11" is our Rust look-alike, "Kimpor" is the dock.
- Kimpor shell not installed (Explorer is the shell): turning the dock off quits it, which brings
  the real Windows taskbar back.

The choice is `taskbar=windows11|kimpor` in `%APPDATA%\KimporsDock\shell.ini` (`kimpor-common`).

## Safety

The guard is what Winlogon starts. It runs the shell, restarts it when it crashes, and gives
Explorer back after three crashes in a minute, when Shift is held at sign-in, or when the shell
asks for it. Explorer only takes the desktop when the user's `Shell` value is gone, so the guard
deletes the value before it starts Explorer. `kimpor-guard.exe --restore` deletes it by hand.
Install does not turn the replacement on unless asked with `-ReplaceShell`.
