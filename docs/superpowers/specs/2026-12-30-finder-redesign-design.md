# Finder redesign

**Why:** Kimpor's Files still looks like Windows Explorer: tab strip, address row and command row stacked on top of
each other, yellow folders, two sidebars in Settings, every setting in its own box. It should read as macOS Finder,
and Settings as macOS System Settings.

**Not:** traffic lights (removed on purpose in f22bd0a, and left out of the references on the user's word; the Windows caption buttons stay, top right), new settings
pages, touching the Dock, removing features. What leaves a bar moves to a menu and keeps its shortcut.

**Approach:** the non-Explorer look (`windows_file_explorer_theme = false`) is already tinted like Finder. Finish
that path and make it the default. The Explorer look stays available in Settings › Appearance › Window and must not
change. (Rewriting both looks doubles the work; deleting the Explorer look takes away a choice.)

Units are logical px. The font stays the system one.

## The rule: solid controls, glass only behind the sidebar

The user found the blue tinted chips with a blue outline cheap and asked to follow macOS more closely. Apple's guidelines say the same: glass is for navigation that floats, not for the content layer.

1. **Never** an accent colour at part strength as a fill, and never an accent outline around a control. No `accent.opacity(…)` behind
   or around a button, chip, card, row or tile. (Drop targets and the rubber band may tint, they last a moment.)
2. A control at rest is a **solid neutral** fill without an outline. Chosen among several: a **solid raised** segment, grey on dark,
   white on light. On, or selected with the focus: the **full** accent with white text. Nothing between.
3. A choice that is one of a few is a segmented control; one of many a pop-up button with its value; on or off a switch; a filter
   a pull-down whose name becomes its value when set. No chips.
4. A press shows at once, on the way down (the stronger fill), menus open from the control that was pressed.
5. Glass (Acrylic) is the sidebar's alone. Content, toolbar, settings pages, lists and groups are solid.

## Tokens (Finder look), all in `theme.rs` as `Palette::finder_*`

| | Dark | Light |
| --- | --- | --- |
| Content, toolbar, bottom bar | #1E1E1F | #FFFFFF |
| Sidebar over Acrylic | #262628 at 80 % | #EEF0F3 at 80 % |
| Text | white 92 % | black 86 % |
| Secondary / tertiary text | white 62 / 45 % | black 60 / 50 % |
| Hairline `finder_edge` | #343436 | #E3E3E6 |
| Control at rest `finder_control` | #38383B | #EEEEF0 |
| Pressed, or on a group `finder_control_strong` | #4A4A4E | #E0E0E3 |
| Track `finder_track` | #2F2F32 | #E6E6E9 |
| Chosen segment `finder_segment` | #626267 | #FFFFFF, small shadow |
| Settings group `finder_group` | #29292B | #F5F5F7 |
| Hover on content `finder_hover` | #2B2B2D | #F1F1F3 |
| Behind a selected icon `finder_picked` | #3F3F43 | #DCDCE0 |
| Every other list row `finder_stripe`, only with `alternating_rows` on (off by default) | #242426 | #F6F6F8 |
| Selected sidebar row `finder_pill` | white 13 % | black 9 % |
| Selection with focus `finder_selection` | #0A6CF0, white text | the same |
| Item counts | #7F9DFF | #3458C8 |

Radius: rows 7, list rows 6, tiles 9, groups 10, segmented control 8 outside and 6 inside, toolbar capsules fully round. The user's
accent and themes still win. Pictures: `solid-dark.html`, `solid-light.html`.

## Spacing: one grid, measured

Steps of 4 px (2 inside a control). What belongs on a line is on it to the pixel; `solid-light.html` checks itself (207 checks).

- **Left and right edge of the content: 20.** The back capsule, section titles and hairlines, list rows, the search bar, settings groups and the
  path all start there, and end 20 before the right edge.
- **Toolbar**: 42 high, every control 32 high and centred on one line. 8 between controls, 20 at the left and right edges.
  The tab row above it is 40 high and holds the caption buttons (46 wide and as high as the tab row) and the sidebar's toggle.
- **Sidebar**: 220 wide, rows inset 10, their content inset another 10: icons and headings all start at 20, text at 46 (20 px icons: 48). 16 above a
  heading, 6 under it, no gap between rows. Icon, text and count are centred on the row's middle.
- **Icon view**: columns of 120, spread so that the first starts at 20 and the last ends 20 before the edge, 12 between rows. In a tile, all centred on
  its middle: icon plate 88 × 74, picture 64 × 54 centred in it both ways, 4, name label 20 high with 7 at each side of the text, 1, count 14
  high. A long name takes up to two lines, centred; the pictures of a row stay on one line whatever the names below do.
- **Sections**: title 18 high, 8, hairline, 10, tiles; 20 before the next title.
- **List view**: rows 28, 10 inside at both sides, header texts exactly above their column's text, picture 20, 9, name.
- **Settings**: segmented control centred on the page, 16 between blocks, groups with 16 inside, rows at least 44 with 10 above and under, title and
  control centred on the row's middle, all controls ending on one line at the right.
- Bottom bar 30, tab track 32 with 2 inside. Icons are centred by their drawn shape, not their file's box.

## A. File window

1. **Sidebar** runs the full height of the window, from the top edge, with a hairline at its right. Width 220. Its toggle is in
   its top right, 56 px stay free above the first heading. Sections *Favourites* (pins), *Locations* (home, drives, cloud, network, Recycle Bin) and
   *Tags* when there are any. Headings 11.5 px, regular weight, tertiary. Rows 30 high, medium weight, 18 px two-tone icons in the
   text colour (`glass-assets/sidebar`), never coloured. The selected row is a grey fill without an outline. No pin glyphs, dividers or
   accent bar. The folder tree is off by default. Settings is the last row.
2. **One toolbar** under the tab row, 42 high: back and forward in one capsule with a hairline between, the breadcrumb address
   track (32 high, `finder_track`, radius 8) filling the room to the view buttons, then on the right a capsule with the views (icons,
   list, columns, gallery), a round "more" button with everything else the command bar had (new, cut, copy, paste, rename, delete,
   share, tags, sort, group, filter, preview, terminal…), and a round search button that opens into a field. In the breadcrumb: PC icon ›
   This PC › drive › folder › folder ›, every name clickable to go there and every chevron clickable to list subfolders; hovering a
   name lights it together with its chevron. Middle parents collapse to "…" when narrow so the current folder stays visible. Places
   without a path, Settings included, show icon + name. Clicking the empty part of the track,
   Ctrl+L or Alt+D turns it into the text field with the full path selected; Esc or leaving brings the breadcrumb back. When narrow,
   the views move into "more". With vertical tabs (no top tab row), the toolbar holds the Windows caption buttons instead.
3. **Tab row on top**, always shown (also with one tab) when tabs are horizontal: the window's title bar, 40 high, starting at the
   content's left edge while the sidebar stays full height. Tabs sit left aligned, each as wide as its name needs (96 to 220 px, measured
   semibold so that becoming active moves nothing), shrinking then scrolling when many, with a round 28 px "+" button directly after the last tab, empty space that drags the window (double-click maximises),
   and the Windows caption buttons at the top right. Each tab has a small two-tone folder/home icon at the left, name left aligned,
   and a close button at the right (visible on the active and hovered tab). The selected tab has solid `finder_segment` fill and
   semibold text; inactive tabs are plain with `finder_hover` on hover and a hairline between adjacent plain ones. Pinned tabs keep
   their icon only (or custom name). Solid neutral fills only, no accent tints, no outlines. Ctrl+T and "+" open a tab.
