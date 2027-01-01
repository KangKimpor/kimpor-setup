//! Window-mark recovery for virtual desktops (`std` + `windows` only; no file journal).
//!
//! # Design
//!
//! The mark on the window itself (`SetPropW` with [`MARKER_PROP`], value = desktop id >= 1) is the
//! single source of truth. It lives and dies with the HWND in kernel memory — no file to corrupt,
//! truncate, race on, or go stale; no handle-reuse or pid/start matching needed.
//!
//! Recovery is always the same small, idempotent function for the guard, host start, host stop,
//! and panic hook:
//! 1. `EnumWindows` for every window carrying [`MARKER_PROP`].
//! 2. Sort owners before their dialogs (`depth` ascending).
//! 3. Queue `ShowWindowAsync(hwnd, if min { SW_SHOWMINNOACTIVE } else { SW_SHOWNA })` for every
//!    marked window (even if currently visible, catching an in-flight `SW_HIDE` from a dead host),
//!    with no waiting in between.
//! 4. Wait for all queued windows together up to one shared deadline, then **always** perform a
//!    final re-check after [`LATE_HIDE_DELAY`] (never skipped even if another window used the wait
//!    budget) and re-queue any window that hid late.
//! 5. Remove [`MARKER_PROP`] only from a window confirmed **visible** on the final check.

use std::ffi::c_void;
use std::time::{Duration, Instant};

/// Fixed window property name set before hiding a window (value = desktop id >= 1).
pub const MARKER_PROP: &str = "Kimpors.VdeskMarker";
/// Shared wall-clock budget for waiting on queued shows before the final late-hide re-check.
pub const RECOVER_BUDGET: Duration = Duration::from_secs(3);
/// Always waited once after queued shows settle so late asynchronous hides are caught and re-shown.
pub const LATE_HIDE_DELAY: Duration = Duration::from_millis(150);

/// One window carrying [`MARKER_PROP`] on the calling thread's desktop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MarkedWindow {
    pub hwnd: isize,
    pub mark: u64,
    /// Owner depth (0 = root owner, 1+ = owned popup/dialog). Recovery shows lower depth first.
    pub depth: u32,
    pub visible: bool,
    pub minimized: bool,
}

/// Summary returned by [`recover`] and [`finish_shows`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Recovered {
    /// Windows confirmed visible after the final late-hide check (mark removed).
    pub shown: usize,
    /// Marked windows that could not be queued or confirmed visible (mark kept for retry).
    pub unresolved: usize,
}

/// Abstraction over Win32 window queries/shows so recovery rules are tested with fakes.
pub trait RecoveryOps {
    fn marked_windows(&mut self) -> Vec<MarkedWindow>;
    fn is_visible(&mut self, hwnd: isize) -> bool;
    fn is_minimized(&mut self, hwnd: isize) -> bool;
    /// Still carries [`MARKER_PROP`] right now (avoids touching a window whose mark is gone).
    fn has_mark(&mut self, hwnd: isize) -> bool;
    /// Queues `ShowWindowAsync` without waiting. Never hides.
    fn queue_show(&mut self, hwnd: isize, minimized: bool) -> bool;
    /// Removes [`MARKER_PROP`] only if the window is currently visible.
    fn clear_marker(&mut self, hwnd: isize);
    fn sleep(&mut self, d: Duration);
    fn now(&self) -> Instant;
}

/// State carried between [`queue_shows`] and [`finish_shows`] so the guard can launch Explorer
/// between queueing and waiting.
pub struct QueuedRecovery {
    queued: Vec<MarkedWindow>,
    failed: usize,
}

impl QueuedRecovery {
    pub fn empty() -> Self {
        Self { queued: Vec::new(), failed: 0 }
    }
}

/// Phase 1 (pure over [`RecoveryOps`]): queues shows for every marked window (owners before
/// dialogs) with no waiting in between, including windows that still look visible right now.
pub fn queue_shows_with(ops: &mut impl RecoveryOps) -> (Vec<MarkedWindow>, usize) {
    let mut list = ops.marked_windows();
    list.sort_by_key(|w| (w.depth, w.hwnd));
    let mut queued = Vec::new();
    let mut failed = 0usize;
    for w in list {
        let min = w.minimized || ops.is_minimized(w.hwnd);
        if ops.queue_show(w.hwnd, min) {
            queued.push(w);
        } else {
            failed += 1;
        }
    }
    (queued, failed)
}

