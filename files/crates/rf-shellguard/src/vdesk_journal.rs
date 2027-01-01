//! `vdesk.json`: shared virtual-desktop journal and recovery (std + `crate::json` + `windows` only).
//!
//! # File format and location
//!
//! Path: `<state_dir>/vdesk.json` (same folder as `shell-state.json`).
//! ```json
//! {
//!   "version": 1,
//!   "current": 1,
//!   "desktops": [{ "id": 1, "name": "Desktop 1" }],
//!   "hidden": [{
//!     "hwnd": 12345,
//!     "pid": 6789,
//!     "start": 133800000000000000,
//!     "session_id": 1,
//!     "class": "Notepad",
//!     "marker": 987654321012345,
//!     "minimized": false,
//!     "topmost": false,
//!     "depth": 0
//!   }]
//! }
//! ```
//!
//! Every write goes to `vdesk.json.tmp` in the same folder, calls `sync_all()` to flush to disk,
//! and atomically renames over `vdesk.json`. Entries are written **before** hiding any window.
//!
//! # Recovery
//!
//! Call [`recover`] from host startup, clean shutdown, panic hook, and `rustyfiles-shellguard.exe`
//! (before relaunching the host or starting Explorer). It is bounded to [`RECOVER_BUDGET`] (3 s),
//! never panics, verifies `hwnd + pid + start + session_id + class + marker` on every handle,
//! shows owners before dialogs, checks `IsWindowVisible` after a bounded wait and once more after
//! [`LATE_HIDE_DELAY`] for late async hides, removes only confirmed-visible or gone/mismatched
//! entries, and keeps unresolved entries in the journal.

use std::ffi::c_void;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::json::Json;

pub const FILE_NAME: &str = "vdesk.json";
pub const VERSION: u64 = 1;
/// Window property set on every window before hiding; recovery requires an exact match.
pub const MARKER_PROP: &str = "Kimpors.VdeskMarker";
/// Safety cap so a corrupt file cannot exhaust memory.
pub const MAX_BYTES: u64 = 512 * 1024;
/// Total wall-clock budget for [`recover`].
pub const RECOVER_BUDGET: Duration = Duration::from_secs(3);
/// Delay before the second pass to catch asynchronous hides that landed late.
pub const LATE_HIDE_DELAY: Duration = Duration::from_millis(150);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedDesktop {
    pub id: u64,
    pub name: String,
}

/// One window currently hidden by our host. Every identity field + the window-property marker must
/// match before recovery ever calls `ShowWindowAsync` on this handle.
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

/// Summary returned by [`recover`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Recovered {
    /// Windows confirmed visible again (marker cleared, removed from journal).
    pub shown: usize,
    /// Entries dropped because the window is gone or its identity/marker no longer matched.
    pub forgotten: usize,
    /// Entries still hidden or unconfirmed (kept in `vdesk.json` for the next recovery pass).
    pub unresolved: usize,
}

/// Live window facts read without sending messages to the target window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveIdentity {
    pub pid: u32,
    pub start: u64,
    pub session_id: u32,
    pub class: String,
    pub marker: Option<u64>,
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
                let Some(id) = item.get("id").and_then(Json::as_u64) else { continue };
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
                let Some(hwnd) = item.get("hwnd").and_then(Json::as_i64) else { continue };
                let Some(pid) = item.get("pid").and_then(Json::as_u64).and_then(|v| u32::try_from(v).ok()) else { continue };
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

    pub fn load(path: &Path) -> Journal {
        let Ok(meta) = std::fs::metadata(path) else { return Journal::default() };
        if meta.len() > MAX_BYTES {
            return Journal::default();
        }
        let Ok(bytes) = std::fs::read(path) else { return Journal::default() };
        let Ok(text) = String::from_utf8(bytes) else { return Journal::default() };
        Journal::from_json_str(&text).unwrap_or_default()
    }

    /// Writes atomically and flushes (`sync_all`) to disk before renaming over `path`.
    pub fn save(&self, path: &Path) -> io::Result<()> {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        let mut tmp_name = path.as_os_str().to_owned();
        tmp_name.push(".tmp");
        let tmp = PathBuf::from(tmp_name);
        let text = self.to_json().to_pretty();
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
    Journal::load(path).hidden
}

