//! Per-tab state (location, history, entries, drives, selection, sort/group/view, search, watcher).
//! Fixes #16 (identity-only selection preservation across refreshes), #17 (clears stale folder
//! items on navigation and separates visible lists), #24 (visual order for grouped navigation),
//! #25 (O(batch) search batch append), E2 (reconciles refreshes against latest selection instead
//! of rolling back user selection changes), and E3 (directory + identity scoped `PendingSelect`,
//! cleared on navigation).

use crate::address::{build_breadcrumbs, Breadcrumb};
use crate::file_ops::{query_file_identity, FileIdentity};
use crate::history::History;
use crate::model::{
    strip_verbatim_prefix, ColumnDef, DriveInfo, FileEntry, GroupBy, Location, SortColumn,
    SortOrder, ViewMode,
};
use crate::selection::Selection;
use crate::sort::{build_display_items, sort_entries, DisplayItem};
use crate::watcher::DirWatcher;
use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Scoped post-load selection / inline-rename request (fixes E3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingSelect {
    pub name: String,
    /// When `Some`, only applies if the tab is still viewing this exact folder.
    pub expected_dir: Option<PathBuf>,
    /// When `Some`, only selects/renames if the matched entry's on-disk `FileIdentity` matches.
    pub expected_identity: Option<FileIdentity>,
    pub start_rename: bool,
}

impl PendingSelect {
    pub fn by_name(name: String) -> Self {
        Self {
            name,
            expected_dir: None,
            expected_identity: None,
            start_rename: false,
        }
    }
}

pub struct Tab {
    pub id: u64,
    pub location: Location,
    pub history: History,
    pub breadcrumbs: Vec<Breadcrumb>,
    pub view_mode: ViewMode,
    pub sort_col: SortColumn,
    pub sort_order: SortOrder,
    pub group_by: GroupBy,
    pub columns: Vec<ColumnDef>,

    pub entries: Vec<FileEntry>,
    pub display: Vec<DisplayItem>,
    pub drives: Vec<DriveInfo>,
    pub portable_devices: Vec<FileEntry>,
    pub recent_items: Vec<FileEntry>,

    pub selection: Selection,
    /// When true, the next `apply_loaded_entries` reconciles against the LATEST selection
    /// at apply time by item identity key (fixes #16 AND E2).
    keep_selection_on_load: bool,
    /// Set when a directory change notification arrives while an inline rename is active (fixes E1).
    pub deferred_refresh: bool,

    pub scroll_y: f32,
    pub loading: bool,
    pub error_message: Option<String>,
    pub status_hint: Option<String>,

    pub search_query: String,
    pub searching: bool,
    pub pending_select: Option<PendingSelect>,

    pub load_gen: u64,
    pub cancel_token: Arc<AtomicBool>,
    pub watcher: Option<DirWatcher>,
}

impl Tab {
    pub fn new(id: u64, initial: Location, default_view: ViewMode) -> Self {
        let breadcrumbs = build_breadcrumbs(&initial);
        Self {
            id,
            history: History::new(initial.clone()),
            location: initial,
            breadcrumbs,
            view_mode: default_view,
            sort_col: SortColumn::Name,
            sort_order: SortOrder::Ascending,
            group_by: GroupBy::None,
            columns: ColumnDef::defaults(),
            entries: Vec::new(),
            display: Vec::new(),
            drives: Vec::new(),
            portable_devices: Vec::new(),
            recent_items: Vec::new(),
            selection: Selection::default(),
            keep_selection_on_load: false,
            deferred_refresh: false,
            scroll_y: 0.0,
            loading: false,
            error_message: None,
            status_hint: None,
            search_query: String::new(),
            searching: false,
            pending_select: None,
            load_gen: 0,
            cancel_token: Arc::new(AtomicBool::new(false)),
            watcher: None,
        }
    }

    pub fn title(&self) -> String {
        if self.searching && !self.search_query.is_empty() {
            format!("Search: {}", self.search_query)
        } else {
            self.location.title()
        }
    }

    pub fn cancel_current_load(&mut self) {
        self.cancel_token.store(true, Ordering::Release);
        self.cancel_token = Arc::new(AtomicBool::new(false));
        self.load_gen = self.load_gen.wrapping_add(1);
    }

    /// Navigates to `loc`, clearing ALL stale content and any pending selection/rename (fixes #17, E3).
    pub fn set_location(&mut self, loc: Location, push_history: bool) {
        self.cancel_current_load();
        self.watcher = None;
        self.searching = false;
        self.search_query.clear();
        self.error_message = None;
        self.status_hint = None;
        self.entries.clear();
        self.display.clear();
        self.drives.clear();
        self.portable_devices.clear();
        self.recent_items.clear();
        self.keep_selection_on_load = false;
        self.deferred_refresh = false;
        self.pending_select = None;
        self.location = loc.clone();
        self.breadcrumbs = build_breadcrumbs(&loc);
        if push_history {
            self.history.push(loc);
        }
        self.scroll_y = 0.0;
        self.selection.clear();
    }

    /// Marks the upcoming async refresh to reconcile against the LATEST selection by item identity
    /// when `apply_loaded_entries` finishes (fixes #16 and E2).
    pub fn snapshot_selection_keys(&mut self) {
        self.keep_selection_on_load = true;
    }

    pub fn clear_preserved_selection(&mut self) {
        self.keep_selection_on_load = false;
    }

    /// Replaces `entries` from a background load, sorts/groups them, and restores selection
    /// strictly by item identity key using the LATEST selection state (never rolling back
    /// user selection changes made while the refresh was in flight — fixes #16 & E2).
    pub fn apply_loaded_entries(&mut self, mut list: Vec<FileEntry>) {
        let keep = self.keep_selection_on_load;
        self.keep_selection_on_load = false;

        // Read the LATEST selected keys right now (not a stale snapshot from refresh start!).
        let (keys, focus_key) = if keep {
            let cur_list = self.visible_entries();
            let keys: HashSet<String> = self
                .selection
                .indices()
                .filter_map(|i| cur_list.get(i).map(|e| e.key.to_ascii_lowercase()))
                .collect();
            let focus = self
                .selection
                .focus
                .and_then(|i| cur_list.get(i).map(|e| e.key.to_ascii_lowercase()));
            (keys, focus)
        } else {
            (HashSet::new(), None)
        };

        sort_entries(&mut list, self.sort_col, self.sort_order);
        let now_ft = current_filetime();
        self.display = build_display_items(&list, self.group_by, now_ft);
        self.entries = list;

        if keys.is_empty() && focus_key.is_none() {
            self.selection.clear();
            return;
        }

        let mut restored = BTreeSet::new();
        let mut restored_focus = None;
        for (i, e) in self.entries.iter().enumerate() {
            let k = e.key.to_ascii_lowercase();
            if keys.contains(&k) {
                restored.insert(i);
            }
            if focus_key.as_deref() == Some(k.as_str()) {
                restored_focus = Some(i);
            }
        }
        self.selection.restore_exact(restored, restored_focus);
    }

    /// Appends a streaming search batch in O(batch) without re-sorting on the UI thread (fixes #25).
    pub fn append_search_batch(&mut self, batch: Vec<FileEntry>) {
        let start = self.entries.len();
        self.entries.extend(batch);
        for i in start..self.entries.len() {
            self.display.push(DisplayItem::Entry(i));
        }
    }

    pub fn resort_and_regroup(&mut self) {
        let selected_keys: HashSet<String> = self
            .selection
            .indices()
            .filter_map(|i| self.entries.get(i).map(|e| e.key.to_ascii_lowercase()))
            .collect();
        let focus_key = self
            .selection
            .focus
            .and_then(|i| self.entries.get(i).map(|e| e.key.to_ascii_lowercase()));

        sort_entries(&mut self.entries, self.sort_col, self.sort_order);
        let now_ft = current_filetime();
        self.display = build_display_items(&self.entries, self.group_by, now_ft);

        // Fast path: with no selection there are no keys to restore; skip lowercasing every
        // entry key on every re-sort.
        if selected_keys.is_empty() && focus_key.is_none() {
            self.selection.clear();
            return;
        }

        let mut restored = BTreeSet::new();
        let mut restored_focus = None;
        for (i, e) in self.entries.iter().enumerate() {
            let k = e.key.to_ascii_lowercase();
            if selected_keys.contains(&k) {
                restored.insert(i);
            }
            if focus_key.as_deref() == Some(k.as_str()) {
                restored_focus = Some(i);
            }
        }
        self.selection.restore_exact(restored, restored_focus);
    }

    /// Checks whether this tab is currently showing `dir` (case-insensitive normalized path match).
    pub fn is_at_dir(&self, dir: &Path) -> bool {
        if self.searching {
            return false;
        }
        let Some(cur) = self.location.as_path() else {
            return false;
        };
        norm_dir_key(cur) == norm_dir_key(dir)
    }

    /// Applies `pending_select` ONLY if `expected_dir` (if set) matches current location and
    /// `expected_identity` (if set) matches the matched entry's on-disk `FileIdentity` (fixes E3).
    /// Returns `(selected_index, should_start_rename)`.
    pub fn apply_pending_selection(&mut self) -> Option<(usize, bool)> {
        let req = self.pending_select.take()?;
        if let Some(ref want_dir) = req.expected_dir {
            if !self.is_at_dir(want_dir) {
                return None;
            }
        }
        let pos = self
            .entries
            .iter()
            .position(|e| e.name.eq_ignore_ascii_case(&req.name))?;
        if let Some(want_id) = req.expected_identity {
            let entry = &self.entries[pos];
            if query_file_identity(&entry.path) != Some(want_id) {
                return None;
            }
        }
        self.selection.click(pos, false, false, self.entries.len());
        Some((pos, req.start_rename))
    }

    /// Returns the entry slice actually visible in the current view mode/location (fixes #17).
    pub fn visible_entries(&self) -> &[FileEntry] {
        if !self.searching {
            match self.location {
                Location::Home => return &self.recent_items,
                Location::ThisPc => return &[],
                _ => {}
            }
        }
        &self.entries
    }

    /// Returns selected entries strictly from the currently visible list (fixes #17).
    pub fn selected_entries(&self) -> Vec<&FileEntry> {
        let list = self.visible_entries();
        self.selection
            .indices()
            .filter_map(|i| list.get(i))
            .collect()
    }

    pub fn selected_total_bytes(&self) -> u64 {
        self.selected_entries()
            .into_iter()
            .filter(|e| !e.is_dir)
            .map(|e| e.size)
            .sum()
    }

    /// Visual display order of entry indices (handles grouped views properly, fixes #24).
    pub fn visual_entry_order(&self) -> Vec<usize> {
        self.visual_order_iter().collect()
    }

    /// Iterator over visual entry indices without allocating (used by type-ahead scans).
    pub fn visual_order_iter(&self) -> VisualOrderIter<'_> {
        if !self.searching && self.location == Location::Home {
            return VisualOrderIter::Indices(0..self.recent_items.len());
        }
        if !self.searching && self.location == Location::ThisPc {
            return VisualOrderIter::Indices(0..0);
        }
        if self.group_by == GroupBy::None {
            return VisualOrderIter::Indices(0..self.entries.len());
        }
        fn entry_index(d: &DisplayItem) -> Option<usize> {
            match d {
                DisplayItem::Entry(i) => Some(*i),
                DisplayItem::GroupHeader { .. } => None,
            }
        }
        VisualOrderIter::Grouped(self.display.iter().filter_map(entry_index))
    }
}

