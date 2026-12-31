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

Still to try on Windows: Escape while a tab is dragged, a tab dragged into another window, the pill under the pointer beside the gap, the
Columns view, the Explorer look, right-to-left, and how smooth it is on a real graphics card.
