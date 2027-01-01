# Feedback Animations Implementation Plan

**Goal:** Presses, dragged tabs and changing files answer with short motions.

**Spec:** `docs/superpowers/specs/2026-12-31-feedback-animations-design.md`

## Tasks

- [x] **1. `rf-app/src/tab_slide.rs`** (pure): `target_slot` (where the dragged tab would land, from the pointer), `offsets` (how far each tab
  stands from its place). Tests: both directions, pinned tabs, different widths, offsets equal the layout after the move.
- [x] **2. Tabs in `workspace.rs`:** the strip and the column follow a `TabDrag`, tabs are drawn with their offset, every drop uses the slot
  shown, the drop marker goes.
- [x] **3. `rf-app/src/list_motion.rs`** (pure): `ListMotion::change(old, new, ...)`, `at(name)`, `running`. Tests: insert, delete, move,
  rename, a second change in mid-motion, animations off.
- [x] **4. Files in `folder_view.rs`:** `swap_in` records the change, Details, Columns and ungrouped tiles draw it.
- [x] **5. Press fill:** `Palette::finder_control_pressed`, used where hover and press were the same.
- [x] **6. Checks:** the test suite, and the program on a screen if it runs here.

## Tried on 2026-12-31

On Linux (the upstream code has a Linux version; four small fill-ins outside the project made this one build): the interface tests, and the
real window for tabs in the row and in the column, Details, icon view, presses in light and dark, and animations off.

## Tried on Windows on 2027-01-01

With the real pointer: tabs in the row, the column and right-to-left, Escape during a drag, leaving the row, a tab dragged into another
window (shown there, Escape, dropped), and the tab under the pointer beside its gap. Columns, Icons and Details when files come, go and
change their names, and the same with animations off.

- The path tip after a drop is no fault: a tab gives way once the pointer is past the middle of its neighbour, so after a drop short of
  that the pointer rests on the neighbour, whose tip comes as always.
- Found and fixed, in 0.3.0 too: after a drop the tab that came to stand where the drag began looked hovered until the pointer moved.

Not tried: the Explorer look (no switch for it in Settings).
