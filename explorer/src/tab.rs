//! Per-tab state (location, history, entries, drives, selection, sort/group/view, search, watcher).
//! Fixes #16 (identity-only selection preservation across refreshes), #17 (clears stale folder
//! items on navigation and separates visible lists), #24 (visual order for grouped navigation),
//! and #25 (O(batch) search batch append without per-batch full re-sort).

use crate::address::{build_breadcrumbs, Breadcrumb};
use crate::history::History;
use crate::model::{
    ColumnDef, DriveInfo, FileEntry, GroupBy, Location, SortColumn, SortOrder, ViewMode,
};
use crate::selection::Selection;
use crate::sort::{build_display_items, sort_entries, DisplayItem};
use crate::watcher::DirWatcher;
use std::collections::{BTreeSet, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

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
    /// Item identity keys snapshotted before a live refresh so deleted/renamed items never
    /// transfer selection to an unrelated file at the old index (fixes #16).
    preserved_selection_keys: HashSet<String>,
    preserved_focus_key: Option<String>,

    pub scroll_y: f32,
    pub loading: bool,
    pub error_message: Option<String>,
    pub status_hint: Option<String>,

    pub search_query: String,
    pub searching: bool,
    pub pending_select: Option<String>,
    pub pending_rename: bool,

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
            preserved_selection_keys: HashSet::new(),
            preserved_focus_key: None,
            scroll_y: 0.0,
            loading: false,
            error_message: None,
            status_hint: None,
            search_query: String::new(),
            searching: false,
            pending_select: None,
            pending_rename: false,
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

    /// Navigates to `loc`, clearing ALL stale content from the previous location (fixes #17).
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
        self.preserved_selection_keys.clear();
        self.preserved_focus_key = None;
        self.pending_rename = false;
        self.location = loc.clone();
        self.breadcrumbs = build_breadcrumbs(&loc);
        if push_history {
            self.history.push(loc);
        }
        self.scroll_y = 0.0;
        self.selection.clear();
    }

    /// Snapshots currently selected item identities before an async refresh (fixes #16).
    pub fn snapshot_selection_keys(&mut self) {
        let (keys, focus_key) = {
            let list = self.visible_entries();
            let keys: HashSet<String> = self
                .selection
                .indices()
                .filter_map(|i| list.get(i).map(|e| e.key.to_ascii_lowercase()))
                .collect();
            let focus_key = self
                .selection
                .focus
                .and_then(|i| list.get(i).map(|e| e.key.to_ascii_lowercase()));
            (keys, focus_key)
        };
        self.preserved_selection_keys = keys;
        self.preserved_focus_key = focus_key;
    }

    pub fn clear_preserved_selection(&mut self) {
        self.preserved_selection_keys.clear();
        self.preserved_focus_key = None;
    }

    /// Replaces `entries` from a background load, sorts/groups them, and restores selection
    /// strictly by item identity key (fixes #16).
    pub fn apply_loaded_entries(&mut self, mut list: Vec<FileEntry>) {
        sort_entries(&mut list, self.sort_col, self.sort_order);
        let now_ft = current_filetime();
        self.display = build_display_items(&list, self.group_by, now_ft);
        self.entries = list;

        let keys = std::mem::take(&mut self.preserved_selection_keys);
        let focus_key = self.preserved_focus_key.take();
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

    pub fn apply_pending_selection(&mut self) -> Option<usize> {
        let target = self.pending_select.take()?;
        let pos = self
            .entries
            .iter()
            .position(|e| e.name.eq_ignore_ascii_case(&target))?;
        self.selection.click(pos, false, false, self.entries.len());
        Some(pos)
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
        if !self.searching && self.location == Location::Home {
            return (0..self.recent_items.len()).collect();
        }
        if !self.searching && self.location == Location::ThisPc {
            return Vec::new();
        }
        if self.group_by == GroupBy::None {
            return (0..self.entries.len()).collect();
        }
        self.display
            .iter()
            .filter_map(|d| match d {
                DisplayItem::Entry(i) => Some(*i),
                DisplayItem::GroupHeader { .. } => None,
            })
            .collect()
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn entry(name: &str) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            path: PathBuf::from(format!(r"C:\Temp\{name}")),
            parsing_name: format!(r"C:\Temp\{name}"),
            key: format!(r"C:\Temp\{name}"),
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

        // Recent items on Home are indexed cleanly through visible_entries/selected_entries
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
    fn regression_25_search_batch_appends_without_per_batch_resort() {
        let mut tab = Tab::new(1, Location::Path(PathBuf::from(r"C:\Temp")), ViewMode::Details);
        tab.searching = true;
        tab.search_query = "txt".into();
        tab.append_search_batch(vec![entry("z.txt"), entry("m.txt")]);
        tab.append_search_batch(vec![entry("a.txt")]);
        let streamed: Vec<&str> = tab.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(streamed, vec!["z.txt", "m.txt", "a.txt"]);
        assert_eq!(tab.display.len(), 3);
        // Final sort runs once on SearchDone
        tab.resort_and_regroup();
        let sorted: Vec<&str> = tab.entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(sorted, vec!["a.txt", "m.txt", "z.txt"]);
    }
}
