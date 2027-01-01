//! `vdesk.json`: shared virtual-desktop journal and recovery (std + `crate::json` + `windows` only).
//!
//! # Rules enforced
//!
//! 1. An entry and its window mark leave ONLY when (a) the window is confirmed gone or confirmed
//!    another one (handle, process id, start time, session, class, and mark all readable and
//!    differing), or (b) we queued a show after the last hide and the window was then seen visible.
//!    "Could not be read" is neither: the entry stays and is tried again.
//! 2. Recovery ALWAYS queues a show for every verified window, even if it is visible right now
//!    (an async hide from a dead host may still be waiting in its thread queue).
//! 3. Recovery queues the show for ALL verified windows first (owners before dialogs) with no
//!    waiting in between, and only then waits for all of them together until one common deadline.
//! 4. A journal that cannot be read, does not parse, or exceeds [`MAX_BYTES`] is an error — never
//!    silently treated as empty. It is quarantined (renamed with a unique suffix, never overwritten).
//!    Writing also enforces [`MAX_BYTES`].
//! 5. [`queue_shows`] + [`finish_shows`] let the guard queue shows, immediately start Explorer,
//!    and finish checking visibility afterwards.

use std::ffi::c_void;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::json::Json;

pub const FILE_NAME: &str = "vdesk.json";
pub const VERSION: u64 = 1;
/// Window property set on every window before hiding; recovery requires an exact match.
pub const MARKER_PROP: &str = "Kimpors.VdeskMarker";
/// Safety cap for both reading and writing `vdesk.json`.
pub const MAX_BYTES: u64 = 512 * 1024;
/// Total wall-clock budget for waiting on queued shows.
pub const RECOVER_BUDGET: Duration = Duration::from_secs(3);
/// Delay before the second check to catch asynchronous hides that landed late.
pub const LATE_HIDE_DELAY: Duration = Duration::from_millis(150);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedDesktop {
    pub id: u64,
    pub name: String,
}

/// One window currently hidden by our host. Every identity field + the window-property marker must
/// match before recovery ever queues a show on this handle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HiddenEntry {
    pub hwnd: isize,
    pub pid: u32,
    pub start: u64,
    pub session_id: u32,
    pub class: String,
    pub marker: u64,
    pub minimized: bool,
    pub topmost: bool,
    /// Owner depth (0 = root owner, 1+ = owned popup/dialog). Recovery shows lower depth first.
    pub depth: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Journal {
    pub version: u64,
    pub current: u64,
    pub desktops: Vec<SavedDesktop>,
    pub hidden: Vec<HiddenEntry>,
}

impl Default for Journal {
    fn default() -> Self {
        Self {
            version: VERSION,
            current: 1,
            desktops: vec![SavedDesktop { id: 1, name: "Desktop 1".to_string() }],
            hidden: Vec::new(),
        }
    }
}

/// Error returned when an existing `vdesk.json` cannot be read or trusted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JournalError {
    TooLarge(u64),
    Io(String),
    Corrupt(String),
}

impl std::fmt::Display for JournalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            JournalError::TooLarge(n) => write!(f, "vdesk.json is {n} bytes (limit {MAX_BYTES})"),
            JournalError::Io(e) => write!(f, "vdesk.json io error: {e}"),
            JournalError::Corrupt(e) => write!(f, "vdesk.json is corrupt: {e}"),
        }
    }
}

/// Outcome of comparing a journal entry against a live window handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdentityCheck {
    /// Window exists and pid, start time, session, class, and marker all match.
    Match,
    /// Window is confirmed gone, or all required fields were readable and differ.
    GoneOrDifferent,
    /// One or more required fields could not be read right now (keep entry and retry).
    Unreadable,
}

/// Live window facts read without sending messages to the target window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveIdentity {
    pub exists: bool,
    pub pid: Option<u32>,
    pub start: Option<u64>,
    pub session_id: Option<u32>,
    pub class: Option<String>,
    pub marker: Option<u64>,
    pub marker_unreadable: bool,
}

impl LiveIdentity {
    /// Builds a complete readable identity (handy in tests).
    pub fn readable(pid: u32, start: u64, session_id: u32, class: impl Into<String>, marker: Option<u64>) -> Self {
        Self {
            exists: true,
            pid: (pid != 0).then_some(pid),
            start: (start != 0).then_some(start),
            session_id: Some(session_id),
            class: {
                let c = class.into();
                (!c.is_empty()).then_some(c)
            },
            marker,
            marker_unreadable: false,
        }
    }
}

