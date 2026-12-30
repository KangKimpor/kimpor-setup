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
| Every other list row `finder_stripe` | #242426 | #F6F6F8 |
| Selected sidebar row `finder_pill` | white 13 % | black 9 % |
| Selection with focus `finder_selection` | #0A6CF0, white text | the same |
| Item counts | #7F9DFF | #3458C8 |

Radius: rows 7, list rows 6, tiles 9, groups 10, segmented control 8 outside and 6 inside, toolbar capsules fully round. The user's
accent and themes still win. Pictures: `solid-dark.html`, `solid-light.html`.

## Spacing: one grid, measured

Steps of 4 px (2 inside a control). What belongs on a line is on it to the pixel; `solid-light.html` checks itself (207 checks).

- **Left and right edge of the content: 20.** The back capsule, section titles and hairlines, list rows, the search bar, settings groups and the
  path all start there, and end 20 before the right edge.
- **Toolbar**: 56 high, every control 32 high and centred on one line with the sidebar's toggle and the glyphs of the caption buttons (these are
  46 wide and as high as the toolbar). 8 between controls, 16 between the back capsule and the title, 12 before the caption buttons.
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
2. **One toolbar**, 56 high, instead of three rows: back and forward in one capsule with a hairline between, the folder's name (16 px
   semibold), then on the right a capsule with the views (icons, list, columns, gallery), a round "more" button with everything
   else the command bar had (new, cut, copy, paste, rename, delete, share, tags, sort, group, filter, preview, terminal…), a round
   search button that opens into a field, the Windows caption buttons in the corner. Empty toolbar space drags the window.
   When narrow, the views move into "more".
3. **Tabs** show only with two or more tabs; one tab is just the folder's name in the toolbar. The tab bar is a row of 42 under the
   toolbar: one capsule track (32 high, `finder_track`) across the content, a round "+" button of 32 at its right.
   The tabs share the track equally, each a capsule inside it (28 high): the selected one has `finder_segment`
   and semibold text, a hovered one `finder_hover`, a hairline stands between two plain ones. Names 12.5 px, centred
   in the tab, **no folder icon and no terminal button** (both stay in the menus). The close button is at the left end, 18 px round, on
   the selected and the hovered tab only; its room is taken from the name only then, and a name that fits never moves.
   Pinned tabs keep their icon, in the two-tone set. Ctrl+T and "more" open a tab.
4. **One bottom bar**, 30 high: the path left ("Local Disk (C:) › Users › Por"), clickable, drop targets as the crumbs were; "12 items,
   94.6 GB available" right. Ctrl+L, Alt+D and a click on the folder's name open the address field for typing.
5. **Icon view** is the default. Tiles 120 wide: picture 64, name (medium), under a folder's name its number of items ("14 items").
   Counting happens in the background, for visible folders only, is cached until the folder changes, and never on network, cloud or
   removable places. Hover is `finder_hover` behind the icon; a hovered folder opens (`folder-open.svg`), its paper sliding up in about
   160 ms, at once with animations off. **Selection as in Finder**: `finder_picked` behind the icon only, and the name in a small
   rounded label of the full accent with white text; both grey when the window has no focus. **Downloads is grouped by date** (Today, Yesterday, Previous 7 Days, Previous 30 Days, then months), other
   folders are not, unless the user groups them. A section title is 13.5 px semibold, secondary, with a hairline under it, no box.
6. **List view** as in Finder: headers 11 px, rows 28, every other row `finder_stripe`, the selected row the full accent with white
   text (grey without focus), radius 6, hover barely lighter. Size shows "--" for a folder instead of "Calculate size" (still in the context menu). No outer card: content meets the window's edges.
   **Folder icons** are `glass-assets/folder.svg` for plain folders in every view. Folders with their own icon keep it.
7. The **preview pane** is off by default.
8. **Existing installs** get the new look once, through a marker in `Settings::migrate`: Explorer look off, tree
   off, preview off, icon view, Acrylic. A later choice by the user stays.

8. **Search** as in Finder: the title says Searching "This PC", the field is in the toolbar. Under it one bar, 36 high: "Search:" and
   the scopes as words, the chosen one on `finder_segment`; at the right Date, Kind and Size as quiet pull-downs; one that is set shows
   "Kind: Folder" on `finder_control` and has "Any" in its menu. No icons in them, no "Search options" title.

## B. Settings

1. A Settings tab replaces the file sidebar: only one sidebar is on the screen. It has the search field, then the
   categories: 28 high, with 20 px full-colour icons (`rf-app/assets/settings`: solid white glyph on a gradient tile), the
   selected row a grey fill without an outline, as in the file window.
2. The page is one centred column, at most 720 wide, with back/forward and the page's name in the toolbar. Sub-pages
   are rows with a chevron, or a segmented control where there are few.
3. Rows stand together in **one rounded group per section**: 42 high at least, a hairline between them starting at
   the text, title left, control right, an optional grey 11 px line under the title. No icon per row, no box per row.
   Section titles are 13 px semibold above the group.
4. Switches are macOS ones: 36 × 21, accent when on. Dropdowns are quiet pop-up buttons.
5. **About**: app icon 96 px centred, name 24 px semibold, "Version 0.2.0" under it. A group with Version, Build
   and Date, and Copy. A group with Logs and Settings Folder, GitHub, License and Third-Party Notices. No reset row.
6. "Reset Page…" is a small button at the end of a page, at its right. At its left, only when something was changed, the words "1 setting
   changed on this page" as a link to the Changed view. No "Changed" chip at the top.
7. **Theme** is a row of small window pictures as in macOS Appearance: the chosen one has a 3 px accent ring around the picture and a
   semibold name, no card. **Accent colour** is one row of round swatches: first Windows' own (half accent, half grey), then the
   colours, last a colour wheel for one's own; a ring around the chosen one and its name under the row. No text chips.
8. **Overview**: "Features" are rows with switches in a group like all others; Changed, Experimental and Needs admin are one
   segmented control with "All" first.

## Seam between A and B

The window (`workspace.rs`) draws the settings list in its sidebar slot and the page's name in its toolbar;
`settings_view.rs` provides them: `set_nav_hosted`, `toolbar_title`, `render_sidebar`. Where the window does not
host them (Explorer look, split pane, narrow or compact window), `render` draws the whole page as before.

## Version

Kimpor's Files showed 1.3.4, the version of the project it was forked from. Files and Dock now share this
repository's own version. The last release is v0.1.0, so this is 0.2.0.

## Must keep working

Drag and drop, keyboard shortcuts, tab dragging, split panes, the Open/Save window, vertical tabs, right to left, the
compact window, the Black theme and HyperGlass, screen reader names, the search in Settings.