/// Replaces `hidden` atomically while preserving `desktops`, `current`, and `version`.
pub fn save_hidden(path: &Path, kept: &[HiddenEntry]) -> io::Result<()> {
    let mut j = Journal::load(path);
    j.hidden = kept.to_vec();
    j.save(path)
}

/// Returns `true` only when every identity field AND the window-property marker match.
pub fn matches(e: &HiddenEntry, live: &LiveIdentity) -> bool {
    e.marker != 0
        && !e.class.is_empty()
        && e.start != 0
        && live.pid == e.pid
        && live.start == e.start
        && live.session_id == e.session_id
        && live.class == e.class
        && live.marker == Some(e.marker)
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

fn live_identity(hwnd: isize) -> Option<LiveIdentity> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows::Win32::UI::WindowsAndMessaging::{GetClassNameW, GetPropW, GetWindowThreadProcessId, IsWindow};
    use windows::core::w;
    if hwnd == 0 {
        return None;
    }
    let h = HWND(hwnd as *mut c_void);
    // SAFETY: read-only queries; never sends a message to the target window.
    unsafe {
        if !IsWindow(Some(h)).as_bool() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        if pid == 0 {
            return None;
        }
        let start = crate::win::tbwin::process_start_time(pid).unwrap_or(0);
        let mut session_id = 0u32;
        let _ = ProcessIdToSessionId(pid, &mut session_id);
        let mut buf = [0u16; 128];
        let n = GetClassNameW(h, &mut buf);
        let class = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
        let prop = GetPropW(h, w!("Kimpors.VdeskMarker"));
        let marker = if prop.0.is_null() { None } else { Some(prop.0 as usize as u64) };
        Some(LiveIdentity { pid, start, session_id, class, marker })
    }
}

fn wait_visible_bounded(hwnd: isize, deadline: Instant) -> bool {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{IsWindow, IsWindowVisible};
    let h = HWND(hwnd as *mut c_void);
    for _ in 0..12 {
        unsafe {
            if !IsWindow(Some(h)).as_bool() {
                return false;
            }
            if IsWindowVisible(h).as_bool() {
                return true;
            }
        }
        if Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    unsafe { IsWindowVisible(h).as_bool() }
}

fn recover_pass(entries: &[HiddenEntry], deadline: Instant) -> (Recovered, Vec<HiddenEntry>) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindow, RemovePropW, SW_SHOWMINNOACTIVE, SW_SHOWNA, ShowWindowAsync};
    use windows::core::w;

    let mut ordered = entries.to_vec();
    ordered.sort_by_key(|e| (e.depth, e.hwnd));

    let mut stats = Recovered::default();
    let mut unresolved = Vec::new();
    for e in ordered {
        let Some(live) = live_identity(e.hwnd) else {
            stats.forgotten += 1;
            continue;
        };
        if !matches(&e, &live) {
            stats.forgotten += 1;
            continue;
        }
        let h = HWND(e.hwnd as *mut c_void);
        if unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(h).as_bool() } {
            unsafe {
                let _ = RemovePropW(h, w!("Kimpors.VdeskMarker"));
            }
            stats.shown += 1;
            continue;
        }
        if Instant::now() >= deadline {
            unresolved.push(e);
            continue;
        }
        let min = e.minimized || unsafe { IsIconic(h).as_bool() };
        let cmd = if min { SW_SHOWMINNOACTIVE } else { SW_SHOWNA };
        if unsafe { ShowWindowAsync(h, cmd).as_bool() } && wait_visible_bounded(e.hwnd, deadline) {
            unsafe {
                let _ = RemovePropW(h, w!("Kimpors.VdeskMarker"));
            }
            stats.shown += 1;
        } else if unsafe { IsWindow(Some(h)).as_bool() } {
            unresolved.push(e);
        } else {
            stats.forgotten += 1;
        }
    }
    stats.unresolved = unresolved.len();
    (stats, unresolved)
}