/// Phase 2 (pure over [`RecoveryOps`]): waits together up to `budget`, **always** runs one final
/// check after [`LATE_HIDE_DELAY`] (re-queueing any late hide), and removes [`MARKER_PROP`] only
/// from windows confirmed visible on that final check.
pub fn finish_shows_with(
    queued: Vec<MarkedWindow>,
    failed: usize,
    budget: Duration,
    ops: &mut impl RecoveryOps,
) -> Recovered {
    if queued.is_empty() {
        return Recovered { shown: 0, unresolved: failed };
    }
    let deadline = ops.now() + budget;
    let mut pending = queued;
    let mut settled = Vec::new();

    // Common deadline wait across all queued windows at once (hung ones never block healthy ones).
    while !pending.is_empty() {
        let mut next = Vec::new();
        for w in pending {
            if !ops.has_mark(w.hwnd) {
                continue;
            }
            if ops.is_visible(w.hwnd) {
                settled.push(w);
            } else {
                next.push(w);
            }
        }
        pending = next;
        if pending.is_empty() || ops.now() >= deadline {
            break;
        }
        let left = deadline.saturating_duration_since(ops.now());
        ops.sleep(Duration::from_millis(25).min(left));
    }

    // Always re-check after LATE_HIDE_DELAY, even if other windows exhausted `budget`.
    ops.sleep(LATE_HIDE_DELAY);
    let mut check_all = settled;
    check_all.extend(pending);

    let mut to_clear = Vec::new();
    let mut late = Vec::new();
    let mut unresolved = failed;
    for w in check_all {
        if !ops.has_mark(w.hwnd) {
            continue;
        }
        if ops.is_visible(w.hwnd) {
            to_clear.push(w);
        } else {
            let min = w.minimized || ops.is_minimized(w.hwnd);
            if ops.queue_show(w.hwnd, min) {
                late.push(w);
            } else {
                unresolved += 1;
            }
        }
    }

    // Brief follow-up wait for any late hides that just got re-queued.
    if !late.is_empty() {
        let late_end = ops.now() + Duration::from_millis(200);
        while !late.is_empty() {
            let mut next = Vec::new();
            for w in late {
                if !ops.has_mark(w.hwnd) {
                    continue;
                }
                if ops.is_visible(w.hwnd) {
                    to_clear.push(w);
                } else {
                    next.push(w);
                }
            }
            late = next;
            if late.is_empty() || ops.now() >= late_end {
                break;
            }
            let left = late_end.saturating_duration_since(ops.now());
            ops.sleep(Duration::from_millis(25).min(left));
        }
    }

    // Remove the mark ONLY from windows that are still visible right now.
    let mut shown = 0usize;
    for w in to_clear {
        if !ops.has_mark(w.hwnd) {
            continue;
        }
        if ops.is_visible(w.hwnd) {
            ops.clear_marker(w.hwnd);
            shown += 1;
        } else {
            unresolved += 1;
        }
    }
    unresolved += late.len();
    Recovered { shown, unresolved }
}

/// Real Win32 recovery ops. THE single `ShowWindowAsync(` call site in `rf-shellguard`.
struct Win32Recovery;

fn owner_depth(hwnd: isize) -> u32 {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{GW_OWNER, GetWindow};
    let mut cur = HWND(hwnd as *mut c_void);
    let mut depth = 0u32;
    while depth < 16 {
        let owner = unsafe { GetWindow(cur, GW_OWNER) }.unwrap_or_default();
        if owner.0.is_null() || owner == cur {
            break;
        }
        depth += 1;
        cur = owner;
    }
    depth
}

fn read_mark(hwnd: isize) -> Option<u64> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::GetPropW;
    use windows::core::w;
    let v = unsafe { GetPropW(HWND(hwnd as *mut c_void), w!("Kimpors.VdeskMarker")) };
    (!v.0.is_null()).then_some(v.0 as usize as u64)
}

fn enum_marked_win32() -> Vec<MarkedWindow> {
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, IsIconic, IsWindowVisible};
    use windows::core::BOOL;

    unsafe extern "system" fn cb(hwnd: HWND, lp: LPARAM) -> BOOL {
        let raw = hwnd.0 as isize;
        if let Some(mark) = read_mark(raw) {
            let out = unsafe { &mut *(lp.0 as *mut Vec<MarkedWindow>) };
            let visible = unsafe { IsWindowVisible(hwnd).as_bool() };
            let minimized = unsafe { IsIconic(hwnd).as_bool() };
            out.push(MarkedWindow { hwnd: raw, mark, depth: owner_depth(raw), visible, minimized });
        }
        BOOL(1)
    }

    let mut out = Vec::new();
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut out as *mut Vec<MarkedWindow> as isize));
    }
    out
}

