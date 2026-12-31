//! A tab dragged along its own row: where it would land, and how far the other tabs stand aside for it meanwhile.
//!
//! WHY OFFSETS and not a reordering while the drag runs: the drag carries the tab's index, and the release outside the window, Escape and
//! the snapping into another window all read it. The tabs keep their order until the drop; only where they are drawn differs. The
//! offsets are exactly the difference to the order after the drop, so nothing jumps when it happens.
//!
//! All lengths run along the row (from its leading edge, so a mirrored window needs nothing special) or down the column.

/// How far each tab is drawn from its own place while tab `from` would land at `slot`. `sizes`: the tabs' widths in their real order.
pub fn offsets(sizes: &[f32], gap: f32, from: usize, slot: usize) -> Vec<f32> {
    let mut out = vec![0.0; sizes.len()];
    if from >= sizes.len() || slot >= sizes.len() {
        return out;
    }
    let step = sizes[from] + gap;
    if slot > from {
        for i in from + 1..=slot {
            out[i] = -step;
            out[from] += sizes[i] + gap;
        }
    } else {
        for i in slot..from {
            out[i] = step;
            out[from] -= sizes[i] + gap;
        }
    }
    out
}

/// Where tab `from` would land with the pointer at `at`, having stood at `slot` until now. `start` is the row's beginning (its scroll taken
/// in), `pinned` how many tabs are pinned: those stand first and a tab never leaves its own side.
///
/// A neighbour gives way once the pointer passes the middle of where it is drawn NOW. Tabs of different widths would otherwise jump to
/// and fro under a pointer that does not move.
pub fn target_slot(at: f32, start: f32, sizes: &[f32], gap: f32, from: usize, slot: usize, pinned: usize) -> usize {
    let n = sizes.len();
    if from >= n {
        return from;
    }
    let pinned = pinned.min(n);
    let (first, last) = if from < pinned { (0, pinned - 1) } else { (pinned, n - 1) };
    let mut slot = slot.clamp(first, last);
    // the row as it is drawn: the dragged tab at `slot`, the others in their order
    let mut order: Vec<usize> = (0..n).filter(|&i| i != from).collect();
    order.insert(slot, from);
    let middle = |order: &[usize], k: usize| start + order[..k].iter().map(|&i| sizes[i] + gap).sum::<f32>() + sizes[order[k]] * 0.5;
    while slot > first && at < middle(&order, slot - 1) {
        order.swap(slot, slot - 1);
        slot -= 1;
    }
    while slot < last && at > middle(&order, slot + 1) {
        order.swap(slot, slot + 1);
        slot += 1;
    }
    slot
}

#[cfg(test)]
mod tests {
    use super::{offsets, target_slot};

    const GAP: f32 = 4.0;

    /// Where each tab is drawn, by its real index.
    fn places(sizes: &[f32], order: &[usize]) -> Vec<f32> {
        let mut out = vec![0.0; sizes.len()];
        let mut x = 0.0;
        for &i in order {
            out[i] = x;
            x += sizes[i] + GAP;
        }
        out
    }

    #[test]
    fn the_tabs_are_drawn_where_the_drop_will_put_them() {
        let sizes = [100.0, 60.0, 220.0, 140.0];
        let home = places(&sizes, &[0, 1, 2, 3]);
        for from in 0..4 {
            for slot in 0..4 {
                let mut order: Vec<usize> = (0..4).collect();
                let tab = order.remove(from);
                order.insert(slot, tab);
                let after = places(&sizes, &order);
                for (i, off) in offsets(&sizes, GAP, from, slot).into_iter().enumerate() {
                    assert!((home[i] + off - after[i]).abs() < 1e-3, "tab {i}, {from} to {slot}");
                }
            }
        }
    }

    #[test]
    fn a_wrong_index_moves_nothing() {
        assert_eq!(offsets(&[10.0, 10.0], GAP, 5, 0), vec![0.0, 0.0]);
        assert_eq!(offsets(&[10.0, 10.0], GAP, 0, 5), vec![0.0, 0.0]);
        assert_eq!(offsets(&[], GAP, 0, 0), Vec::<f32>::new());
        assert_eq!(target_slot(50.0, 0.0, &[], GAP, 0, 0, 0), 0);
    }

    #[test]
    fn a_neighbour_gives_way_at_its_middle() {
        let sizes = [100.0; 4];
        // tab 1 stands at 104..204, tab 2 at 208..308
        assert_eq!(target_slot(154.0, 0.0, &sizes, GAP, 1, 1, 0), 1);
        assert_eq!(target_slot(257.0, 0.0, &sizes, GAP, 1, 1, 0), 1);
        assert_eq!(target_slot(259.0, 0.0, &sizes, GAP, 1, 1, 0), 2);
        assert_eq!(target_slot(49.0, 0.0, &sizes, GAP, 1, 1, 0), 0);
        // one fast move passes several
        assert_eq!(target_slot(900.0, 0.0, &sizes, GAP, 0, 0, 0), 3);
        assert_eq!(target_slot(-50.0, 0.0, &sizes, GAP, 3, 3, 0), 0);
        // a row that starts further in, or is scrolled
        assert_eq!(target_slot(259.0, 240.0, &sizes, GAP, 1, 1, 0), 0);
    }

    #[test]
    fn a_resting_pointer_never_makes_tabs_jump_to_and_fro() {
        let sizes = [60.0, 220.0, 90.0, 150.0];
        for from in 0..4 {
            for start in 0..4 {
                for at in (0..560).step_by(3) {
                    let once = target_slot(at as f32, 0.0, &sizes, GAP, from, start, 0);
                    assert_eq!(target_slot(at as f32, 0.0, &sizes, GAP, from, once, 0), once, "tab {from}, pointer {at}");
                }
            }
        }
    }

    #[test]
    fn pinned_tabs_and_the_others_stay_on_their_own_side() {
        let sizes = [40.0, 40.0, 120.0, 120.0];
        assert_eq!(target_slot(0.0, 0.0, &sizes, GAP, 3, 3, 2), 2);
        assert_eq!(target_slot(900.0, 0.0, &sizes, GAP, 0, 0, 2), 1);
        assert_eq!(target_slot(0.0, 0.0, &sizes, GAP, 1, 1, 2), 0);
    }
}