/// Summary returned by [`recover`] and [`finish_shows`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Recovered {
    /// Windows confirmed visible after we queued a show (marker cleared, removed from journal).
    pub shown: usize,
    /// Entries dropped because the window is confirmed gone or confirmed another window.
    pub forgotten: usize,
    /// Entries kept in `vdesk.json` (unreadable, show refused, or not yet confirmed visible).
    pub unresolved: usize,
    /// True when the journal itself could not be read and was quarantined.
    pub journal_error: bool,
}

pub fn path_in(dir: &Path) -> PathBuf {
    dir.join(FILE_NAME)
}

/// Generates a non-zero random marker for `SetPropW`.
pub fn new_marker() -> u64 {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let mut h = RandomState::new().build_hasher();
    h.write_u64(COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    h.write_u32(std::process::id());
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(1);
    h.write_u128(nanos);
    let v = h.finish();
    if v == 0 { 1 } else { v }
}

/// Renames an unreadable journal aside without overwriting any previous backup.
pub fn quarantine(path: &Path) -> io::Result<PathBuf> {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    for attempt in 0u32..1000 {
        let mut name = path.as_os_str().to_owned();
        if attempt == 0 {
            name.push(format!(".corrupt.{ts}"));
        } else {
            name.push(format!(".corrupt.{ts}.{attempt}"));
        }
        let dest = PathBuf::from(name);
        if !dest.exists() {
            std::fs::rename(path, &dest)?;
            return Ok(dest);
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, "could not pick a unique quarantine name"))
}

impl Journal {
    pub fn from_json_str(text: &str) -> Result<Journal, String> {
        let doc = Json::parse(text.trim_start_matches('\u{feff}'))?;
        if !doc.is_obj() {
            return Err("vdesk.json is not an object".into());
        }
        let version = doc.get("version").and_then(Json::as_u64).unwrap_or(VERSION);
        let current = doc.get("current").and_then(Json::as_u64).unwrap_or(1);
        let mut desktops = Vec::new();
        if let Some(arr) = doc.get("desktops").and_then(Json::as_arr) {
            for item in arr {
                let Some(id) = item.get("id").and_then(Json::as_u64) else {
                    return Err("desktop entry missing id".into());
                };
                let name = item.get("name").and_then(Json::as_str).unwrap_or("").to_string();
                if id != 0 {
                    desktops.push(SavedDesktop { id, name });
                }
            }
        }
        if desktops.is_empty() {
            desktops.push(SavedDesktop { id: 1, name: "Desktop 1".to_string() });
        }
        let mut hidden = Vec::new();
        if let Some(arr) = doc.get("hidden").and_then(Json::as_arr) {
            for item in arr {
                let Some(hwnd) = item.get("hwnd").and_then(Json::as_i64) else {
                    return Err("hidden entry missing hwnd".into());
                };
                let Some(pid) = item.get("pid").and_then(Json::as_u64).and_then(|v| u32::try_from(v).ok()) else {
                    return Err("hidden entry missing pid".into());
                };
                let start = item.get("start").and_then(Json::as_u64).unwrap_or(0);
                let session_id = item.get("session_id").and_then(Json::as_u64).and_then(|v| u32::try_from(v).ok()).unwrap_or(0);
                let class = item.get("class").and_then(Json::as_str).unwrap_or("").to_string();
                let marker = item.get("marker").and_then(Json::as_u64).unwrap_or(0);
                let minimized = item.get("minimized").and_then(Json::as_bool).unwrap_or(false);
                let topmost = item.get("topmost").and_then(Json::as_bool).unwrap_or(false);
                let depth = item.get("depth").and_then(Json::as_u64).and_then(|v| u32::try_from(v).ok()).unwrap_or(0);
                if hwnd != 0 && pid != 0 {
                    hidden.push(HiddenEntry { hwnd: hwnd as isize, pid, start, session_id, class, marker, minimized, topmost, depth });
                }
            }
        }
        Ok(Journal { version, current, desktops, hidden })
    }

    pub fn to_json(&self) -> Json {
        let desktops = self
            .desktops
            .iter()
            .map(|d| Json::Obj(vec![("id".into(), Json::num(d.id)), ("name".into(), Json::Str(d.name.clone()))]))
            .collect();
        let hidden = self
            .hidden
            .iter()
            .map(|e| {
                Json::Obj(vec![
                    ("hwnd".into(), Json::Num(e.hwnd.to_string())),
                    ("pid".into(), Json::num(u64::from(e.pid))),
                    ("start".into(), Json::num(e.start)),
                    ("session_id".into(), Json::num(u64::from(e.session_id))),
                    ("class".into(), Json::Str(e.class.clone())),
                    ("marker".into(), Json::num(e.marker)),
                    ("minimized".into(), Json::Bool(e.minimized)),
                    ("topmost".into(), Json::Bool(e.topmost)),
                    ("depth".into(), Json::num(u64::from(e.depth))),
                ])
            })
            .collect();
        Json::Obj(vec![
            ("version".into(), Json::num(self.version)),
            ("current".into(), Json::num(self.current)),
            ("desktops".into(), Json::Arr(desktops)),
            ("hidden".into(), Json::Arr(hidden)),
        ])
    }

    /// Strict load: missing file returns `Ok(default)`; corrupt/oversized/IO errors return `Err`.
    pub fn load_strict(path: &Path) -> Result<Journal, JournalError> {
        let meta = match std::fs::metadata(path) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Journal::default()),
            Err(e) => return Err(JournalError::Io(e.to_string())),
        };
        if meta.len() > MAX_BYTES {
            return Err(JournalError::TooLarge(meta.len()));
        }
        let bytes = std::fs::read(path).map_err(|e| JournalError::Io(e.to_string()))?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(JournalError::TooLarge(bytes.len() as u64));
        }
        let text = String::from_utf8(bytes).map_err(|_| JournalError::Corrupt("not UTF-8".into()))?;
        Journal::from_json_str(&text).map_err(JournalError::Corrupt)
    }

    /// Convenience loader that returns `default` when missing (prefer [`load_strict`] for writes).
    pub fn load(path: &Path) -> Journal {
        Journal::load_strict(path).unwrap_or_default()
    }

    /// Writes atomically and flushes (`sync_all`) to disk before renaming over `path`.
    /// Enforces [`MAX_BYTES`] on write too.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        let text = self.to_json().to_pretty();
        if text.len() as u64 > MAX_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("vdesk.json would be {} bytes (limit {MAX_BYTES})", text.len()),
            ));
        }
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let mut tmp_name = path.as_os_str().to_owned();
        tmp_name.push(".tmp");
        let tmp = PathBuf::from(tmp_name);
        let res = (|| -> io::Result<()> {
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(text.as_bytes())?;
            f.sync_all()?;
            drop(f);
            std::fs::rename(&tmp, path)
        })();
        if res.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        res
    }

    pub fn record_hidden(&mut self, entry: HiddenEntry) {
        if let Some(existing) = self.hidden.iter_mut().find(|e| e.hwnd == entry.hwnd) {
            *existing = entry;
        } else {
            self.hidden.push(entry);
        }
    }

    pub fn remove_hidden(&mut self, hwnd: isize) {
        self.hidden.retain(|e| e.hwnd != hwnd);
    }
}

