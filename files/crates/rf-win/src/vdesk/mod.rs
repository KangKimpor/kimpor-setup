//! Our own virtual desktops, used only while `explorer.exe` is not the Windows shell.
//!
//! # Threading model
//!
//! All window operations, `vdesk.json` I/O (`sync_all`), and waits run on ONE worker thread
//! (`rf-vdesk-worker`). The UI thread and the WinEvent hook only send commands over an unbounded
//! channel (no event is ever dropped because a lock is busy) and read a cached [`Snapshot`] from
//! an `RwLock`.
//!
//! # External integration for `kimpors-dock.exe` (macOS Dock)
//!
//! 1. **Toggle Task View:** post registered window message [`TOGGLE_TASK_VIEW_MSG_NAME`]
//!    (`"Kimpors.ToggleTaskView"`) to the host's `Shell_TrayWnd`.
//! 2. **Desktop state:** read `<KIMPORS_FILES_CONFIG_DIR>/vdesk.json` (format in [`journal`]).

pub mod apply;
pub mod journal;
pub mod model;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use apply::{LATE_HIDE_DELAY, VERIFY_BUDGET, VERIFY_STEP, Win32Ops, WindowOps, is_complete_identity};
use journal::{HiddenEntry, IdentityCheck, Journal, check_identity, new_marker, quarantine};
use model::{Desktop, DesktopModel, ReshowAction, SwitchPlan};

/// Registered window message name that `kimpors-dock.exe` posts to the host's `Shell_TrayWnd`.
pub const TOGGLE_TASK_VIEW_MSG_NAME: &str = "Kimpors.ToggleTaskView";

pub fn toggle_task_view_msg_id() -> u32 {
    static ID: OnceLock<u32> = OnceLock::new();
    *ID.get_or_init(|| unsafe {
        windows::Win32::UI::WindowsAndMessaging::RegisterWindowMessageW(windows::core::w!("Kimpors.ToggleTaskView"))
    })
}

/// Snapshot of virtual desktop membership for fast, non-blocking reads on the UI thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub active: bool,
    pub current: u64,
    pub desktops: Vec<Desktop>,
    pub window_desktops: Vec<(isize, Option<u64>)>,
    pub hidden: Vec<isize>,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            active: false,
            current: 1,
            desktops: vec![Desktop { id: 1, name: "Desktop 1".to_string() }],
            window_desktops: Vec::new(),
            hidden: Vec::new(),
        }
    }
}

/// Emitted whenever the active desktop changes (drives the brief switch OSD).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SwitchNotice {
    pub from: u64,
    pub to: u64,
    pub name: String,
    pub direction: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WinEvent {
    Created(isize),
    Shown(isize),
    Hidden(isize),
    Destroyed(isize),
    Foreground(isize),
}

const IN_FLIGHT_WINDOW: Duration = Duration::from_millis(600);

/// Orchestrator combining [`DesktopModel`], [`Journal`], and [`WindowOps`].
pub struct VdeskCore<O: WindowOps> {
    pub model: DesktopModel,
    pub ops: O,
    pub journal: Journal,
    journal_path: PathBuf,
    /// Set when the existing journal could not be read; no new hides run while `Some`.
    pub journal_blocked: Option<String>,
    /// `(hwnd -> (expecting_hidden, deadline))` to tell our own hide/show events from app events.
    in_flight: HashMap<isize, (bool, Instant)>,
}

impl<O: WindowOps> VdeskCore<O> {
    pub fn new(ops: O, journal_path: PathBuf) -> Self {
        let (journal, journal_blocked) = match Journal::load_strict(&journal_path) {
            Ok(j) => (j, None),
            Err(err) => {
                let msg = err.to_string();
                log::warn!("vdesk: {msg}");
                match quarantine(&journal_path) {
                    Ok(dest) => log::warn!("vdesk: quarantined unreadable journal to {}", dest.display()),
                    Err(e) => log::warn!("vdesk: could not quarantine {}: {e}", journal_path.display()),
                }
                (Journal::default(), Some(msg))
            }
        };
        let desktops: Vec<Desktop> = journal.desktops.iter().cloned().map(journal::desktop_of).collect();
        let model = DesktopModel::from_saved(desktops, journal.current);
        Self { model, ops, journal, journal_path, journal_blocked, in_flight: HashMap::new() }
    }

    fn sync_journal_desktops(&mut self) {
        self.journal.version = journal::VERSION;
        self.journal.current = self.model.current();
        self.journal.desktops = self.model.desktops().iter().map(journal::saved_of).collect();
    }

    fn try_save_journal(&mut self) -> bool {
        if self.journal_blocked.is_some() {
            return false;
        }
        self.sync_journal_desktops();
        match self.journal.save(&self.journal_path) {
            Ok(()) => true,
            Err(e) => {
                log::warn!("vdesk: failed to save {}: {e}", self.journal_path.display());
                false
            }
        }
    }

    fn mark_in_flight(&mut self, hwnd: isize, expecting_hidden: bool) {
        self.in_flight.insert(hwnd, (expecting_hidden, self.ops.now() + IN_FLIGHT_WINDOW));
    }

    fn take_own_event(&mut self, hwnd: isize, is_hide_event: bool) -> bool {
        let now = self.ops.now();
        self.in_flight.retain(|_, (_, until)| *until > now);
        if let Some(&(expect_hidden, until)) = self.in_flight.get(&hwnd)
            && until > now
            && expect_hidden == is_hide_event
        {
            self.in_flight.remove(&hwnd);
            return true;
        }
        false
    }

    /// Recovers all entries in `self.journal.hidden` (owners before dialogs):
    /// - Queues shows for ALL matching windows first (even if currently visible — Rule 2).
    /// - Waits for ALL of them together until one common deadline (Rule 3).
    /// - Re-checks once after [`LATE_HIDE_DELAY`] to catch late async hides.
    /// - Unreadable identity keeps the entry (Rule 1).
    pub fn recover_from_journal(&mut self) -> usize {
        if self.journal.hidden.is_empty() {
            return 0;
        }
        self.restore_entries_common_deadline(self.journal.hidden.clone(), journal::RECOVER_BUDGET, true)
    }

