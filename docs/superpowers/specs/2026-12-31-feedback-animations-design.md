# Feedback animations

**Why.** Files should answer at once and show what happened: a press is seen when it is made, a dragged tab shows where it will land, and a
file that comes, goes or changes places does not make the list jump. Approved on 2026-12-31 with the updates and the taskbar.

## What the user sees

- **Press.** The buttons of the Finder toolbar, the tab row and the vertical tab column get a fill of their own while they are held. Until
  now a held toolbar button looked the same as a hovered one.
- **Tabs.** While a tab is dragged along its own row, the tabs between its place and the pointer slide aside and leave a gap where it would
  land. The dragged tab waits in the gap, faint. Letting go puts it there without a jump; Escape or leaving the row slides everything back.
- **Files.** When the open folder changes (a drop, a copy, a deletion, a rename), items that stay glide to their new places and new items
  fade in. A deleted item goes at once and the others close the gap.

## Rules

- 120 ms for presses and tabs, 180 ms for files; ease-out, no bounce. `rf_ui::tokens::motion` and `rf_ui::motion::fade`.
- With animations off (Settings, or Windows' own switch) everything is at its end at once. The gap for a dragged tab still opens.
- Opening a folder, sorting, filtering and scrolling do not play it: only a change on the disk of the folder that is shown.
- A change in a folder of 100,000 files costs the same as in one of 100: only items near the screen are looked at.
- Frames are asked for only while something moves.

## Approaches

1. **Offsets at drawing time (chosen).** The tab order and the list are the real ones at every moment; only where an item is drawn differs
   for a moment. Clicks, keys, selection and the tab drag's index stay right.
2. Reordering the tabs for real during the drag: the drag carries the tab's index, and the release outside the window, Escape and the
   snapping into other windows all read it. Many places to get wrong for the same look.
3. A layout animation inside the UI library: it is upstream's code, and every list would pay for it.

## Not in it

The dock (it is replaced next), the Photos layout, grouped tiles and the List filled by columns (items there appear as before), a fade-out of
deleted items, a new setting.
