# Traffic lights for every app

**Why:** the dock and bar make Windows look like a Mac, but every window still ends in — ▢ ✕.

**Goal:** red, yellow and green lights where each app has its own three buttons.
**Not:** loading code into other programs, moving the buttons to the left, touching games or video.

## Approaches
| Way | Trade-off |
| --- | --- |
| **Lights laid over the buttons, top right (picked)** | Covers nothing else. Needs to find and follow each window. |
| The same, top left | More like a Mac, but covers tabs and buttons that apps have there. |
| Code inside every app or the compositor | Seamless, but upsets antivirus and anti-cheat and breaks with Windows updates. |

## What it does
- Red, yellow, green from left to right. Red asks the window to close, yellow minimises, green
  switches between maximised and not. An app that closes to the tray still does.
- Symbols appear while the pointer is on the lights. Grey on windows that are not in front, coloured
  again under the pointer. A button that the window has switched off stays grey and does nothing.
- The rest of the patch, the corner included, does nothing when clicked.
- The patch copies the title bar's colour from right beside it.
- Lights follow a window that is dragged; they may trail by a frame.
- No lights: games and full-screen video, programs running as administrator, windows that do not say
  where their buttons are. Those keep the Windows ones.
- *Traffic Lights* in the settings menu, on by default. Off, or quitting, brings the old ones back.
- An app that only tells where its maximise button is (ChatGPT) gets all three, if there is just enough
  room for a close button beside it.
- Known: no Snap pop-up on maximise (`Win+Z` still works); see-through title bars may show the patch.

## Constraint
As light as the rest: no graphics driver, nothing drawn at rest, and an app that hangs must not hold
up the dock.