pub enum VisualOrderIter<'a> {
    Indices(std::ops::Range<usize>),
    Grouped(std::iter::FilterMap<std::slice::Iter<'a, DisplayItem>, fn(&DisplayItem) -> Option<usize>>),
}

impl Iterator for VisualOrderIter<'_> {
    type Item = usize;
    fn next(&mut self) -> Option<usize> {
        match self {
            VisualOrderIter::Indices(range) => range.next(),
            VisualOrderIter::Grouped(iter) => iter.next(),
        }
    }
}

fn norm_dir_key(p: &Path) -> String {
    let s = strip_verbatim_prefix(p).replace('/', "\\");
    let t = s.trim_end_matches('\\');
    if t.len() == 2 && t.ends_with(':') {
        format!("{}\\", t.to_ascii_lowercase())
    } else {
        t.to_ascii_lowercase()
    }
}

pub fn current_filetime() -> u64 {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::Foundation::FILETIME;
        use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
        let ft: FILETIME = GetSystemTimeAsFileTime();
        ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
    }
    #[cfg(not(windows))]
    {
        0
    }
}

/// Whatever a tab was still listing or searching is of no use once it has gone.
impl Drop for Tab {
    fn drop(&mut self) {
        self.cancel_token.store(true, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn entry(name: &str) -> FileEntry {
        entry_in(r"C:\Temp", name)
    }

    fn entry_in(dir: &str, name: &str) -> FileEntry {
        let full = PathBuf::from(dir).join(name);
        let full_s = full.to_string_lossy().into_owned();
        FileEntry {
            name: name.to_string(),
            path: full,
            parsing_name: full_s.clone(),
            key: full_s,
            is_dir: false,
            is_container: false,
            is_hidden: false,
            is_system: false,
            is_readonly: false,
            is_reparse_point: false,
            size: 10,
            modified: 0,
            created: 0,
            file_type: "Text Document".into(),
            extension: "txt".into(),
            original_location: String::new(),
            date_deleted: 0,
            is_virtual: false,
        }
    }

    /// Regression test for #16: after an external delete/rename, refresh never shifts selection to another file.
    #[test]
    fn regression_16_refresh_restores_selection_by_identity_only() {
        let mut tab = Tab::new(1, Location::Path(PathBuf::from(r"C:\Temp")), ViewMode::Details);
        tab.apply_loaded_entries(vec![entry("a.txt"), entry("b.txt"), entry("c.txt")]);
        tab.selection.click(0, false, false, 3); // select a.txt
        tab.snapshot_selection_keys();

        // External deletion removes a.txt; b.txt is now at index 0.
        tab.apply_loaded_entries(vec![entry("b.txt"), entry("c.txt")]);
        assert!(tab.selection.is_empty(), "b.txt must NOT inherit a.txt's selection");
        assert_eq!(tab.selection.focus, None);

        // Now select c.txt (index 1) and remove b.txt -> c.txt stays selected at its new index 0!
        tab.selection.click(1, false, false, 2);
        tab.snapshot_selection_keys();
        tab.apply_loaded_entries(vec![entry("c.txt")]);
        assert_eq!(tab.selected_entries().len(), 1);
        assert_eq!(tab.selected_entries()[0].name, "c.txt");
    }

    /// Regression test for E2: selecting b.txt while a refresh is in flight MUST NOT roll back to a.txt.
    #[test]
    fn regression_e2_selection_change_during_refresh_is_not_rolled_back() {
        let mut tab = Tab::new(1, Location::Path(PathBuf::from(r"C:\Temp")), ViewMode::Details);
        tab.apply_loaded_entries(vec![entry("a.txt"), entry("b.txt"), entry("c.txt")]);
        // User has a.txt selected when refresh starts
        tab.selection.click(0, false, false, 3);
        tab.snapshot_selection_keys();

        // While refresh is running in the background, user selects b.txt!
        tab.selection.click(1, false, false, 3);
        assert_eq!(tab.selected_entries()[0].name, "b.txt");

        // Refresh completes with a new entry added (d.txt) -> b.txt MUST stay selected, NOT rolled back to a.txt!
        tab.apply_loaded_entries(vec![entry("a.txt"), entry("b.txt"), entry("c.txt"), entry("d.txt")]);
        assert_eq!(tab.selected_entries().len(), 1);
        assert_eq!(tab.selected_entries()[0].name, "b.txt");
    }

    /// Regression test for E3: pending New Folder selection/rename is cleared on navigation and
    /// rejected if directory or FileIdentity does not match.
    #[test]
    fn regression_e3_pending_select_scoped_to_directory_and_identity() {
        let root = std::env::temp_dir().join(format!("kimpor-reg-e3-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir1 = root.join("dir1");
        let dir2 = root.join("dir2");
        let nf1 = dir1.join("New folder");
        let nf2 = dir2.join("New folder");
        std::fs::create_dir_all(&nf1).unwrap();
        std::fs::create_dir_all(&nf2).unwrap();
        let id1 = query_file_identity(&nf1).unwrap();

        let mut tab = Tab::new(1, Location::Path(dir1.clone()), ViewMode::Details);
        tab.pending_select = Some(PendingSelect {
            name: "New folder".into(),
            expected_dir: Some(dir1.clone()),
            expected_identity: Some(id1),
            start_rename: true,
        });

        // 1. Navigating to dir2 MUST clear pending_select immediately!
        tab.set_location(Location::Path(dir2.clone()), true);
        assert!(tab.pending_select.is_none());

        // 2. Even if a delayed OpDone tries to apply dir1's PendingSelect while tab is in dir2, it is rejected!
        tab.entries = vec![entry_in(&dir2.to_string_lossy(), "New folder")];
        tab.pending_select = Some(PendingSelect {
            name: "New folder".into(),
            expected_dir: Some(dir1.clone()),
            expected_identity: Some(id1),
            start_rename: true,
        });
        assert_eq!(tab.apply_pending_selection(), None);
        assert!(tab.selection.is_empty());

        // 3. Even if expected_dir wasn't checked, mismatched FileIdentity still rejects!
        tab.pending_select = Some(PendingSelect {
            name: "New folder".into(),
            expected_dir: Some(dir2.clone()),
            expected_identity: Some(id1), // id1 belongs to dir1\New folder, NOT dir2\New folder
            start_rename: true,
        });
        assert_eq!(tab.apply_pending_selection(), None);

        let _ = std::fs::remove_dir_all(&root);
    }

    /// Regression test for #17: navigating to Home or This PC clears previous folder entries.
    #[test]
    fn regression_17_home_and_this_pc_clear_previous_folder_entries() {
        let mut tab = Tab::new(1, Location::Path(PathBuf::from(r"C:\Temp")), ViewMode::Details);
        tab.apply_loaded_entries(vec![entry("secret.txt")]);
        tab.selection.click(0, false, false, 1);

        tab.set_location(Location::Home, true);
        assert!(tab.entries.is_empty());
        assert!(tab.display.is_empty());
        assert!(tab.selected_entries().is_empty());

        tab.recent_items = vec![entry("recent_doc.txt")];
        tab.selection.click(0, false, false, tab.recent_items.len());
        assert_eq!(tab.selected_entries().len(), 1);
        assert_eq!(tab.selected_entries()[0].name, "recent_doc.txt");

        tab.set_location(Location::ThisPc, true);
        assert!(tab.entries.is_empty());
        assert!(tab.recent_items.is_empty());
        assert!(tab.visible_entries().is_empty());
        assert!(tab.selected_entries().is_empty());
    }

    /// Regression test for #25: streaming search batches append in O(batch) without re-sorting every batch.
    #[test]
    fn visual_order_iter_matches_materialized_order() {
        let mut tab = Tab::new(1, Location::Path(PathBuf::from(r"C:\Temp")), ViewMode::Details);
        tab.group_by = GroupBy::Name;
        tab.apply_loaded_entries(vec![
            entry("10.txt"),
            entry("apple.txt"),
            entry("Zed.txt"),
            entry("beta.txt"),
            entry("folder"),
        ]);
        let materialized = tab.visual_entry_order();
        let iterated: Vec<usize> = tab.visual_order_iter().collect();
        assert_eq!(iterated, materialized);
        assert_eq!(iterated.len(), 5);
        tab.group_by = GroupBy::None;
        tab.resort_and_regroup();
        assert_eq!(tab.visual_order_iter().collect::<Vec<_>>(), tab.visual_entry_order());
        tab.location = Location::ThisPc;
        assert_eq!(tab.visual_order_iter().count(), 0);
        tab.searching = true;
        assert_eq!(tab.visual_order_iter().collect::<Vec<_>>(), tab.visual_entry_order());
    }

    #[test]
    fn regression_25_search_batch_appends_without_per_batch_resort() {
        let mut tab = Tab::new(1, Location::Path(PathBuf::from(r"C:\Temp")), ViewMode::Details);
        tab.searching = true;
        tab.search_query = "txt".into();
        tab.append_search_batch(vec![entry("z.txt"), entry("m.txt")]);
        tab.append_search_batch(vec![entry("a.txt")]);
        let streamed: Vec<&str> = tab.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(streamed, vec!["z.txt", "m.txt", "a.txt"]);
        assert_eq!(tab.display.len(), 3);
        tab.resort_and_regroup();
        let sorted: Vec<&str> = tab.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(sorted, vec!["a.txt", "m.txt", "z.txt"]);
    }
}

#[cfg(test)]
mod close_tests {
    use super::*;

    #[test]
    fn a_closed_tab_stops_its_listing_or_search() {
        let tab = Tab::new(1, Location::Home, ViewMode::Details);
        let cancel = tab.cancel_token.clone();
        drop(tab);
        assert!(cancel.load(Ordering::Acquire));
    }
}
