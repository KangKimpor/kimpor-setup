//! File list selection state machine: click, Ctrl, Shift range, rubber band, keyboard, type-ahead.

use std::collections::BTreeSet;

#[derive(Clone, Debug, Default)]
pub struct Selection {
    selected: BTreeSet<usize>,
    pub anchor: Option<usize>,
    pub focus: Option<usize>,
    /// Snapshot before rubber-band drag began (for Ctrl+drag additive selection).
    rubber_base: BTreeSet<usize>,
}

impl Selection {
    pub fn clear(&mut self) {
        self.selected.clear();
        self.anchor = None;
        self.focus = None;
    }

    pub fn is_selected(&self, idx: usize) -> bool {
        self.selected.contains(&idx)
    }

    pub fn count(&self) -> usize {
        self.selected.len()
    }

    pub fn is_empty(&self) -> bool {
        self.selected.is_empty()
    }

    pub fn indices(&self) -> impl Iterator<Item = usize> + '_ {
        self.selected.iter().copied()
    }

    pub fn first_selected(&self) -> Option<usize> {
        self.selected.iter().next().copied()
    }

    /// Plain click, Ctrl+click, or Shift+click on `idx`.
    pub fn click(&mut self, idx: usize, ctrl: bool, shift: bool, total: usize) {
        if idx >= total {
            return;
        }
        if shift {
            let anchor = self.anchor.unwrap_or(idx).min(total - 1);
            if !ctrl {
                self.selected.clear();
            }
            let (lo, hi) = if anchor <= idx { (anchor, idx) } else { (idx, anchor) };
            for i in lo..=hi {
                self.selected.insert(i);
            }
            self.focus = Some(idx);
            if self.anchor.is_none() {
                self.anchor = Some(anchor);
            }
        } else if ctrl {
            if !self.selected.remove(&idx) {
                self.selected.insert(idx);
            }
            self.anchor = Some(idx);
            self.focus = Some(idx);
        } else {
            self.selected.clear();
            self.selected.insert(idx);
            self.anchor = Some(idx);
            self.focus = Some(idx);
        }
    }

    /// Right-click behavior: if `idx` is already selected, keep multi-selection intact;
    /// otherwise select only `idx`.
    pub fn right_click(&mut self, idx: usize, total: usize) {
        if idx >= total {
            return;
        }
        if !self.selected.contains(&idx) {
            self.selected.clear();
            self.selected.insert(idx);
            self.anchor = Some(idx);
        }
        self.focus = Some(idx);
    }

    pub fn select_all(&mut self, total: usize) {
        self.selected.clear();
        for i in 0..total {
            self.selected.insert(i);
        }
        if total > 0 && self.focus.is_none() {
            self.focus = Some(0);
            self.anchor = Some(0);
        }
    }

    pub fn invert(&mut self, total: usize) {
        let mut next = BTreeSet::new();
        for i in 0..total {
            if !self.selected.contains(&i) {
                next.insert(i);
            }
        }
        self.selected = next;
    }

    /// Keyboard focus movement (`delta` steps, or jump to `target`).
    pub fn move_to(&mut self, target: usize, total: usize, ctrl: bool, shift: bool) {
        if total == 0 {
            self.clear();
            return;
        }
        let idx = target.min(total - 1);
        if shift {
            let anchor = self.anchor.or(self.focus).unwrap_or(0).min(total - 1);
            self.anchor = Some(anchor);
            self.selected.clear();
            let (lo, hi) = if anchor <= idx { (anchor, idx) } else { (idx, anchor) };
            for i in lo..=hi {
                self.selected.insert(i);
            }
            self.focus = Some(idx);
        } else if ctrl {
            self.focus = Some(idx);
            self.anchor = Some(idx);
        } else {
            self.selected.clear();
            self.selected.insert(idx);
            self.anchor = Some(idx);
            self.focus = Some(idx);
        }
    }

    pub fn toggle_focus(&mut self, total: usize) {
        if let Some(f) = self.focus.filter(|&i| i < total) {
            if !self.selected.remove(&f) {
                self.selected.insert(f);
            }
            self.anchor = Some(f);
        }
    }

    /// Starts a rubber-band (marquee) selection.
    pub fn begin_rubber_band(&mut self, additive: bool) {
        if additive {
            self.rubber_base = self.selected.clone();
        } else {
            self.rubber_base.clear();
            self.selected.clear();
        }
    }

    /// Updates selection to match the set of items currently intersecting the rubber-band rect.
    pub fn update_rubber_band(&mut self, hits: &[usize], toggle_additive: bool) {
        self.selected = self.rubber_base.clone();
        for &idx in hits {
            if toggle_additive && self.rubber_base.contains(&idx) {
                self.selected.remove(&idx);
            } else {
                self.selected.insert(idx);
            }
        }
        if let Some(&last) = hits.last() {
            self.focus = Some(last);
            if self.anchor.is_none() {
                self.anchor = Some(last);
            }
        }
    }

    /// Finds the next item whose name starts with `prefix` (case-insensitive),
    /// starting after `focus` when typing a single repeated character, or from `focus` otherwise.
    pub fn find_type_ahead<F>(&self, prefix: &str, total: usize, name_at: F) -> Option<usize>
    where
        F: Fn(usize) -> String,
    {
        if prefix.is_empty() || total == 0 {
            return None;
        }
        let needle = prefix.to_lowercase();
        let start = match self.focus {
            Some(f) if needle.chars().count() == 1 => (f + 1) % total,
            Some(f) => f % total,
            None => 0,
        };
        for offset in 0..total {
            let idx = (start + offset) % total;
            if name_at(idx).to_lowercase().starts_with(&needle) {
                return Some(idx);
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn click_ctrl_and_shift_ranges() {
        let mut s = Selection::default();
        s.click(2, false, false, 10);
        assert_eq!(s.indices().collect::<Vec<_>>(), vec![2]);

        s.click(5, false, true, 10);
        assert_eq!(s.indices().collect::<Vec<_>>(), vec![2, 3, 4, 5]);

        s.click(3, true, false, 10);
        assert_eq!(s.indices().collect::<Vec<_>>(), vec![2, 4, 5]);

        s.click(8, true, false, 10);
        assert_eq!(s.indices().collect::<Vec<_>>(), vec![2, 4, 5, 8]);

        // Shift-click backwards from anchor 8 to 6
        s.click(6, false, true, 10);
        assert_eq!(s.indices().collect::<Vec<_>>(), vec![6, 7, 8]);
    }

    #[test]
    fn rubber_band_and_type_ahead() {
        let mut s = Selection::default();
        s.click(1, false, false, 5);
        s.begin_rubber_band(true);
        s.update_rubber_band(&[1, 3, 4], true);
        assert_eq!(s.indices().collect::<Vec<_>>(), vec![3, 4]);

        let names = ["Alpha", "Beta", "Gamma", "Delta", "Echo"];
        s.click(0, false, false, names.len());
        let hit = s.find_type_ahead("ga", names.len(), |i| names[i].to_string());
        assert_eq!(hit, Some(2));
    }
}
