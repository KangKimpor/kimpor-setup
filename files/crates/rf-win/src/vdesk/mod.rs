//! Our own virtual desktops, used only while `explorer.exe` is not the Windows shell.
//!
//! # One membership model
//!
//! This module is the single source of truth for "which desktop is this window on" for both Docks,
//! Task View, Alt+Tab, app launch matching, Win+D, and full-screen detection:
//! - [`is_on_current_desktop`], [`desktop_of`], [`is_hidden`], [`hidden_hwnds`], [`snapshot`]
//! - [`subscribe`] / [`set_on_switch`] notify listeners whenever membership or active desktop changes.
//!
//! # External integration for `kimpors-dock.exe` (macOS Dock)
//!
//! `kimpors-dock.exe` is a separate executable in `src/` and is not wired here. To integrate:
//! 1. **Toggle Task View:** post the registered window message [`TOGGLE_TASK_VIEW_MSG_NAME`]
//!    (`"Kimpors.ToggleTaskView"`) to the host's `Shell_TrayWnd`:
//!    `PostMessageW(FindWindowW("Shell_TrayWnd", NULL), RegisterWindowMessageW("Kimpors.ToggleTaskView"), 0, 0)`.
//! 2. **Desktop state:** read `<KIMPORS_FILES_CONFIG_DIR>/vdesk.json` (format documented in
//!    [`journal`]) to know the current desktop id, desktop names/order, and which windows are
//!    currently hidden on other desktops (`hidden[].hwnd` + `pid`/`start`/`marker`).

pub mod apply;
pub mod journal;
pub mod model;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use apply::{LATE_HIDE_DELAY, RestoreResult, Win32Ops, WindowOps, restore_entry, wait_visible};
use journal::{HiddenEntry, Journal, new_marker};
use model::{Desktop, DesktopModel, ReshowAction, SwitchPlan};

/// Registered window message name that `kimpors-dock.exe` posts to the host's `Shell_TrayWnd`.
pub const TOGGLE_TASK_VIEW_MSG_NAME: &str = "Kimpors.ToggleTaskView";

/// Session message id for [`TOGGLE_TASK_VIEW_MSG_NAME`].
pub fn toggle_task_view_msg_id() -> u32 {
    static ID: OnceLock<u32> = OnceLock::new();
    *ID.get_or_init(|| unsafe {
        windows::Win32::UI::WindowsAndMessaging::RegisterWindowMessageW(windows::core::w!("Kimpors.ToggleTaskView"))
    })
}

/// Snapshot of the current virtual desktop state for UI and menus.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub active: bool,
    pub current: u64,
    pub desktops: Vec<Desktop>,
    pub window_desktops: Vec<(isize, Option<u64>)>,
    pub hidden: Vec<isize>,
}

/// Info emitted whenever the active desktop changes (drives the brief switch OSD).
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

/// How long we recognize a WinEvent as caused by our own `ShowWindowAsync` call.
const IN_FLIGHT_WINDOW: Duration = Duration::from_millis(600);

/// Orchestrator combining [`DesktopModel`], [`Journal`], and [`WindowOps`].
pub struct VdeskCore<O: WindowOps> {
    pub model: DesktopModel,
    pub ops: O,
    pub journal: Journal,
    journal_path: PathBuf,
    /// `(hwnd -> (expecting_hidden, deadline))` to tell our own hide/show events apart from app events.
    in_flight: HashMap<isize, (bool, Instant)>,
}

impl<O: WindowOps> VdeskCore<O> {
    pub fn new(ops: O, journal_path: PathBuf) -> Self {
        let journal = Journal::load(&journal_path);
        let desktops: Vec<Desktop> = journal.desktops.iter().cloned().map(journal::desktop_of).collect();
        let model = DesktopModel::from_saved(desktops, journal.current);
        Self { model, ops, journal, journal_path, in_flight: HashMap::new() }
    }

    fn sync_journal_desktops(&mut self) {
        self.journal.version = journal::VERSION;
        self.journal.current = self.model.current();
        self.journal.desktops = self.model.desktops().iter().map(journal::saved_of).collect();
    }

