//! The "buy me a coffee" strip's messages. Some are plain thanks; the others quote what the
//! speed test measured on this PC (Settings → Speed test): how much faster rustyfiles opened a
//! big folder, copied or unzipped than Windows, how much less memory it took. A comparison is
//! only said when it was measured here and the difference is real (at least 1.3×); nothing is
//! estimated.

use std::sync::Mutex;

use rf_win::bench::AppKind;

use crate::bench::{OpenTest, Results, Versus};

/// Below this, "faster" / "less memory" is not worth saying.
const MIN_RATIO: f64 = 1.3;

/// What the last speed test on this PC found, worked out once in the background.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Facts {
    /// Opening the biggest test folder: (files, times faster than File Explorer).
    pub open: Option<(u32, f64)>,
    /// Times less memory than File Explorer showing that folder (Task Manager's figure).
    pub memory: Option<f64>,
    /// Copying (small files or one big file, the better of the two), times faster than Windows.
    pub copy: Option<f64>,
    /// Extracting a ZIP, times faster than Windows.
    pub unzip: Option<f64>,
    /// Searching the test folders by name: (ms, entries looked at).
    pub search: Option<(f64, u64)>,
}

#[allow(dead_code)]
static FACTS: Mutex<Option<Facts>> = Mutex::new(None);

/// Disabled in Kimpor's Files (upstream donation strip silenced).
pub fn refresh() {}

fn ratio(slow: f64, fast: f64) -> Option<f64> {
    (fast > 0.0 && slow / fast >= MIN_RATIO).then_some(slow / fast)
}

#[allow(dead_code)]
fn versus(v: &Option<Versus>) -> Option<f64> {
    let v = v.as_ref()?;
    ratio(v.windows_ms?, v.ours_ms?)
}

/// The comparisons a saved result supports.
#[allow(dead_code)]
pub fn facts(r: &Results) -> Facts {
    let mut f = Facts::default();
    // the biggest folder both rustyfiles and File Explorer opened
    for (test, files) in [(OpenTest::Files100k, 100_000), (OpenTest::Files10k, 10_000), (OpenTest::Files1k, 1_000)] {
        let Some(o) = r.open.iter().find(|o| o.test == test) else { continue };
        let pick = |k: AppKind| o.apps.iter().filter(|a| a.app == k).filter_map(|a| a.median()).filter(|m| !m.timed_out).min_by(|a, b| a.settled_ms.total_cmp(&b.settled_ms));
        let (Some(ours), Some(ex)) = (pick(AppKind::Rustyfiles), pick(AppKind::Explorer)) else { continue };
        f.open = ratio(ex.settled_ms, ours.settled_ms).map(|x| (files, x));
        // Explorer's memory only means something when its window had a process of its own
        // (otherwise it is the whole shell: taskbar, desktop…)
        // Task Manager's figure, measured while both showed the same folder (results saved
        // before it was measured say nothing about memory)
        if !ex.shared && !ours.shared && ex.private_ws > 0 && ours.private_ws > 0 {
            f.memory = ratio(ex.private_ws as f64, ours.private_ws as f64);
        }
        break;
    }
    f.copy = match (versus(&r.engines.copy_small), versus(&r.engines.copy_big)) {
        (Some(a), Some(b)) => Some(a.max(b)),
        (a, b) => a.or(b),
    };
    f.unzip = versus(&r.engines.unzip);
    f.search = r.engines.search_ms.filter(|_| r.engines.search_entries > 0).map(|ms| (ms, r.engines.search_entries));
    f
}

/// "1,6" / "1.6".
#[allow(dead_code)]
fn times(x: f64) -> String {
    let s = if x >= 10.0 { format!("{x:.0}") } else { format!("{x:.1}") };
    if crate::i18n::is_tr() { s.replace('.', ",") } else { s }
}

#[allow(dead_code)]
fn thousands(n: u64) -> String {
    let s = n.to_string();
    let sep = if crate::i18n::is_tr() { '.' } else { ',' };
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(sep);
        }
        out.push(c);
    }
    out
}

/// Every message the strip can show (silenced in Kimpor's Files).
pub fn messages(_starts: u32) -> Vec<String> {
    Vec::new()
}

#[cfg_attr(not(test), allow(dead_code))]
pub fn messages_for(_f: &Facts, _starts: u32) -> Vec<String> {
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::{Facts, ratio};

    #[test]
    fn only_real_differences_are_said() {
        assert_eq!(ratio(1228.0, 780.0).map(|x| (x * 10.0).round() / 10.0), Some(1.6));
        assert_eq!(ratio(162.0, 155.0), None); // 4 % less memory: not a claim
        assert_eq!(ratio(100.0, 0.0), None);
        assert!(super::messages_for(&Facts::default(), 12).is_empty());
        assert!(super::messages(12).is_empty());
    }
}
