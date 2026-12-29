//! Per-tab back/forward navigation history.

use crate::model::Location;

const MAX_HISTORY: usize = 128;

#[derive(Clone, Debug)]
pub struct History {
    entries: Vec<Location>,
    index: usize,
}

impl History {
    pub fn new(initial: Location) -> Self {
        Self {
            entries: vec![initial],
            index: 0,
        }
    }

    #[cfg(test)]
    pub fn current(&self) -> &Location {
        &self.entries[self.index]
    }

    pub fn can_back(&self) -> bool {
        self.index > 0
    }

    pub fn can_forward(&self) -> bool {
        self.index + 1 < self.entries.len()
    }

    /// Pushes a new location, discarding any forward entries if we were in the middle.
    /// Navigating to the already-current location is a no-op.
    pub fn push(&mut self, loc: Location) {
        if self.entries[self.index] == loc {
            return;
        }
        self.entries.truncate(self.index + 1);
        self.entries.push(loc);
        if self.entries.len() > MAX_HISTORY {
            self.entries.remove(0);
        }
        self.index = self.entries.len() - 1;
    }

    pub fn back(&mut self) -> Option<&Location> {
        if self.can_back() {
            self.index -= 1;
            Some(&self.entries[self.index])
        } else {
            None
        }
    }

    pub fn forward(&mut self) -> Option<&Location> {
        if self.can_forward() {
            self.index += 1;
            Some(&self.entries[self.index])
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn back_forward_and_branch_truncation() {
        let mut h = History::new(Location::Home);
        let a = Location::Path(PathBuf::from(r"C:\A"));
        let b = Location::Path(PathBuf::from(r"C:\B"));
        let c = Location::Path(PathBuf::from(r"C:\C"));

        assert!(!h.can_back());
        assert!(!h.can_forward());

        h.push(a.clone());
        h.push(b.clone());
        h.push(b.clone()); // duplicate is ignored
        assert_eq!(h.current(), &b);
        assert!(h.can_back());
        assert!(!h.can_forward());

        assert_eq!(h.back(), Some(&a));
        assert!(h.can_forward());
        assert_eq!(h.back(), Some(&Location::Home));
        assert_eq!(h.back(), None);

        assert_eq!(h.forward(), Some(&a));
        h.push(c.clone()); // truncates B
        assert!(!h.can_forward());
        assert_eq!(h.current(), &c);
        assert_eq!(h.back(), Some(&a));
    }
}
