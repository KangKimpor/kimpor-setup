//! Per-tab state (location, history, entries, drives, selection, sort/group/view, search, watcher).

use crate::address::{build_breadcrumbs, Breadcrumb};
use crate::history::History;
use crate::model::{
    ColumnDef, DriveInfo, FileEntry, GroupBy, Location, SortColumn, SortOrder, ViewMode,
};
use crate::selection::Selection;
use crate::sort::{build_display_items, sort_entries, DisplayItem};
use crate::watcher::DirWatcher;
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

    pub fn set_location(&mut self, loc: Location, push_history: bool) {
        self.cancel_current_load();
        self.watcher = None;
        self.searching = false;
        self.search_query.clear();
        self.error_message = None;
        self.location = loc.clone();
        self.breadcrumbs = build_breadcrumbs(&loc);
        if push_history {
            self.history.push(loc);
        }
        self.scroll_y = 0.0;
        self.selection.clear();
    }

    pub fn resort_and_regroup(&mut self) {
        // Remember selected keys so selection survives sort changes.
        let selected_keys: std::collections::HashSet<String> = self
            .selection
            .indices()
            .filter_map(|i| self.entries.get(i).map(|e| e.key.clone()))
            .collect();
        let focus_key = self
            .selection
            .focus
            .and_then(|i| self.entries.get(i).map(|e| e.key.clone()));

        sort_entries(&mut self.entries, self.sort_col, self.sort_order);
        let now_ft = current_filetime();
        self.display = build_display_items(&self.entries, self.group_by, now_ft);

        self.selection.clear();
        for (i, e) in self.entries.iter().enumerate() {
            if selected_keys.contains(&e.key) {
                self.selection.click(i, true, false, self.entries.len());
            }
            if focus_key.as_deref() == Some(e.key.as_str()) {
                self.selection.focus = Some(i);
                self.selection.anchor = Some(i);
            }
        }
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

    pub fn selected_entries(&self) -> Vec<&FileEntry> {
        self.selection
            .indices()
            .filter_map(|i| self.entries.get(i))
            .collect()
    }

    pub fn selected_total_bytes(&self) -> u64 {
        self.selection
            .indices()
            .filter_map(|i| self.entries.get(i))
            .filter(|e| !e.is_dir)
            .map(|e| e.size)
            .sum()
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
