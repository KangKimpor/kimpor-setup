//! Background item counting for visible folders in Finder icon view.
//!
//! Counts are computed off the UI thread with bounded concurrency, cached until the folder's
//! timestamp or hidden-file filter changes, cancelled when the user navigates away, and skipped
//! for network, cloud placeholder, and removable locations.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use rf_core::Entry;

/// Maximum number of cached folder item counts before oldest entries are evicted.
pub(crate) const CACHE_LIMIT: usize = 4096;

/// Maximum number of background folder counts running at the same time.
pub(crate) const MAX_CONCURRENT: usize = 4;

/// Maximum number of queued visible-folder requests waiting for a worker slot.
pub(crate) const MAX_QUEUE: usize = 256;

/// The cached outcome of counting a folder's visible direct children.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CountState {
    /// Counted successfully (`0`, `1`, `14`, ...).
    Count(usize),
    /// Could not be read (e.g. access denied); cached so we do not retry every frame.
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct CountKey {
    pub path: PathBuf,
    pub modified_ms: i64,
    pub show_hidden: bool,
    pub show_system: bool,
    pub dot_hidden: bool,
}

impl CountKey {
    pub fn new(
        path: PathBuf,
        modified_ms: i64,
        show_hidden: bool,
        show_system: bool,
        dot_hidden: bool,
    ) -> Self {
        Self { path, modified_ms, show_hidden, show_system, dot_hidden }
    }
}

/// Bounded LRU-ish (FIFO eviction) cache + bounded in-flight queue for folder item counts.
pub(crate) struct ItemCountCache {
    entries: HashMap<CountKey, CountState>,
    order: VecDeque<CountKey>,
    limit: usize,
    max_concurrent: usize,
    max_queue: usize,
    in_flight: HashSet<CountKey>,
    queue: VecDeque<CountKey>,
    queued: HashSet<CountKey>,
    generation: Arc<AtomicU64>,
}

impl ItemCountCache {
    pub fn new() -> Self {
        Self::with_limits(CACHE_LIMIT, MAX_CONCURRENT, MAX_QUEUE)
    }

    pub fn with_limits(limit: usize, max_concurrent: usize, max_queue: usize) -> Self {
        Self {
            entries: HashMap::new(),
            order: VecDeque::new(),
            limit: limit.max(1),
            max_concurrent: max_concurrent.max(1),
            max_queue: max_queue.max(1),
            in_flight: HashSet::new(),
            queue: VecDeque::new(),
            queued: HashSet::new(),
            generation: Arc::new(AtomicU64::new(0)),
        }
    }

