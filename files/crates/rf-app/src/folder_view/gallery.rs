//! Explorer's Gallery (`Location::Gallery`): every picture under the picture folders, newest first under month headers. It is
//! drawn by the Photos layout (`photos.rs`), so selecting, the keyboard, the context menu and the thumbnails are the file
//! list's own; this file finds the pictures and groups them.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Instant;

use futures::StreamExt;
use futures::channel::mpsc;
use gpui::Context;
use rf_core::folder_template::{group_gallery_entries, is_gallery_media};
use rf_core::{Entry, Location, SortDir, SortKey, SortSpec, SortThen};

use super::{FolderView, GroupBy, MONTHS, Msg, Narrow, Row, View};
use crate::layouts::FolderLayout;
use crate::t;

/// How far under a picture folder the pictures are looked for (the folder itself is the first level).
const DEPTH: usize = 5;
/// The most pictures shown, so that a huge photo library still opens quickly.
const MOST: usize = 5_000;

/// The Gallery's own layout: large pictures by month, newest first. `now` gives the sizes.
pub(super) fn layout(now: FolderLayout) -> FolderLayout {
    FolderLayout {
        view: 5,
        sort: SortKey::Modified,
        desc: true,
        dirs_first: false,
        files_first: false,
        group: GroupBy::Month.index(),
        then: SortThen::NONE,
        sort_property: None,
        group_property: None,
        photo_group_off: false,
        ..now
    }
}

/// The folders the Gallery reads: Pictures with its Camera Roll, Screenshots and Saved Pictures, wherever those are. One that is
/// inside another is left to the walk of the outer one, so no picture comes twice.
fn roots() -> Vec<PathBuf> {
    let mut all = Vec::new();
    if let Some(pictures) = rf_win::known::KnownFolder::Pictures.path() {
        all.extend(["Camera Roll", "Screenshots", "Saved Pictures"].map(|name| pictures.join(name)));
        all.push(pictures);
    }
    // (the user may have moved it)
    #[cfg(windows)]
    all.extend(rf_win::known::screenshots_folder());
    all.retain(|p| p.is_dir());
    outermost(all)
}

/// `dirs` without the ones that are inside, or are, another of them.
fn outermost(mut dirs: Vec<PathBuf>) -> Vec<PathBuf> {
    // (Windows paths differ in case without being different folders)
    let key = |p: &Path| {
        let p = p.to_string_lossy().into_owned();
        PathBuf::from(if cfg!(windows) { p.to_lowercase() } else { p })
    };
    dirs.sort_by_key(|p| key(p).components().count());
    let mut out: Vec<PathBuf> = Vec::new();
    for d in dirs {
        if !out.iter().any(|o| key(&d).starts_with(key(o))) {
            out.push(d);
        }
    }
    out
}

/// Reads `roots` level by level and keeps the newest `MOST` pictures by modified time so deep or large folders never drop recent photos.
fn scan(roots: Vec<PathBuf>, hidden: bool, cancelled: &dyn Fn() -> bool, found: &mut dyn FnMut(Vec<Entry>, Vec<Arc<Path>>)) -> usize {
    use std::cmp::Reverse;
    use std::collections::BinaryHeap;

    let mut level = roots;
    let mut kept: Vec<Option<(Entry, Arc<Path>)>> = Vec::new();
    // Min-heap of `(modified_ms, slot)` so the oldest retained photo is evicted once we exceed `MOST`.
    let mut heap: BinaryHeap<Reverse<(i64, usize)>> = BinaryHeap::new();
    for _ in 0..DEPTH {
        let mut deeper = Vec::new();
        for dir in level {
            if cancelled() {
                break;
            }
            let parent: Arc<Path> = dir.clone().into();
            // (a folder that cannot be read is left out: the others still show)
            let _ = rf_win::list_dir(&dir, 512, cancelled, &mut |batch| {
                for e in batch {
                    if e.is_dir() {
                        // links are not followed: they may lead anywhere, and in a circle
                        if !e.link && (hidden || !(e.is_hidden() || e.is_system() || e.name.starts_with('.'))) {
                            deeper.push(dir.join(&*e.name));
                        }
                    } else if is_gallery_media(&e) {
                        if heap.len() < MOST {
                            let slot = kept.len();
                            heap.push(Reverse((e.modified_ms, slot)));
                            kept.push(Some((e, parent.clone())));
                        } else if let Some(&Reverse((oldest_ms, slot))) = heap.peek()
                            && e.modified_ms > oldest_ms
                        {
                            heap.pop();
                            let modified_ms = e.modified_ms;
                            kept[slot] = Some((e, parent.clone()));
                            heap.push(Reverse((modified_ms, slot)));
                        }
                    }
                }
            });
        }
        if cancelled() {
            break;
        }
        level = deeper;
    }
    let mut pictures: Vec<Entry> = Vec::with_capacity(heap.len());
    let mut parents: Vec<Arc<Path>> = Vec::with_capacity(heap.len());
    for item in kept.into_iter().flatten() {
        pictures.push(item.0);
        parents.push(item.1);
    }
    let total = pictures.len();
    if total > 0 && !cancelled() {
        found(pictures, parents);
    }
    total
}