impl RecoveryOps for Win32Recovery {
    fn marked_windows(&mut self) -> Vec<MarkedWindow> {
        enum_marked_win32()
    }

    fn is_visible(&mut self, hwnd: isize) -> bool {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
        unsafe { IsWindowVisible(HWND(hwnd as *mut c_void)).as_bool() }
    }

    fn is_minimized(&mut self, hwnd: isize) -> bool {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::IsIconic;
        unsafe { IsIconic(HWND(hwnd as *mut c_void)).as_bool() }
    }

    fn has_mark(&mut self, hwnd: isize) -> bool {
        read_mark(hwnd).is_some()
    }

    fn queue_show(&mut self, hwnd: isize, min: bool) -> bool {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{SW_SHOWMINNOACTIVE, SW_SHOWNA, ShowWindowAsync};
        let cmd = if min { SW_SHOWMINNOACTIVE } else { SW_SHOWNA };
        unsafe { ShowWindowAsync(HWND(hwnd as *mut c_void), cmd).as_bool() }
    }

    fn clear_marker(&mut self, hwnd: isize) {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{IsWindowVisible, RemovePropW};
        use windows::core::w;
        let h = HWND(hwnd as *mut c_void);
        unsafe {
            if IsWindowVisible(h).as_bool() {
                let _ = RemovePropW(h, w!("Kimpors.VdeskMarker"));
            }
        }
    }

    fn sleep(&mut self, d: Duration) {
        std::thread::sleep(d);
    }

    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// Lists `(hwnd, mark)` for every marked window on the calling thread's desktop.
pub fn list_marked() -> Vec<(isize, u64)> {
    enum_marked_win32().into_iter().map(|w| (w.hwnd, w.mark)).collect()
}

/// Phase 1: queues shows for all marked windows (owners before dialogs) without waiting.
pub fn queue_shows(log: &mut dyn FnMut(&str)) -> QueuedRecovery {
    let mut ops = Win32Recovery;
    let (queued, failed) = queue_shows_with(&mut ops);
    if !queued.is_empty() || failed > 0 {
        log(&format!("vdesk: queued {} window(s), failed {failed}", queued.len()));
    }
    QueuedRecovery { queued, failed }
}

/// Phase 2: waits up to `budget`, always re-checks after [`LATE_HIDE_DELAY`], and removes marks
/// only from visible windows.
pub fn finish_shows(q: QueuedRecovery, budget: Duration, log: &mut dyn FnMut(&str)) -> Recovered {
    if q.queued.is_empty() && q.failed == 0 {
        return Recovered::default();
    }
    let mut ops = Win32Recovery;
    let stats = finish_shows_with(q.queued, q.failed, budget, &mut ops);
    if stats.shown > 0 || stats.unresolved > 0 {
        log(&format!("vdesk: recovered {} window(s), unresolved {}", stats.shown, stats.unresolved));
    }
    stats
}

/// [`crate::sys::HiddenWindows`] over the real windows.
#[derive(Default)]
pub struct RealHidden {
    queued: Option<QueuedRecovery>,
}

impl crate::sys::HiddenWindows for RealHidden {
    fn queue(&mut self, log: &mut dyn FnMut(&str)) {
        self.queued = Some(queue_shows(log));
    }

    fn finish(&mut self, log: &mut dyn FnMut(&str)) {
        if let Some(q) = self.queued.take() {
            finish_shows(q, RECOVER_BUDGET, log);
        }
    }
}

/// Public recovery entry point (guard, host start, host stop, panic hook).
/// Bounded (~3.35 s max), idempotent, safe to run twice or concurrently, never panics.
pub fn recover(log: &mut dyn FnMut(&str)) -> Recovered {
    let q = queue_shows(log);
    finish_shows(q, RECOVER_BUDGET, log)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet};

    struct FakeOps {
        marks: HashMap<isize, (u64, u32)>,
        vis: HashSet<isize>,
        min: HashSet<isize>,
        refuse_show: HashSet<isize>,
        hung: HashSet<isize>,
        late_hide: Option<isize>,
        calls: Vec<String>,
        now: Instant,
        slept_late: bool,
    }

    impl FakeOps {
        fn new() -> Self {
            Self {
                marks: HashMap::new(),
                vis: HashSet::new(),
                min: HashSet::new(),
                refuse_show: HashSet::new(),
                hung: HashSet::new(),
                late_hide: None,
                calls: Vec::new(),
                now: Instant::now(),
                slept_late: false,
            }
        }
    }