    /// The current generation token; workers compare against this and bail if the user left.
    pub fn generation_token(&self) -> Arc<AtomicU64> {
        self.generation.clone()
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    /// Cancel all queued and running work (called when navigating away or refreshing).
    pub fn cancel_pending(&mut self) {
        self.generation.fetch_add(1, Ordering::Relaxed);
        self.queue.clear();
        self.queued.clear();
        self.in_flight.clear();
    }

    /// Clear cached counts and cancel pending work (called on manual refresh / F5).
    pub fn clear(&mut self) {
        self.cancel_pending();
        self.entries.clear();
        self.order.clear();
    }

    /// Look up a cached state without starting work.
    #[cfg(test)]
    pub fn get(&self, key: &CountKey) -> Option<CountState> {
        self.entries.get(key).copied()
    }

    /// Store a finished result if its generation is still current.
    pub fn finish(&mut self, key: CountKey, state: CountState, epoch: u64) -> bool {
        if epoch != self.generation() {
            return false;
        }
        self.in_flight.remove(&key);
        self.insert(key, state);
        true
    }

    /// Store a result directly (also evicting the oldest entry if over `limit`).
    pub fn insert(&mut self, key: CountKey, state: CountState) {
        if !self.entries.contains_key(&key) {
            while self.entries.len() >= self.limit {
                if let Some(oldest) = self.order.pop_front() {
                    self.entries.remove(&oldest);
                } else {
                    break;
                }
            }
            self.order.push_back(key.clone());
        }
        self.entries.insert(key, state);
    }

    /// Enqueue a visible folder if not cached, not running, and not already queued.
    /// Evicts the oldest queued item if the queue is full so scrolling stays responsive.
    pub fn request(&mut self, key: CountKey) -> Option<CountState> {
        if let Some(&state) = self.entries.get(&key) {
            return Some(state);
        }
        if self.in_flight.contains(&key) || self.queued.contains(&key) {
            return None;
        }
        if self.queue.len() >= self.max_queue {
            if let Some(dropped) = self.queue.pop_front() {
                self.queued.remove(&dropped);
            }
        }
        self.queued.insert(key.clone());
        self.queue.push_back(key);
        None
    }

    /// Pop the next queued requests up to `max_concurrent`, marking them in-flight.
    pub fn drain_ready(&mut self) -> Vec<(CountKey, u64)> {
        let epoch = self.generation();
        let mut ready = Vec::new();
        while self.in_flight.len() < self.max_concurrent {
            let Some(key) = self.queue.pop_back() else { break };
            self.queued.remove(&key);
            if self.entries.contains_key(&key) {
                continue;
            }
            self.in_flight.insert(key.clone());
            ready.push((key, epoch));
        }
        ready
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub fn in_flight_len(&self) -> usize {
        self.in_flight.len()
    }

    #[cfg(test)]
    pub fn queued_len(&self) -> usize {
        self.queue.len()
    }
}

/// Whether a folder may be counted in the background.
/// Never counts network paths, SFTP/FTP locations, cloud placeholders, or removable/optical drives.
pub(crate) fn can_count_folder(
    path: &Path,
    entry: &Entry,
    is_network_or_removable_drive: bool,
) -> bool {
    if !entry.is_dir() || entry.is_cloud_placeholder() || is_network_or_removable_drive {
        return false;
    }
    let s = path.to_string_lossy();
    // UNC network share (\\server\share or \\?\UNC\...)
    if s.starts_with(r"\\") && !s.starts_with(r"\\?\") {
        return false;
    }
    if s.starts_with(r"\\?\UNC\") {
        return false;
    }
    // Remote virtual schemes (ftp://, sftp://, etc.)
    if s.contains("://") {
        return false;
    }
    true
}

/// Count direct children of `dir` matching the folder view's visibility rules.
/// Returns `None` if cancelled or unreadable (e.g. access denied).
pub(crate) fn count_visible_children(
    key: &CountKey,
    epoch: u64,
    current_gen: &AtomicU64,
    cancel: Option<&AtomicBool>,
) -> Option<CountState> {
    if current_gen.load(Ordering::Relaxed) != epoch {
        return None;
    }
    if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
        return None;
    }
    let read = match std::fs::read_dir(&key.path) {
        Ok(r) => r,
        Err(_) => return Some(CountState::Unavailable),
    };
    let mut count = 0usize;
    for item in read {
        if current_gen.load(Ordering::Relaxed) != epoch {
            return None;
        }
        if cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
            return None;
        }
        let Ok(entry) = item else { continue };
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == "." || name_str == ".." {
            continue;
        }
        let is_dot = name_str.starts_with('.');
        let (is_hidden, is_system) = entry_hidden_system(&entry);
        if is_visible_child(is_hidden, is_system, is_dot, key.show_hidden, key.show_system, key.dot_hidden) {
            count += 1;
        }
    }
    Some(CountState::Count(count))
}

#[cfg(windows)]
fn entry_hidden_system(entry: &std::fs::DirEntry) -> (bool, bool) {
    use std::os::windows::fs::MetadataExt;
    match entry.metadata() {
        Ok(m) => {
            let a = m.file_attributes();
            (a & rf_core::attrs::HIDDEN != 0, a & rf_core::attrs::SYSTEM != 0)
        }
        Err(_) => (false, false),
    }
}

#[cfg(not(windows))]
fn entry_hidden_system(_entry: &std::fs::DirEntry) -> (bool, bool) {
    (false, false)
}

/// Visibility predicate matching `rf_core::entry::Filter` for counting direct children.
pub(crate) fn is_visible_child(
    is_hidden: bool,
    is_system: bool,
    is_dot: bool,
    show_hidden: bool,
    show_system: bool,
    dot_hidden: bool,
) -> bool {
    if is_system && !show_system {
        return false;
    }
    if is_hidden && !show_hidden {
        return false;
    }
    if is_dot && dot_hidden && !show_hidden {
        return false;
    }
    true
}