    fn try_save_journal(&mut self) -> bool {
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
        self.in_flight.insert(hwnd, (expecting_hidden, Instant::now() + IN_FLIGHT_WINDOW));
    }

    fn take_own_event(&mut self, hwnd: isize, is_hide_event: bool) -> bool {
        let now = Instant::now();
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

    /// Restores every matching window recorded in `vdesk.json` (owners before dialogs).
    /// Handles asynchronous hides that land late by re-checking unresolved or just-visible entries
    /// after [`LATE_HIDE_DELAY`]. Keeps unresolved entries in the journal; removes entries only
    /// once confirmed visible or gone / mismatched.
    pub fn recover_from_journal(&mut self) -> usize {
        if self.journal.hidden.is_empty() {
            return 0;
        }
        let mut shown = self.recover_pass();
        // Catch async hide requests from a crashed host that landed just after the first check.
        if !self.journal.hidden.is_empty() || shown > 0 {
            let candidates: Vec<HiddenEntry> = self.journal.hidden.clone();
            if !candidates.is_empty() {
                self.ops.sleep(LATE_HIDE_DELAY);
                shown += self.recover_pass();
            }
        }
        shown
    }

    fn recover_pass(&mut self) -> usize {
        let mut entries = std::mem::take(&mut self.journal.hidden);
        entries.sort_by_key(|e| (e.depth, e.hwnd));
        let mut kept = Vec::new();
        let mut shown = 0usize;
        for entry in entries {
            match restore_entry(&mut self.ops, &entry) {
                RestoreResult::Shown => {
                    shown += 1;
                    self.model.mark_shown(entry.hwnd);
                }
                RestoreResult::Forgotten => {
                    self.model.untrack_window(entry.hwnd);
                }
                RestoreResult::Unresolved => {
                    kept.push(entry);
                }
            }
        }
        self.journal.hidden = kept;
        let _ = self.try_save_journal();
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

    /// Hides `hwnds`, grouped by ownership family.
    /// Rules enforced:
    /// - Full identity (`pid`, `start`, `session_id`, `class`) + random `SetPropW` marker required.
    /// - Journal written and flushed (`sync_all`) **BEFORE** calling `hide_async`.
    /// - If recording fails, or any needed member can't be identified/marked/hidden, the **entire
    ///   family** stays visible on all desktops and any already-hidden sibling is shown back.
    fn hide_windows(&mut self, hwnds: &[isize]) {
        if hwnds.is_empty() {
            return;
        }
        let mut pending: Vec<HiddenEntry> = Vec::new();
        let mut abort_families: Vec<isize> = Vec::new();
        let mut created_markers: Vec<isize> = Vec::new();

        for &h in hwnds {
            if !self.ops.is_managed(h) {
                continue;
            }
            let Some(id) = self.ops.identity(h) else {
                abort_families.push(h);
                continue;
            };
            if !id.is_complete() {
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
                pid: id.pid,
                start: id.start,
                session_id: id.session_id,
                class: id.class,
                marker,
                minimized: self.ops.is_minimized(h),
                topmost: self.ops.is_topmost(h),
                depth: self.model.owner_depth(h) as u32,
            };
            self.journal.record_hidden(entry.clone());
            pending.push(entry);
        }

        // If any member couldn't be identified or marked, abort its whole family before hiding anything.
        if !abort_families.is_empty() {
            let mut to_show = Vec::new();
            let mut aborted_set = std::collections::HashSet::new();
            for bad in abort_families {
                for m in self.model.family_members(bad) {
                    aborted_set.insert(m);
                }
                to_show.extend(self.model.mark_family_unhideable(bad));
            }
            pending.retain(|e| !aborted_set.contains(&e.hwnd));
            for h in aborted_set {
                self.journal.remove_hidden(h);
                if created_markers.contains(&h) {
                    self.ops.clear_marker(h);
                }
            }
            if !to_show.is_empty() {
                self.show_windows(&to_show);
            }
        }

        if pending.is_empty() {
            return;
        }

        // CRITICAL: journal must be written and flushed to disk BEFORE calling ShowWindowAsync.
        if !self.try_save_journal() {
            for e in pending {
                self.journal.remove_hidden(e.hwnd);
                self.ops.clear_marker(e.hwnd);
            }
            return;
        }

        let mut failed_families: Vec<isize> = Vec::new();
        for entry in pending {
            self.mark_in_flight(entry.hwnd, true);
            if self.ops.hide_async(entry.hwnd) && wait_visible(&mut self.ops, entry.hwnd, false) {
                self.model.mark_hidden(entry.hwnd, true, entry.minimized, entry.topmost);
            } else {
                self.in_flight.remove(&entry.hwnd);
                failed_families.push(entry.hwnd);
            }
        }

        if !failed_families.is_empty() {
            let mut show_siblings = Vec::new();
            for bad in failed_families {
                show_siblings.extend(self.model.mark_family_unhideable(bad));
                for m in self.model.family_members(bad) {
                    self.journal.remove_hidden(m);
                    self.ops.clear_marker(m);
                }
            }
            let _ = self.try_save_journal();
            if !show_siblings.is_empty() {
                self.show_windows(&show_siblings);
            }
        }
    }

    /// Shows `hwnds` (sorted owners-before-dialogs), only if recorded in the journal with matching
    /// full identity and marker. Keeps unresolved entries in the journal.
    fn show_windows(&mut self, hwnds: &[isize]) {
        if hwnds.is_empty() {
            return;
        }
        let mut ordered = hwnds.to_vec();
        self.model.sort_owners_first(&mut ordered);
        let mut changed = false;
        for h in ordered {
            let Some(pos) = self.journal.hidden.iter().position(|e| e.hwnd == h) else {
                self.model.mark_shown(h);
                continue;
            };
            let entry = self.journal.hidden[pos].clone();
            self.mark_in_flight(h, false);
            match restore_entry(&mut self.ops, &entry) {
                RestoreResult::Shown => {
                    self.journal.remove_hidden(h);
                    self.model.mark_shown(h);
                    changed = true;
                }
                RestoreResult::Forgotten => {
                    self.journal.remove_hidden(h);
                    self.model.untrack_window(h);
                    changed = true;
                }
                RestoreResult::Unresolved => {
                    // Keep entry in journal until confirmed visible or gone.
                }
            }
        }
        if changed {
            let _ = self.try_save_journal();
        }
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
        let plan = self.model.switch_to(id).unwrap();
        self.apply_switch_plan(plan)
    }

    pub fn close_desktop(&mut self, id: u64) -> Option<Option<SwitchNotice>> {
        let closed = self.model.close_desktop(id)?;
        let notice = closed.switch.map(|plan| self.apply_switch_plan(plan));
        if notice.is_none() {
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
                // Distinguish our own SW_HIDE events from the app hiding its own window.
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
                            self.journal.remove_hidden(h);
                            self.ops.clear_marker(h);
                            return Some(self.apply_switch_plan(plan));
                        }
                        ReshowAction::KeepShown => {
                            self.journal.remove_hidden(h);
                            self.ops.clear_marker(h);
                            let _ = self.try_save_journal();
                        }
                        ReshowAction::Rehide => {
                            // Re-hide and ensure it stays journaled.
                            self.hide_windows(&[h]);
                        }
                        ReshowAction::LeaveFamilyOnAllDesktops { show_siblings } => {
                            self.journal.remove_hidden(h);
                            self.ops.clear_marker(h);
                            self.show_windows(&show_siblings);
                            let _ = self.try_save_journal();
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

    /// Shows every window recorded in the journal (owners before dialogs).
    /// Keeps unresolved entries so a subsequent start or guard can still recover them.
    pub fn restore_all(&mut self) -> usize {
        self.recover_pass()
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

// ---------------------------------------------------------------- global service (shell mode only)

type SwitchCallback = std::sync::Arc<dyn Fn(SwitchNotice) + Send + Sync>;
type ChangeCallback = std::sync::Arc<dyn Fn() + Send + Sync>;

struct GlobalService {
    core: Option<VdeskCore<Win32Ops>>,
    watch_thread: u32,
    journal_path: Option<PathBuf>,
    on_switch: Option<SwitchCallback>,
    on_change: Vec<ChangeCallback>,
}

static SERVICE: Mutex<GlobalService> = Mutex::new(GlobalService {
    core: None,
    watch_thread: 0,
    journal_path: None,
    on_switch: None,
    on_change: Vec::new(),
});

/// Single shared recovery entry point callable from host start, shutdown, panic, or guard.
pub fn recover_journal_at_start(config_dir: &Path) -> usize {
    let path = journal::path_in(config_dir);
    let mut core = VdeskCore::new(Win32Ops, path.clone());
    let n = core.recover_from_journal();
    if let Ok(mut g) = SERVICE.lock() {
        g.journal_path = Some(path);
    }
    if n > 0 {
        log::info!("vdesk: recovered {n} hidden window(s) from {}", journal::FILE_NAME);
    }
    n
}

pub fn set_on_switch(cb: impl Fn(SwitchNotice) + Send + Sync + 'static) {
    if let Ok(mut g) = SERVICE.lock() {
        g.on_switch = Some(std::sync::Arc::new(cb));
    }
}

/// Registers a plain change callback notified when desktop membership or active desktop changes.
pub fn subscribe(cb: impl Fn() + Send + Sync + 'static) {
    if let Ok(mut g) = SERVICE.lock() {
        g.on_change.push(std::sync::Arc::new(cb));
    }
}

fn emit_change() {
    let cbs: Vec<ChangeCallback> = {
        let g = SERVICE.lock().unwrap_or_else(|p| p.into_inner());
        g.on_change.clone()
    };
    for cb in cbs {
        cb();
    }
}

fn emit_switch(notice: Option<SwitchNotice>) {
    let Some(n) = notice else { return };
    let (on_switch, on_change) = {
        let g = SERVICE.lock().unwrap_or_else(|p| p.into_inner());
        (g.on_switch.clone(), g.on_change.clone())
    };
    if let Some(cb) = on_switch {
        cb(n);
    }
    for cb in on_change {
        cb();
    }
}

pub fn start(config_dir: &Path) {
    let path = journal::path_in(config_dir);
    let mut core = VdeskCore::new(Win32Ops, path.clone());
    let recovered = core.recover_from_journal();
    if recovered > 0 {
        log::info!("vdesk: recovered {recovered} window(s) before starting");
    }
    core.adopt_existing();
    let watch_thread = {
        let mut g = SERVICE.lock().unwrap_or_else(|p| p.into_inner());
        if g.core.is_some() {
            return;
        }
        g.journal_path = Some(path);
        g.core = Some(core);
        g.watch_thread
    };
    if watch_thread == 0
        && let Ok(tid) = spawn_watcher()
        && let Ok(mut g) = SERVICE.lock()
    {
        g.watch_thread = tid;
    }
    log::info!("vdesk: started (shell mode)");
    emit_change();
}

pub fn stop() {
    let (tid, mut core) = {
        let mut g = SERVICE.lock().unwrap_or_else(|p| p.into_inner());
        (std::mem::take(&mut g.watch_thread), g.core.take())
    };
    if tid != 0 {
        stop_watcher(tid);
    }
    if let Some(ref mut c) = core {
        let n = c.restore_all();
        if n > 0 {
            log::info!("vdesk: restored {n} hidden window(s) on stop");
        }
    }
    emit_change();
}

pub fn restore_on_panic() {
    if let Ok(mut g) = SERVICE.try_lock() {
        if let Some(ref mut c) = g.core {
            let _ = c.restore_all();
            return;
        }
        if let Some(path) = g.journal_path.clone() {
            let mut c = VdeskCore::new(Win32Ops, path);
            let _ = c.recover_from_journal();
        }
    }
}

pub fn is_active() -> bool {
    SERVICE.lock().unwrap_or_else(|p| p.into_inner()).core.is_some()
}

pub fn current_desktop() -> u64 {
    SERVICE.lock().unwrap_or_else(|p| p.into_inner()).core.as_ref().map(|c| c.model.current()).unwrap_or(1)
}

pub fn is_on_current_desktop(hwnd: isize) -> bool {
    let g = SERVICE.lock().unwrap_or_else(|p| p.into_inner());
    g.core.as_ref().is_none_or(|c| c.model.is_on_current_desktop(hwnd))
}

pub fn snapshot() -> Snapshot {
    let g = SERVICE.lock().unwrap_or_else(|p| p.into_inner());
    match &g.core {
        Some(c) => c.snapshot(true),
        None => Snapshot {
            active: false,
            current: 1,
            desktops: vec![Desktop { id: 1, name: "Desktop 1".to_string() }],
            window_desktops: Vec::new(),
            hidden: Vec::new(),
        },
    }
}

pub fn is_hidden(hwnd: isize) -> bool {
    let g = SERVICE.lock().unwrap_or_else(|p| p.into_inner());
    g.core.as_ref().is_some_and(|c| c.model.is_hidden_by_us(hwnd))
}

pub fn hidden_hwnds() -> Vec<isize> {
    let g = SERVICE.lock().unwrap_or_else(|p| p.into_inner());
    g.core.as_ref().map(|c| c.model.hidden_hwnds()).unwrap_or_default()
}

pub fn desktop_of(hwnd: isize) -> Option<Option<u64>> {
    let g = SERVICE.lock().unwrap_or_else(|p| p.into_inner());
    g.core.as_ref()?.model.desktop_of(hwnd)
}

pub fn is_on_all_desktops(hwnd: isize) -> bool {
    let g = SERVICE.lock().unwrap_or_else(|p| p.into_inner());
    g.core.as_ref().is_some_and(|c| c.model.is_on_all_desktops(hwnd))
}

pub fn switch_to(id: u64) -> Option<SwitchNotice> {
    let notice = {
        let mut g = SERVICE.lock().unwrap_or_else(|p| p.into_inner());
        g.core.as_mut()?.switch_to(id)
    };
    emit_switch(notice.clone());
    notice
}

pub fn switch_dir(delta: i32) -> Option<SwitchNotice> {
    let notice = {
        let mut g = SERVICE.lock().unwrap_or_else(|p| p.into_inner());
        g.core.as_mut()?.switch_dir(delta)
    };
    emit_switch(notice.clone());
    notice
}

pub fn switch_to_window(hwnd: isize) -> Option<SwitchNotice> {
    let notice = {
        let mut g = SERVICE.lock().unwrap_or_else(|p| p.into_inner());
        g.core.as_mut()?.switch_to_window(hwnd)
    };
    emit_switch(notice.clone());
    notice
}

pub fn new_desktop(name: Option<String>) -> Option<u64> {
    let id = {
        let mut g = SERVICE.lock().unwrap_or_else(|p| p.into_inner());
        g.core.as_mut()?.new_desktop(name)
    };
    emit_change();
    Some(id)
}

pub fn new_desktop_and_switch() -> Option<SwitchNotice> {
    let notice = {
        let mut g = SERVICE.lock().unwrap_or_else(|p| p.into_inner());
        Some(g.core.as_mut()?.new_desktop_and_switch())
    };
    emit_switch(notice.clone());
    notice
}

pub fn close_desktop(id: u64) -> Option<Option<SwitchNotice>> {
    let res = {
        let mut g = SERVICE.lock().unwrap_or_else(|p| p.into_inner());
        g.core.as_mut()?.close_desktop(id)
    };
    if let Some(Some(ref n)) = res {
        emit_switch(Some(n.clone()));
    } else if res.is_some() {
        emit_change();
    }
    res
}

pub fn close_current_desktop() -> Option<SwitchNotice> {
    let notice = {
        let mut g = SERVICE.lock().unwrap_or_else(|p| p.into_inner());
        g.core.as_mut()?.close_current_desktop()
    };
    emit_switch(notice.clone());
    notice
}

pub fn rename_desktop(id: u64, name: &str) -> bool {
    let ok = {
        let mut g = SERVICE.lock().unwrap_or_else(|p| p.into_inner());
        g.core.as_mut().is_some_and(|c| c.rename_desktop(id, name))
    };
    if ok {
        emit_change();
    }
    ok
}

pub fn reorder_desktop(id: u64, to_index: usize) -> bool {
    let ok = {
        let mut g = SERVICE.lock().unwrap_or_else(|p| p.into_inner());
        g.core.as_mut().is_some_and(|c| c.reorder_desktop(id, to_index))
    };
    if ok {
        emit_change();
    }
    ok
}

pub fn move_window(hwnd: isize, target: Option<u64>) -> bool {
    let ok = {
        let mut g = SERVICE.lock().unwrap_or_else(|p| p.into_inner());
        g.core.as_mut().is_some_and(|c| c.move_window(hwnd, target))
    };
    if ok {
        emit_change();
    }
    ok
}

pub fn pin_window(hwnd: isize, all: bool) -> bool {
    let ok = {
        let mut g = SERVICE.lock().unwrap_or_else(|p| p.into_inner());
        g.core.as_mut().is_some_and(|c| c.pin_window(hwnd, all))
    };
    if ok {
        emit_change();
    }
    ok
}

// ---------------------------------------------------------------- out-of-context WinEvent watcher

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
    let notice = {
        let Ok(mut g) = SERVICE.try_lock() else { return };
        g.core.as_mut().and_then(|c| c.on_event(ev))
    };
    if notice.is_some() {
        emit_switch(notice);
    }
}

fn spawn_watcher() -> std::io::Result<u32> {
    use windows::Win32::System::Threading::GetCurrentThreadId;
    use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent};
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, EVENT_OBJECT_CREATE, EVENT_OBJECT_HIDE, EVENT_SYSTEM_FOREGROUND, GetMessageW, MSG, TranslateMessage,
        WINEVENT_OUTOFCONTEXT,
    };
    let (tx, rx) = std::sync::mpsc::channel::<u32>();
    std::thread::Builder::new().name("rf-vdesk-watch".into()).spawn(move || {
        let ranges = [
            (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
            (EVENT_OBJECT_CREATE, EVENT_OBJECT_HIDE),
        ];
        let hooks: Vec<_> = ranges
            .iter()
            .map(|&(a, b)| unsafe { SetWinEventHook(a, b, None, Some(win_event_proc), 0, 0, WINEVENT_OUTOFCONTEXT) })
            .collect();
        let _ = tx.send(unsafe { GetCurrentThreadId() });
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
    Ok(rx.recv().unwrap_or(0))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::{HashMap, HashSet};
    use std::rc::Rc;

    #[derive(Default)]
    struct World {
        ids: HashMap<isize, apply::WindowIdentity>,
        markers: HashMap<isize, u64>,
        owners: HashMap<isize, isize>,
        min: HashSet<isize>,
        visible: HashSet<isize>,
        refuse_marker: HashSet<isize>,
        refuse_hide: HashSet<isize>,
        refuse_show: HashSet<isize>,
        /// Window hides itself on the Nth sleep (simulates late async hide landing during recovery).
        late_hide_on_sleep: Option<isize>,
        foreground: isize,
        calls: Vec<String>,
        journal_at_hide: Vec<usize>,
        journal_path: PathBuf,
        sleeps: usize,
    }

    #[derive(Clone)]
    struct FakeOps(Rc<RefCell<World>>);

    impl WindowOps for FakeOps {
        fn exists(&self, h: isize) -> bool { self.0.borrow().ids.contains_key(&h) }
        fn is_visible(&self, h: isize) -> bool { self.0.borrow().visible.contains(&h) }
        fn is_minimized(&self, h: isize) -> bool { self.0.borrow().min.contains(&h) }
        fn is_topmost(&self, _h: isize) -> bool { false }
        fn identity(&self, h: isize) -> Option<apply::WindowIdentity> { self.0.borrow().ids.get(&h).cloned() }
        fn get_marker(&self, h: isize) -> Option<u64> { self.0.borrow().markers.get(&h).copied() }
        fn set_marker(&mut self, h: isize, m: u64) -> bool {
            let mut w = self.0.borrow_mut();
            if w.refuse_marker.contains(&h) {
                return false;
            }
            w.markers.insert(h, m);
            true
        }
        fn clear_marker(&mut self, h: isize) { self.0.borrow_mut().markers.remove(&h); }
        fn owner_of(&self, h: isize) -> Option<isize> { self.0.borrow().owners.get(&h).copied() }
        fn last_enabled_popup(&self, h: isize) -> isize { h }
        fn is_foreground(&self, h: isize) -> bool { self.0.borrow().foreground == h }
        fn is_managed(&self, h: isize) -> bool { self.0.borrow().ids.contains_key(&h) }
        fn enum_windows(&self) -> Vec<isize> { self.0.borrow().ids.keys().copied().collect() }
        fn hide_async(&mut self, h: isize) -> bool {
            let mut w = self.0.borrow_mut();
            let saved = Journal::load(&w.journal_path);
            w.journal_at_hide.push(saved.hidden.len());
            if w.refuse_hide.contains(&h) {
                return false;
            }
            w.visible.remove(&h);
            w.calls.push(format!("hide:{h}"));
            true
        }
        fn show_async(&mut self, h: isize, minimized: bool) -> bool {
            let mut w = self.0.borrow_mut();
            if w.refuse_show.contains(&h) {
                return false;
            }
            w.visible.insert(h);
            w.calls.push(format!("show:{h}:min={minimized}"));
            true
        }
        fn activate(&mut self, h: isize) -> bool {
            let mut w = self.0.borrow_mut();
            w.foreground = h;
            w.calls.push(format!("activate:{h}"));
            true
        }
        fn activate_desktop(&mut self) { self.0.borrow_mut().calls.push("activate-desktop".into()); }
        fn sleep(&mut self, _d: Duration) {
            let mut w = self.0.borrow_mut();
            w.sleeps += 1;
            if let Some(target) = w.late_hide_on_sleep.take() {
                w.visible.remove(&target);
            }
        }
    }

    fn temp_path(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rf-vdesk-core-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        journal::path_in(&dir)
    }

    fn id(pid: u32, start: u64, class: &str) -> apply::WindowIdentity {
        apply::WindowIdentity { pid, start, session_id: 1, class: class.into() }
    }

    #[test]
    fn writes_journal_with_marker_before_hiding_and_restores_owners_first() {
        let path = temp_path("owners-first");
        let w = Rc::new(RefCell::new(World { journal_path: path.clone(), ..Default::default() }));
        w.borrow_mut().ids.insert(1, id(10, 100, "App"));
        w.borrow_mut().ids.insert(2, id(10, 100, "#32770"));
        w.borrow_mut().owners.insert(2, 1);
        w.borrow_mut().visible.insert(1);
        w.borrow_mut().visible.insert(2);

        let mut core = VdeskCore::new(FakeOps(w.clone()), path.clone());
        core.adopt_existing();
        core.new_desktop_and_switch();
        assert!(w.borrow().journal_at_hide.iter().all(|&n| n == 2));
        assert!(w.borrow().markers.contains_key(&1) && w.borrow().markers.contains_key(&2));
        w.borrow_mut().calls.clear();

        assert_eq!(core.restore_all(), 2);
        assert_eq!(w.borrow().calls, vec!["show:1:min=false", "show:2:min=false"], "owner before dialog");
        assert!(Journal::load(&path).hidden.is_empty());

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn failed_journal_write_refuses_to_hide_anything() {
        // Use a directory path where a file is expected so atomic write fails deterministically.
        let dir = std::env::temp_dir().join(format!("rf-vdesk-failwrite-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let bad_journal_path = dir.join("vdesk.json");
        std::fs::create_dir_all(&bad_journal_path).unwrap(); // rename onto directory fails

        let w = Rc::new(RefCell::new(World { journal_path: bad_journal_path.clone(), ..Default::default() }));
        w.borrow_mut().ids.insert(1, id(10, 100, "App"));
        w.borrow_mut().visible.insert(1);

        let mut core = VdeskCore::new(FakeOps(w.clone()), bad_journal_path);
        core.adopt_existing();
        core.new_desktop_and_switch();
        assert!(w.borrow().visible.contains(&1), "window MUST NOT be hidden if journal write failed");
        assert_eq!(w.borrow().markers.get(&1), None, "marker cleared when hide aborted");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn family_with_elevated_member_stays_visible_together() {
        let path = temp_path("elev-family");
        let w = Rc::new(RefCell::new(World { journal_path: path.clone(), ..Default::default() }));
        w.borrow_mut().ids.insert(10, id(100, 1000, "App"));
        w.borrow_mut().ids.insert(11, id(100, 1000, "#32770"));
        w.borrow_mut().owners.insert(11, 10);
        w.borrow_mut().visible.insert(10);
        w.borrow_mut().visible.insert(11);
        w.borrow_mut().refuse_marker.insert(11); // elevated dialog cannot receive SetPropW

        let mut core = VdeskCore::new(FakeOps(w.clone()), path.clone());
        core.adopt_existing();
        core.new_desktop_and_switch();
        assert!(w.borrow().visible.contains(&10), "owner stays visible when dialog is elevated");
        assert!(w.borrow().visible.contains(&11));
        assert!(core.model.is_on_all_desktops(10));
        assert!(core.model.is_on_all_desktops(11));
        assert!(Journal::load(&path).hidden.is_empty());

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn recovery_forgets_marker_mismatch_and_keeps_unresolved_entries() {
        let path = temp_path("recover-strict");
        let mut j = Journal::default();
        j.record_hidden(HiddenEntry { hwnd: 10, pid: 100, start: 1000, session_id: 1, class: "App".into(), marker: 42, minimized: false, topmost: false, depth: 0 });
        j.record_hidden(HiddenEntry { hwnd: 20, pid: 200, start: 2000, session_id: 1, class: "App".into(), marker: 99, minimized: false, topmost: false, depth: 0 });
        j.save(&path).unwrap();

        let w = Rc::new(RefCell::new(World { journal_path: path.clone(), ..Default::default() }));
        w.borrow_mut().ids.insert(10, id(100, 1000, "App"));
        w.borrow_mut().markers.insert(10, 777); // reused handle inside same process: marker mismatch!
        w.borrow_mut().ids.insert(20, id(200, 2000, "App"));
        w.borrow_mut().markers.insert(20, 99);
        w.borrow_mut().refuse_show.insert(20); // cannot show right now -> unresolved!

        let mut core = VdeskCore::new(FakeOps(w.clone()), path.clone());
        assert_eq!(core.recover_from_journal(), 0);
        assert!(!w.borrow().visible.contains(&10), "marker mismatch must NEVER be shown");
        let left = Journal::load(&path).hidden;
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].hwnd, 20, "unresolved entry must remain in journal");

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn recovery_handles_late_async_hide() {
        let path = temp_path("late-hide");
        let mut j = Journal::default();
        j.record_hidden(HiddenEntry { hwnd: 30, pid: 300, start: 3000, session_id: 1, class: "App".into(), marker: 55, minimized: false, topmost: false, depth: 0 });
        j.save(&path).unwrap();

        let w = Rc::new(RefCell::new(World { journal_path: path.clone(), ..Default::default() }));
        w.borrow_mut().ids.insert(30, id(300, 3000, "App"));
        w.borrow_mut().markers.insert(30, 55);
        w.borrow_mut().refuse_show.insert(30); // first pass unresolved
        w.borrow_mut().late_hide_on_sleep = Some(30);

        let mut core = VdeskCore::new(FakeOps(w.clone()), path.clone());
        assert_eq!(core.recover_from_journal(), 0);
        assert!(w.borrow().sleeps >= 1, "recovery must re-check after a short delay");

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