4. **One bottom bar**, 30 high: no path (it is in the toolbar). Item count and selection stay at the left; free space
   ("94.6 GB available") stays at the right.
5. **Details view** is the default for everything, and a view chosen anywhere is saved as the single global default view for every
   folder, new tab, new window and restart (sorting, grouping, sizes and columns stay remembered per folder; Gallery keeps its photo
   layout). In Icon view, tiles are 120 wide: picture 64, name (medium), under a folder's name its number of items ("14 items").
   Counting happens in the background, for visible folders only, is cached until the folder changes, and never on network, cloud or
   removable places. Hover is `finder_hover` behind the icon; a hovered folder opens (`folder-open.svg`), its paper sliding up in about
   160 ms, at once with animations off. **Selection as in Finder**: `finder_picked` behind the icon only, and the name in a small
   rounded label of the full accent with white text; both grey when the window has no focus. **Downloads is grouped by date** (Today, Yesterday, Previous 7 Days, Previous 30 Days, then months) in the active global view, other
   folders are not, unless the user groups them. A section title is 12.5 px semibold, secondary, with no hairline and no box.
6. **List view** is flat: headers 11 px, rows 28, names in regular weight, no stripes and no rules between rows or groups, the selected row the full accent with white
   text (grey without focus), radius 6, hover barely lighter. Size shows "--" for a folder instead of "Calculate size" (still in the context menu). No outer card: content meets the window's edges.
   **Folder icons** are yellow `assets/finder/folder.svg` (`folder-open.svg` on hover/drag-over) for plain folders in every view. Folders with their own icon keep it.
