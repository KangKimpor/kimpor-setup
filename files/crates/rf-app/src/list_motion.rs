//! A changed folder: the items that stay glide to their new places, the new ones fade in.
//!
//! The list itself is the new one from the first moment (clicks, keys and the selection see nothing of this); only where an item is drawn
//! differs until the motion is over. Items are known by their names, because a new listing renumbers them.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How long an item takes to its new place, and a new one to be there in full.
pub const DURATION: Duration = rf_ui::tokens::motion::STANDARD;

/// An item and where the list puts it (px, in the list's own coordinates).
pub type Seat = (Arc<str>, f32, f32);

/// How an item is drawn for the moment: moved by `dx`, `dy` and this strong.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pose {
    pub dx: f32,
    pub dy: f32,
    pub opacity: f32,
}

#[derive(Clone, Copy, Debug)]
struct Item {
    dx: f32,
    dy: f32,
    moved: Instant,
    /// When it came, for a new one.
    came: Option<Instant>,
}

impl Item {
    fn pose(&self, now: Instant) -> Pose {
        let fade = |from, to, since: Instant| rf_ui::motion::fade(from, to, now.saturating_duration_since(since), DURATION, true);
        Pose { dx: fade(self.dx, 0., self.moved), dy: fade(self.dy, 0., self.moved), opacity: self.came.map_or(1., |c| fade(0., 1., c)) }
    }

    fn over(&self, now: Instant) -> bool {
        let done = |since: Instant| now.saturating_duration_since(since) >= DURATION;
        done(self.moved) && self.came.is_none_or(done)
    }
}

#[derive(Default)]
pub struct ListMotion {
    items: HashMap<Arc<str>, Item>,
}

impl ListMotion {
    /// The listing changed from `old` to `new` (the items near the screen of each). `renamed`: an item's name until now and its new one.
    /// `reach`: the furthest an item comes from, so that one from far away does not race across the list. An item still on its way from
    /// the change before goes on from where it is.
    pub fn change(&mut self, old: &[Seat], new: &[Seat], renamed: Option<(&str, &str)>, reach: f32, now: Instant) {
        let before: HashMap<&str, (f32, f32)> = old.iter().map(|(n, x, y)| (&**n, (*x, *y))).collect();
        let mut items = HashMap::new();
        for (name, x, y) in new {
            let was = match renamed {
                Some((from, to)) if to == &**name && !before.contains_key(to) => from,
                _ => &**name,
            };
            let item = match before.get(was) {
                None => Item { dx: 0., dy: 0., moved: now, came: Some(now) },
                Some(&(old_x, old_y)) => {
                    let (last, came) = self.items.get(was).map_or((None, None), |i| (Some(i.pose(now)), i.came));
                    let (dx, dy) = last.map_or((0., 0.), |p| (p.dx, p.dy));
                    let (dx, dy) = ((old_x + dx - x).clamp(-reach, reach), (old_y + dy - y).clamp(-reach, reach));
                    Item { dx, dy, moved: now, came }
                }
            };
            if item.came.is_some() || item.dx.abs() > 0.5 || item.dy.abs() > 0.5 {
                items.insert(name.clone(), item);
            }
        }
        items.retain(|_, i| !i.over(now));
        self.items = items;
    }

    /// Everything is where it belongs (another folder, another layout).
    pub fn clear(&mut self) {
        self.items.clear();
    }

    /// Whether something still moves: a frame has to be asked for. Forgets what has arrived.
    pub fn running(&mut self, now: Instant) -> bool {
        self.items.retain(|_, i| !i.over(now));
        !self.items.is_empty()
    }

    /// How item `name` is drawn now; `None`: as the list puts it.
    pub fn pose(&self, name: &str, now: Instant) -> Option<Pose> {
        self.items.get(name).filter(|i| !i.over(now)).map(|i| i.pose(now))
    }
}

/// The one item that was renamed between two listings of the same length: exactly one name went and one came. Read from the names near the screen, so a
/// file that was replaced by another at the same moment counts as renamed too, which looks the same.
pub fn renamed<'a>(old: &'a [Seat], new: &'a [Seat]) -> Option<(&'a str, &'a str)> {
    let one_only_in = |a: &'a [Seat], b: &[Seat]| {
        let names: std::collections::HashSet<&str> = b.iter().map(|s| &*s.0).collect();
        let mut only = a.iter().map(|s| &*s.0).filter(|n| !names.contains(n));
        match (only.next(), only.next()) {
            (Some(n), None) => Some(n),
            _ => None,
        }
    };
    one_only_in(old, new).zip(one_only_in(new, old))
}