pub fn parse_hidden(text: &str) -> Result<Vec<HiddenEntry>, String> {
    Journal::from_json_str(text).map(|j| j.hidden)
}

pub fn load_hidden(path: &Path) -> Vec<HiddenEntry> {
    Journal::load_strict(path).map(|j| j.hidden).unwrap_or_default()
}

/// Replaces `hidden` atomically while preserving `desktops`, `current`, and `version`.
pub fn save_hidden(path: &Path, kept: &[HiddenEntry]) -> io::Result<()> {
    let mut j = Journal::load_strict(path).map_err(|e| io::Error::other(e.to_string()))?;
    j.hidden = kept.to_vec();
    j.save(path)
}

/// Classifies `live` against `e` per Rule 1.
/// "Could not be read" (start time unavailable, no class, no pid, access denied) is
/// [`IdentityCheck::Unreadable`] and NEVER drops the journal entry.
pub fn check_identity(e: &HiddenEntry, live: &LiveIdentity) -> IdentityCheck {
    if !live.exists {
        return IdentityCheck::GoneOrDifferent;
    }
    if e.marker == 0 || e.start == 0 || e.class.is_empty() {
        return IdentityCheck::Unreadable;
    }
    let (Some(pid), Some(start), Some(session_id), Some(class)) = (live.pid, live.start, live.session_id, live.class.as_deref()) else {
        return IdentityCheck::Unreadable;
    };
    if live.marker_unreadable {
        return IdentityCheck::Unreadable;
    }
    if pid != e.pid || start != e.start || session_id != e.session_id || class != e.class {
        return IdentityCheck::GoneOrDifferent;
    }
    match live.marker {
        Some(m) if m == e.marker => IdentityCheck::Match,
        Some(_) => IdentityCheck::GoneOrDifferent,
        // Property genuinely absent (not access-denied): handle reused in the same process or already unmarked.
        None => IdentityCheck::GoneOrDifferent,
    }
}

