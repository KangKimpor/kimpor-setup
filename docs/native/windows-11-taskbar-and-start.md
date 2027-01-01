# The real thing: this PC's own Windows 11 taskbar (build 26300, dark, transparency on), measured 2027-01-01

The user: "Make it match window 11 native stuff 1:1, currently its not." These numbers replace every other number in the design or a brief.
Pictures (the taskbar at 125 %, 1920 x 60 px = 1536 x 48 dip): `native\native-bar.png`, enlarged four times: `native\native-mid-x4.png`, `native\native-right-x4.png`.
All numbers below in dip (100 %), px = dip x 1.25 in the pictures.

Bar: y = screen height - 48, full width, 48 high, no gap, no corner. Top line 1 px (physical) about white 15 % over the bar (69,66,69 over 36,31,35). Nothing else: no second line, no strip under it, no plates behind the groups.
Middle group: one row of cells 44 wide, 48 high, NO gaps between them, centred on the SCREEN's middle (Start's left edge to the last app's right edge).
  Order: Start, [Search], [Task View], pinned apps, other running apps.
  Picture in a cell: 24 x 24, centred in both directions (y 12..36). Start's logo 23 x 23 in four light blue squares with a gradient. Task View: two overlapping squares, the front one white, the one behind grey (see the picture), not an outline icon.
  Plate (hover, or the app in front): 40 x 40, 2 from the cell's sides, 4 from top and bottom, radius 4; fill about white 6 %, a 1 px edge a touch lighter.
  Line under a running app: 6 x 3, fully round ends, grey (about 158,158,158), top at y = 40, bottom at 43. The app in front: 16 x 3, the accent's light shade (Windows' "accent light 2", here 96,205,255-like), same place.
  Badge: red circle on the picture's top right corner, as in the picture.
Right side, from the right edge: Show desktop strip 12 wide; clock cell 56 wide, its text right-aligned and ending 19 from the screen's edge, two lines of 12 dip Segoe UI Variable Text (time above, date below; line centres at y 15.5 and 31.5);
  then ONE button (one plate for all three on hover) holding network, volume, battery: pictures 16 x 16, cells 24, 24, 28 wide with 4 between; the battery is filled green with a bolt while charging;
  then language: cell 44 wide, text 12 dip "ENG", centred; then tray icons: cells 32 wide, pictures 16 x 16; then the chevron "Show hidden icons", cell 32 wide. No gaps between these cells.
Exact left edges on this 1536 wide screen (125 %: 1920): Start 613.6, Task View 658.4, apps from 702.4 in steps of 44; chevron 1164, tray 1196, 1228, 1260, language 1324, network 1372, volume 1400, battery 1428, clock 1464, show desktop 1524.

## It follows Windows' own taskbar settings
The user's taskbar has no search box and has Task View. So our bar reads what Windows' Settings > Personalisation > Taskbar says and follows changes at once (RegNotifyChangeKeyValue or the settings-change message):
HKCU\Software\Microsoft\Windows\CurrentVersion\Search `SearchboxTaskbarMode` (0 hidden, 1 icon only, 2 box, 3 icon and label), ...\Explorer\Advanced `ShowTaskViewButton`, `TaskbarAl` (0 left, 1 or missing centre),
`ShowSecondsInSystemClock`, `TaskbarGlomLevel`, `TaskbarSd`, `TaskbarBadges`, `TaskbarFlashing`; the theme from `SystemUsesLightTheme` (not AppsUseLightTheme), `EnableTransparency`, `ColorPrevalence` (accent colour on the taskbar). Read only, never write them.

## How "1:1" is checked (not by eye alone)
Draw our bar with the same apps, in front of the same wallpaper, at 125 %, take exactly the bar's rectangle, and compare with `native-bar.png`:
each cell's left edge, each picture's box, each plate and each line must be within 1 physical px; colours within 6 per channel. Put the table (ours / real / difference) and a picture with the two bars one above the other, four times enlarged, in your report.
Start, Quick Settings, the clock panel: `native\native-start.txt`, `native-quick.txt`, `native-clock.txt` hold the real parts with their rectangles in physical px (they appear in that folder when the PC has been idle; if they are missing, go on with the bar first).