    /// Queues shows for `targets` (owners first), waits together up to `budget`, optionally
    /// re-checks after [`LATE_HIDE_DELAY`], and updates journal + model per Rule 1.
    fn restore_entries_common_deadline(&mut self, mut entries: Vec<HiddenEntry>, budget: Duration, check_late: bool) -> usize {
        if entries.is_empty() {
            return 0;
        }
        entries.sort_by_key(|e| (e.depth, e.hwnd));
        let deadline = self.ops.now() + budget;

        // Phase 1: queue EVERY matching show without waiting in between.
        let mut pending: Vec<HiddenEntry> = Vec::new();
        let mut forgotten: Vec<isize> = Vec::new();
        for e in entries {
            let live = self.ops.identity(e.hwnd);
            match check_identity(&e, &live) {
                IdentityCheck::GoneOrDifferent => {
                    forgotten.push(e.hwnd);
                }
                IdentityCheck::Unreadable => {
                    // Rule 1: keep entry and retry later.
                }
                IdentityCheck::Match => {
                    // Rule 2: ALWAYS queue a show, even when `is_visible` is currently true.
                    let min = e.minimized || self.ops.is_minimized(e.hwnd);
                    self.mark_in_flight(e.hwnd, false);
                    if self.ops.show_async(e.hwnd, min) {
                        pending.push(e);
                    }
                }
            }
        }

        // Phase 2: wait for all queued windows together until the single common deadline.
        let mut shown_candidates: Vec<HiddenEntry> = Vec::new();
        while !pending.is_empty() {
            let mut next = Vec::new();
            for e in pending {
                if !self.ops.exists(e.hwnd) {
                    forgotten.push(e.hwnd);
                } else if self.ops.is_visible(e.hwnd) {
                    shown_candidates.push(e);
                } else {
                    next.push(e);
                }
            }
            pending = next;
            if pending.is_empty() || self.ops.now() >= deadline {
                break;
            }
            let left = deadline.saturating_duration_since(self.ops.now());
            self.ops.sleep(VERIFY_STEP.min(left));
        }

        // Optional single shared re-check for late async hides.
        if check_late && !shown_candidates.is_empty() && self.ops.now() + LATE_HIDE_DELAY <= deadline {
            self.ops.sleep(LATE_HIDE_DELAY);
            let mut confirmed = Vec::new();
            for e in shown_candidates {
                let live = self.ops.identity(e.hwnd);
                if !live.exists {
                    forgotten.push(e.hwnd);
                } else if self.ops.is_visible(e.hwnd) {
                    confirmed.push(e);
                } else if check_identity(&e, &live) == IdentityCheck::Match {
                    // Late hide landed! Re-queue show right now.
                    let min = e.minimized || self.ops.is_minimized(e.hwnd);
                    self.mark_in_flight(e.hwnd, false);
                    if self.ops.show_async(e.hwnd, min) {
                        pending.push(e);
                    }
                }
            }
            shown_candidates = confirmed;

            while !pending.is_empty() {
                let mut next = Vec::new();
                for e in pending {
                    if !self.ops.exists(e.hwnd) {
                        forgotten.push(e.hwnd);
                    } else if self.ops.is_visible(e.hwnd) {
                        shown_candidates.push(e);
                    } else {
                        next.push(e);
                    }
                }
                pending = next;
                if pending.is_empty() || self.ops.now() >= deadline {
                    break;
                }
                let left = deadline.saturating_duration_since(self.ops.now());
                self.ops.sleep(VERIFY_STEP.min(left));
            }
        }

        // Rule 1: remove entry and clear marker ONLY for confirmed-visible or confirmed-gone/different.
        let mut changed = false;
        for h in forgotten {
            self.journal.remove_hidden(h);
            self.model.untrack_window(h);
            changed = true;
        }
        let mut shown = 0usize;
        for e in shown_candidates {
            self.ops.clear_marker(e.hwnd);
            self.journal.remove_hidden(e.hwnd);
            self.model.mark_shown(e.hwnd);
            shown += 1;
            changed = true;
        }
        if changed {
            let _ = self.try_save_journal();
        }
        shown
    }

    pub fn adopt_existing(&mut self) {
        let hwnds = self.ops.enum_windows();
        for h in hwnds {
            if self.ops.is_managed(h) {
                let owner = self.ops.owner_of(h);
                let vis = self.ops.is_visible(h);
                let min = self.ops.is_minimized(h);
                let top = self.ops.is_topmost(h);
                self.model.track_window(h, owner, false, vis, min, top);
                if self.ops.is_foreground(h) {
                    self.model.remember_active(self.model.current(), h);
                }
            }
        }
    }

    /// Rolls back a set of failed families (Rule 5):
    /// 1. Marks each family unhideable in the model.
    /// 2. Keeps EVERY journal entry & marker intact until a show is queued and confirmed visible!
    /// 3. Queues `show_async` for all affected family members (including already-hidden siblings)
    ///    in owner-before-dialog order and verifies them together.
    fn rollback_families(&mut self, bad_hwnds: &[isize], attempted: &[HiddenEntry]) {
        let mut families = HashSet::new();
        for &h in bad_hwnds {
            if let Some(w) = self.model.window(h) {
                families.insert(w.family);
            } else {
                families.insert(h);
            }
        }
        let mut member_hwnds = HashSet::new();
        for &h in bad_hwnds {
            member_hwnds.insert(h);
            for m in self.model.family_members(h) {
                member_hwnds.insert(m);
            }
        }
        for w in self.model.windows() {
            if families.contains(&w.family) {
                member_hwnds.insert(w.hwnd);
            }
        }
        for &h in bad_hwnds {
            let _ = self.model.mark_family_unhideable(h);
        }

        // Collect journal entries for every member that was marked/journaled (whether hidden now or
        // possibly hidden by a slow queued `ShowWindowAsync`).
        let mut entries_to_restore: Vec<HiddenEntry> = Vec::new();
        let mut seen = HashSet::new();
        for e in &self.journal.hidden {
            if member_hwnds.contains(&e.hwnd) && seen.insert(e.hwnd) {
                entries_to_restore.push(e.clone());
            }
        }
        for e in attempted {
            if member_hwnds.contains(&e.hwnd) && seen.insert(e.hwnd) {
                entries_to_restore.push(e.clone());
            }
        }
        if !entries_to_restore.is_empty() {
            let _ = self.restore_entries_common_deadline(entries_to_restore, VERIFY_BUDGET, false);
        }
    }

