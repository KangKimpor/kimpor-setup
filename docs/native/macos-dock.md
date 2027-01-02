# macOS Dock: Observed Behavior & References

Short factual reference for aligning `kimpors-dock.exe` with the real macOS Dock.
Checked against Apple's documentation and public technical descriptions on 2027-01-02.

## Sources

1. Apple Support — *Use the Dock on Mac* (macOS User Guide):
   https://support.apple.com/guide/mac-help/use-the-dock-mh35859/mac
2. Apple Support — *Change Dock & Menu Bar settings / Desktop & Dock settings on Mac*:
   https://support.apple.com/guide/mac-help/change-dock-menu-bar-settings-mchlp1119/mac
3. Apple Human Interface Guidelines — *The Dock* / *Dock menus*:
   https://developer.apple.com/design/human-interface-guidelines/the-dock
   (also *Going full screen*: https://developer.apple.com/design/human-interface-guidelines/going-full-screen)
4. Apple Developer Documentation — `NSApplication.requestUserAttention(_:)` and `NSApplication.RequestUserAttentionType`:
   https://developer.apple.com/documentation/appkit/nsapplication/requestuserattention(_:)
5. Project spec — `docs/superpowers/specs/2027-01-02-app-polish-design.md` (motion and optical centring rules).

## Verified behavior

### Magnification and layout
- Icons sit on a single horizontal baseline inside a rounded translucent plate; the plate grows and shrinks dynamically to accommodate magnification and icon additions/removals (Sources 1, 2).
- Magnification responds immediately to the pointer position along the Dock without lag; only the overall magnification strength eases in on enter and out on leave.
- Running applications display a small dot indicator centered beneath the icon (Sources 1, 2).
- The divider separates applications (left) from files/folders/Trash (right) (Source 1).

### Labels (tooltips)
- Hovering an item displays a pill label with the item's name above the icon.
- Moving across the Dock moves the label immediately from icon to icon without fading out and back in; leaving the Dock dismisses it immediately.

### Press and launch feedback
- Pressing an icon gives immediate visual feedback (darkening) on pointer down and restores on pointer up.
- Launching an app bounces its icon vertically until the app finishes opening (a window appears), then finishes its current hop and lands cleanly (Source 2).
- Attention requests use `NSApplication.RequestUserAttentionType`:
  - `informationalRequest`: bounces for one second (single bounce) and remains active until activated or canceled (Source 4).
  - `criticalRequest`: bounces repeatedly until the app becomes active or canceled (Source 4).
- Activating the app cancels any active attention bounce; an already-active app does not bounce (Source 4).

### Clicking a running app
- Clicking a running app brings its windows forward and activates it (Source 1).
- If all windows of that app are minimized, the most recent window is restored.
- Clicking an app that is already in front leaves it in front (it does not minimize or cycle windows by default).

### Dragging and dropping
- Dragging an app reorders it in the Dock; neighboring icons slide smoothly out of the way to open a gap (Source 1).
- Dragging an app far away from the Dock displays a "Remove" label; releasing removes the shortcut from the Dock (without deleting the app) (Source 1).
- Dropping a file onto an app opens/passes it to that app; dropping a file onto Trash moves it to Trash (Source 1).

### Divider resizing and context menu
- Hovering the divider line changes the pointer to a vertical double-arrow resize cursor (`IDC_SIZENS`). Dragging it up/down resizes the Dock icons live (Source 1).
- Right-clicking (Control-clicking) the divider opens the Dock's settings menu (Source 1).

### Right-click (context) menus
- Running app menu order (Sources 1, 3):
  1. Open windows list (with active check mark)
  2. Separator
  3. **Options** submenu (e.g., *Keep in Dock* / *Remove from Dock*, *Show in Finder* / *Show in Files*)
  4. **Show All Windows** (when applicable)
  5. **Hide** (minimizes/hides the app's windows)
  6. **Quit** (closes the app gracefully; holding `Option`/`Alt` changes **Quit** to **Force Quit** when supported)
- Trash menu: **Open**, separator, **Empty Trash** (Source 1).
- Terminology on Mac uses **Trash** (not "Recycle Bin").

### Auto-hide and full-screen
- When hidden, the Dock slides off the screen edge and slides back in when the pointer reaches the edge (Sources 2, 3).
- Sliding is interruptible and reverses smoothly from its current position and velocity without jumping.

## Windows-specific additions kept by this project
- **Hover window previews** (DWM live thumbnails): not part of macOS Dock itself; retained here with a rest delay before the first preview, instant switch from app to app while open, and immediate dismissal on click.
- **Click Again to Minimise**: kept as an opt-in toggle in the Dock's settings menu (`config.ini`), defaulting to off (macOS behavior).
- **Clear Glass Icons**, **Full Screen Apps**, **Replace Windows Taskbar**, **Show in Screenshots**, **Open at Login**: project settings kept in the Dock settings menu.

## What could not be verified directly
- No physical Mac was available during this session to measure exact millisecond timings, spring damping ratios, exact pixel distances for label/dot/divider offsets, or exact "Remove" drag threshold distance.
- Exact visual fade/poof curve when removing an icon (Apple replaced the classic smoke poof with a shrink/fade in newer macOS releases; exact duration in ms is not published in Apple's docs).
- Exact press darkening luminance multiplier and tooltip corner radius in macOS Tahoe/Sequoia (Apple's docs describe behavior, not shader constants).
- Exact `Option`-key menu toggle behavior for `Alt` on Windows: checked live when the menu is open or pressed, mapped to `Force Quit` only via a clean process termination path where safe.