/// Convenience boolean wrapper around [`check_identity`].
pub fn matches(e: &HiddenEntry, live: &LiveIdentity) -> bool {
    check_identity(e, live) == IdentityCheck::Match
}

/// Filters and sorts matching entries **owners before dialogs** (`depth` ascending).
pub fn plan_show(entries: &[HiddenEntry], mut identity: impl FnMut(isize) -> Option<LiveIdentity>) -> Vec<HiddenEntry> {
    let mut out = Vec::new();
    for e in entries {
        let Some(live) = identity(e.hwnd) else { continue };
        if matches(e, &live) {
            out.push(e.clone());
        }
    }
    out.sort_by_key(|e| (e.depth, e.hwnd));
    out
}

/// Trait abstracting recovery window calls so Rules 1–3 are tested with fakes.
pub trait RecoveryOps {
    fn identity(&mut self, hwnd: isize) -> LiveIdentity;
    fn is_minimized(&mut self, hwnd: isize) -> bool;
    fn is_visible(&mut self, hwnd: isize) -> bool;
    /// Queues `ShowWindowAsync` without waiting. Never hides.
    fn queue_show(&mut self, hwnd: isize, minimized: bool) -> bool;
    fn clear_marker(&mut self, hwnd: isize);
    fn sleep(&mut self, d: Duration);
    fn now(&self) -> Instant;
}

/// State between [`queue_shows`] and [`finish_shows`] (Rule 8).
pub struct QueuedRecovery {
    state_dir: PathBuf,
    journal: Option<Journal>,
    queued: Vec<HiddenEntry>,
    unresolved: Vec<HiddenEntry>,
    forgotten: usize,
    journal_error: bool,
}

impl QueuedRecovery {
    pub fn empty(state_dir: PathBuf) -> Self {
        Self { state_dir, journal: None, queued: Vec::new(), unresolved: Vec::new(), forgotten: 0, journal_error: false }
    }

    pub fn has_pending(&self) -> bool {
        !self.queued.is_empty() || !self.unresolved.is_empty()
    }
}

/// Phase 1 (pure over [`RecoveryOps`]): checks identity and queues shows for ALL matching windows
/// (owners before dialogs) with NO waiting in between, even if a window reports visible right now.
pub fn queue_pass(entries: &[HiddenEntry], ops: &mut impl RecoveryOps) -> (Vec<HiddenEntry>, Vec<HiddenEntry>, usize) {
    let mut ordered = entries.to_vec();
    ordered.sort_by_key(|e| (e.depth, e.hwnd));
    let mut queued = Vec::new();
    let mut unresolved = Vec::new();
    let mut forgotten = 0usize;
    for e in ordered {
        let live = ops.identity(e.hwnd);
        match check_identity(&e, &live) {
            IdentityCheck::GoneOrDifferent => {
                forgotten += 1;
            }
            IdentityCheck::Unreadable => {
                unresolved.push(e);
            }
            IdentityCheck::Match => {
                // Rule 2: ALWAYS queue a show, even when `is_visible` is currently true!
                let min = e.minimized || ops.is_minimized(e.hwnd);
                if ops.queue_show(e.hwnd, min) {
                    queued.push(e);
                } else {
                    unresolved.push(e);
                }
            }
        }
    }
    (queued, unresolved, forgotten)
}

