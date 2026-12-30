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

## Tokens (Finder look): glass over the blurred desktop

The user's references (30 December): a glass window, quiet two-tone icons, outlined pills, dated sections, periwinkle folders.

| | Dark | Light |
| --- | --- | --- |
| Window material | blurred desktop (Acrylic), by default | the same |
| Content wash | #222223 at 78 % | #F2F4F6 at 76 % |
| Sidebar wash | #121212 at 80 % | #ECF1F5 at 66 % |
| Text / secondary / tertiary | white 92 / 62 / 45 % | black 86 / 60 / 50 % |
| Hairline | white 10 % | black 10 % |
| Glass edge (window, sidebar, pills, capsules) | white 20 % | white 85 % |
| Pill fill (selected, hovered) | white 4.5 % | white 42 % |
| Capsule fill (toolbar controls) | white 5 % | white 38 % |
| Selected segment | white 16 % | white 85 % |
| Track of a switch that is off | white 16 % | black 15 % |
| Accent | #0A84FF | #007AFF |
| Item counts | #7F9DFF | #3458C8 |
| Settings group | white 5 %, glass edge at half strength | white 45 % |

Radius: sidebar rows and list rows 9, grid tiles 12, groups 12, toolbar capsules fully round. The user's accent colour and
themes still win. Text must stay readable over a white and over a black wallpaper: raise a wash before lowering a text colour.
Without transparency effects, with the Black theme or when the system gives no blur, the washes become opaque.

## A. File window

1. **Sidebar** runs the full height of the window, from the top edge, with a glass edge at its right. Width 220. Its toggle is in
   its top right, 56 px stay free above the first heading. Sections *Favourites* (pins), *Locations* (home, drives, cloud, network, Recycle Bin) and
   *Tags* when there are any. Headings 11.5 px, regular weight, tertiary. Rows 32 high, medium weight, 18 px two-tone icons in the
   text colour (`glass-assets/sidebar`), never coloured. The selected row is an outlined glass pill. No pin glyphs, dividers or
   accent bar. The folder tree is off by default. Settings is the last row.
2. **One toolbar**, 56 high, instead of three rows: back and forward in one capsule with a hairline between, the folder's name (16 px
   semibold), then on the right a capsule with the views (icons, list, columns, gallery), a round "more" button with everything
   else the command bar had (new, cut, copy, paste, rename, delete, share, tags, sort, group, filter, preview, terminal…), a round
   search button that opens into a field, the Windows caption buttons in the corner. Empty toolbar space drags the window.
   When narrow, the views move into "more".
3. **Tabs** show only with two or more tabs; one tab is just the folder's name in the toolbar. The tab bar is a row of 42 under the
   toolbar: one capsule track (32 high, capsule fill, hairline edge) across the content, a round "+" button of 32 at its right.
   The tabs share the track equally, each a capsule inside it (28 high): the selected one has the selected-segment fill, the
   glass edge and semibold text, a hovered one the pill fill, a hairline stands between two plain ones. Names 12.5 px, centred
   in the tab, **no folder icon and no terminal button** (both stay in the menus). The close button is at the left end, 18 px round, on
   the selected and the hovered tab only; its room is taken from the name only then, and a name that fits never moves.
   Pinned tabs keep their icon, in the two-tone set. Ctrl+T and "more" open a tab.
4. **One bottom bar**, 30 high: the path left ("Local Disk (C:) › Users › Por"), clickable, drop targets as the crumbs were; "12 items,
   94.6 GB available" right. Ctrl+L, Alt+D and a click on the folder's name open the address field for typing.
5. **Icon view** is the default. Tiles 112 wide: icon 68, name (medium), under a folder's name its number of items ("14 items").
   Counting happens in the background, for visible folders only, is cached until the folder changes, and never on network, cloud or
   removable places. Hover and selection are the outlined glass pill; a hovered folder opens (`folder-open.svg`), its paper
   sliding up in about 160 ms, at once with animations off. The selection has a stronger fill (accent at 22 %) than hover, so the two
   are told apart. **Downloads is grouped by date** (Today, Yesterday, Previous 7 Days, Previous 30 Days, then months), other
   folders are not, unless the user groups them. A section title is 13.5 px semibold, secondary, with a hairline under it, no box.
6. **List view**: headers 11 px, rows 30, no stripes, hover and selection as in 5. Size shows "--" for a folder instead of
   "Calculate size" (still in the context menu). No outer card: content meets the window's edges.
   **Folder icons** are `glass-assets/folder.svg` for plain folders in every view. Folders with their own icon keep it.
7. The **preview pane** is off by default.
8. **Existing installs** get the new look once, through a marker in `Settings::migrate`: Explorer look off, tree
   off, preview off, icon view, Acrylic. A later choice by the user stays.

## B. Settings

1. A Settings tab replaces the file sidebar: only one sidebar is on the screen. It has the search field, then the
   categories: 28 high, with 20 px full-colour icons (`rf-app/assets/settings`: solid white glyph on a gradient tile), the
   selected row an outlined glass pill as in the file window.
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
