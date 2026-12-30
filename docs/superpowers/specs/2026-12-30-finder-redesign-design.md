# Finder redesign

**Why:** Kimpor's Files still looks like Windows Explorer: tab strip, address row and command row stacked on top of
each other, yellow folders, two sidebars in Settings, every setting in its own box. It should read as macOS Finder,
and Settings as macOS System Settings.

**Not:** traffic lights (removed on purpose in f22bd0a; the Windows caption buttons stay, top right), new settings
pages, touching the Dock, removing features. What leaves a bar moves to a menu and keeps its shortcut.

**Approach:** the non-Explorer look (`windows_file_explorer_theme = false`) is already tinted like Finder. Finish
that path and make it the default. The Explorer look stays available in Settings › Appearance › Window and must not
change. (Rewriting both looks doubles the work; deleting the Explorer look takes away a choice.)

Units are logical px. The font stays the system one.

## Tokens (Finder look)

| | Dark | Light |
| --- | --- | --- |
| Content | #1E1E20 | #FFFFFF |
| Sidebar | #2A2A2D (may keep the window material) | #E9E9EC |
| Text / secondary / tertiary | white 92 / 58 / 38 % | black 86 / 52 / 35 % |
| Hairline | white 9 % | black 9 % |
| Control fill | white 8 % | black 5.5 % |
| Track of a switch that is off | white 16 % | black 15 % |
| Selected segment | white 16 % | #FFFFFF with a small shadow |
| Accent | #0A84FF | #007AFF |
| Striped row | white 3.5 % | black 3 % |
| Settings group | #2A2A2D | #F5F5F7 |

Radius: rows 6, controls 7, groups 10. The user's own accent colour and themes still win.

## A. File window

1. **Sidebar** runs the full height of the window, from the top edge. Its toggle is in its top right. Width 220.
   Sections *Favorites* (pins), *Locations* (home, drives, cloud, Recycle Bin) and *Tags*. Rows 28 high, radius 6,
   blue 16 px line icons, grey fill on the selected row, 11 px semibold headings. No pin glyphs, dividers or accent
   bar. The folder tree is off by default. Settings is the last row.
2. **One toolbar**, 52 high, instead of three rows: back and forward, the folder's name (15 px semibold), then on the right a view
   switch (icons, list, columns, gallery), sort/group, share, tags, a "more" menu with everything else the command
   bar had (new, cut, copy, paste, rename, delete, filter, preview, terminal…), a search field, the caption buttons.
   Empty toolbar space drags the window. When narrow, the search field turns into an icon, then buttons move into "more".
3. **Tabs** show as a thin row under the toolbar only with two or more tabs. Ctrl+T and "more" open one.
4. **Path bar** at the bottom, 26 high: small folder icons and names, clickable, drop targets as the crumbs were.
   Ctrl+L, Alt+D and a click on the folder's name open the address field for typing. Under it the **status bar**,
   26 high, centred: "1 of 13 selected, 94.6 GB available".
5. **List**: headers 11 px, rows 26, stripes across the full width with radius 6, the selected row solid accent
   with white text while the list has the focus, grey when it does not. Size shows "--" for a folder instead of
   "Calculate size" (still in the context menu). No outer card: content meets the window's edges.
6. **Folder icons** are blue in the Finder look, for plain folders. Folders with their own icon keep it.
7. The **preview pane** is off by default.
8. **Existing installs** get the new look once, through a marker in `Settings::migrate`: Explorer look off, tree
   off, preview off. A later choice by the user stays.

## B. Settings

1. A Settings tab replaces the file sidebar: only one sidebar is on the screen. It has the search field, then the
   categories: 28 high, with 20 px full-colour icons (`rf-app/assets/settings`: solid white glyph on a gradient tile), the
   selected row solid accent with white text.
2. The page is one centred column, at most 720 wide, with back/forward and the page's name in the toolbar. Sub-pages
   are rows with a chevron, or a segmented control where there are few.
3. Rows stand together in **one rounded group per section**: 42 high at least, a hairline between them starting at
   the text, title left, control right, an optional grey 11 px line under the title. No icon per row, no box per row.
   Section titles are 13 px semibold above the group.
4. Switches are macOS ones: 36 × 21, accent when on. Dropdowns are quiet pop-up buttons.
5. **About**: app icon 96 px centred, name 24 px semibold, "Version 0.2.0" under it. A group with Version, Build
   and Date, and Copy. A group with Logs and Settings Folder, GitHub, License and Third-Party Notices. No reset row.
6. "Reset this page" is a quiet button at the end of a page, not a card.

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