    /// Hides `hwnds`, grouped by ownership family (Rules 1, 2, 4, 5, 6).
    fn hide_windows(&mut self, hwnds: &[isize]) {
        if hwnds.is_empty() || self.journal_blocked.is_some() {
            return;
        }
        let mut pending: Vec<HiddenEntry> = Vec::new();
        let mut abort_families: Vec<isize> = Vec::new();
        let mut created_markers: Vec<isize> = Vec::new();

        for &h in hwnds {
            if !self.ops.is_managed(h) {
                continue;
            }
            let live = self.ops.identity(h);
            if !is_complete_identity(&live) {
                abort_families.push(h);
                continue;
            }
            let marker = new_marker();
            if !self.ops.set_marker(h, marker) {
                abort_families.push(h);
                continue;
            }
            created_markers.push(h);
            let entry = HiddenEntry {
                hwnd: h,
                pid: live.pid.unwrap_or(0),
                start: live.start.unwrap_or(0),
                session_id: live.session_id.unwrap_or(0),
                class: live.class.unwrap_or_default(),
                marker,
                minimized: self.ops.is_minimized(h),
                topmost: self.ops.is_topmost(h),
                depth: self.model.owner_depth(h) as u32,
            };
            self.journal.record_hidden(entry.clone());
            pending.push(entry);
        }

        // Before hiding ANYTHING, abort any family where a member failed identity or marker.
        if !abort_families.is_empty() {
            let mut aborted_set = HashSet::new();
            for &bad in &abort_families {
                aborted_set.insert(bad);
                for m in self.model.family_members(bad) {
                    aborted_set.insert(m);
                }
            }
            let rollback_entries: Vec<HiddenEntry> = pending.iter().filter(|e| aborted_set.contains(&e.hwnd)).cloned().collect();
            pending.retain(|e| !aborted_set.contains(&e.hwnd));
            // Any sibling already hidden earlier needs rollback via queued show (entries kept!).
            self.rollback_families(&abort_families, &rollback_entries);
            // Entries that were never passed to hide_async can have their markers cleared only if not in journal.
            for h in created_markers {
                if !self.journal.hidden.iter().any(|e| e.hwnd == h) && aborted_set.contains(&h) {
                    self.ops.clear_marker(h);
                }
            }
        }

        if pending.is_empty() {
            return;
        }

        // Rule 6: journal MUST be flushed to disk BEFORE any hide_async call.
        if !self.try_save_journal() {
            for e in pending {
                self.journal.remove_hidden(e.hwnd);
                self.ops.clear_marker(e.hwnd);
            }
            return;
        }

        let mut failed_families: Vec<isize> = Vec::new();
        let mut hide_attempted: Vec<HiddenEntry> = Vec::new();
        for entry in pending {
            // Rule 4: re-check full identity, marker, and `is_managed` RIGHT before hiding THIS window.
            if !self.ops.is_managed(entry.hwnd) {
                failed_families.push(entry.hwnd);
                hide_attempted.push(entry);
                continue;
            }
            let live = self.ops.identity(entry.hwnd);
            match check_identity(&entry, &live) {
                IdentityCheck::Match => {}
                IdentityCheck::GoneOrDifferent => {
                    // Handle was reused or gone since we marked it: DO NOT hide it!
                    failed_families.push(entry.hwnd);
                    self.journal.remove_hidden(entry.hwnd);
                    continue;
                }
                IdentityCheck::Unreadable => {
                    // Rule 1 & Rule 4: DO NOT hide it, and keep the journal entry!
                    failed_families.push(entry.hwnd);
                    continue;
                }
            }
            hide_attempted.push(entry.clone());
            self.mark_in_flight(entry.hwnd, true);
            if self.ops.hide_async(entry.hwnd) {
                // Bounded check: if it hasn't hidden yet (slow hide >300 ms), treat family as failed
                // and roll back via queued show (keeping journal entry until confirmed visible!).
                if apply::wait_visible(&mut self.ops, entry.hwnd, false) {
                    self.model.mark_hidden(entry.hwnd, true, entry.minimized, entry.topmost);
                } else {
                    self.in_flight.remove(&entry.hwnd);
                    failed_families.push(entry.hwnd);
                }
            } else {
                self.in_flight.remove(&entry.hwnd);
                failed_families.push(entry.hwnd);
            }
        }

        if !failed_families.is_empty() {
            // Rule 5: DO NOT clear entries or markers first! `rollback_families` queues shows for
            // every member (including already-hidden dialogs/siblings) and only removes each entry
            // once confirmed visible or gone.
            self.rollback_families(&failed_families, &hide_attempted);
            let _ = self.try_save_journal();
        }
    }

    /// Shows `hwnds` (owners before dialogs) using the common-deadline queue+wait helper.
    fn show_windows(&mut self, hwnds: &[isize]) {
        if hwnds.is_empty() {
            return;
        }
        let wanted: HashSet<isize> = hwnds.iter().copied().collect();
        let entries: Vec<HiddenEntry> = self.journal.hidden.iter().filter(|e| wanted.contains(&e.hwnd)).cloned().collect();
        for &h in hwnds {
            if !entries.iter().any(|e| e.hwnd == h) {
                self.model.mark_shown(h);
            }
        }
        let _ = self.restore_entries_common_deadline(entries, VERIFY_BUDGET, false);
    }

    fn apply_switch_plan(&mut self, plan: SwitchPlan) -> SwitchNotice {
        let from_idx = self.model.desktops().iter().position(|d| d.id == plan.from).unwrap_or(0);
        let to_idx = self.model.desktops().iter().position(|d| d.id == plan.to).unwrap_or(0);
        let direction = if to_idx > from_idx { 1 } else if to_idx < from_idx { -1 } else { 0 };

        self.show_windows(&plan.to_show);
        self.hide_windows(&plan.to_hide);
        let _ = self.try_save_journal();

        match plan.activate {
            Some(h) if self.ops.exists(h) => {
                let target = self.ops.last_enabled_popup(h);
                self.ops.activate(target);
            }
            _ => self.ops.activate_desktop(),
        }
        SwitchNotice {
            from: plan.from,
            to: plan.to,
            name: self.model.desktop_name(plan.to).unwrap_or("Desktop").to_string(),
            direction,
        }
    }

    pub fn switch_to(&mut self, id: u64) -> Option<SwitchNotice> {
        let plan = self.model.switch_to(id)?;
        Some(self.apply_switch_plan(plan))
    }

    pub fn switch_dir(&mut self, delta: i32) -> Option<SwitchNotice> {
        let plan = self.model.switch_dir(delta)?;
        Some(self.apply_switch_plan(plan))
    }

    pub fn new_desktop(&mut self, name: Option<String>) -> u64 {
        let id = self.model.new_desktop(name);
        let _ = self.try_save_journal();
        id
    }

    pub fn new_desktop_and_switch(&mut self) -> SwitchNotice {
        let id = self.model.new_desktop(None);
        let plan = self.model.switch_to(id).expect("new desktop differs from current");
        self.apply_switch_plan(plan)
    }

    pub fn close_desktop(&mut self, id: u64) -> Option<Option<SwitchNotice>> {
        let closed = self.model.close_desktop(id)?;
        let notice = closed.switch.map(|plan| self.apply_switch_plan(plan));
        if notice.is_none() {
            // Finding 12: show windows moved from closed non-current desktop onto current desktop.
            if !closed.to_show.is_empty() {
                self.show_windows(&closed.to_show);
            }
            let _ = self.try_save_journal();
        }
        Some(notice)
    }

    pub fn close_current_desktop(&mut self) -> Option<SwitchNotice> {
        let cur = self.model.current();
        self.close_desktop(cur).flatten()
    }

    pub fn rename_desktop(&mut self, id: u64, name: &str) -> bool {
        if self.model.rename_desktop(id, name) {
            let _ = self.try_save_journal();
            return true;
        }
        false
    }