7. The **preview pane** is off by default.
   **Gallery** is a grid of equal cells by month: the whole picture, never cropped and never larger than its own pixels, on a quiet 4:3
   tile, its name and date under it. (The Photos view of an ordinary folder keeps its justified rows.)
8. **Existing installs** get the new look once, through markers in `Settings::migrate`: Explorer look off, tree
   off, preview off, Acrylic (`finder_layout_migrated`), and Details as the default view (`details_default_migrated`). A later choice by the user stays.

8. **Search** as in Finder: the title says Searching "This PC", the field is in the toolbar. Under it one bar, 36 high: "Search:" and
   the scopes as words, the chosen one on `finder_segment`; at the right Date, Kind and Size as quiet pull-downs; one that is set shows
   "Kind: Folder" on `finder_control` and has "Any" in its menu. No icons in them, no "Search options" title.
9. **Two panes**: each pane has its own path above its headers, in a capsule 26 high, radius 8, level with the rows and the toolbar (20 px in). The pane in
   front is marked as the chosen tab is, by a neutral fill (`finder_control`) and stronger text; the other has no fill and quieter text,
   and its selection is grey. No accent line. The folder shown is semibold, those above it secondary, and in a narrow pane they shorten first.

## B. Settings

1. Settings opens in the main area and the file sidebar stays as it is. Its **five pages**, no search field, are one segmented
   control that stays at the top of the main area: **General, Appearance, Files, Shortcuts, About**, with 16 px full-colour icons (`rf-app/assets/settings`:
   solid white glyph on a gradient tile; General uses `system.svg`). The chosen page is a solid raised segment; changing the page changes only what is under it.
   No Overview, no "Most asked", no "Features", no "Recently changed", no filter control, no sub-pages, no chevrons to other
   pages, and no "N settings changed" links. Settings opens on General.
2. The page is one centred column, at most 720 wide, with back/forward and "Settings" in the toolbar.
3. Rows stand together in **one rounded group per section**: 44 high at least, a hairline between them starting at
   the text, title left, control right, at most one optional short grey 11 px line under the title. No icon per row, no box per row.
   Section titles are 13 px semibold above the group.
4. Switches are macOS ones: 36 × 21, accent when on. Dropdowns are quiet pop-up buttons.
5. **General**: three sections — *Windows* (Default file manager, Use Files in Open and Save windows when the DLL is present,
   Start with Windows and keep running as one switch driving both settings, Kimpor's Dock), *Opening* (Folders from other programs
   open in, When Files starts), and *Language* (language pop-up).