/// A month header: "Aralık 2026".
fn month_label(year: i32, month: u32) -> String {
    match month.checked_sub(1).and_then(|m| MONTHS.get(m as usize)) {
        Some(name) => format!("{} {year}", crate::i18n::t(name)),
        None => t!("Bilinmiyor").to_string(),
    }
}

/// The view of the Gallery's months: what `narrow` lets through, grouped by `group_gallery_entries`.
pub(super) fn view(entries: &[Entry], narrow: Narrow, sort: SortSpec, then: SortThen) -> View {
    // (kept in the view for a later change of sort or grouping, as every view's is)
    let mut sorted: Vec<u32> = (0..entries.len() as u32).collect();
    sort.sort_indices_then(&then, entries, &mut sorted);
    let mut shown = vec![false; entries.len()];
    for i in narrow.indices(entries, &sorted) {
        shown[i as usize] = true;
    }
    let (mut visible, mut rows, mut row_of_vi) = (Vec::new(), Vec::new(), Vec::new());
    for group in group_gallery_entries(entries) {
        let items: Vec<usize> = group.items.into_iter().filter(|&i| shown[i]).collect();
        if items.is_empty() {
            continue;
        }
        rows.push(Row::Header(month_label(group.year, group.month).into(), items.len()));
        for i in items {
            row_of_vi.push(rows.len());
            rows.push(Row::Item(visible.len()));
            visible.push(i as u32);
        }
    }
    View { visible, sorted: Arc::new(sorted), rows, row_of_vi, spec: (narrow, sort, GroupBy::Month, then), len: entries.len() }
}

impl FolderView {
    /// The Gallery as it opens: by month, newest first. Another sort or grouping chosen in it is shown as in any list.
    pub(super) fn gallery_months(&self) -> bool {
        matches!(self.location(), Location::Gallery) && self.group == GroupBy::Month && self.sort.key == SortKey::Modified && self.sort.dir == SortDir::Desc
    }

    /// Looks for the pictures off the UI thread; leaving the Gallery stops the walk.
    pub(super) fn load_gallery(&mut self, cx: &mut Context<Self>) {
        self.loading = true;
        self.load_started = Instant::now();
        let generation = self.generation;
        let cancel = self.cancel.clone();
        let hidden = self.filter.show_hidden;
        let (tx, mut rx) = mpsc::unbounded::<Msg>();
        std::thread::Builder::new()
            .name("rf-gallery".into())
            .spawn(move || {
                let n = scan(roots(), hidden, &|| cancel.load(Ordering::Relaxed), &mut |es, ps| {
                    let _ = tx.unbounded_send(Msg::Hits(es, ps));
                });
                let _ = tx.unbounded_send(Msg::Done(Ok(n)));
            })
            .ok();
        self._load_task = Some(cx.spawn(async move |this, cx| {
            while let Some(first) = rx.next().await {
                let mut msgs = vec![first];
                while let Ok(m) = rx.try_recv() {
                    msgs.push(m);
                }
                if this.update(cx, |v, cx| v.apply(generation, msgs, cx)).is_err() {
                    break;
                }
            }
        }));
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rf_core::EntryKind;

    #[test]
    fn a_folder_inside_another_is_not_read_twice() {
        let dirs = ["/p/Pictures/Screenshots", "/p/Pictures", "/elsewhere/Shots", "/p/Pictures"];
        let out = outermost(dirs.iter().map(PathBuf::from).collect());
        assert_eq!(out.len(), 2);
        assert!(out.contains(&PathBuf::from("/p/Pictures")) && out.contains(&PathBuf::from("/elsewhere/Shots")));
    }

    #[test]
    fn the_months_hold_only_the_pictures_shown() {
        let month = 31 * 24 * 3_600_000_i64;
        let file = |name: &str, modified: i64| Entry::new(name, EntryKind::File, 1, modified, 0, 0);
        let entries = [file("old.jpg", 100 * month), file("notes.txt", 112 * month), file("new.png", 112 * month), file("no-date.gif", 0)];
        let sort = SortSpec { key: SortKey::Modified, dir: SortDir::Desc, ..Default::default() };
        let v = view(&entries, Narrow::default(), sort, SortThen::NONE);
        assert_eq!(v.visible, [2, 0, 3]);
        assert_eq!(v.rows.iter().filter(|r| matches!(r, Row::Header(..))).count(), 3);
        assert_eq!(v.row_of_vi, [1, 3, 5]);
    }

    #[test]
    fn the_walk_stops_at_its_depth() {
        let root = std::env::temp_dir().join(format!("rf-gallery-{}", std::process::id()));
        let deep = root.join("1/2/3/4/5");
        std::fs::create_dir_all(&deep).unwrap();
        std::fs::write(root.join("a.jpg"), b"x").unwrap();
        std::fs::write(root.join("1/2/3/4/b.jpg"), b"x").unwrap();
        std::fs::write(deep.join("c.jpg"), b"x").unwrap();
        let mut names = Vec::new();
        let n = scan(vec![root.clone()], false, &|| false, &mut |es, ps| {
            assert_eq!(es.len(), ps.len());
            names.extend(es.iter().map(|e| e.name.to_string()));
        });
        std::fs::remove_dir_all(&root).ok();
        assert_eq!((n, names), (2, vec!["a.jpg".to_string(), "b.jpg".to_string()]));
    }
}