/// Phase 2 (pure over [`RecoveryOps`]): waits for ALL queued windows together until one common
/// deadline, checks once more after [`LATE_HIDE_DELAY`] for late async hides, clears markers only
/// for confirmed-visible windows, and returns `(stats, remaining_unresolved)`.
pub fn wait_pass(
    queued: Vec<HiddenEntry>,
    mut unresolved: Vec<HiddenEntry>,
    forgotten_so_far: usize,
    budget: Duration,
    ops: &mut impl RecoveryOps,
) -> (Recovered, Vec<HiddenEntry>) {
    let deadline = ops.now() + budget;
    let mut pending = queued;
    let mut shown_candidates: Vec<HiddenEntry> = Vec::new();
    let mut forgotten = forgotten_so_far;

    // Common deadline wait across all queued windows at once (Rule 3).
    while !pending.is_empty() {
        let mut next = Vec::new();
        for e in pending {
            let live = ops.identity(e.hwnd);
            if !live.exists {
                forgotten += 1;
            } else if ops.is_visible(e.hwnd) {
                shown_candidates.push(e);
            } else {
                next.push(e);
            }
        }
        pending = next;
        if pending.is_empty() || ops.now() >= deadline {
            break;
        }
        let left = deadline.saturating_duration_since(ops.now());
        ops.sleep(Duration::from_millis(25).min(left));
    }

    // Re-check once after LATE_HIDE_DELAY to catch any async hide that landed late.
    if !shown_candidates.is_empty() && ops.now() + LATE_HIDE_DELAY <= deadline {
        ops.sleep(LATE_HIDE_DELAY);
        let mut confirmed = Vec::new();
        for e in shown_candidates {
            let live = ops.identity(e.hwnd);
            if !live.exists {
                forgotten += 1;
            } else if ops.is_visible(e.hwnd) {
                confirmed.push(e);
            } else if matches(&e, &live) {
                // Late hide caught! Queue another show right now and keep checking briefly.
                let min = e.minimized || ops.is_minimized(e.hwnd);
                if ops.queue_show(e.hwnd, min) {
                    pending.push(e);
                } else {
                    unresolved.push(e);
                }
            } else {
                unresolved.push(e);
            }
        }
        shown_candidates = confirmed;

        // Brief follow-up wait within the same common deadline for any re-queued late hides.
        while !pending.is_empty() {
            let mut next = Vec::new();
            for e in pending {
                let live = ops.identity(e.hwnd);
                if !live.exists {
                    forgotten += 1;
                } else if ops.is_visible(e.hwnd) {
                    shown_candidates.push(e);
                } else {
                    next.push(e);
                }
            }
            pending = next;
            if pending.is_empty() || ops.now() >= deadline {
                break;
            }
            let left = deadline.saturating_duration_since(ops.now());
            ops.sleep(Duration::from_millis(25).min(left));
        }
    }

    let mut shown = 0usize;
    for e in shown_candidates {
        ops.clear_marker(e.hwnd);
        shown += 1;
    }
    unresolved.extend(pending);
    let stats = Recovered { shown, forgotten, unresolved: unresolved.len(), journal_error: false };
    (stats, unresolved)
}

/// Real Win32 recovery ops. THE single `ShowWindowAsync(` call site in `rf-shellguard`.
struct Win32Recovery;

impl RecoveryOps for Win32Recovery {
    fn identity(&mut self, hwnd: isize) -> LiveIdentity {
        use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SUCCESS, GetLastError, HWND, SetLastError};
        use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
        use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, GetPropW, GetWindowThreadProcessId, IsWindow};
        use windows::core::w;
        if hwnd == 0 {
            return LiveIdentity { exists: false, pid: None, start: None, session_id: None, class: None, marker: None, marker_unreadable: false };
        }
        let h = HWND(hwnd as *mut c_void);
        // SAFETY: read-only queries; never sends a message to the target window.
        unsafe {
            if !IsWindow(Some(h)).as_bool() {
                return LiveIdentity { exists: false, pid: None, start: None, session_id: None, class: None, marker: None, marker_unreadable: false };
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(h, Some(&mut pid));
            let pid_opt = (pid != 0).then_some(pid);
            let start = pid_opt.and_then(crate::win::tbwin::process_start_time).filter(|&t| t != 0);
            let mut sid = 0u32;
            let session_id = pid_opt.and_then(|p| ProcessIdToSessionId(p, &mut sid).ok().map(|()| sid));
            let mut buf = [0u16; 128];
            let n = GetClassNameW(h, &mut buf);
            let class = (n > 0).then(|| String::from_utf16_lossy(&buf[..n as usize]));
            SetLastError(ERROR_SUCCESS);
            let prop = GetPropW(h, w!("Kimpors.VdeskMarker"));
            let (marker, marker_unreadable) = if !prop.0.is_null() {
                (Some(prop.0 as usize as u64), false)
            } else {
                let err = GetLastError();
                (None, err == ERROR_ACCESS_DENIED)
            };
            LiveIdentity { exists: true, pid: pid_opt, start, session_id, class, marker, marker_unreadable }
        }
    }

    fn is_minimized(&mut self, hwnd: isize) -> bool {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::IsIconic;
        unsafe { IsIconic(HWND(hwnd as *mut c_void)).as_bool() }
    }

    fn is_visible(&mut self, hwnd: isize) -> bool {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
        unsafe { IsWindowVisible(HWND(hwnd as *mut c_void)).as_bool() }
    }

    fn queue_show(&mut self, hwnd: isize, min: bool) -> bool {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{SW_SHOWMINNOACTIVE, SW_SHOWNA, ShowWindowAsync};
        let cmd = if min { SW_SHOWMINNOACTIVE } else { SW_SHOWNA };
        unsafe { ShowWindowAsync(HWND(hwnd as *mut c_void), cmd).as_bool() }
    }

    fn clear_marker(&mut self, hwnd: isize) {
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::RemovePropW;
        use windows::core::w;
        unsafe {
            let _ = RemovePropW(HWND(hwnd as *mut c_void), w!("Kimpors.VdeskMarker"));
        }
    }

    fn sleep(&mut self, d: Duration) {
        std::thread::sleep(d);
    }

    fn now(&self) -> Instant {
        Instant::now()
    }
}