    pub fn reorder_desktop(&mut self, id: u64, to_index: usize) -> bool {
        if self.model.reorder_desktop(id, to_index) {
            let _ = self.try_save_journal();
            return true;
        }
        false
    }

    pub fn move_window(&mut self, hwnd: isize, target: Option<u64>) -> bool {
        if self.model.window(hwnd).is_none() && self.ops.is_managed(hwnd) {
            let owner = self.ops.owner_of(hwnd);
            let vis = self.ops.is_visible(hwnd);
            let min = self.ops.is_minimized(hwnd);
            let top = self.ops.is_topmost(hwnd);
            self.model.track_window(hwnd, owner, false, vis, min, top);
        }
        let Some(moved) = self.model.move_window(hwnd, target) else {
            return false;
        };
        let cur = self.model.current();
        let should_show = target.is_none() || target == Some(cur);
        if should_show {
            self.show_windows(&moved);
        } else {
            self.hide_windows(&moved);
        }
        true
    }

    pub fn pin_window(&mut self, hwnd: isize, all: bool) -> bool {
        let target = if all { None } else { Some(self.model.current()) };
        self.move_window(hwnd, target)
    }

    pub fn switch_to_window(&mut self, hwnd: isize) -> Option<SwitchNotice> {
        let desk = self.model.desktop_of(hwnd)??;
        if desk != self.model.current() {
            return self.switch_to(desk);
        }
        if self.model.is_hidden_by_us(hwnd) {
            self.show_windows(&[hwnd]);
        }
        None
    }

    pub fn on_event(&mut self, ev: WinEvent) -> Option<SwitchNotice> {
        match ev {
            WinEvent::Created(h) => {
                if self.ops.is_managed(h) {
                    let owner = self.ops.owner_of(h);
                    let vis = self.ops.is_visible(h);
                    let min = self.ops.is_minimized(h);
                    let top = self.ops.is_topmost(h);
                    self.model.track_window(h, owner, false, vis, min, top);
                }
                None
            }
            WinEvent::Destroyed(h) => {
                self.in_flight.remove(&h);
                self.model.untrack_window(h);
                if self.journal.hidden.iter().any(|e| e.hwnd == h) {
                    self.journal.remove_hidden(h);
                    let _ = self.try_save_journal();
                }
                None
            }
            WinEvent::Hidden(h) => {
                let _ = self.take_own_event(h, true);
                None
            }
            WinEvent::Shown(h) => {
                if self.take_own_event(h, false) {
                    return None;
                }
                if self.model.is_hidden_by_us(h) {
                    let fg = self.ops.is_foreground(h);
                    match self.model.on_window_shown(h, fg) {
                        ReshowAction::SwitchToWindow(plan) => {
                            // Still verify show/clear marker cleanly via restore_entries.
                            self.show_windows(&[h]);
                            return Some(self.apply_switch_plan(plan));
                        }
                        ReshowAction::KeepShown => {
                            self.show_windows(&[h]);
                        }
                        ReshowAction::Rehide => {
                            self.hide_windows(&[h]);
                        }
                        ReshowAction::LeaveFamilyOnAllDesktops { show_siblings } => {
                            self.show_windows(&show_siblings);
                        }
                        ReshowAction::Ignore => {}
                    }
                } else if self.ops.is_managed(h) {
                    let owner = self.ops.owner_of(h);
                    let min = self.ops.is_minimized(h);
                    let top = self.ops.is_topmost(h);
                    self.model.track_window(h, owner, false, true, min, top);
                }
                None
            }
            WinEvent::Foreground(h) => {
                if h == 0 || !self.ops.exists(h) {
                    return None;
                }
                if self.model.window(h).is_none() && self.ops.is_managed(h) {
                    let owner = self.ops.owner_of(h);
                    let min = self.ops.is_minimized(h);
                    let top = self.ops.is_topmost(h);
                    self.model.track_window(h, owner, false, true, min, top);
                }
                if let Some(plan) = self.model.on_foreground(h) {
                    return Some(self.apply_switch_plan(plan));
                }
                None
            }
        }
    }

    /// Shows every window recorded in the journal (owners before dialogs, common deadline).
    /// Keeps unresolved entries so a subsequent start or guard can still recover them.
    pub fn restore_all(&mut self) -> usize {
        self.restore_entries_common_deadline(self.journal.hidden.clone(), journal::RECOVER_BUDGET, true)
    }

    pub fn snapshot(&self, active: bool) -> Snapshot {
        let window_desktops = self
            .model
            .windows()
            .map(|w| (w.hwnd, if w.unhideable { None } else { w.desktop }))
            .collect();
        Snapshot {
            active,
            current: self.model.current(),
            desktops: self.model.desktops().to_vec(),
            window_desktops,
            hidden: self.model.hidden_hwnds(),
        }
    }
}

// ---------------------------------------------------------------- single worker thread + cached snapshot

type SwitchCallback = Arc<dyn Fn(SwitchNotice) + Send + Sync>;
type ChangeCallback = Arc<dyn Fn() + Send + Sync>;

enum Cmd {
    Event(WinEvent),
    SwitchTo(u64),
    SwitchDir(i32),
    SwitchToWindow(isize),
    NewDesktop(Option<String>),
    NewDesktopAndSwitch,
    NewDesktopAndMoveWindow(isize),
    CloseDesktop(u64),
    CloseCurrentDesktop,
    RenameDesktop(u64, String),
    ReorderDesktop(u64, usize),
    MoveWindow(isize, Option<u64>),
    PinWindow(isize, bool),
    Stop(mpsc::Sender<()>),
}

struct Handle {
    tx: Sender<Cmd>,
    watch_thread: u32,
}

static WORKER: Mutex<Option<Handle>> = Mutex::new(None);
static JOURNAL_PATH: Mutex<Option<PathBuf>> = Mutex::new(None);
static ONESHOT_RECOVERED: AtomicBool = AtomicBool::new(false);
static SNAPSHOT: OnceLock<RwLock<Snapshot>> = OnceLock::new();
static ON_SWITCH: Mutex<Option<SwitchCallback>> = Mutex::new(None);
static ON_CHANGE: Mutex<Vec<ChangeCallback>> = Mutex::new(Vec::new());

fn snap_lock() -> &'static RwLock<Snapshot> {
    SNAPSHOT.get_or_init(|| RwLock::new(Snapshot::default()))
}

fn publish_snapshot(s: Snapshot) {
    if let Ok(mut g) = snap_lock().write() {
        *g = s;
    }
}

fn send_cmd(cmd: Cmd) -> bool {
    let tx = WORKER.lock().unwrap_or_else(|p| p.into_inner()).as_ref().map(|h| h.tx.clone());
    tx.is_some_and(|tx| tx.send(cmd).is_ok())
}

pub fn set_on_switch(cb: impl Fn(SwitchNotice) + Send + Sync + 'static) {
    if let Ok(mut g) = ON_SWITCH.lock() {
        *g = Some(Arc::new(cb));
    }
}