/// Format an item count for the Finder icon view and screen reader description.
pub(crate) fn format_count(count: usize) -> String {
    if count == 1 {
        format!("1 {}", crate::t!("öğe tekil"))
    } else {
        format!("{count} {}", crate::t!("öğe"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rf_core::{Entry, EntryKind};

    fn key(name: &str, mtime: i64, hidden: bool) -> CountKey {
        CountKey::new(PathBuf::from(name), mtime, hidden, false, true)
    }

    #[test]
    fn cache_evicts_oldest_at_limit() {
        let mut cache = ItemCountCache::with_limits(2, 2, 10);
        let k1 = key("a", 1, false);
        let k2 = key("b", 1, false);
        let k3 = key("c", 1, false);
        cache.insert(k1.clone(), CountState::Count(1));
        cache.insert(k2.clone(), CountState::Count(2));
        cache.insert(k3.clone(), CountState::Count(3));
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.get(&k1), None, "oldest entry evicted");
        assert_eq!(cache.get(&k2), Some(CountState::Count(2)));
        assert_eq!(cache.get(&k3), Some(CountState::Count(3)));
    }

    #[test]
    fn cache_invalidates_when_modified_time_or_hidden_flag_changes() {
        let mut cache = ItemCountCache::with_limits(10, 2, 10);
        let k1 = key("docs", 100, false);
        let k2 = key("docs", 101, false);
        let k3 = key("docs", 100, true);
        cache.insert(k1.clone(), CountState::Count(5));
        assert_eq!(cache.get(&k1), Some(CountState::Count(5)));
        assert_eq!(cache.get(&k2), None, "changed mtime misses cache");
        assert_eq!(cache.get(&k3), None, "changed hidden flag misses cache");
    }

    #[test]
    fn concurrency_and_queue_are_bounded_and_cancel_drops_stale_results() {
        let mut cache = ItemCountCache::with_limits(10, 2, 3);
        let k1 = key("1", 0, false);
        let k2 = key("2", 0, false);
        let k3 = key("3", 0, false);
        let k4 = key("4", 0, false);
        assert_eq!(cache.request(k1.clone()), None);
        assert_eq!(cache.request(k2.clone()), None);
        assert_eq!(cache.request(k3.clone()), None);
        // Queue limit is 3, so requesting k4 drops k1.
        assert_eq!(cache.request(k4.clone()), None);
        assert_eq!(cache.queued_len(), 3);

        // Max concurrency is 2, pops newest first (LIFO so newly scrolled-in folders load first).
        let ready = cache.drain_ready();
        assert_eq!(ready.len(), 2);
        assert_eq!(ready[0].0, k4);
        assert_eq!(ready[1].0, k3);
        assert_eq!(cache.in_flight_len(), 2);
        assert_eq!(cache.queued_len(), 1);

        // Navigating away cancels pending work and rejects stale completions.
        let stale_gen = ready[0].1;
        cache.cancel_pending();
        assert_eq!(cache.in_flight_len(), 0);
        assert_eq!(cache.queued_len(), 0);
        assert!(!cache.finish(k4.clone(), CountState::Count(99), stale_gen));
        assert_eq!(cache.get(&k4), None);

        // Fresh generation accepts completion.
        let fresh_gen = cache.generation();
        assert!(cache.finish(k2.clone(), CountState::Count(7), fresh_gen));
        assert_eq!(cache.get(&k2), Some(CountState::Count(7)));
    }

    #[test]
    fn skips_network_cloud_and_removable_folders() {
        let dir = Entry::new("Photos", EntryKind::Dir, 0, 0, 0, 0);
        let cloud_dir = Entry::new("Cloud", EntryKind::Dir, 0, 0, 0, rf_core::attrs::RECALL_ON_DATA_ACCESS);
        let file = Entry::new("note.txt", EntryKind::File, 10, 0, 0, 0);

        assert!(can_count_folder(Path::new(r"C:\Users\Por\Downloads"), &dir, false));
        assert!(!can_count_folder(Path::new(r"C:\Users\Por\Downloads"), &file, false));
        assert!(!can_count_folder(Path::new(r"C:\Users\Por\OneDrive\Cloud"), &cloud_dir, false));
        assert!(!can_count_folder(Path::new(r"E:\USB\Folder"), &dir, true));
        assert!(!can_count_folder(Path::new(r"\\server\share\Folder"), &dir, false));
        assert!(!can_count_folder(Path::new(r"\\?\UNC\server\share\Folder"), &dir, false));
        assert!(!can_count_folder(Path::new("sftp://host/home/user"), &dir, false));
    }

    #[test]
    fn counts_visible_children_respecting_hidden_settings() {
        let tmp = std::env::temp_dir().join(format!("rf_item_count_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        std::fs::write(tmp.join("a.txt"), b"a").unwrap();
        std::fs::create_dir(tmp.join("sub")).unwrap();
        std::fs::write(tmp.join(".hidden"), b"h").unwrap();

        let k_no_dot = CountKey::new(tmp.clone(), 0, false, false, true);
        let k_with_dot = CountKey::new(tmp.clone(), 0, true, false, true);
        let epoch = AtomicU64::new(1);

        assert_eq!(count_visible_children(&k_no_dot, 1, &epoch, None), Some(CountState::Count(2)));
        assert_eq!(count_visible_children(&k_with_dot, 1, &epoch, None), Some(CountState::Count(3)));

        let missing = CountKey::new(tmp.join("does_not_exist"), 0, false, false, true);
        assert_eq!(count_visible_children(&missing, 1, &epoch, None), Some(CountState::Unavailable));

        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn visibility_predicate_handles_hidden_system_and_dotfiles() {
        assert!(is_visible_child(false, false, false, false, false, true));
        assert!(!is_visible_child(true, false, false, false, false, true));
        assert!(is_visible_child(true, false, false, true, false, true));
        assert!(!is_visible_child(false, true, false, true, false, true));
        assert!(is_visible_child(false, true, false, true, true, true));
        assert!(!is_visible_child(false, false, true, false, false, true));
        assert!(is_visible_child(false, false, true, false, false, false));
        assert!(is_visible_child(false, false, true, true, false, true));
    }
}