## Start (native\native-start.txt, physical px at 125 %; here in dip). This is the NEW Start of this build: one page, no separate "All" page.
Panel 641 wide, centred on the screen, its bottom 12 above the bar, height about 720 on this 960-high screen (it fills the screen's height less 12 + 12 + bar, up to its own maximum); radius 8, acrylic, 1 px edge.
- Search field: 577 x 31, 32 from the panel's sides, fully round, picture 16 at 16 from its left, text "Search for apps, settings, and documents".
- "Pinned" heading 14 dip semibold, 62 from the panel's left; button "Show all" at the right (96 x 33). Grid: 6 columns, cells 96 x 84, two rows, starting 31 from the left; icon 32, name 12 dip under it, one or two lines.
- "Recommended" heading the same, "Show all" at the right; two columns of rows 268 x 56, 20 between the columns; icon 32, name 12 dip, second line in secondary text. (The user's own recent files: ours already has that list.)
- "All" heading, at its right the view chooser (button 142 x 34: "View: Category", choices Category, Grid, List). Category view: cards 156 x 104, 22 between them, radius 8, each with two big icons 68 x 68 and a row of small ones, its category name under it. The whole page under the search field scrolls.
- Footer: 537 x 40 at the bottom: the user's picture and name (145 wide) at the left, Power 40 x 40 at the right.

## Clock panel (native\native-clock.txt, physical px at 125 %; here in dip)
Two separate cards at the right edge, 336 wide, 12 from the screen's right edge, 12 between them, radius 8, acrylic, 1 px edge. The lower one ends 12 above the bar.
- Calendar card: 336 x 462 open. Head 52 high: the date written out ("Friday, January 1") 14 dip at 17 from the left, a round-cornered button 24 x 24 at the right that folds the calendar. Then the month name button (237 x 38) and the two arrows (35 x 38 each), the weekday line, 6 rows of days; today is a filled accent circle. At the bottom the Focus row (see the file for the rectangles).
- Notifications card above it, as tall as its content, at most up to 8 from the top: head "Notifications" 14 dip, Do Not Disturb toggle 40 x 40, "Clear all" 64 x 24; groups by program: program line 40 high with picture 16, name, settings and close buttons (47 x 40, 48 x 40); each message: time line, title 14 semibold, text, picture full width; "See more / less".
Quick Settings follows as a picture, native\native-quick.png, and the calendar as native\native-calendar.png.

## The dark colour of the taskbar: NOT one colour (measured and checked 2027-01-01 15:10)
The user: "For the dock dark mode, the color still does not perfectly match, so improve on that."
`36,31,36` was only what the real bar showed over one wallpaper. The wallpaper has changed since; the real bar is now 54,28,18 at its left end, 45,29,24 near the middle and 23,39,42 at its right. A fixed fill (`BAR_DARK_RGB`, `Style::Solid`) can therefore never match. The real bar is Windows' acrylic over what is behind it:
1. take the picture behind the bar, only the bar's own rectangle, edge pixels repeated outwards (nothing of a window above the bar bleeds in);
2. real Gaussian blur, deviation 30 dip (37.5 px at 125 %), no bending, no zoom, no rim;
3. tint T = #222222, luminosity 0.96, colour 0.52, on sRGB-encoded values 0..1, lum(c) = 0.3 r + 0.59 g + 0.11 b:
   a = c * (1 - 0.96) + setlum(c, lum(T)) * 0.96
   out = a * (1 - 0.52) + setlum(T, lum(a)) * 0.52
   setlum(c, l): add l - lum(c) to every channel, then clip: n = min, m = max, L = lum; if n < 0: c = L + (c - L) * L / (L - n); if m > 1: c = L + (c - L) * (1 - L) / (m - L).
   (T is grey, so setlum(T, lum(a)) is simply the grey lum(a): the colour is kept at 48 %.)
4. grain about +-1 of 255 that stands still; then the 1 px top line, white 15 %.
No extra saturation, contrast or brightness step. Checked against the real bar over two different wallpapers at some 20 places each: mean difference 0.3 of 255 on both, largest about 1 (colour 0.55, the first try: 0.5 and 0.9, largest 1.3 and 2.4; the fixed colour before: mean 10, largest 18). Program and pictures: `native\colour\acr.py`, `fin.py`, `desk.png` (the desktop), `bar-now.png` (the real bar at the same moment), `t001.img` with `native-bar.png` the earlier pair.
With Windows' transparency switched off: solid #1C1C1C. With `ColorPrevalence` 1 the accent shade as before. NOT measured: light colours (start from Windows' documented light acrylic: tint #F3F3F3, colour 0, luminosity 0.9; off: #EEEEEE) and the panels.
Panels (Start, Quick Settings, calendar, menus, previews): the same four steps through the same shader path, with Windows' documented dark values for panels, tint #2C2C2C, colour 0.15, luminosity 0.96, until a picture of the real ones is there. Keep the numbers together in one place so that they can be changed.