/// Public recovery entry point for `rustyfiles-shellguard.exe` (and host start/shutdown/panic).
///
/// Bounded to [`RECOVER_BUDGET`] (~3 s), never panics, restores matching windows (owners before
/// dialogs), checks again after [`LATE_HIDE_DELAY`] for late async hides, and keeps unresolved
/// entries in `<state_dir>/vdesk.json`.
pub fn recover(state_dir: &Path, log: &mut dyn FnMut(&str)) -> Recovered {
    let deadline = Instant::now() + RECOVER_BUDGET;
    let path = path_in(state_dir);
    let mut journal = Journal::load(&path);
    if journal.hidden.is_empty() {
        return Recovered::default();
    }
    let (mut stats, mut unresolved) = recover_pass(&journal.hidden, deadline);
    if !unresolved.is_empty() && Instant::now() + LATE_HIDE_DELAY < deadline {
        std::thread::sleep(LATE_HIDE_DELAY);
        let (stats2, unresolved2) = recover_pass(&unresolved, deadline);
        stats.shown += stats2.shown;
        stats.forgotten += stats2.forgotten;
        unresolved = unresolved2;
        stats.unresolved = unresolved.len();
    }
    journal.hidden = unresolved;
    if let Err(e) = journal.save(&path) {
        log(&format!("vdesk: could not update {}: {e}", path.display()));
    }
    if stats.shown > 0 || stats.forgotten > 0 || stats.unresolved > 0 {
        log(&format!("vdesk: recovered {} window(s), forgot {}, unresolved {}", stats.shown, stats.forgotten, stats.unresolved));
    }
    stats
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_full_journal_and_verifies_marker_session_class_and_order() {
        let mut j = Journal::default();
        j.desktops.push(SavedDesktop { id: 2, name: "Work".into() });
        j.current = 2;
        j.record_hidden(HiddenEntry { hwnd: 20, pid: 10, start: 100, session_id: 1, class: "#32770".into(), marker: 55, minimized: false, topmost: false, depth: 1 });
        j.record_hidden(HiddenEntry { hwnd: 10, pid: 10, start: 100, session_id: 1, class: "App".into(), marker: 44, minimized: true, topmost: true, depth: 0 });
        j.record_hidden(HiddenEntry { hwnd: 30, pid: 10, start: 100, session_id: 1, class: "App".into(), marker: 66, minimized: false, topmost: false, depth: 0 });
        j.record_hidden(HiddenEntry { hwnd: 40, pid: 10, start: 100, session_id: 1, class: "App".into(), marker: 77, minimized: false, topmost: false, depth: 0 });

        let text = j.to_json().to_pretty();
        let loaded = Journal::from_json_str(&text).unwrap();
        assert_eq!(loaded, j);

        let to_show = plan_show(&loaded.hidden, |h| match h {
            10 => Some(LiveIdentity { pid: 10, start: 100, session_id: 1, class: "App".into(), marker: Some(44) }),
            20 => Some(LiveIdentity { pid: 10, start: 100, session_id: 1, class: "#32770".into(), marker: Some(55) }),
            30 => Some(LiveIdentity { pid: 10, start: 100, session_id: 1, class: "App".into(), marker: Some(999) }), // marker mismatch
            40 => Some(LiveIdentity { pid: 10, start: 100, session_id: 2, class: "App".into(), marker: Some(77) }), // session mismatch
            _ => None,
        });
        assert_eq!(to_show.iter().map(|e| e.hwnd).collect::<Vec<_>>(), vec![10, 20], "owner before dialog; mismatches dropped");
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
        j.record_hidden(HiddenEntry { hwnd: 10, pid: 20, start: 30, session_id: 1, class: "App".into(), marker: 99, minimized: false, topmost: false, depth: 0 });
        j.save(&path).unwrap();
        assert!(!dir.join("vdesk.json.tmp").exists());
        assert_eq!(Journal::load(&path), j);

        save_hidden(&path, &[]).unwrap();
        assert!(load_hidden(&path).is_empty());
        let after = Journal::load(&path);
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
