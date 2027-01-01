//! Our own virtual desktops, used only while `explorer.exe` is not the Windows shell (and only in a
//! session started and watched by `kimpors-shellguard.exe`).
//!
//! # Safety base: window marks only
//!
//! There is no file journal of hidden windows. Before any window is hidden, `SetPropW` writes
//! [`journal::MARKER_PROP`] (`desktop_id >= 1`) and reads it back. Recovery (`rf_shellguard::vdesk_journal::recover`)
//! enumerates windows carrying that mark, queues `ShowWindowAsync(SW_SHOWNA / SW_SHOWMINNOACTIVE)`
//! owners-before-dialogs with no waiting in between, always re-checks after `LATE_HIDE_DELAY`, and
//! removes the mark only from a window confirmed visible.
//!
//! # Threading model
//!
//! All window operations and waits run on ONE worker thread (`rf-vdesk-worker`). The UI thread and
//! the WinEvent hook only send commands over an unbounded channel and read a cached [`Snapshot`].
//!
//! # External integration for `kimpors-dock.exe` (macOS Dock)
//!
//! Post registered window message [`TOGGLE_TASK_VIEW_MSG_NAME`] (`"Kimpors.ToggleTaskView"`) to the
//! host's `Shell_TrayWnd`.

pub mod apply;
pub mod journal;
pub mod model;
pub mod pictures;
pub mod saved;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

use apply::{LATE_HIDE_DELAY, VERIFY_BUDGET, VERIFY_STEP, Win32Ops, WindowOps};
use model::{Desktop, DesktopModel, ReshowAction, SwitchPlan};
pub use pictures::{CAPTURE_BUDGET, CaptureOutcome, KeptPicture, PictureStore};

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
    /// Most-recently-used window handles per desktop (front first).
    pub mru: Vec<(u64, Vec<isize>)>,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            active: false,
            current: 1,
            desktops: vec![Desktop { id: 1, name: "Desktop 1".to_string() }],
            window_desktops: Vec::new(),
            hidden: Vec::new(),
            mru: Vec::new(),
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
/// Retry delays (seconds) for windows that could not be shown (H8).
const RETRY_BACKOFF_SECS: [u64; 4] = [2, 5, 15, 30];
/// A program that did not hide its window in time may still do it: Windows calls it hung only after 5 s without an answer.
const OVERDUE_HIDE: Duration = Duration::from_secs(6);

/// A hide that was asked for, with what the window was like then.
struct AskedHide {
    hwnd: isize,
    minimized: bool,
    topmost: bool,
    at: Instant,
    taken: bool,
}

/// The hides of one family: all of them are carried out, or none stays.
struct AskedFamily {
    fam: isize,
    asked: Vec<AskedHide>,
    /// Marked and not asked any more, because one before it failed.
    rest: Vec<isize>,
    failed: bool,
}

/// Orchestrator combining [`DesktopModel`] and [`WindowOps`] using window marks only.
pub struct VdeskCore<O: WindowOps> {
    pub model: DesktopModel,
    pub ops: O,
    /// Shared flag checked before every single hide (H6).
    stop_flag: Arc<AtomicBool>,
    /// `(hwnd -> (expecting_hidden, deadline))` to tell our own hide/show events from app events.
    in_flight: HashMap<isize, (bool, Instant)>,
    /// Windows that could not be shown yet: `(retry_attempt, next_try_at)` (H8).
    pub unresolved: HashMap<isize, (u32, Instant)>,
    /// Windows whose hide was asked for and not carried out in time, with the moment it was asked. Their mark stays until it is certain
    /// that the hide will not come any more.
    overdue: HashMap<isize, Instant>,
    /// Last pictures captured just before hiding (memory only, max 40).
    pub pictures: PictureStore,
    /// Set once a capture ran out of time; no other runs until that one has come back (`WindowOps::capture_free`).
    capture_stuck: bool,
}

impl<O: WindowOps> VdeskCore<O> {
    pub fn new(ops: O, stop_flag: Arc<AtomicBool>) -> Self {
        Self::with_model(ops, stop_flag, DesktopModel::new())
    }