/// Phase 1 (public for Rule 8): loads `vdesk.json` strictly, quarantines if unreadable/corrupt,
/// and queues shows for ALL verified windows (owners before dialogs) without waiting.
pub fn queue_shows(state_dir: &Path, log: &mut dyn FnMut(&str)) -> QueuedRecovery {
    let path = path_in(state_dir);
    let journal = match Journal::load_strict(&path) {
        Ok(j) => j,
        Err(err) => {
            log(&format!("vdesk: {err}"));
            match quarantine(&path) {
                Ok(dest) => log(&format!("vdesk: quarantined unreadable journal to {}", dest.display())),
                Err(e) => log(&format!("vdesk: could not quarantine {}: {e}", path.display())),
            }
            return QueuedRecovery {
                state_dir: state_dir.to_path_buf(),
                journal: None,
                queued: Vec::new(),
                unresolved: Vec::new(),
                forgotten: 0,
                journal_error: true,
            };
        }
    };
    if journal.hidden.is_empty() {
        return QueuedRecovery {
            state_dir: state_dir.to_path_buf(),
            journal: Some(journal),
            queued: Vec::new(),
            unresolved: Vec::new(),
            forgotten: 0,
            journal_error: false,
        };
    }
    let mut ops = Win32Recovery;
    let (queued, unresolved, forgotten) = queue_pass(&journal.hidden, &mut ops);
    if !queued.is_empty() || !unresolved.is_empty() || forgotten > 0 {
        log(&format!("vdesk: queued {} window(s), forgot {forgotten}, pending {}", queued.len(), unresolved.len()));
    }
    QueuedRecovery {
        state_dir: state_dir.to_path_buf(),
        journal: Some(journal),
        queued,
        unresolved,
        forgotten,
        journal_error: false,
    }
}

/// Phase 2 (public for Rule 8): waits for all queued windows together up to `budget`, updates
/// `vdesk.json` keeping any unresolved entries, and returns summary stats.
pub fn finish_shows(q: QueuedRecovery, budget: Duration, log: &mut dyn FnMut(&str)) -> Recovered {
    if q.journal_error {
        return Recovered { journal_error: true, ..Recovered::default() };
    }
    let Some(mut journal) = q.journal else {
        return Recovered::default();
    };
    if q.queued.is_empty() && q.unresolved.is_empty() && q.forgotten == 0 {
        return Recovered::default();
    }
    let mut ops = Win32Recovery;
    let (stats, unresolved) = wait_pass(q.queued, q.unresolved, q.forgotten, budget, &mut ops);
    let path = path_in(&q.state_dir);
    journal.hidden = unresolved;
    if let Err(e) = journal.save(&path) {
        log(&format!("vdesk: could not update {}: {e}", path.display()));
    }
    if stats.shown > 0 || stats.forgotten > 0 || stats.unresolved > 0 {
        log(&format!("vdesk: recovered {} window(s), forgot {}, unresolved {}", stats.shown, stats.forgotten, stats.unresolved));
    }
    stats
}