pub fn subscribe(cb: impl Fn() + Send + Sync + 'static) {
    if let Ok(mut g) = ON_CHANGE.lock() {
        g.push(Arc::new(cb));
    }
}

fn emit_change() {
    let cbs: Vec<ChangeCallback> = ON_CHANGE.lock().unwrap_or_else(|p| p.into_inner()).clone();
    for cb in cbs {
        cb();
    }
}

fn emit_switch(notice: Option<SwitchNotice>) {
    let Some(n) = notice else { return };
    let on_switch = ON_SWITCH.lock().unwrap_or_else(|p| p.into_inner()).clone();
    if let Some(cb) = on_switch {
        cb(n);
    }
    emit_change();
}

/// Beside-mode one-shot recovery: runs once on a background thread without starting the service
/// or watcher (Rule 10, Finding 10 & 13).
pub fn recover_journal_once(config_dir: &Path) {
    let path = journal::path_in(config_dir);
    if let Ok(mut g) = JOURNAL_PATH.lock() {
        *g = Some(path);
    }
    if ONESHOT_RECOVERED.swap(true, Ordering::SeqCst) {
        return;
    }
    let dir = config_dir.to_path_buf();
    let _ = std::thread::Builder::new().name("rf-vdesk-recover".into()).spawn(move || {
        let mut logs = Vec::new();
        let rec = journal::recover(&dir, &mut |s| logs.push(s.to_string()));
        for l in logs {
            log::info!("{l}");
        }
        if rec.shown > 0 {
            emit_change();
        }
    });
}

/// Synchronous recovery entry point (kept for probes / tests).
pub fn recover_journal_at_start(config_dir: &Path) -> usize {
    let path = journal::path_in(config_dir);
    if let Ok(mut g) = JOURNAL_PATH.lock() {
        *g = Some(path.clone());
    }
    let mut core = VdeskCore::new(Win32Ops, path);
    core.recover_from_journal()
}

/// Starts the virtual desktop worker thread (shell mode only).
/// Rule 7 / Finding 9: if already running, DOES NOTHING AT ALL.
pub fn start(config_dir: &Path) {
    let mut g = WORKER.lock().unwrap_or_else(|p| p.into_inner());
    if g.is_some() {
        return;
    }
    let path = journal::path_in(config_dir);
    if let Ok(mut jp) = JOURNAL_PATH.lock() {
        *jp = Some(path.clone());
    }
    let (tx, rx): (Sender<Cmd>, Receiver<Cmd>) = mpsc::channel();
    let tx_events = tx.clone();
    let worker_spawned = std::thread::Builder::new().name("rf-vdesk-worker".into()).spawn(move || {
        let mut core = VdeskCore::new(Win32Ops, path);
        // Only recover once per process start (Finding 10).
        if !ONESHOT_RECOVERED.swap(true, Ordering::SeqCst) {
            let recovered = core.recover_from_journal();
            if recovered > 0 {
                log::info!("vdesk: recovered {recovered} window(s) before starting");
            }
        }
        core.adopt_existing();
        publish_snapshot(core.snapshot(true));
        emit_change();

        while let Ok(cmd) = rx.recv() {
            let mut notice = None;
            let mut dirty = false;
            match cmd {
                Cmd::Event(ev) => {
                    notice = core.on_event(ev);
                    dirty = true;
                }
                Cmd::SwitchTo(id) => {
                    notice = core.switch_to(id);
                    dirty = notice.is_some();
                }
                Cmd::SwitchDir(d) => {
                    notice = core.switch_dir(d);
                    dirty = notice.is_some();
                }
                Cmd::SwitchToWindow(h) => {
                    notice = core.switch_to_window(h);
                    dirty = true;
                }
                Cmd::NewDesktop(name) => {
                    let _ = core.new_desktop(name);
                    dirty = true;
                }
                Cmd::NewDesktopAndSwitch => {
                    notice = Some(core.new_desktop_and_switch());
                    dirty = true;
                }
                Cmd::NewDesktopAndMoveWindow(h) => {
                    let id = core.new_desktop(None);
                    dirty = core.move_window(h, Some(id)) || true;
                }
                Cmd::CloseDesktop(id) => {
                    if let Some(opt_n) = core.close_desktop(id) {
                        notice = opt_n;
                        dirty = true;
                    }
                }
                Cmd::CloseCurrentDesktop => {
                    notice = core.close_current_desktop();
                    dirty = notice.is_some();
                }
                Cmd::RenameDesktop(id, name) => {
                    dirty = core.rename_desktop(id, &name);
                }
                Cmd::ReorderDesktop(id, idx) => {
                    dirty = core.reorder_desktop(id, idx);
                }
                Cmd::MoveWindow(h, target) => {
                    dirty = core.move_window(h, target);
                }
                Cmd::PinWindow(h, all) => {
                    dirty = core.pin_window(h, all);
                }
                Cmd::Stop(done) => {
                    let n = core.restore_all();
                    if n > 0 {
                        log::info!("vdesk: restored {n} hidden window(s) on stop");
                    }
                    publish_snapshot(Snapshot::default());
                    let _ = done.send(());
                    return;
                }
            }
            if dirty {
                publish_snapshot(core.snapshot(true));
                if notice.is_some() {
                    emit_switch(notice);
                } else {
                    emit_change();
                }
            }
        }
    });
    if let Err(e) = worker_spawned {
        log::warn!("vdesk: could not start worker thread: {e}");
        return;
    }
    let watch_thread = spawn_watcher(tx_events).unwrap_or(0);
    *g = Some(Handle { tx, watch_thread });
    log::info!("vdesk: started (shell mode)");
}

/// Stops the service and waits up to 4 s for the worker to restore all hidden windows.
pub fn stop() {
    let handle = WORKER.lock().unwrap_or_else(|p| p.into_inner()).take();
    let Some(h) = handle else { return };
    if h.watch_thread != 0 {
        stop_watcher(h.watch_thread);
    }
    let (done_tx, done_rx) = mpsc::channel();
    if h.tx.send(Cmd::Stop(done_tx)).is_ok() {
        let _ = done_rx.recv_timeout(Duration::from_secs(4));
    }
    publish_snapshot(Snapshot::default());
    emit_change();
}

/// Best-effort panic-hook recovery using the shared `rf_shellguard::vdesk_journal::recover`.
pub fn restore_on_panic() {
    if let Ok(g) = JOURNAL_PATH.try_lock()
        && let Some(path) = g.clone()
        && let Some(dir) = path.parent()
    {
        let _ = journal::recover(dir, &mut |_| {});
    }
}

pub fn is_active() -> bool {
    WORKER.lock().unwrap_or_else(|p| p.into_inner()).is_some()
}

pub fn current_desktop() -> u64 {
    snap_lock().read().map(|s| s.current).unwrap_or(1)
}