    pub fn with_model(ops: O, stop_flag: Arc<AtomicBool>, model: DesktopModel) -> Self {
        Self {
            model,
            ops,
            stop_flag,
            in_flight: HashMap::new(),
            unresolved: HashMap::new(),
            overdue: HashMap::new(),
            pictures: PictureStore::new(),
            capture_stuck: false,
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

    fn record_unresolved(&mut self, hwnd: isize) {
        let now = self.ops.now();
        let entry = self.unresolved.entry(hwnd).or_insert((0, now));
        let idx = (entry.0 as usize).min(RETRY_BACKOFF_SECS.len() - 1);
        entry.1 = now + Duration::from_secs(RETRY_BACKOFF_SECS[idx]);
        entry.0 = entry.0.saturating_add(1);
    }

    /// The window is gone (or its handle is another window's now): nothing that was known about it applies.
    fn forget(&mut self, hwnd: isize) {
        self.in_flight.remove(&hwnd);
        self.unresolved.remove(&hwnd);
        self.overdue.remove(&hwnd);
        self.pictures.remove(hwnd);
        self.model.untrack_window(hwnd);
    }

    /// Reads existing windows into the model. One that still carries a mark was hidden by a host before us and could not be shown at
    /// our start: it is ours now, whatever kind of window it is, and is tried again until it is back.
    pub fn adopt_existing(&mut self) {
        let hwnds = self.ops.enum_windows();
        for h in hwnds {
            if self.ops.get_marker(h).is_some() && !self.model.is_hidden_by_us(h) {
                if self.ops.is_visible(h) {
                    self.overdue.insert(h, self.ops.now());
                } else {
                    let (owner, min, top) = (self.ops.owner_of(h), self.ops.is_minimized(h), self.ops.is_topmost(h));
                    self.model.adopt_hidden(h, owner, min, top);
                }
                self.record_unresolved(h);
            }
            if self.model.is_hidden_by_us(h) || !self.ops.is_managed(h) {
                continue;
            }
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

    /// Hides `hwnds` grouped by ownership family (M7 + H6):
    /// 1. Check `can_hide` and `set_marker` (with read-back) for the **entire family** first.
    /// 2. If any member fails, clear newly-set un-hidden marks for that family, mark the whole family
    ///    unhideable, and hide **none** of them.
    /// 3. Check `stop_flag` before every single `hide_async`.
    /// 4. All families are asked without waiting in between and then waited for together: one after the other, a desktop full of
    ///    windows took half a second to go away.
    /// 5. If a hide fails or times out, roll back the whole family via queued `show_async`, keeping
    ///    marks and `unresolved` entries on any member not confirmed visible (H8).
    fn hide_windows(&mut self, hwnds: &[isize]) {
        if hwnds.is_empty() || self.stop_flag.load(Ordering::Acquire) {
            return;
        }
        // Group requested handles by ownership family, preserving dialogs-before-owners inside each.
        let mut by_family: HashMap<isize, Vec<isize>> = HashMap::new();
        let mut family_order: Vec<isize> = Vec::new();
        for &h in hwnds {
            let fam = self.model.window(h).map(|w| w.family).unwrap_or(h);
            if !by_family.contains_key(&fam) {
                family_order.push(fam);
            }
            by_family.entry(fam).or_default().push(h);
        }

        let mut asked: Vec<AskedFamily> = Vec::new();
        for fam in family_order {
            if self.stop_flag.load(Ordering::Acquire) {
                break;
            }
            let mut members = by_family.remove(&fam).unwrap_or_default();
            for m in self.model.family_members(fam) {
                if !members.contains(&m) {
                    members.push(m);
                }
            }
            self.model.sort_dialogs_first(&mut members);

            let desktop_id = self
                .model
                .window(fam)
                .and_then(|w| w.desktop)
                .or_else(|| members.iter().find_map(|&m| self.model.window(m).and_then(|w| w.desktop)))
                .unwrap_or_else(|| self.model.current());

            // Phase 1 (M7): verify EVERY member can be hidden and accepts its mark before hiding ANY.
            let mut prepared: Vec<isize> = Vec::new();
            let mut family_ok = true;
            for &h in &members {
                if self.stop_flag.load(Ordering::Acquire) {
                    family_ok = false;
                    break;
                }
                // A window its own program keeps hidden (closed to the tray, a helper window) is left alone: taken for one of ours,
                // it would be shown on the way back.
                if !self.ops.exists(h) || (!self.ops.is_visible(h) && !self.model.is_hidden_by_us(h)) {
                    continue;
                }
                if !self.ops.can_hide(h) || !self.ops.set_marker(h, desktop_id) {
                    family_ok = false;
                    break;
                }
                prepared.push(h);
            }
            if !family_ok {
                for h in prepared {
                    if self.ops.is_visible(h) {
                        self.ops.clear_marker(h);
                    } else {
                        self.record_unresolved(h);
                    }
                }
                if !self.stop_flag.load(Ordering::Acquire) {
                    let already_hidden = self.model.mark_family_unhideable(fam);
                    if !already_hidden.is_empty() {
                        self.show_windows(&already_hidden);
                    }
                }
                continue;
            }

            // Phase 2: hide dialogs before owners, checking `stop_flag` before EACH hide (H6).
            let mut family = AskedFamily { fam, asked: Vec::new(), rest: Vec::new(), failed: false };
            for h in prepared {
                if family.failed || self.stop_flag.load(Ordering::Acquire) || !self.ops.can_hide(h) || self.ops.get_marker(h) != Some(desktop_id) {
                    family.failed = true;
                    family.rest.push(h);
                    continue;
                }
                let (minimized, topmost) = (self.ops.is_minimized(h), self.ops.is_topmost(h));
                self.mark_in_flight(h, true);
                let at = self.ops.now();
                let taken = self.ops.hide_async(h);
                family.failed = !taken;
                family.asked.push(AskedHide { hwnd: h, minimized, topmost, at, taken });
            }
            asked.push(family);
        }

        // Phase 3: wait for all of them together.
        let deadline = self.ops.now() + VERIFY_BUDGET;
        while asked.iter().flat_map(|f| &f.asked).any(|a| a.taken && self.ops.exists(a.hwnd) && self.ops.is_visible(a.hwnd)) {
            let left = deadline.saturating_duration_since(self.ops.now());
            if left.is_zero() {
                break;
            }
            self.ops.sleep(VERIFY_STEP.min(left));
        }

        // Phase 4: note what is hidden, and bring back every family that is not hidden as a whole.
        let mut back: Vec<isize> = Vec::new();
        for mut family in asked {
            for a in &family.asked {
                if a.taken && !(self.ops.exists(a.hwnd) && self.ops.is_visible(a.hwnd)) {
                    self.model.mark_hidden(a.hwnd, true, a.minimized, a.topmost);
                    self.overdue.remove(&a.hwnd);
                } else {
                    self.in_flight.remove(&a.hwnd);
                    if a.taken {
                        self.overdue.insert(a.hwnd, a.at);
                    }
                    family.failed = true;
                }
            }
            if !family.failed {
                continue;
            }
            back.extend(family.asked.iter().map(|a| a.hwnd));
            for h in family.rest {
                if self.ops.is_visible(h) {
                    self.ops.clear_marker(h);
                } else {
                    back.push(h);
                }
            }
            if !self.stop_flag.load(Ordering::Acquire) {
                let _ = self.model.mark_family_unhideable(family.fam);
            }
        }
        self.show_windows(&back);
    }

    /// Shows `hwnds` (owners before dialogs) using one common deadline.
    /// Keeps the mark, `hidden_by_us`, desktop membership, and schedules retry if a window stays hidden (H8), or if a hide that was
    /// asked of it may still come.
    fn show_windows(&mut self, hwnds: &[isize]) -> Vec<isize> {
        if hwnds.is_empty() {
            return Vec::new();
        }
        let mut ordered = hwnds.to_vec();
        self.model.sort_owners_first(&mut ordered);
        let deadline = self.ops.now() + VERIFY_BUDGET;

        // Queue every show first without waiting in between.
        let mut pending = Vec::new();
        for h in ordered {
            if !self.ops.exists(h) {
                self.forget(h);
                continue;
            }
            let min = self.ops.is_minimized(h);
            self.mark_in_flight(h, false);
            if self.ops.show_async(h, min) {
                pending.push(h);
            } else {
                self.in_flight.remove(&h);
                self.record_unresolved(h);
            }
        }

        // Wait together up to one shared deadline.
        let mut confirmed = Vec::new();
        while !pending.is_empty() {
            let mut next = Vec::new();
            for h in pending {
                if !self.ops.exists(h) {
                    self.forget(h);
                } else if self.ops.is_visible(h) {
                    confirmed.push(h);
                } else {
                    next.push(h);
                }
            }
            pending = next;
            if pending.is_empty() || self.ops.now() >= deadline {
                break;
            }
            let left = deadline.saturating_duration_since(self.ops.now());
            self.ops.sleep(VERIFY_STEP.min(left));
        }

        if confirmed.iter().any(|h| self.overdue.contains_key(h)) {
            self.ops.sleep(LATE_HIDE_DELAY);
        }
        confirmed.retain(|&h| {
            // (looked at once more right before its mark goes: a window without one that is hidden after all is lost)
            let settled = self.ops.is_visible(h)
                && self.overdue.get(&h).is_none_or(|&asked| self.ops.now() >= asked + OVERDUE_HIDE && !self.ops.is_hung(h));
            if settled {
                self.ops.clear_marker(h);
                self.unresolved.remove(&h);
                self.overdue.remove(&h);
                self.model.finalize_unhideable_shown(h);
            } else {
                pending.push(h);
            }
            settled
        });
        // H8: unresolved windows stay hidden_by_us with their desktop intact and retry later!
        for h in pending {
            self.record_unresolved(h);
        }
        confirmed
    }

    /// Retries the unresolved windows that belong on the screen now (called at desktop switch, unlock, wake, or backoff expiry). One
    /// of another desktop waits until the user goes there. True: there was something to try.
    pub fn retry_unresolved(&mut self, force: bool) -> bool {
        let now = self.ops.now();
        let due: Vec<isize> = self
            .unresolved
            .iter()
            .filter(|(_, (_, next_at))| force || *next_at <= now)
            .map(|(&h, _)| h)
            .filter(|&h| !self.model.is_hidden_by_us(h) || self.model.is_on_current_desktop(h))
            .collect();
        if !due.is_empty() {
            let _ = self.show_windows(&due);
        }
        !due.is_empty()
    }

    /// Captures last pictures of `hwnds` (MRU first) within one shared 80 ms budget before hiding.
    /// Never blocks a switch if the budget runs out or a helper hangs.
    fn capture_before_hide(&mut self, from_desktop: u64, hwnds: &[isize]) {
        // (a window that was only slow once must not end the pictures for the whole session)
        self.capture_stuck &= !self.ops.capture_free();
        if hwnds.is_empty() || self.capture_stuck || self.stop_flag.load(Ordering::Acquire) {
            return;
        }
        let mru = self.model.mru_on(from_desktop);
        let mut ordered = hwnds.to_vec();
        ordered.sort_by_key(|h| mru.iter().position(|x| x == h).unwrap_or(usize::MAX));
        let deadline = self.ops.now() + CAPTURE_BUDGET;
        for h in ordered {
            if self.stop_flag.load(Ordering::Acquire) {
                return;
            }
            let now = self.ops.now();
            if now >= deadline {
                return;
            }
            // Skip hung, minimized, already-hidden, or gone windows.
            if !self.ops.exists(h) || !self.ops.is_visible(h) || self.ops.is_minimized(h) || self.ops.is_hung(h) {
                continue;
            }
            let rem = deadline.saturating_duration_since(now);
            match self.ops.capture_picture(h, rem) {
                CaptureOutcome::Picture(pic) => {
                    // Throw away a finished picture if its window was already hidden meanwhile.
                    if !self.model.is_hidden_by_us(h) && self.ops.is_visible(h) && !self.ops.is_minimized(h) {
                        self.pictures.insert(h, pic);
                    }
                }
                CaptureOutcome::TimedOut => {
                    self.capture_stuck = true;
                    return;
                }
                CaptureOutcome::None => {}
            }
        }
    }

    fn apply_switch_plan(&mut self, plan: SwitchPlan, activate_override: Option<isize>) -> SwitchNotice {
        let from_idx = self.model.desktops().iter().position(|d| d.id == plan.from).unwrap_or(0);
        let to_idx = self.model.desktops().iter().position(|d| d.id == plan.to).unwrap_or(0);
        let direction = if to_idx > from_idx { 1 } else if to_idx < from_idx { -1 } else { 0 };

        // Retry any unresolved windows at every switch (H8).
        self.retry_unresolved(true);
        self.show_windows(&plan.to_show);

        // M3: activate target ONLY after its desktop's windows have been shown.
        match activate_override.or(plan.activate) {
            Some(h) if self.ops.exists(h) => {
                let target = self.ops.last_enabled_popup(h);
                self.ops.activate(target);
            }
            _ => self.ops.activate_desktop(),
        }

        // Capture last pictures of outgoing windows (MRU first, 80 ms shared budget) just before hiding.
        self.capture_before_hide(plan.from, &plan.to_hide);
        self.hide_windows(&plan.to_hide);

        SwitchNotice {
            from: plan.from,
            to: plan.to,
            name: self.model.desktop_name(plan.to).unwrap_or("Desktop").to_string(),
            direction,
        }
    }

    pub fn switch_to(&mut self, id: u64) -> Option<SwitchNotice> {
        let plan = self.model.switch_to(id)?;
        Some(self.apply_switch_plan(plan, None))
    }

    pub fn switch_dir(&mut self, delta: i32) -> Option<SwitchNotice> {
        let plan = self.model.switch_dir(delta)?;
        Some(self.apply_switch_plan(plan, None))
    }

    /// Is `hwnd` still the window the user picked?
    fn is_picked(&self, hwnd: isize, pid: Option<u32>) -> bool {
        pid.is_none_or(|p| self.ops.is_window_of(hwnd, p))
    }

    /// M3: single ordered operation — switch to `hwnd`'s desktop, show its windows, then activate.
    pub fn switch_and_activate(&mut self, hwnd: isize) -> Option<SwitchNotice> {
        let desk = self.model.desktop_of(hwnd)?;
        if let Some(d) = desk
            && d != self.model.current()
        {
            let plan = self.model.switch_to(d)?;
            return Some(self.apply_switch_plan(plan, Some(hwnd)));
        }
        if self.model.is_hidden_by_us(hwnd) {
            self.show_windows(&[hwnd]);
        }
        if self.ops.exists(hwnd) {
            let target = self.ops.last_enabled_popup(hwnd);
            self.ops.activate(target);
        }
        None
    }

    pub fn new_desktop(&mut self, name: Option<String>) -> u64 {
        self.model.new_desktop(name)
    }

    pub fn new_desktop_and_switch(&mut self) -> SwitchNotice {
        let id = self.model.new_desktop(None);
        let plan = self.model.switch_to(id).expect("new desktop differs from current");
        self.apply_switch_plan(plan, None)
    }

    pub fn close_desktop(&mut self, id: u64) -> Option<Option<SwitchNotice>> {
        let closed = self.model.close_desktop(id)?;
        let notice = closed.switch.map(|plan| self.apply_switch_plan(plan, None));
        if notice.is_none() && !closed.to_show.is_empty() {
            self.show_windows(&closed.to_show);
        }
        Some(notice)
    }

    pub fn close_current_desktop(&mut self) -> Option<SwitchNotice> {
        let cur = self.model.current();
        self.close_desktop(cur).flatten()
    }

    pub fn rename_desktop(&mut self, id: u64, name: &str) -> bool {
        self.model.rename_desktop(id, name)
    }

    pub fn reorder_desktop(&mut self, id: u64, to_index: usize) -> bool {
        self.model.reorder_desktop(id, to_index)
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
        if target.is_none() || target == Some(cur) {
            // (only what we hid: a helper window its program keeps hidden stays so)
            let ours: Vec<isize> = moved.into_iter().filter(|&h| self.model.is_hidden_by_us(h) || self.unresolved.contains_key(&h)).collect();
            self.show_windows(&ours);
        } else {
            self.hide_windows(&moved);
        }
        true
    }

    pub fn pin_window(&mut self, hwnd: isize, all: bool) -> bool {
        let target = if all { None } else { Some(self.model.current()) };
        self.move_window(hwnd, target)
    }

    /// `h` is on the screen and we did not put it there: it is tracked from now on, and a window its program had hidden until
    /// now (one that comes back from the tray) opens on the desktop the user is looking at, as in Windows.
    fn note_visible(&mut self, h: isize) {
        if !self.ops.is_managed(h) {
            return;
        }
        let was_away = self.model.window(h).is_some_and(|w| !w.was_visible && !w.hidden_by_us);
        let owner = self.ops.owner_of(h);
        let min = self.ops.is_minimized(h);
        let top = self.ops.is_topmost(h);
        self.model.track_window(h, owner, false, true, min, top);
        let cur = self.model.current();
        let elsewhere = self.model.window(h).is_some_and(|w| w.family == h && w.desktop.is_some_and(|d| d != cur));
        if was_away && elsewhere {
            self.move_window(h, Some(cur));
        }
    }

    pub fn on_event(&mut self, ev: WinEvent) -> Option<SwitchNotice> {
        match ev {
            WinEvent::Created(h) => {
                // A new window with the handle of one we had hidden: what is known about the old one does not apply.
                self.pictures.remove(h);
                if (self.model.is_hidden_by_us(h) || self.unresolved.contains_key(&h)) && self.ops.get_marker(h).is_none() {
                    self.forget(h);
                }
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
                // H9: a late Destroyed(h) must NEVER delete a brand-new window that reused handle `h`.
                if self.ops.exists(h) {
                    return None;
                }
                self.forget(h);
                None
            }
            WinEvent::Hidden(h) => {
                if !self.take_own_event(h, true) && !self.model.is_hidden_by_us(h) && !self.ops.is_visible(h) {
                    self.model.note_app_hid(h);
                }
                None
            }
            WinEvent::Shown(h) => {
                // (a late event of a window that is hidden again by now says nothing)
                if self.take_own_event(h, false) || !self.ops.is_visible(h) {
                    return None;
                }
                if self.model.is_hidden_by_us(h) {
                    let fg = self.ops.is_foreground(h);
                    match self.model.on_window_shown(h, fg) {
                        ReshowAction::SwitchToWindow(plan) => {
                            self.show_windows(&[h]);
                            return Some(self.apply_switch_plan(plan, Some(h)));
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
                } else {
                    self.note_visible(h);
                }
                None
            }
            WinEvent::Foreground(h) => {
                // M4: verify `h` is STILL the foreground window right now (never switch back on stale events).
                if h == 0 || !self.ops.exists(h) || !self.ops.is_foreground(h) {
                    return None;
                }
                if self.ops.is_visible(h) && self.model.window(h).is_none_or(|w| !w.was_visible) {
                    self.note_visible(h);
                }
                if let Some(plan) = self.model.on_foreground(h) {
                    return Some(self.apply_switch_plan(plan, None));
                }
                None
            }
        }
    }

    /// Shows every window hidden by this core (and any marked windows in Win32).
    pub fn restore_all(&mut self) -> usize {
        let mut to_show: Vec<isize> = self.model.hidden_hwnds();
        for h in self.unresolved.keys().copied() {
            if !to_show.contains(&h) {
                to_show.push(h);
            }
        }
        let mut seen = self.show_windows(&to_show).len();
        seen += self.ops.recover_marked();
        self.pictures.clear();
        seen
    }

    pub fn snapshot(&self, active: bool) -> Snapshot {
        let window_desktops = self
            .model
            .windows()
            .map(|w| (w.hwnd, if w.unhideable && !w.hidden_by_us { None } else { w.desktop }))
            .collect();
        let mru = self.model.desktops().iter().map(|d| (d.id, self.model.mru_on(d.id))).collect();
        Snapshot {
            active,
            current: self.model.current(),
            desktops: self.model.desktops().to_vec(),
            window_desktops,
            hidden: self.model.hidden_hwnds(),
            mru,
        }
    }
}

// ---------------------------------------------------------------- single worker thread + cached snapshot

type SwitchCallback = Arc<dyn Fn(SwitchNotice) + Send + Sync>;
type ChangeCallback = Arc<dyn Fn() -> bool + Send + Sync>;

enum Cmd {
    Event(WinEvent),
    SwitchTo(u64),
    SwitchDir(i32),
    /// The window and, when the caller knew it, the process it belonged to: a handle may be another window's by the time it is used.
    SwitchAndActivate(isize, Option<u32>),
    NewDesktop(Option<String>),
    NewDesktopAndSwitch,
    NewDesktopAndMoveWindow(isize, Option<u32>),
    CloseDesktop(u64),
    CloseCurrentDesktop,
    RenameDesktop(u64, String),
    ReorderDesktop(u64, usize),
    MoveWindow(isize, Option<u32>, Option<u64>),
    RetryUnresolved,
    Stop(mpsc::Sender<()>),
}

struct Handle {
    tx: Sender<Cmd>,
    stop_flag: Arc<AtomicBool>,
    watch_thread: u32,
}

static WORKER: Mutex<Option<Handle>> = Mutex::new(None);
static WORKER_ALIVE: AtomicBool = AtomicBool::new(false);
static SNAPSHOT: OnceLock<RwLock<Snapshot>> = OnceLock::new();
static PICTURES: OnceLock<RwLock<HashMap<isize, KeptPicture>>> = OnceLock::new();
static ON_SWITCH: Mutex<Option<SwitchCallback>> = Mutex::new(None);
static ON_CHANGE: Mutex<Vec<ChangeCallback>> = Mutex::new(Vec::new());

/// Held by the one process (its worker thread) whose windows the marks are: only it may show them while it lives. Windows gives it
/// away when that process ends, however it ends.
struct Owner(windows::Win32::Foundation::HANDLE);

impl Owner {
    fn claim(wait: Duration) -> Option<Owner> {
        use windows::Win32::Foundation::{CloseHandle, WAIT_ABANDONED, WAIT_OBJECT_0};
        use windows::Win32::System::Threading::{CreateMutexW, WaitForSingleObject};
        // SAFETY: the handle is made here and closed once, here or when the owner is dropped.
        unsafe {
            let h = CreateMutexW(None, false, windows::core::w!("Local\\Kimpors.VdeskOwner")).ok()?;
            let got = WaitForSingleObject(h, wait.as_millis() as u32);
            if got == WAIT_OBJECT_0 || got == WAIT_ABANDONED {
                return Some(Owner(h));
            }
            let _ = CloseHandle(h);
            None
        }
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        // SAFETY: claimed on this thread, closed once.
        unsafe {
            let _ = windows::Win32::System::Threading::ReleaseMutex(self.0);
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

/// The last thing a worker does. One that was told to stop looks whether it is wanted again by now.
struct AfterWorker(Arc<AtomicBool>);
impl Drop for AfterWorker {
    fn drop(&mut self) {
        if self.0.load(Ordering::Acquire) {
            settle_soon();
        }
    }
}

struct WorkerGuard;
impl Drop for WorkerGuard {
    fn drop(&mut self) {
        publish_snapshot(Snapshot::default());
        publish_pictures(HashMap::new());
        // M5: best-effort recovery if the worker exits or unwinds unexpectedly.
        let _ = journal::recover(&mut |s| log::warn!("{s}"));
        // (only now: until here no other worker may start)
        WORKER_ALIVE.store(false, Ordering::Release);
    }
}

fn snap_lock() -> &'static RwLock<Snapshot> {
    SNAPSHOT.get_or_init(|| RwLock::new(Snapshot::default()))
}

fn pic_lock() -> &'static RwLock<HashMap<isize, KeptPicture>> {
    PICTURES.get_or_init(|| RwLock::new(HashMap::new()))
}

fn publish_snapshot(s: Snapshot) {
    if let Ok(mut g) = snap_lock().write() {
        *g = s;
    }
}

fn publish_pictures(p: HashMap<isize, KeptPicture>) {
    if let Ok(mut g) = pic_lock().write() {
        *g = p;
    }
}

pub fn pictures() -> HashMap<isize, KeptPicture> {
    pic_lock().read().map(|g| g.clone()).unwrap_or_default()
}

pub fn picture_of(hwnd: isize) -> Option<KeptPicture> {
    pic_lock().read().ok().and_then(|g| g.get(&hwnd).cloned())
}

fn send_cmd(cmd: Cmd) -> bool {
    if !WORKER_ALIVE.load(Ordering::Acquire) {
        return false;
    }
    let tx = WORKER.lock().unwrap_or_else(|p| p.into_inner()).as_ref().map(|h| h.tx.clone());
    tx.is_some_and(|tx| tx.send(cmd).is_ok())
}

pub fn set_on_switch(cb: impl Fn(SwitchNotice) + Send + Sync + 'static) {
    if let Ok(mut g) = ON_SWITCH.lock() {
        *g = Some(Arc::new(cb));
    }
}

pub fn subscribe(cb: impl Fn() + Send + Sync + 'static) {
    subscribe_while(move || {
        cb();
        true
    });
}

/// Registers a change callback that is automatically removed once it returns `false`.
pub fn subscribe_while(cb: impl Fn() -> bool + Send + Sync + 'static) {
    if let Ok(mut g) = ON_CHANGE.lock() {
        g.push(Arc::new(cb));
    }
}

fn emit_change() {
    tell(&ON_CHANGE);
}

/// Calls each listener once and lets go of those that want no more.
fn tell(listeners: &Mutex<Vec<ChangeCallback>>) {
    let cbs: Vec<ChangeCallback> = listeners.lock().unwrap_or_else(|p| p.into_inner()).clone();
    let gone: Vec<ChangeCallback> = cbs.into_iter().filter(|cb| !cb()).collect();
    if !gone.is_empty() {
        listeners.lock().unwrap_or_else(|p| p.into_inner()).retain(|cb| !gone.iter().any(|g| Arc::ptr_eq(g, cb)));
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

/// Shows the windows a dead host left hidden (beside Explorer). Not while a host that hid them lives.
pub fn recover_marked_once() {
    static DONE: AtomicBool = AtomicBool::new(false);
    if DONE.swap(true, Ordering::SeqCst) {
        return;
    }
    let _ = std::thread::Builder::new().name("rf-vdesk-recover".into()).spawn(|| {
        let Some(_owner) = Owner::claim(Duration::ZERO) else { return };
        let mut logs = Vec::new();
        let rec = journal::recover(&mut |s| logs.push(s.to_string()));
        for l in logs {
            log::info!("{l}");
        }
        if rec.shown > 0 {
            emit_change();
        }
    });
}

/// The settings folder while virtual desktops are wanted, `None` while they are not.
static WANTED: Mutex<Option<PathBuf>> = Mutex::new(None);
/// One start or stop at a time.
static LIFE: Mutex<()> = Mutex::new(());

/// Says whether virtual desktops are wanted now (only as the real shell, in a session the guard watches), and never waits. What counts
/// is the last word: when Explorer comes and goes while a start or a stop is under way, that one is finished first and then followed
/// by whatever is wanted by then.
pub fn set_wanted(dir: Option<&Path>) {
    *WANTED.lock().unwrap_or_else(|p| p.into_inner()) = dir.map(Path::to_path_buf);
    if dir.is_some() != is_active() {
        settle_soon();
    }
}

fn settle_soon() {
    if let Err(e) = std::thread::Builder::new().name("rf-vdesk-settle".into()).spawn(settle) {
        log::warn!("vdesk: could not start or stop: {e}");
    }
}

fn settle() {
    let _one = LIFE.lock().unwrap_or_else(|p| p.into_inner());
    settle_with(
        || WANTED.lock().unwrap_or_else(|p| p.into_inner()).clone(),
        is_active,
        |dir| start_now(dir),
        stop_now,
    );
}

/// Starts or stops until what runs is what is wanted. A start that is not possible yet ends it: the worker that is in the way settles
/// again when it is gone ([`AfterWorker`]).
fn settle_with(wanted: impl Fn() -> Option<PathBuf>, runs: impl Fn() -> bool, mut start: impl FnMut(&Path) -> bool, mut stop: impl FnMut()) {
    loop {
        match (wanted(), runs()) {
            (Some(dir), false) => {
                if !start(&dir) {
                    return;
                }
            }
            (None, true) => stop(),
            _ => return,
        }
    }
}

/// Starts the worker thread. False: a worker is still cleaning up (H6), or the WinEvent watcher could not be installed (M5), without
/// which nothing may be hidden. Waits for the watcher, so never on the UI thread.
fn start_now(dir: &Path) -> bool {
    if WORKER_ALIVE.load(Ordering::Acquire) {
        return false;
    }
    // (a worker that ended by itself leaves its handle and its watcher)
    if let Some(old) = WORKER.lock().unwrap_or_else(|p| p.into_inner()).take() {
        stop_watcher(old.watch_thread);
    }
    let stop_flag = Arc::new(AtomicBool::new(false));
    let worker_stop = stop_flag.clone();
    let (tx, rx): (Sender<Cmd>, Receiver<Cmd>) = mpsc::channel();
    let watch_thread = match spawn_watcher(tx.clone()) {
        Ok(tid) => tid,
        Err(e) => {
            log::warn!("vdesk: WinEvent watcher failed to install ({e}); recovering and staying inactive");
            if let Some(_owner) = Owner::claim(Duration::ZERO) {
                let _ = journal::recover(&mut |s| log::warn!("{s}"));
            }
            return false;
        }
    };

    let dir = dir.to_path_buf();
    WORKER_ALIVE.store(true, Ordering::Release);
    let spawned = std::thread::Builder::new().name("rf-vdesk-worker".into()).spawn(move || {
        let _after = AfterWorker(worker_stop.clone());
        let Some(_owner) = Owner::claim(Duration::from_secs(4)) else {
            WORKER_ALIVE.store(false, Ordering::Release);
            log::warn!("vdesk: another host still keeps windows on virtual desktops; staying inactive");
            return;
        };
        let _guard = WorkerGuard;
        let _ = journal::recover(&mut |s| log::info!("{s}"));
        let mut core = VdeskCore::with_model(Win32Ops, worker_stop.clone(), saved::load(&dir));
        let mut kept = saved::write_out(&core.model);
        core.adopt_existing();
        publish_snapshot(core.snapshot(true));
        emit_change();

        while !worker_stop.load(Ordering::Acquire) {
            let first = rx.recv_timeout(Duration::from_secs(2));
            // Windows that could not be shown are tried again when it is time (H8), however busy the session is.
            if core.retry_unresolved(false) {
                publish_snapshot(core.snapshot(true));
                emit_change();
            }
            let Ok(first) = first else { continue };
            // M4: drain consecutive queued commands/events in one batch before publishing snapshot.
            let mut batch = vec![first];
            while let Ok(more) = rx.try_recv() {
                batch.push(more);
            }
            let mut notice = None;
            let mut dirty = false;
            let mut stop_reply = None;
            for cmd in batch {
                match cmd {
                    Cmd::Event(ev) => {
                        if let Some(n) = core.on_event(ev) {
                            notice = Some(n);
                        }
                        dirty = true;
                    }
                    Cmd::SwitchTo(id) => {
                        if let Some(n) = core.switch_to(id) {
                            notice = Some(n);
                            dirty = true;
                        }
                    }
                    Cmd::SwitchDir(d) => {
                        if let Some(n) = core.switch_dir(d) {
                            notice = Some(n);
                            dirty = true;
                        }
                    }
                    Cmd::SwitchAndActivate(h, pid) => {
                        if !core.is_picked(h, pid) {
                            continue;
                        }
                        if let Some(n) = core.switch_and_activate(h) {
                            notice = Some(n);
                        }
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
                    Cmd::NewDesktopAndMoveWindow(h, pid) => {
                        if !core.is_picked(h, pid) {
                            continue;
                        }
                        let id = core.new_desktop(None);
                        dirty = core.move_window(h, Some(id)) || true;
                    }
                    Cmd::CloseDesktop(id) => {
                        if let Some(opt_n) = core.close_desktop(id) {
                            if let Some(n) = opt_n {
                                notice = Some(n);
                            }
                            dirty = true;
                        }
                    }
                    Cmd::CloseCurrentDesktop => {
                        if let Some(n) = core.close_current_desktop() {
                            notice = Some(n);
                            dirty = true;
                        }
                    }
                    Cmd::RenameDesktop(id, name) => {
                        dirty |= core.rename_desktop(id, &name);
                    }
                    Cmd::ReorderDesktop(id, idx) => {
                        dirty |= core.reorder_desktop(id, idx);
                    }
                    Cmd::MoveWindow(h, pid, target) => {
                        dirty |= core.is_picked(h, pid) && core.move_window(h, target);
                    }
                    Cmd::RetryUnresolved => {
                        dirty |= core.retry_unresolved(true);
                    }
                    Cmd::Stop(done) => {
                        stop_reply = Some(done);
                        break;
                    }
                }
            }
            if let Some(done) = stop_reply {
                let n = core.restore_all();
                if n > 0 {
                    log::info!("vdesk: restored {n} hidden window(s) on stop");
                }
                publish_snapshot(Snapshot::default());
                publish_pictures(HashMap::new());
                let _ = done.send(());
                return;
            }
            let now = saved::write_out(&core.model);
            if now != kept {
                if let Err(e) = saved::save(&dir, &now) {
                    log::warn!("vdesk: the desktops' names were not saved: {e}");
                }
                kept = now;
            }
            if dirty {
                publish_pictures(core.pictures.snapshot());
                publish_snapshot(core.snapshot(true));
                if notice.is_some() {
                    emit_switch(notice);
                } else {
                    emit_change();
                }
            }
        }
        let _ = core.restore_all();
        publish_snapshot(Snapshot::default());
        publish_pictures(HashMap::new());
    });
    if let Err(e) = spawned {
        WORKER_ALIVE.store(false, Ordering::Release);
        stop_watcher(watch_thread);
        log::warn!("vdesk: could not start worker thread: {e}");
        return false;
    }
    *WORKER.lock().unwrap_or_else(|p| p.into_inner()) = Some(Handle { tx, stop_flag, watch_thread });
    log::info!("vdesk: started (mark-only, shell mode)");
    true
}

/// The host ends: no more virtual desktops, and every window is back. Bounded.
pub fn stop() {
    *WANTED.lock().unwrap_or_else(|p| p.into_inner()) = None;
    let _one = LIFE.lock().unwrap_or_else(|p| p.into_inner());
    stop_now();
}

/// Signals the worker to stop immediately (H6: checked before every single hide) and waits up to 4 s for it.
fn stop_now() {
    let handle = WORKER.lock().unwrap_or_else(|p| p.into_inner()).take();
    let Some(h) = handle else { return };
    h.stop_flag.store(true, Ordering::Release);
    if h.watch_thread != 0 {
        stop_watcher(h.watch_thread);
    }
    let (done_tx, done_rx) = mpsc::channel();
    if h.tx.send(Cmd::Stop(done_tx)).is_ok() {
        let _ = done_rx.recv_timeout(Duration::from_secs(4));
    }
    publish_snapshot(Snapshot::default());
    publish_pictures(HashMap::new());
    emit_change();
}

/// Best-effort panic-hook recovery using window marks (no file I/O). Only in the host that hid them: an ordinary Files window that
/// fails has no business with the desktops of a host that runs on.
pub fn restore_on_panic() {
    if !WORKER_ALIVE.load(Ordering::Acquire) {
        return;
    }
    if let Ok(g) = WORKER.try_lock()
        && let Some(h) = g.as_ref()
    {
        h.stop_flag.store(true, Ordering::Release);
    }
    let _ = journal::recover(&mut |_| {});
}

pub fn is_active() -> bool {
    WORKER_ALIVE.load(Ordering::Acquire) && WORKER.lock().unwrap_or_else(|p| p.into_inner()).is_some()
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

/// Goes to the window's desktop and brings it to the front; `pid`: the process it belonged to when it was picked, if that is known.
pub fn switch_and_activate(hwnd: isize, pid: Option<u32>) {
    let _ = send_cmd(Cmd::SwitchAndActivate(hwnd, pid));
}

pub fn new_desktop(name: Option<String>) {
    let _ = send_cmd(Cmd::NewDesktop(name));
}

pub fn new_desktop_and_switch() {
    let _ = send_cmd(Cmd::NewDesktopAndSwitch);
}

pub fn new_desktop_and_move_window(hwnd: isize, pid: Option<u32>) {
    let _ = send_cmd(Cmd::NewDesktopAndMoveWindow(hwnd, pid));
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

/// To desktop `target`, or on all of them (`None`).
pub fn move_window(hwnd: isize, pid: Option<u32>, target: Option<u64>) {
    let _ = send_cmd(Cmd::MoveWindow(hwnd, pid, target));
}

/// Does `hwnd` have a window of its own in front of it that wants an answer ("Save changes?")?
pub fn has_prompt(hwnd: isize) -> bool {
    Win32Ops.last_enabled_popup(hwnd) != hwnd
}

/// Is `hwnd` there and shown?
pub fn is_shown(hwnd: isize) -> bool {
    Win32Ops.exists(hwnd) && Win32Ops.is_visible(hwnd)
}

pub fn retry_unresolved() {
    let _ = send_cmd(Cmd::RetryUnresolved);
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
        DispatchMessageW, EVENT_OBJECT_CREATE, EVENT_OBJECT_HIDE, EVENT_SYSTEM_FOREGROUND, GetMessageW, MSG,
        TranslateMessage, WINEVENT_OUTOFCONTEXT,
    };
    let (ready_tx, ready_rx) = mpsc::channel::<Result<u32, String>>();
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
        // M5: if any hook failed to install, abort cleanly instead of hiding blindly.
        if hooks.iter().any(|h| h.is_invalid()) {
            for h in hooks {
                if !h.is_invalid() {
                    unsafe {
                        let _ = UnhookWinEvent(h);
                    }
                }
            }
            let _ = ready_tx.send(Err("SetWinEventHook returned null".into()));
            return;
        }
        if ready_tx.send(Ok(unsafe { GetCurrentThreadId() })).is_err() {
            // (too late: nobody waits for it any more)
            for h in hooks {
                unsafe {
                    let _ = UnhookWinEvent(h);
                }
            }
            return;
        }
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
    ready_rx
        .recv_timeout(Duration::from_secs(3))
        .map_err(|_| std::io::Error::other("no answer"))?
        .map_err(std::io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashSet;
    use std::rc::Rc;

    #[derive(Default)]
    struct World {
        windows: HashSet<isize>,
        owners: HashMap<isize, isize>,
        marks: HashMap<isize, u64>,
        visible: HashSet<isize>,
        min: HashSet<isize>,
        refuse_marker: HashSet<isize>,
        cannot_hide: HashSet<isize>,
        refuse_hide: HashSet<isize>,
        refuse_show: HashSet<isize>,
        hung_hide: HashSet<isize>,
        hung_app: HashSet<isize>,
        /// Simulated capture delay per window (ms) advancing the fake clock.
        cap_delay_ms: u64,
        /// Window whose capture times out (marks capture helper stuck).
        cap_timeout: HashSet<isize>,
        /// The capture that timed out has come back.
        cap_free: bool,
        /// Window that gets hidden while its capture is finishing (must be discarded).
        cap_hide_during: HashSet<isize>,
        foreground: isize,
        calls: Vec<String>,
        /// A hide that is carried out only when its program gets to it: the moment it lands.
        late_hide: HashMap<isize, Instant>,
        /// The process each handle belongs to (none given: whichever is asked about).
        pids: HashMap<isize, u32>,
        recovered: usize,
        stop_on_hide_count: Option<(usize, Arc<AtomicBool>)>,
        hide_count: usize,
        now: Option<Instant>,
    }

    #[derive(Clone)]
    struct FakeOps(Rc<RefCell<World>>);

    impl WindowOps for FakeOps {
        fn exists(&self, h: isize) -> bool { self.0.borrow().windows.contains(&h) }
        fn is_visible(&self, h: isize) -> bool { self.0.borrow().visible.contains(&h) }
        fn is_minimized(&self, h: isize) -> bool { self.0.borrow().min.contains(&h) }
        fn is_topmost(&self, _h: isize) -> bool { false }
        fn set_marker(&mut self, h: isize, mark: u64) -> bool {
            let mut w = self.0.borrow_mut();
            if w.refuse_marker.contains(&h) || mark == 0 {
                return false;
            }
            w.marks.insert(h, mark);
            w.calls.push(format!("mark:{h}:{mark}"));
            true
        }
        fn get_marker(&self, h: isize) -> Option<u64> { self.0.borrow().marks.get(&h).copied() }
        fn clear_marker(&mut self, h: isize) {
            let mut w = self.0.borrow_mut();
            w.marks.remove(&h);
            w.calls.push(format!("clear:{h}"));
        }
        fn owner_of(&self, h: isize) -> Option<isize> { self.0.borrow().owners.get(&h).copied() }
        fn last_enabled_popup(&self, h: isize) -> isize { h }
        fn is_foreground(&self, h: isize) -> bool { self.0.borrow().foreground == h }
        fn is_hung(&self, h: isize) -> bool { self.0.borrow().hung_app.contains(&h) }
        fn capture_free(&self) -> bool { self.0.borrow().cap_free }
        fn capture_picture(&mut self, h: isize, budget: Duration) -> CaptureOutcome {
            let mut w = self.0.borrow_mut();
            w.calls.push(format!("cap:{h}"));
            if w.cap_timeout.contains(&h) {
                w.now = Some(w.now.unwrap_or_else(Instant::now) + budget);
                return CaptureOutcome::TimedOut;
            }
            if w.cap_delay_ms > 0 {
                w.now = Some(w.now.unwrap_or_else(Instant::now) + Duration::from_millis(w.cap_delay_ms));
            }
            if w.cap_hide_during.contains(&h) {
                w.visible.remove(&h);
            }
            CaptureOutcome::Picture(KeptPicture { width: 4, height: 4, bgra: Arc::from(vec![42u8; 64]) })
        }
        fn is_managed(&self, h: isize) -> bool { self.exists(h) }
        fn can_hide(&self, h: isize) -> bool {
            let w = self.0.borrow();
            w.windows.contains(&h) && !w.cannot_hide.contains(&h)
        }
        fn enum_windows(&self) -> Vec<isize> { self.0.borrow().windows.iter().copied().collect() }
        fn hide_async(&mut self, h: isize) -> bool {
            let mut w = self.0.borrow_mut();
            w.hide_count += 1;
            if let Some((n, ref flag)) = w.stop_on_hide_count
                && w.hide_count >= n
            {
                flag.store(true, Ordering::Release);
            }
            if w.refuse_hide.contains(&h) {
                w.calls.push(format!("hide-refused:{h}"));
                return false;
            }
            if w.hung_hide.contains(&h) {
                w.calls.push(format!("hide-hung:{h}"));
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
            let now = w.now.unwrap_or_else(Instant::now) + d;
            w.now = Some(now);
            let landed: Vec<isize> = w.late_hide.iter().filter(|(_, at)| **at <= now).map(|(&h, _)| h).collect();
            for h in landed {
                w.late_hide.remove(&h);
                w.visible.remove(&h);
            }
        }
        fn is_window_of(&self, h: isize, pid: u32) -> bool { self.0.borrow().pids.get(&h).is_none_or(|&p| p == pid) }
        fn recover_marked(&mut self) -> usize {
            self.0.borrow_mut().recovered += 1;
            0
        }
        fn now(&self) -> Instant { self.0.borrow().now.unwrap_or_else(Instant::now) }
    }

    fn new_core(w: Rc<RefCell<World>>) -> (VdeskCore<FakeOps>, Arc<AtomicBool>) {
        let stop = Arc::new(AtomicBool::new(false));
        (VdeskCore::new(FakeOps(w), stop.clone()), stop)
    }

    #[test]
    fn refused_mark_hides_nothing_in_family() {
        let w = Rc::new(RefCell::new(World { now: Some(Instant::now()), ..Default::default() }));
        w.borrow_mut().windows.extend([10, 11]);
        w.borrow_mut().visible.extend([10, 11]);
        w.borrow_mut().owners.insert(11, 10);
        w.borrow_mut().refuse_marker.insert(11);

        let (mut core, _) = new_core(w.clone());
        core.adopt_existing();
        core.new_desktop_and_switch();

        assert!(w.borrow().visible.contains(&10));
        assert!(w.borrow().visible.contains(&11));
        assert!(w.borrow().calls.iter().all(|c| !c.starts_with("hide:")), "M7: no member may be hidden");
        assert!(w.borrow().marks.is_empty(), "newly-set mark on visible sibling must be cleared");
    }

    #[test]
    fn refused_hide_rolls_back_already_hidden_dialog_and_clears_only_when_visible() {
        let w = Rc::new(RefCell::new(World { now: Some(Instant::now()), ..Default::default() }));
        w.borrow_mut().windows.extend([10, 11]);
        w.borrow_mut().visible.extend([10, 11]);
        w.borrow_mut().owners.insert(11, 10);
        w.borrow_mut().refuse_hide.insert(10);

        let (mut core, _) = new_core(w.clone());
        core.adopt_existing();
        core.new_desktop_and_switch();

        assert!(w.borrow().visible.contains(&10));
        assert!(w.borrow().visible.contains(&11));
        assert!(w.borrow().marks.is_empty());
        assert!(w.borrow().calls.iter().any(|c| c.starts_with("show:11:")));
    }

    #[test]
    fn slow_windows_are_waited_for_together() {
        let start = Instant::now();
        let w = Rc::new(RefCell::new(World { now: Some(start), ..Default::default() }));
        for h in 1..=10 {
            let mut b = w.borrow_mut();
            b.windows.insert(h);
            b.visible.insert(h);
            b.hung_hide.insert(h);
            b.late_hide.insert(h, start + Duration::from_millis(100));
        }
        let (mut core, _) = new_core(w.clone());
        core.adopt_existing();
        // (a picture of each costs no time here)
        core.new_desktop_and_switch();
        assert!(w.borrow().visible.is_empty());
        assert!((1..=10).all(|h| core.model.is_hidden_by_us(h)) && core.overdue.is_empty());
        assert!(w.borrow().now.unwrap() - start <= Duration::from_millis(100) + VERIFY_STEP);
    }

    #[test]
    fn a_family_that_will_not_hide_comes_back_and_the_others_stay_hidden() {
        let w = Rc::new(RefCell::new(World { now: Some(Instant::now()), ..Default::default() }));
        w.borrow_mut().windows.extend([10, 11, 20]);
        w.borrow_mut().visible.extend([10, 11, 20]);
        w.borrow_mut().owners.insert(11, 10);
        w.borrow_mut().hung_hide.insert(10);
        let (mut core, _) = new_core(w.clone());
        core.adopt_existing();
        core.new_desktop_and_switch();
        assert_eq!(w.borrow().visible, HashSet::from([10, 11]));
        assert!(core.model.is_hidden_by_us(20) && w.borrow().marks.contains_key(&20));
        assert!(!core.model.is_hidden_by_us(11));
    }

    #[test]
    fn stop_flag_halts_hiding_with_50_windows_waiting() {
        let w = Rc::new(RefCell::new(World { now: Some(Instant::now()), ..Default::default() }));
        for h in 1..=50 {
            w.borrow_mut().windows.insert(h);
            w.borrow_mut().visible.insert(h);
        }
        let (mut core, stop) = new_core(w.clone());
        w.borrow_mut().stop_on_hide_count = Some((2, stop.clone()));
        core.adopt_existing();
        core.new_desktop_and_switch();

        assert!(w.borrow().hide_count <= 2, "H6: must stop immediately when stop_flag turns true");
        core.restore_all();
        assert_eq!(w.borrow().visible.len(), 50);
        assert!(w.borrow().marks.is_empty());
    }

    #[test]
    fn h8_failed_show_keeps_desktop_and_retries_later() {
        let w = Rc::new(RefCell::new(World { now: Some(Instant::now()), ..Default::default() }));
        w.borrow_mut().windows.insert(10);
        w.borrow_mut().visible.insert(10);
        let (mut core, _) = new_core(w.clone());
        core.adopt_existing();
        let d2 = core.new_desktop_and_switch().to;
        assert!(!w.borrow().visible.contains(&10));

        // Refuse showing 10 when returning to Desktop 1.
        w.borrow_mut().refuse_show.insert(10);
        core.switch_to(1);
        assert!(core.unresolved.contains_key(&10), "must record unresolved retry");
        assert_eq!(core.model.desktop_of(10), Some(Some(1)), "must keep desktop membership");
        assert!(core.model.is_hidden_by_us(10), "must keep hidden_by_us for Dock/Task View");

        // Now allow show and retry!
        w.borrow_mut().refuse_show.clear();
        core.retry_unresolved(true);
        assert!(w.borrow().visible.contains(&10));
        assert!(!core.unresolved.contains_key(&10));
        assert!(w.borrow().marks.is_empty());
        let _ = d2;
    }

    #[test]
    fn h9_late_destroyed_event_never_deletes_live_reused_window() {
        let w = Rc::new(RefCell::new(World { now: Some(Instant::now()), ..Default::default() }));
        w.borrow_mut().windows.insert(42);
        w.borrow_mut().visible.insert(42);
        let (mut core, _) = new_core(w.clone());
        core.adopt_existing();
        core.on_event(WinEvent::Destroyed(42));
        assert!(core.model.window(42).is_some(), "live window with same handle must NOT be dropped");
        w.borrow_mut().windows.remove(&42);
        core.on_event(WinEvent::Destroyed(42));
        assert!(core.model.window(42).is_none());
    }

    #[test]
    fn m3_switch_and_activate_shows_before_activating() {
        let w = Rc::new(RefCell::new(World { now: Some(Instant::now()), ..Default::default() }));
        w.borrow_mut().windows.insert(10);
        w.borrow_mut().visible.insert(10);
        let (mut core, _) = new_core(w.clone());
        core.adopt_existing();
        core.new_desktop_and_switch();
        w.borrow_mut().calls.clear();

        core.switch_and_activate(10);
        let wb = w.borrow();
        let show_pos = wb.calls.iter().position(|c| c.starts_with("show:10:")).unwrap();
        let act_pos = wb.calls.iter().position(|c| c == "activate:10").unwrap();
        assert!(show_pos < act_pos, "must show window before activating it: {:?}", wb.calls);
    }

    #[test]
    fn m4_stale_foreground_event_does_not_switch_back() {
        let w = Rc::new(RefCell::new(World { now: Some(Instant::now()), ..Default::default() }));
        w.borrow_mut().windows.insert(10);
        w.borrow_mut().visible.insert(10);
        let (mut core, _) = new_core(w.clone());
        core.adopt_existing();
        let d2 = core.new_desktop_and_switch().to;
        // 10 is NOT foreground right now -> stale event must be ignored.
        w.borrow_mut().foreground = 0;
        assert!(core.on_event(WinEvent::Foreground(10)).is_none());
        assert_eq!(core.model.current(), d2);
    }

    #[test]
    fn mark_lives_through_simulated_kill_between_mark_and_hide_and_between_hides() {
        let w = Rc::new(RefCell::new(World { now: Some(Instant::now()), ..Default::default() }));
        w.borrow_mut().windows.extend([1, 2]);
        w.borrow_mut().visible.extend([1, 2]);
        // Simulate host killed right after marking window 1 (before hiding) and hiding window 2.
        w.borrow_mut().marks.insert(1, 2);
        w.borrow_mut().marks.insert(2, 2);
        w.borrow_mut().visible.remove(&2);

        let (mut core, _) = new_core(w.clone());
        core.show_windows(&[1, 2]);
        assert!(w.borrow().visible.contains(&1));
        assert!(w.borrow().visible.contains(&2));
        assert!(w.borrow().marks.is_empty());
    }

    #[test]
    fn a_window_that_could_not_be_recovered_at_the_start_is_taken_over_and_tried_again() {
        let w = Rc::new(RefCell::new(World { now: Some(Instant::now()), ..Default::default() }));
        // hidden by the host before this one; not a window that would take part otherwise
        w.borrow_mut().windows.insert(10);
        w.borrow_mut().marks.insert(10, 7);
        w.borrow_mut().cannot_hide.insert(10);
        let (mut core, _) = new_core(w.clone());
        core.adopt_existing();
        assert!(core.model.is_hidden_by_us(10));
        assert!(!core.retry_unresolved(false), "not at once");
        core.ops.sleep(Duration::from_secs(3));
        assert!(core.retry_unresolved(false));
        assert!(w.borrow().visible.contains(&10));
        assert!(w.borrow().marks.is_empty());
        assert!(!core.model.is_hidden_by_us(10) && core.unresolved.is_empty());
    }

    #[test]
    fn a_hide_that_lands_after_the_roll_back_does_not_lose_the_window() {
        let w = Rc::new(RefCell::new(World { now: Some(Instant::now()), ..Default::default() }));
        w.borrow_mut().windows.insert(10);
        w.borrow_mut().visible.insert(10);
        w.borrow_mut().hung_hide.insert(10);
        let (mut core, _) = new_core(w.clone());
        core.adopt_existing();
        let lands = w.borrow().now.unwrap() + Duration::from_secs(4);
        w.borrow_mut().late_hide.insert(10, lands);
        core.new_desktop_and_switch();
        assert!(w.borrow().visible.contains(&10), "still there, and on every desktop from now on");
        assert!(w.borrow().marks.contains_key(&10), "its mark stays: the hide may still come");
        core.ops.sleep(Duration::from_secs(5));
        assert!(!w.borrow().visible.contains(&10), "now it came");
        core.on_event(WinEvent::Hidden(10));
        core.retry_unresolved(false);
        assert!(w.borrow().visible.contains(&10));
        core.ops.sleep(Duration::from_secs(10));
        core.retry_unresolved(false);
        assert!(w.borrow().marks.is_empty() && core.unresolved.is_empty() && core.overdue.is_empty());
    }

    #[test]
    fn a_program_that_hangs_keeps_its_mark_until_it_answers() {
        let w = Rc::new(RefCell::new(World { now: Some(Instant::now()), ..Default::default() }));
        w.borrow_mut().windows.insert(10);
        w.borrow_mut().visible.insert(10);
        w.borrow_mut().hung_hide.insert(10);
        w.borrow_mut().hung_app.insert(10);
        let (mut core, _) = new_core(w.clone());
        core.adopt_existing();
        core.new_desktop_and_switch();
        for _ in 0..5 {
            core.ops.sleep(Duration::from_secs(40));
            core.retry_unresolved(false);
            assert!(w.borrow().marks.contains_key(&10));
        }
        w.borrow_mut().hung_app.clear();
        core.ops.sleep(Duration::from_secs(40));
        core.retry_unresolved(false);
        assert!(w.borrow().marks.is_empty());
    }

    #[test]
    fn a_retry_never_shows_a_window_of_another_desktop() {
        let w = Rc::new(RefCell::new(World { now: Some(Instant::now()), ..Default::default() }));
        w.borrow_mut().windows.insert(10);
        w.borrow_mut().visible.insert(10);
        let (mut core, _) = new_core(w.clone());
        core.adopt_existing();
        let d2 = core.new_desktop_and_switch().to;
        w.borrow_mut().refuse_show.insert(10);
        core.switch_to(1);
        assert!(core.unresolved.contains_key(&10));
        // it could be shown again, but the user is on the other desktop by now
        w.borrow_mut().refuse_show.clear();
        core.switch_to(d2);
        core.retry_unresolved(true);
        assert!(!w.borrow().visible.contains(&10));
        core.switch_to(1);
        assert!(w.borrow().visible.contains(&10));
        assert!(w.borrow().marks.is_empty());
    }

    #[test]
    fn a_handle_that_is_another_programs_by_now_is_not_the_window_that_was_picked() {
        let w = Rc::new(RefCell::new(World { now: Some(Instant::now()), ..Default::default() }));
        w.borrow_mut().windows.insert(10);
        w.borrow_mut().visible.insert(10);
        w.borrow_mut().pids.insert(10, 500);
        let (mut core, _) = new_core(w.clone());
        core.adopt_existing();
        assert!(core.is_picked(10, Some(500)) && core.is_picked(10, None) && !core.is_picked(10, Some(900)));
        // the picture of the old window goes when a new one is made with its handle
        core.new_desktop_and_switch();
        assert!(core.pictures.get(10).is_some());
        core.on_event(WinEvent::Created(10));
        assert!(core.pictures.get(10).is_none());
    }

    #[test]
    fn restoring_goes_through_the_window_operations_only() {
        let w = Rc::new(RefCell::new(World { now: Some(Instant::now()), ..Default::default() }));
        let (mut core, _) = new_core(w.clone());
        core.restore_all();
        assert_eq!(w.borrow().recovered, 1);
    }

    #[test]
    fn a_listener_hears_of_a_change_once_also_when_another_one_leaves() {
        use std::sync::atomic::AtomicUsize;
        let heard = Arc::new(AtomicUsize::new(0));
        let h = heard.clone();
        let list: Mutex<Vec<ChangeCallback>> = Mutex::new(vec![
            Arc::new(move || {
                h.fetch_add(1, Ordering::SeqCst);
                true
            }),
            Arc::new(|| false),
        ]);
        tell(&list);
        assert_eq!((heard.load(Ordering::SeqCst), list.lock().unwrap().len()), (1, 1));
    }

    #[test]
    fn what_is_wanted_last_is_what_runs_in_the_end() {
        use std::cell::Cell;
        let dir = || Some(PathBuf::from("d"));
        // Explorer comes and goes while the stop is under way: started again after it
        let (want, runs) = (RefCell::new(None), Cell::new(true));
        settle_with(|| want.borrow().clone(), || runs.get(), |_| { runs.set(true); true }, || { runs.set(false); *want.borrow_mut() = dir(); });
        assert!(runs.get());
        // Explorer comes while the start is under way: stopped again
        let (want, runs) = (RefCell::new(dir()), Cell::new(false));
        settle_with(|| want.borrow().clone(), || runs.get(), |_| { runs.set(true); *want.borrow_mut() = None; true }, || runs.set(false));
        assert!(!runs.get());
        // a start that is not possible yet is not tried in a circle
        let tries = Cell::new(0);
        settle_with(dir, || false, |_| { tries.set(tries.get() + 1); false }, || {});
        assert_eq!(tries.get(), 1);
    }

    #[test]
    fn a_window_its_program_keeps_hidden_is_never_marked_or_shown() {
        let w = Rc::new(RefCell::new(World { now: Some(Instant::now()), ..Default::default() }));
        // 10 is an open window, 11 its hidden helper, 20 a program that was closed to the tray.
        w.borrow_mut().windows.extend([10, 11, 20]);
        w.borrow_mut().owners.insert(11, 10);
        w.borrow_mut().visible.insert(10);
        let (mut core, _) = new_core(w.clone());
        core.adopt_existing();
        let d2 = core.new_desktop_and_switch().to;
        assert!(w.borrow().visible.is_empty());
        assert_eq!(w.borrow().marks.keys().copied().collect::<Vec<_>>(), vec![10]);
        core.switch_to(1);
        assert_eq!(w.borrow().visible.iter().copied().collect::<Vec<_>>(), vec![10]);
        // moving the open one away and back does not bring the helper out either
        core.move_window(10, Some(d2));
        core.move_window(10, Some(1));
        core.pin_window(10, true);
        assert_eq!(w.borrow().visible.iter().copied().collect::<Vec<_>>(), vec![10]);
    }

    #[test]
    fn a_window_that_comes_back_from_the_tray_opens_on_the_desktop_in_use() {
        let w = Rc::new(RefCell::new(World { now: Some(Instant::now()), ..Default::default() }));
        w.borrow_mut().windows.insert(20);
        w.borrow_mut().visible.insert(20);
        let (mut core, _) = new_core(w.clone());
        core.adopt_existing();
        // its program hides it, the user goes to another desktop and opens it there
        w.borrow_mut().visible.remove(&20);
        core.on_event(WinEvent::Hidden(20));
        let d2 = core.new_desktop_and_switch().to;
        w.borrow_mut().visible.insert(20);
        w.borrow_mut().foreground = 20;
        assert!(core.on_event(WinEvent::Shown(20)).is_none(), "no jump back to the desktop it was on before");
        assert!(core.on_event(WinEvent::Foreground(20)).is_none());
        assert_eq!(core.model.current(), d2);
        assert_eq!(core.model.desktop_of(20), Some(Some(d2)));
    }

    #[test]
    fn a_late_shown_event_of_a_window_hidden_again_is_ignored() {
        let w = Rc::new(RefCell::new(World { now: Some(Instant::now()), ..Default::default() }));
        w.borrow_mut().windows.insert(10);
        w.borrow_mut().visible.insert(10);
        let (mut core, _) = new_core(w.clone());
        core.adopt_existing();
        core.new_desktop_and_switch();
        let before = w.borrow().hide_count;
        for _ in 0..10 {
            core.on_event(WinEvent::Shown(10));
        }
        assert_eq!(w.borrow().hide_count, before);
        assert!(core.model.is_hidden_by_us(10));
    }

    #[test]
    fn a_new_window_with_an_old_handle_starts_afresh() {
        let w = Rc::new(RefCell::new(World { now: Some(Instant::now()), ..Default::default() }));
        w.borrow_mut().windows.insert(10);
        w.borrow_mut().visible.insert(10);
        let (mut core, _) = new_core(w.clone());
        core.adopt_existing();
        let d2 = core.new_desktop_and_switch().to;
        // the old window is gone with its mark, a new one has its handle, and the event of the old one's end comes late
        w.borrow_mut().marks.clear();
        w.borrow_mut().visible.insert(10);
        core.on_event(WinEvent::Created(10));
        assert!(!core.model.is_hidden_by_us(10));
        assert_eq!(core.model.desktop_of(10), Some(Some(d2)));
    }

    #[test]
    fn closing_non_current_desktop_shows_windows_moved_to_current() {
        let w = Rc::new(RefCell::new(World { now: Some(Instant::now()), ..Default::default() }));
        w.borrow_mut().windows.insert(1);
        w.borrow_mut().visible.insert(1);
        let (mut core, _) = new_core(w.clone());
        core.adopt_existing();
        let d2 = core.new_desktop_and_switch().to;
        w.borrow_mut().windows.insert(2);
        w.borrow_mut().visible.insert(2);
        core.adopt_existing();
        core.switch_to(1);
        assert!(w.borrow().visible.contains(&1));
        assert!(!w.borrow().visible.contains(&2));
        core.close_desktop(d2);
        assert!(w.borrow().visible.contains(&2));
        assert!(w.borrow().marks.is_empty());
    }

    #[test]
    fn budget_over_still_hides_every_window() {
        let w = Rc::new(RefCell::new(World { now: Some(Instant::now()), cap_delay_ms: 50, ..Default::default() }));
        for h in 1..=5 {
            w.borrow_mut().windows.insert(h);
            w.borrow_mut().visible.insert(h);
        }
        let (mut core, _) = new_core(w.clone());
        core.adopt_existing();
        core.new_desktop_and_switch();
        // 50 ms each with 80 ms shared budget -> at most 2 captures run, ALL 5 windows hidden.
        assert!(w.borrow().visible.is_empty(), "every outgoing window must still be hidden");
        assert_eq!(w.borrow().calls.iter().filter(|c| c.starts_with("cap:")).count(), 2);
        assert_eq!(core.pictures.len(), 2);
    }

    #[test]
    fn stuck_capture_does_not_delay_next_switch_or_stop() {
        let w = Rc::new(RefCell::new(World { now: Some(Instant::now()), ..Default::default() }));
        w.borrow_mut().windows.extend([1, 2]);
        w.borrow_mut().visible.extend([1, 2]);
        w.borrow_mut().cap_timeout.insert(1);
        let (mut core, _) = new_core(w.clone());
        core.adopt_existing();
        let d2 = core.new_desktop_and_switch().to;
        assert!(w.borrow().visible.is_empty(), "all windows still hidden after capture timeout");
        assert!(core.capture_stuck);

        // Next switch must NOT attempt any capture at all.
        w.borrow_mut().calls.clear();
        core.switch_to(1);
        core.switch_to(d2);
        assert!(w.borrow().calls.iter().all(|c| !c.starts_with("cap:")), "no captures while stuck");
        // The slow window answered at last: pictures are taken again.
        w.borrow_mut().cap_free = true;
        w.borrow_mut().cap_timeout.clear();
        core.switch_to(1);
        core.switch_to(d2);
        assert!(w.borrow().calls.iter().any(|c| c.starts_with("cap:")), "captures again once the slow one came back");
        // Stop/restore completes cleanly and clears pictures.
        core.restore_all();
        assert!(core.pictures.is_empty());
    }

    #[test]
    fn finished_picture_of_already_hidden_window_is_thrown_away() {
        let w = Rc::new(RefCell::new(World { now: Some(Instant::now()), ..Default::default() }));
        w.borrow_mut().windows.insert(10);
        w.borrow_mut().visible.insert(10);
        w.borrow_mut().cap_hide_during.insert(10);
        let (mut core, _) = new_core(w.clone());
        core.adopt_existing();
        core.new_desktop_and_switch();
        assert!(core.pictures.get(10).is_none(), "picture finished after hide must be discarded");
    }

    #[test]
    fn pictures_removed_on_destroy_and_on_stop() {
        let w = Rc::new(RefCell::new(World { now: Some(Instant::now()), ..Default::default() }));
        w.borrow_mut().windows.extend([10, 20]);
        w.borrow_mut().visible.extend([10, 20]);
        let (mut core, _) = new_core(w.clone());
        core.adopt_existing();
        core.new_desktop_and_switch();
        assert_eq!(core.pictures.len(), 2);

        w.borrow_mut().windows.remove(&10);
        core.on_event(WinEvent::Destroyed(10));
        assert!(core.pictures.get(10).is_none());
        assert!(core.pictures.get(20).is_some());

        core.restore_all();
        assert!(core.pictures.is_empty());
    }

    #[test]
    fn capture_skips_hung_and_minimized_and_runs_after_activate_before_hide() {
        let w = Rc::new(RefCell::new(World { now: Some(Instant::now()), ..Default::default() }));
        w.borrow_mut().windows.extend([10, 11, 12]);
        w.borrow_mut().visible.extend([10, 11, 12]);
        w.borrow_mut().hung_app.insert(11);
        w.borrow_mut().min.insert(12);
        let (mut core, _) = new_core(w.clone());
        core.adopt_existing();
        core.new_desktop_and_switch();

        let wb = w.borrow();
        let act_pos = wb.calls.iter().position(|c| c == "activate-desktop").unwrap();
        let cap_pos = wb.calls.iter().position(|c| c == "cap:10").unwrap();
        let hide_pos = wb.calls.iter().position(|c| c == "hide:10").unwrap();
        assert!(act_pos < cap_pos && cap_pos < hide_pos, "order: activate -> capture -> hide: {:?}", wb.calls);
        assert!(wb.calls.iter().all(|c| c != "cap:11" && c != "cap:12"));
        assert!(core.pictures.get(10).is_some());
        assert!(core.pictures.get(11).is_none());
        assert!(core.pictures.get(12).is_none());
    }
}