#[cfg(test)]
mod tests {
    use super::{DURATION, ListMotion, Pose, Seat, renamed};
    use std::time::Instant;

    const ROW: f32 = 28.0;

    fn rows(names: &[&str]) -> Vec<Seat> {
        names.iter().enumerate().map(|(i, n)| ((*n).into(), 0.0, i as f32 * ROW)).collect()
    }

    fn change(m: &mut ListMotion, old: &[&str], new: &[&str], now: Instant) {
        let (old, new) = (rows(old), rows(new));
        let same_length = old.len() == new.len();
        m.change(&old, &new, renamed(&old, &new).filter(|_| same_length), 1000.0, now);
    }

    #[test]
    fn a_new_item_fades_in_and_the_ones_below_make_room() {
        let (mut m, t) = (ListMotion::default(), Instant::now());
        change(&mut m, &["a", "c", "d"], &["a", "b", "c", "d"], t);
        assert_eq!(m.pose("a", t), None);
        assert_eq!(m.pose("b", t), Some(Pose { dx: 0., dy: 0., opacity: 0. }));
        assert_eq!(m.pose("c", t), Some(Pose { dx: 0., dy: -ROW, opacity: 1. }));
        let half = m.pose("d", t + DURATION / 2).unwrap();
        assert!(half.dy > -ROW && half.dy < 0.);
        assert!(m.running(t + DURATION / 2));
        assert_eq!(m.pose("d", t + DURATION), None);
        assert!(!m.running(t + DURATION));
    }

    #[test]
    fn a_deleted_item_leaves_a_gap_that_closes() {
        let (mut m, t) = (ListMotion::default(), Instant::now());
        change(&mut m, &["a", "b", "c", "d"], &["a", "d"], t);
        assert_eq!(m.pose("a", t), None);
        assert_eq!(m.pose("d", t).unwrap().dy, 2. * ROW);
        assert_eq!(m.pose("b", t), None);
    }

    #[test]
    fn a_renamed_item_moves_and_does_not_fade() {
        let (mut m, t) = (ListMotion::default(), Instant::now());
        change(&mut m, &["a", "b", "c"], &["b", "c", "z"], t);
        assert_eq!(m.pose("z", t), Some(Pose { dx: 0., dy: -2. * ROW, opacity: 1. }));
        // in place: nothing is seen of it at all
        let mut m = ListMotion::default();
        change(&mut m, &["a", "b"], &["a", "b2"], t);
        assert!(!m.running(t));
    }

    #[test]
    fn a_change_that_moves_nothing_asks_for_no_frame() {
        let (mut m, t) = (ListMotion::default(), Instant::now());
        change(&mut m, &["a", "b"], &["a", "b"], t);
        assert!(!m.running(t));
        change(&mut m, &["a", "b"], &["a"], t);
        assert!(!m.running(t), "the last one went");
    }

    #[test]
    fn a_second_change_goes_on_from_where_the_items_are() {
        let (mut m, t) = (ListMotion::default(), Instant::now());
        change(&mut m, &["b", "c"], &["a", "b", "c"], t);
        let mid = t + DURATION / 2;
        let (a, c) = (m.pose("a", mid).unwrap(), m.pose("c", mid).unwrap());
        change(&mut m, &["a", "b", "c"], &["a", "b", "bb", "c"], mid);
        assert_eq!(m.pose("a", mid).unwrap().opacity, a.opacity, "its fade goes on");
        assert!((m.pose("c", mid).unwrap().dy - (c.dy - ROW)).abs() < 1e-3);
    }

    #[test]
    fn an_item_from_far_away_does_not_race_across_the_list() {
        let (mut m, t) = (ListMotion::default(), Instant::now());
        m.change(&[("a".into(), 0., 9000.)], &[("a".into(), 0., 0.)], None, 300., t);
        assert_eq!(m.pose("a", t).unwrap().dy, 300.);
        m.clear();
        assert!(!m.running(t));
    }

    #[test]
    fn a_rename_is_one_name_for_one() {
        assert_eq!(renamed(&rows(&["a", "b"]), &rows(&["b", "c"])), Some(("a", "c")));
        assert_eq!(renamed(&rows(&["a", "b"]), &rows(&["a"])), None);
        assert_eq!(renamed(&rows(&["a", "b"]), &rows(&["c", "d"])), None);
        assert_eq!(renamed(&rows(&["a"]), &rows(&["a"])), None);
    }
}