/// Public recovery entry point for `kimpors-shellguard.exe` (and host start/shutdown/panic).
/// Bounded to [`RECOVER_BUDGET`] (~3 s), never panics.
pub fn recover(state_dir: &Path, log: &mut dyn FnMut(&str)) -> Recovered {
    let q = queue_shows(state_dir, log);
    finish_shows(q, RECOVER_BUDGET, log)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet};

    struct FakeRec {
        ids: HashMap<isize, LiveIdentity>,
        vis: HashSet<isize>,
        refuse_show: HashSet<isize>,
        /// Windows that stay invisible when show is queued (simulates hung window).
        hung: HashSet<isize>,
        /// Windows that get hidden during LATE_HIDE_DELAY sleep (simulates late async hide).
        late_hide: Option<isize>,
        calls: Vec<String>,
        now: Instant,
        slept_late: bool,
    }

    impl FakeRec {
        fn new() -> Self {
            Self {
                ids: HashMap::new(),
                vis: HashSet::new(),
                refuse_show: HashSet::new(),
                hung: HashSet::new(),
                late_hide: None,
                calls: Vec::new(),
                now: Instant::now(),
                slept_late: false,
            }
        }
    }

    impl RecoveryOps for FakeRec {
        fn identity(&mut self, h: isize) -> LiveIdentity {
            self.ids.get(&h).cloned().unwrap_or(LiveIdentity {
                exists: false,
                pid: None,
                start: None,
                session_id: None,
                class: None,
                marker: None,
                marker_unreadable: false,
            })
        }
        fn is_minimized(&mut self, _h: isize) -> bool { false }
        fn is_visible(&mut self, h: isize) -> bool { self.vis.contains(&h) }
        fn queue_show(&mut self, h: isize, _min: bool) -> bool {
            self.calls.push(format!("show:{h}"));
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
            if let Some(id) = self.ids.get_mut(&h) {
                id.marker = None;
            }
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
        fn now(&self) -> Instant { self.now }
    }

    fn entry(hwnd: isize, pid: u32, marker: u64, depth: u32) -> HiddenEntry {
        HiddenEntry { hwnd, pid, start: 100, session_id: 1, class: "App".into(), marker, minimized: false, topmost: false, depth }
    }

    #[test]
    fn round_trips_full_journal_and_verifies_marker_session_class_and_order() {
        let mut j = Journal::default();
        j.desktops.push(SavedDesktop { id: 2, name: "Work".into() });
        j.current = 2;
        j.record_hidden(HiddenEntry { class: "#32770".into(), ..entry(20, 10, 55, 1) });
        j.record_hidden(entry(10, 10, 44, 0));
        j.record_hidden(entry(30, 10, 66, 0));
        j.record_hidden(entry(40, 10, 77, 0));

        let text = j.to_json().to_pretty();
        let loaded = Journal::from_json_str(&text).unwrap();
        assert_eq!(loaded, j);

        let to_show = plan_show(&loaded.hidden, |h| match h {
            10 => Some(LiveIdentity::readable(10, 100, 1, "App", Some(44))),
            20 => Some(LiveIdentity::readable(10, 100, 1, "#32770", Some(55))),
            30 => Some(LiveIdentity::readable(10, 100, 1, "App", Some(999))),
            40 => Some(LiveIdentity::readable(10, 100, 2, "App", Some(77))),
            _ => None,
        });
        assert_eq!(to_show.iter().map(|e| e.hwnd).collect::<Vec<_>>(), vec![10, 20]);
    }

    #[test]
    fn finding_4_unreadable_identity_is_kept_not_dropped() {
        let e = entry(10, 100, 42, 0);
        let no_start = LiveIdentity { exists: true, pid: Some(100), start: None, session_id: Some(1), class: Some("App".into()), marker: Some(42), marker_unreadable: false };
        let no_class = LiveIdentity { exists: true, pid: Some(100), start: Some(100), session_id: Some(1), class: None, marker: Some(42), marker_unreadable: false };
        let denied = LiveIdentity { exists: true, pid: Some(100), start: Some(100), session_id: Some(1), class: Some("App".into()), marker: None, marker_unreadable: true };
        assert_eq!(check_identity(&e, &no_start), IdentityCheck::Unreadable);
        assert_eq!(check_identity(&e, &no_class), IdentityCheck::Unreadable);
        assert_eq!(check_identity(&e, &denied), IdentityCheck::Unreadable);

        let mut ops = FakeRec::new();
        ops.ids.insert(10, no_start);
        let (queued, unresolved, forgotten) = queue_pass(&[e.clone()], &mut ops);
        assert!(queued.is_empty());
        assert_eq!(unresolved, vec![e]);
        assert_eq!(forgotten, 0);
    }

    #[test]
    fn finding_2_always_queues_show_even_when_already_visible() {
        let e = entry(10, 100, 42, 0);
        let mut ops = FakeRec::new();
        ops.ids.insert(10, LiveIdentity::readable(100, 100, 1, "App", Some(42)));
        ops.vis.insert(10); // visible right now, maybe a hide is still queued!

        let (queued, unresolved, forgotten) = queue_pass(&[e], &mut ops);
        assert_eq!(queued.len(), 1);
        assert!(unresolved.is_empty());
        assert_eq!(forgotten, 0);
        assert_eq!(ops.calls, vec!["show:10"], "must queue show even if visible right now");
    }

    #[test]
    fn finding_6_hung_windows_never_block_showing_healthy_ones() {
        let mut entries = Vec::new();
        let mut ops = FakeRec::new();
        // 10 hung windows followed by 1 healthy window.
        for i in 1..=10 {
            entries.push(entry(i, 100, i as u64 + 10, 0));
            ops.ids.insert(i, LiveIdentity::readable(100, 100, 1, "App", Some(i as u64 + 10)));
            ops.hung.insert(i);
        }
        entries.push(entry(99, 200, 999, 0));
        ops.ids.insert(99, LiveIdentity::readable(200, 100, 1, "App", Some(999)));

        let (queued, unresolved, forgotten) = queue_pass(&entries, &mut ops);
        assert_eq!(queued.len(), 11, "ALL shows queued before any wait");
        let (stats, left) = wait_pass(queued, unresolved, forgotten, RECOVER_BUDGET, &mut ops);
        assert_eq!(stats.shown, 1, "healthy window restored despite 10 hung windows");
        assert_eq!(stats.unresolved, 10);
        assert_eq!(left.len(), 10);
        assert!(ops.calls.contains(&"show:99".to_string()));
        assert!(ops.calls.contains(&"clear:99".to_string()));
    }

    #[test]
    fn finding_18_late_hide_landing_during_delay_is_caught_and_reshown() {
        let e = entry(7, 100, 77, 0);
        let mut ops = FakeRec::new();
        ops.ids.insert(7, LiveIdentity::readable(100, 100, 1, "App", Some(77)));
        ops.late_hide = Some(7);

        let (queued, unresolved, forgotten) = queue_pass(&[e], &mut ops);
        let (stats, left) = wait_pass(queued, unresolved, forgotten, RECOVER_BUDGET, &mut ops);
        assert_eq!(stats.shown, 1);
        assert!(left.is_empty());
        assert_eq!(ops.calls.iter().filter(|c| *c == "show:7").count(), 2, "must re-queue show after late hide");
    }

    #[test]
    fn finding_8_corrupt_or_oversized_journal_errors_and_is_quarantined() {
        let dir = std::env::temp_dir().join(format!("rf-sg-vdesk-corrupt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = path_in(&dir);

        // Corrupt JSON is an error and is quarantined, never silently overwritten as empty.
        std::fs::write(&path, "{not valid json").unwrap();
        assert!(matches!(Journal::load_strict(&path), Err(JournalError::Corrupt(_))));
        let mut logs = Vec::new();
        let rec = recover(&dir, &mut |s| logs.push(s.to_string()));
        assert!(rec.journal_error);
        assert!(!path.exists(), "corrupt file should be renamed aside");
        let backups: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().collect();
        assert_eq!(backups.len(), 1, "backup file must remain intact");

        // Oversized journal is rejected on load AND save.
        std::fs::write(&path, vec![b' '; (MAX_BYTES as usize) + 10]).unwrap();
        assert!(matches!(Journal::load_strict(&path), Err(JournalError::TooLarge(_))));

        let mut huge = Journal::default();
        for i in 0..5000 {
            huge.record_hidden(HiddenEntry { class: "X".repeat(120), ..entry(i + 1, 1, 1, 0) });
        }
        assert!(huge.save(&dir.join("huge.json")).is_err(), "save must enforce MAX_BYTES");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_and_load_preserve_desktops_and_unresolved_entries() {
        let dir = std::env::temp_dir().join(format!("rf-sg-vdesk-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = path_in(&dir);

        let mut j = Journal::default();
        j.desktops.push(SavedDesktop { id: 2, name: "Code".into() });
        j.current = 2;
        j.record_hidden(entry(10, 20, 99, 0));
        j.save(&path).unwrap();
        assert!(!dir.join("vdesk.json.tmp").exists());
        assert_eq!(Journal::load_strict(&path).unwrap(), j);

        save_hidden(&path, &[]).unwrap();
        assert!(load_hidden(&path).is_empty());
        let after = Journal::load_strict(&path).unwrap();
        assert_eq!(after.current, 2);
        assert_eq!(after.desktops.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn recover_on_missing_or_empty_journal_returns_zero_without_panicking() {
        let dir = std::env::temp_dir().join(format!("rf-sg-vdesk-empty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut logs = Vec::new();
        assert_eq!(recover(&dir, &mut |s| logs.push(s.to_string())), Recovered::default());
        assert!(logs.is_empty());
    }

    #[test]
    fn markers_are_nonzero_and_distinct() {
        let a = new_marker();
        let b = new_marker();
        assert_ne!(a, 0);
        assert_ne!(b, 0);
        assert_ne!(a, b);
    }
}