    impl RecoveryOps for FakeOps {
        fn marked_windows(&mut self) -> Vec<MarkedWindow> {
            self.marks
                .iter()
                .map(|(&hwnd, &(mark, depth))| MarkedWindow {
                    hwnd,
                    mark,
                    depth,
                    visible: self.vis.contains(&hwnd),
                    minimized: self.min.contains(&hwnd),
                })
                .collect()
        }
        fn is_visible(&mut self, h: isize) -> bool {
            self.vis.contains(&h)
        }
        fn is_minimized(&mut self, h: isize) -> bool {
            self.min.contains(&h)
        }
        fn has_mark(&mut self, h: isize) -> bool {
            self.marks.contains_key(&h)
        }
        fn queue_show(&mut self, h: isize, min: bool) -> bool {
            self.calls.push(format!("show:{h}:min={min}"));
            if self.refuse_show.contains(&h) {
                return false;
            }
            if !self.hung.contains(&h) {
                self.vis.insert(h);
            }
            true
        }
        fn clear_marker(&mut self, h: isize) {
            self.calls.push(format!("clear:{h}"));
            self.marks.remove(&h);
        }
        fn sleep(&mut self, d: Duration) {
            self.now += d;
            if d == LATE_HIDE_DELAY && !self.slept_late {
                self.slept_late = true;
                if let Some(target) = self.late_hide.take() {
                    self.vis.remove(&target);
                }
            }
        }
        fn now(&self) -> Instant {
            self.now
        }
    }

    #[test]
    fn queues_owners_before_dialogs_and_even_when_visible() {
        let mut ops = FakeOps::new();
        ops.marks.insert(20, (2, 1)); // dialog
        ops.marks.insert(10, (2, 0)); // owner
        ops.vis.insert(10); // already visible (in-flight hide possible!)
        ops.min.insert(20);

        let (queued, failed) = queue_shows_with(&mut ops);
        assert_eq!(failed, 0);
        assert_eq!(queued.iter().map(|w| w.hwnd).collect::<Vec<_>>(), vec![10, 20]);
        assert_eq!(ops.calls, vec!["show:10:min=false", "show:20:min=true"]);

        let stats = finish_shows_with(queued, failed, RECOVER_BUDGET, &mut ops);
        assert_eq!(stats, Recovered { shown: 2, unresolved: 0 });
        assert!(ops.marks.is_empty());
    }

    #[test]
    fn hung_windows_never_block_healthy_ones_and_late_hide_is_always_checked() {
        let mut ops = FakeOps::new();
        for i in 1..=10 {
            ops.marks.insert(i, (2, 0));
            ops.hung.insert(i);
        }
        ops.marks.insert(99, (2, 0));
        ops.late_hide = Some(99);

        let (queued, failed) = queue_shows_with(&mut ops);
        assert_eq!(queued.len(), 11);
        let stats = finish_shows_with(queued, failed, RECOVER_BUDGET, &mut ops);
        assert_eq!(stats, Recovered { shown: 1, unresolved: 10 });
        assert!(!ops.marks.contains_key(&99), "healthy late-hidden window recovered and unmarked");
        assert_eq!(ops.marks.len(), 10, "hung windows keep their marks for later retry");
        assert_eq!(ops.calls.iter().filter(|c| *c == "show:99:min=false").count(), 2);
    }

    #[test]
    fn refused_show_keeps_mark_and_two_recoveries_are_idempotent() {
        let mut ops = FakeOps::new();
        ops.marks.insert(1, (2, 0));
        ops.marks.insert(2, (2, 0));
        ops.refuse_show.insert(1);

        let (q1, f1) = queue_shows_with(&mut ops);
        let s1 = finish_shows_with(q1, f1, RECOVER_BUDGET, &mut ops);
        assert_eq!(s1, Recovered { shown: 1, unresolved: 1 });
        assert!(ops.marks.contains_key(&1), "refused window keeps mark");
        assert!(!ops.marks.contains_key(&2));

        // Second recovery after refusal clears does no harm and recovers window 1.
        ops.refuse_show.clear();
        let (q2, f2) = queue_shows_with(&mut ops);
        let s2 = finish_shows_with(q2, f2, RECOVER_BUDGET, &mut ops);
        assert_eq!(s2, Recovered { shown: 1, unresolved: 0 });
        assert!(ops.marks.is_empty());

        // Third recovery on clean state is a no-op.
        let (q3, f3) = queue_shows_with(&mut ops);
        let s3 = finish_shows_with(q3, f3, RECOVER_BUDGET, &mut ops);
        assert_eq!(s3, Recovered { shown: 0, unresolved: 0 });
    }
}