pub fn is_on_current_desktop(hwnd: isize) -> bool {
    let Ok(s) = snap_lock().read() else { return true };
    if !s.active {
        return true;
    }
    match s.window_desktops.iter().find(|(h, _)| *h == hwnd) {
        Some((_, Some(d))) => *d == s.current,
        Some((_, None)) | None => true,
    }
}

pub fn snapshot() -> Snapshot {
    snap_lock().read().map(|s| s.clone()).unwrap_or_default()
}

pub fn is_hidden(hwnd: isize) -> bool {
    snap_lock().read().map(|s| s.active && s.hidden.contains(&hwnd)).unwrap_or(false)
}

pub fn hidden_hwnds() -> Vec<isize> {
    snap_lock().read().map(|s| if s.active { s.hidden.clone() } else { Vec::new() }).unwrap_or_default()
}

pub fn desktop_of(hwnd: isize) -> Option<Option<u64>> {
    let s = snap_lock().read().ok()?;
    if !s.active {
        return None;
    }
    s.window_desktops.iter().find(|(h, _)| *h == hwnd).map(|(_, d)| *d)
}

pub fn is_on_all_desktops(hwnd: isize) -> bool {
    let Ok(s) = snap_lock().read() else { return false };
    s.active && s.window_desktops.iter().any(|(h, d)| *h == hwnd && d.is_none())
}

pub fn switch_to(id: u64) {
    let _ = send_cmd(Cmd::SwitchTo(id));
}

pub fn switch_dir(delta: i32) {
    let _ = send_cmd(Cmd::SwitchDir(delta));
}

pub fn switch_to_window(hwnd: isize) {
    let _ = send_cmd(Cmd::SwitchToWindow(hwnd));
}

pub fn new_desktop(name: Option<String>) {
    let _ = send_cmd(Cmd::NewDesktop(name));
}

pub fn new_desktop_and_switch() {
    let _ = send_cmd(Cmd::NewDesktopAndSwitch);
}

pub fn new_desktop_and_move_window(hwnd: isize) {
    let _ = send_cmd(Cmd::NewDesktopAndMoveWindow(hwnd));
}

pub fn close_desktop(id: u64) {
    let _ = send_cmd(Cmd::CloseDesktop(id));
}

pub fn close_current_desktop() {
    let _ = send_cmd(Cmd::CloseCurrentDesktop);
}

pub fn rename_desktop(id: u64, name: &str) {
    let _ = send_cmd(Cmd::RenameDesktop(id, name.to_string()));
}

pub fn reorder_desktop(id: u64, to_index: usize) {
    let _ = send_cmd(Cmd::ReorderDesktop(id, to_index));
}

pub fn move_window(hwnd: isize, target: Option<u64>) {
    let _ = send_cmd(Cmd::MoveWindow(hwnd, target));
}

pub fn pin_window(hwnd: isize, all: bool) {
    let _ = send_cmd(Cmd::PinWindow(hwnd, all));
}

// ---------------------------------------------------------------- out-of-context WinEvent watcher

thread_local! {
    static EVENT_TX: std::cell::RefCell<Option<Sender<Cmd>>> = const { std::cell::RefCell::new(None) };
}

fn stop_watcher(tid: u32) {
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};
    unsafe {
        let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
    }
}

unsafe extern "system" fn win_event_proc(
    _hook: windows::Win32::UI::Accessibility::HWINEVENTHOOK,
    event: u32,
    hwnd: windows::Win32::Foundation::HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    use windows::Win32::UI::WindowsAndMessaging::{
        EVENT_OBJECT_CREATE, EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE, EVENT_OBJECT_SHOW, EVENT_SYSTEM_FOREGROUND,
    };
    if id_object != 0 || id_child != 0 || hwnd.is_invalid() {
        return;
    }
    let raw = hwnd.0 as isize;
    let ev = match event {
        EVENT_OBJECT_CREATE => WinEvent::Created(raw),
        EVENT_OBJECT_SHOW => WinEvent::Shown(raw),
        EVENT_OBJECT_HIDE => WinEvent::Hidden(raw),
        EVENT_OBJECT_DESTROY => WinEvent::Destroyed(raw),
        EVENT_SYSTEM_FOREGROUND => WinEvent::Foreground(raw),
        _ => return,
    };
    // Unbounded send: never blocks and never drops an event due to a busy lock!
    EVENT_TX.with(|c| {
        if let Some(tx) = c.borrow().as_ref() {
            let _ = tx.send(Cmd::Event(ev));
        }
    });
}