6. **Appearance**: Theme cards (row of small window pictures with a 3 px accent ring around the chosen one and a semibold name),
   Accent colour swatches (Windows' own first, presets, custom wheel last; ring around the chosen one and its name under the row),
   Text size, and Animations. Nothing else.
7. **Files**: Show hidden items, Show file name extensions, Open items with a single click, Ask before deleting, Folder tree in
   the sidebar, and Preview pane. **Shortcuts**: the keyboard shortcut list/editor with its filter box (Ctrl+F focuses it on
   Shortcuts and is a no-op on the other four pages).
8. **About**: app icon 96 px centred, name 24 px semibold, "Version 0.2.0" under it; a group with Version, Build, Date and Copy;
   a group with Logs and Settings Folder, GitHub, and License and Third-Party Notices; and one small group at the end with
   Export settings…, Import settings…, and Reset all settings…. Every other setting keeps its field, default, loading/saving and
   behaviour in `rf-settings` with no row here. Old addresses, links and notices resolve to the closest of the five pages;
   context-menu hidden commands remain reachable from the context menu itself when any command is hidden.

## C. Recycle Bin

Deleting for good and emptying take the rows away as soon as they are confirmed; the work goes on behind, and only what could not be
deleted comes back, with the reason. Our own engine removes the item's data, then its record, only inside this user's own bin
folders; what it cannot remove goes to the shell (which may ask for administrator rights).

## Open and Save windows

The `--pick` dialogs other programs show (Select folder, Open, Save as) use the same Finder chrome, material,
full-height sidebar, colours, radii, fonts, yellow folders and Details list when `windows_file_explorer_theme` and
`compact_window` are both off; with either on, the dialog stays as before.

- **Title row (44 high)**: with one tab, shows no tab — just the dialog title (13 px semibold) and the calling app's
  name in secondary colour. With two or more tabs, the Finder tab row takes its place. Close button only at the top right;
  drag, double-click maximise and edge resizing stay.
- **Toolbar (48 high)**: back/forward capsule, breadcrumb address track, view capsule (moves into "more" when narrow),
  a round New folder button in Folder and Save modes (Open mode keeps it under "more"), round "more", round search. No
  command bar row.
- **"More" menu**: New tab, view and sort, New folder, show hidden items, preview pane, plus the three dialog controls
  as words — always start this program in this folder (pin, checked when active), Quick jump (Ctrl+G), and use Windows'
  own window for this program.
- **Sidebar**: full named sidebar (collapsible, not starting as an icon rail) with Favorites, Locations and Tags; no
  Settings, Gallery or Recycle Bin rows.
- **Bottom bar (56 high)**: one bar replacing status bar + footer, hairline on top, 16 px side padding. Small secondary
  item/selection count only when there is room. Field (32 high, radius 8, `finder_track`, accent focus ring) with folder
  glyph (Folder), file glyph (Open) or "Save as" label (Save); file type selector (Open/Save when types were given);
  32 px radius-8 buttons (min 88, 8 px apart) in `prompt.rs` order: Primary (accent with white text, neutral disabled
  look when nothing can be accepted) then Cancel (`finder_control`).
- **Preview pane**: shown only when the user's `preview_open` setting is on.
- **Narrow (640×400)**: field and type selector shrink first; buttons never shrink or clip.

## Seam between A and B

The window (`workspace.rs`) keeps its own sidebar on Settings and tells `settings_view.rs` so with `set_nav_hosted`; the page
then draws its categories as tabs along its top (`render_page_tabs`) in place of its own list. Where the window does not
host them (Explorer look, split pane, narrow or compact window), `render` draws the whole page as before.

## Version

Kimpor's Files showed 1.3.4, the version of the project it was forked from. Files and Dock now share this
repository's own version. It was first 0.2.0; this redesign of the list, tabs, Gallery and bin is 0.3.0.

## Must keep working

Drag and drop, keyboard shortcuts, tab dragging, split panes, the Open/Save window, vertical tabs, right to left, the
compact window, the Black theme and HyperGlass, screen reader names, the search in Settings.