fn spawn_watcher(tx: Sender<Cmd>) -> std::io::Result<u32> {
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent};
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, EVENT_OBJECT_CREATE, EVENT_OBJECT_HIDE, EVENT_SYSTEM_FOREGROUND, GetMessageW, MSG, TranslateMessage,
        WINEVENT_OUTOFCONTEXT,
    };
    let (ready_tx, ready_rx) = mpsc::channel::<u32>();
    std::thread::Builder::new().name("rf-vdesk-watch".into()).spawn(move || {
        EVENT_TX.with(|c| *c.borrow_mut() = Some(tx));
        let ranges = [
            (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
            (EVENT_OBJECT_CREATE, EVENT_OBJECT_HIDE),
        ];
        let hooks: Vec<_> = ranges
            .iter()
            .map(|&(a, b)| unsafe { SetWinEventHook(a, b, None, Some(win_event_proc), 0, 0, WINEVENT_OUTOFCONTEXT) })
            .collect();
        let _ = ready_tx.send(unsafe { GetCurrentThreadId() });
        let mut msg = MSG::default();
        unsafe {
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            for h in hooks {
                if !h.is_invalid() {
                    let _ = UnhookWinEvent(h);
                }
            }
        }
    })?;
    Ok(ready_rx.recv().unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Default)]
    struct World {
        ids: HashMap<isize, journal::LiveIdentity>,
        owners: HashMap<isize, isize>,
        min: HashSet<isize>,
        visible: HashSet<isize>,
        refuse_marker: HashSet<isize>,
        refuse_hide: HashSet<isize>,
        refuse_show: HashSet<isize>,
        /// Hides that return `true` from `hide_async` but stay visible past VERIFY_BUDGET (Finding 2).
        slow_hide: HashSet<isize>,
        /// Mutate identity on the 2nd identity read (simulates handle reuse right before hide — Finding 5).
        reuse_before_hide: Option<(isize, journal::LiveIdentity)>,
        /// Window hidden during LATE_HIDE_DELAY sleep (real Finding 18 test).
        late_hide_on_sleep: Option<isize>,
        foreground: isize,
        calls: Vec<String>,
        journal_at_hide: Vec<usize>,
        journal_path: PathBuf,
        now: Option<Instant>,
        slept_late: bool,
    }

    #[derive(Clone)]
    struct FakeOps(Rc<RefCell<World>>);

    impl WindowOps for FakeOps {
        fn exists(&self, h: isize) -> bool {
            self.0.borrow().ids.get(&h).is_some_and(|i| i.exists)
        }
        fn is_visible(&self, h: isize) -> bool {
            self.0.borrow().visible.contains(&h)
        }
        fn is_minimized(&self, h: isize) -> bool {
            self.0.borrow().min.contains(&h)
        }
        fn is_topmost(&self, _h: isize) -> bool { false }
        fn identity(&self, h: isize) -> journal::LiveIdentity {
            let mut w = self.0.borrow_mut();
            let already_marked = w.ids.get(&h).is_some_and(|i| i.marker.is_some());
            if already_marked
                && let Some((target, new_id)) = w.reuse_before_hide.take()
                && target == h
            {
                w.ids.insert(h, new_id.clone());
                return new_id;
            }
            w.ids.get(&h).cloned().unwrap_or(journal::LiveIdentity {
                exists: false, pid: None, start: None, session_id: None, class: None, marker: None, marker_unreadable: false,
            })
        }
        fn set_marker(&mut self, h: isize, m: u64) -> bool {
            let mut w = self.0.borrow_mut();
            if w.refuse_marker.contains(&h) {
                return false;
            }
            if let Some(i) = w.ids.get_mut(&h) {
                i.marker = Some(m);
            }
            true
        }
        fn clear_marker(&mut self, h: isize) {
            let mut w = self.0.borrow_mut();
            if let Some(i) = w.ids.get_mut(&h) {
                i.marker = None;
            }
            w.calls.push(format!("clear:{h}"));
        }
        fn owner_of(&self, h: isize) -> Option<isize> {
            self.0.borrow().owners.get(&h).copied()
        }
        fn last_enabled_popup(&self, h: isize) -> isize { h }
        fn is_foreground(&self, h: isize) -> bool {
            self.0.borrow().foreground == h
        }
        fn is_managed(&self, h: isize) -> bool {
            self.exists(h)
        }
        fn enum_windows(&self) -> Vec<isize> {
            self.0.borrow().ids.keys().copied().collect()
        }
        fn hide_async(&mut self, h: isize) -> bool {
            let mut w = self.0.borrow_mut();
            let saved = Journal::load(&w.journal_path);
            w.journal_at_hide.push(saved.hidden.len());
            if w.refuse_hide.contains(&h) {
                w.calls.push(format!("hide-refused:{h}"));
                return false;
            }
            if w.slow_hide.contains(&h) {
                // Returns true (queued) but remains visible past VERIFY_BUDGET!
                w.calls.push(format!("hide-slow:{h}"));
                return true;
            }
            w.visible.remove(&h);
            w.calls.push(format!("hide:{h}"));
            true
        }
        fn show_async(&mut self, h: isize, min: bool) -> bool {
            let mut w = self.0.borrow_mut();
            w.calls.push(format!("show:{h}:min={min}"));
            if w.refuse_show.contains(&h) {
                return false;
            }
            w.visible.insert(h);
            true
        }
        fn activate(&mut self, h: isize) -> bool {
            let mut w = self.0.borrow_mut();
            w.foreground = h;
            w.calls.push(format!("activate:{h}"));
            true
        }
        fn activate_desktop(&mut self) {
            self.0.borrow_mut().calls.push("activate-desktop".into());
        }
        fn sleep(&mut self, d: Duration) {
            let mut w = self.0.borrow_mut();
            let cur = w.now.unwrap_or_else(Instant::now);
            w.now = Some(cur + d);
            if d == LATE_HIDE_DELAY && !w.slept_late {
                w.slept_late = true;
                if let Some(target) = w.late_hide_on_sleep.take() {
                    w.visible.remove(&target);
                }
            }
        }
        fn now(&self) -> Instant {
            self.0.borrow().now.unwrap_or_else(Instant::now)
        }
    }

    fn temp_path(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rf-vdesk-core-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        journal::path_in(&dir)
    }

    fn lid(pid: u32, start: u64, class: &str) -> journal::LiveIdentity {
        journal::LiveIdentity::readable(pid, start, 1, class, None)
    }

    #[test]
    fn finding_1_dialog_hidden_owner_refuses_shows_dialog_back_before_removing_entry() {
        let path = temp_path("f1");
        let w = Rc::new(RefCell::new(World { journal_path: path.clone(), now: Some(Instant::now()), ..Default::default() }));
        w.borrow_mut().ids.insert(10, lid(100, 1000, "Owner"));
        w.borrow_mut().ids.insert(11, lid(100, 1000, "#32770"));
        w.borrow_mut().owners.insert(11, 10);
        w.borrow_mut().visible.insert(10);
        w.borrow_mut().visible.insert(11);
        // Owner refuses hide, dialog hides first (depth 1 -> hidden before owner depth 0).
        w.borrow_mut().refuse_hide.insert(10);

        let mut core = VdeskCore::new(FakeOps(w.clone()), path.clone());
        core.adopt_existing();
        core.new_desktop_and_switch();

        assert!(w.borrow().visible.contains(&10), "owner stayed visible");
        assert!(w.borrow().visible.contains(&11), "dialog MUST be shown back when owner refused hide!");
        assert!(w.borrow().calls.iter().any(|c| c.starts_with("show:11:")), "show must be queued for dialog");
        assert!(Journal::load(&path).hidden.is_empty(), "journal cleared only after dialog confirmed visible");
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn finding_2_slow_hide_queues_show_after_it_and_keeps_entry_if_unresolved() {
        let path = temp_path("f2");
        let w = Rc::new(RefCell::new(World { journal_path: path.clone(), now: Some(Instant::now()), ..Default::default() }));
        w.borrow_mut().ids.insert(1, lid(10, 100, "App"));
        w.borrow_mut().visible.insert(1);
        w.borrow_mut().slow_hide.insert(1);

        let mut core = VdeskCore::new(FakeOps(w.clone()), path.clone());
        core.adopt_existing();
        core.new_desktop_and_switch();

        assert!(w.borrow().calls.iter().any(|c| c.starts_with("show:1:")), "must queue show after slow hide");
        assert!(w.borrow().visible.contains(&1));
        assert!(Journal::load(&path).hidden.is_empty());

        // If the rollback show is refused too, the journal entry MUST stay unresolved (Rule 1).
        let path2 = temp_path("f2-unresolved");
        let w2 = Rc::new(RefCell::new(World { journal_path: path2.clone(), now: Some(Instant::now()), ..Default::default() }));
        w2.borrow_mut().ids.insert(2, lid(10, 100, "App"));
        w2.borrow_mut().visible.insert(2);
        w2.borrow_mut().slow_hide.insert(2);
        w2.borrow_mut().refuse_show.insert(2);

        let mut core2 = VdeskCore::new(FakeOps(w2.clone()), path2.clone());
        core2.adopt_existing();
        core2.new_desktop_and_switch();
        assert!(w2.borrow().calls.iter().any(|c| c.starts_with("show:2:")), "must still queue show");
        assert_eq!(Journal::load(&path2).hidden.len(), 1, "unresolved entry must stay in journal");

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
        let _ = std::fs::remove_dir_all(path2.parent().unwrap());
    }

    #[test]
    fn finding_5_handle_reused_right_before_hide_is_not_hidden() {
        let path = temp_path("f5");
        let w = Rc::new(RefCell::new(World { journal_path: path.clone(), now: Some(Instant::now()), ..Default::default() }));
        w.borrow_mut().ids.insert(1, lid(10, 100, "App"));
        w.borrow_mut().visible.insert(1);

        let mut core = VdeskCore::new(FakeOps(w.clone()), path.clone());
        core.adopt_existing();
        // Reuse handle right when hide loop re-checks identity!
        w.borrow_mut().reuse_before_hide = Some((1, journal::LiveIdentity::readable(999, 888, 1, "OtherApp", None)));
        core.new_desktop_and_switch();
        assert!(w.borrow().visible.contains(&1), "reused handle must NOT be hidden");
        assert!(!w.borrow().calls.iter().any(|c| c == "hide:1"));
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn finding_18_real_late_hide_is_caught_and_restored_on_second_pass() {
        let path = temp_path("f18");
        let mut j = Journal::default();
        j.record_hidden(HiddenEntry { hwnd: 30, pid: 300, start: 3000, session_id: 1, class: "App".into(), marker: 55, minimized: false, topmost: false, depth: 0 });
        j.save(&path).unwrap();

        let w = Rc::new(RefCell::new(World { journal_path: path.clone(), now: Some(Instant::now()), ..Default::default() }));
        w.borrow_mut().ids.insert(30, journal::LiveIdentity::readable(300, 3000, 1, "App", Some(55)));
        w.borrow_mut().late_hide_on_sleep = Some(30); // hidden DURING the LATE_HIDE_DELAY sleep!

        let mut core = VdeskCore::new(FakeOps(w.clone()), path.clone());
        assert_eq!(core.recover_from_journal(), 1);
        assert!(w.borrow().visible.contains(&30), "late-hidden window must be visible after recovery");
        assert_eq!(w.borrow().calls.iter().filter(|c| c.starts_with("show:30:")).count(), 2, "must re-queue show after late hide");
        assert!(Journal::load(&path).hidden.is_empty());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn finding_12_closing_non_current_desktop_restores_moved_windows_in_core() {
        let path = temp_path("f12");
        let w = Rc::new(RefCell::new(World { journal_path: path.clone(), now: Some(Instant::now()), ..Default::default() }));
        w.borrow_mut().ids.insert(1, lid(10, 100, "D1App"));
        w.borrow_mut().ids.insert(2, lid(20, 200, "D2App"));
        w.borrow_mut().visible.insert(1);
        w.borrow_mut().visible.insert(2);

        let mut core = VdeskCore::new(FakeOps(w.clone()), path.clone());
        w.borrow_mut().ids.remove(&2);
        w.borrow_mut().visible.remove(&2);
        core.adopt_existing();
        let d2 = core.new_desktop_and_switch().to;
        assert!(!w.borrow().visible.contains(&1));
        w.borrow_mut().ids.insert(2, lid(20, 200, "D2App"));
        w.borrow_mut().visible.insert(2);
        core.adopt_existing();
        core.switch_to(1);
        assert!(w.borrow().visible.contains(&1));
        assert!(!w.borrow().visible.contains(&2));

        // Close Desktop 2 while staying on Desktop 1 -> window 2 moves to Desktop 1 and MUST be shown!
        core.close_desktop(d2);
        assert!(w.borrow().visible.contains(&2), "window moved onto current desktop must be shown");
        assert!(Journal::load(&path).hidden.is_empty());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn writes_journal_with_marker_before_hiding_and_restores_owners_first() {
        let path = temp_path("owners-first");
        let w = Rc::new(RefCell::new(World { journal_path: path.clone(), now: Some(Instant::now()), ..Default::default() }));
        w.borrow_mut().ids.insert(1, lid(10, 100, "App"));
        w.borrow_mut().ids.insert(2, lid(10, 100, "#32770"));
        w.borrow_mut().owners.insert(2, 1);
        w.borrow_mut().visible.insert(1);
        w.borrow_mut().visible.insert(2);

        let mut core = VdeskCore::new(FakeOps(w.clone()), path.clone());
        core.adopt_existing();
        core.new_desktop_and_switch();
        assert!(w.borrow().journal_at_hide.iter().all(|&n| n == 2));
        w.borrow_mut().calls.clear();

        assert_eq!(core.restore_all(), 2);
        let wb = w.borrow();
        let shows: Vec<&str> = wb.calls.iter().map(String::as_str).filter(|c| c.starts_with("show:")).collect();
        assert_eq!(shows, vec!["show:1:min=false", "show:2:min=false"], "owner before dialog");
        assert!(Journal::load(&path).hidden.is_empty());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn failed_journal_write_refuses_to_hide_anything() {
        let dir = std::env::temp_dir().join(format!("rf-vdesk-failwrite-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bad_journal_path = dir.join("vdesk.json");
        std::fs::create_dir_all(&bad_journal_path).unwrap();

        let w = Rc::new(RefCell::new(World { journal_path: bad_journal_path.clone(), now: Some(Instant::now()), ..Default::default() }));
        w.borrow_mut().ids.insert(1, lid(10, 100, "App"));
        w.borrow_mut().visible.insert(1);

        let mut core = VdeskCore::new(FakeOps(w.clone()), bad_journal_path);
        assert!(core.journal_blocked.is_some(), "unreadable journal must block hiding");
        core.adopt_existing();
        core.new_desktop_and_switch();
        assert!(w.borrow().visible.contains(&1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn family_with_elevated_member_stays_visible_together() {
        let path = temp_path("elev-family");
        let w = Rc::new(RefCell::new(World { journal_path: path.clone(), now: Some(Instant::now()), ..Default::default() }));
        w.borrow_mut().ids.insert(10, lid(100, 1000, "App"));
        w.borrow_mut().ids.insert(11, lid(100, 1000, "#32770"));
        w.borrow_mut().owners.insert(11, 10);
        w.borrow_mut().visible.insert(10);
        w.borrow_mut().visible.insert(11);
        w.borrow_mut().refuse_marker.insert(11);

        let mut core = VdeskCore::new(FakeOps(w.clone()), path.clone());
        core.adopt_existing();
        core.new_desktop_and_switch();
        assert!(w.borrow().visible.contains(&10));
        assert!(w.borrow().visible.contains(&11));
        assert!(core.model.is_on_all_desktops(10));
        assert!(core.model.is_on_all_desktops(11));
        assert!(Journal::load(&path).hidden.is_empty());
        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
