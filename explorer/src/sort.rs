//! Natural sort order (`StrCmpLogicalW`-style, pure Rust & Unicode-safe) and Explorer grouping.

use crate::model::{FileEntry, GroupBy, SortColumn, SortOrder};
use std::cmp::Ordering;

/// Natural logical string comparison: embedded ASCII digit runs compare numerically
/// (`file2.txt` < `file10.txt`), non-digits compare case-insensitively across Unicode.
/// Allocation-free: digit runs are compared in place and ASCII text takes a byte fast path.
#[inline]
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut a = a;
    let mut b = b;

    loop {
        let (Some(ba), Some(bb)) = (
            a.as_bytes().first().copied(),
            b.as_bytes().first().copied(),
        ) else {
            return match (a.is_empty(), b.is_empty()) {
                (true, true) => Ordering::Equal,
                (true, false) => Ordering::Less,
                (false, true) => Ordering::Greater,
                _ => unreachable!(),
            };
        };

        if ba.is_ascii_digit() && bb.is_ascii_digit() {
            // Compare digit runs in place without allocating Strings (runs are ASCII, so byte
            // offsets are always valid UTF-8 boundaries).
            let ab = a.as_bytes();
            let bb_s = b.as_bytes();
            let ra = ab.iter().position(|c| !c.is_ascii_digit()).unwrap_or(ab.len());
            let rb = bb_s.iter().position(|c| !c.is_ascii_digit()).unwrap_or(bb_s.len());
            let run_a = &ab[..ra];
            let run_b = &bb_s[..rb];
            let ta = &run_a[run_a.iter().position(|&c| c != b'0').unwrap_or(run_a.len())..];
            let tb = &run_b[run_b.iter().position(|&c| c != b'0').unwrap_or(run_b.len())..];
            let ord = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb));
            if ord != Ordering::Equal {
                return ord;
            }
            // Tie-break on leading zeros (fewer leading zeros first, matching Explorer).
            let z_ord = run_a.len().cmp(&run_b.len());
            if z_ord != Ordering::Equal {
                return z_ord;
            }
            a = &a[ra..];
            b = &b[rb..];
            continue;
        }

        if ba.is_ascii() && bb.is_ascii() {
            let la = ba.to_ascii_lowercase();
            let lb = bb.to_ascii_lowercase();
            if la != lb {
                return la.cmp(&lb);
            }
            a = &a[1..];
            b = &b[1..];
            continue;
        }

        // General Unicode case folding (handles multi-char lowercase expansions).
        // Slices are always on UTF-8 char boundaries.
        let ca = a.chars().next().unwrap_or('\u{FFFD}');
        let cb = b.chars().next().unwrap_or('\u{FFFD}');
        a = &a[ca.len_utf8()..];
        b = &b[cb.len_utf8()..];
        let mut la = ca.to_lowercase();
        let mut lb = cb.to_lowercase();
        loop {
            match (la.next(), lb.next()) {
                (Some(x), Some(y)) if x == y => continue,
                (Some(x), Some(y)) => return x.cmp(&y),
                (None, None) => break,
                (None, Some(_)) => return Ordering::Less,
                (Some(_), None) => return Ordering::Greater,
            }
        }
    }
}

/// Case-insensitive lowercase-prefix match without allocating a lowercased copy of `name`.
/// `needle_lower` must already be lowercased (matches `name.to_lowercase().starts_with(needle_lower)`).
#[inline]
pub fn lowercase_starts_with(name: &str, needle_lower: &str) -> bool {
    let mut needle = needle_lower.chars();
    let mut want = needle.next();
    for ch in name.chars() {
        for lc in ch.to_lowercase() {
            match want {
                Some(w) if w == lc => want = needle.next(),
                Some(_) => return false,
                None => return true,
            }
        }
    }
    want.is_none()
}

/// Sorts entries in place with folders always before files (Windows Explorer behavior).
pub fn sort_entries(entries: &mut [FileEntry], column: SortColumn, order: SortOrder) {
    let desc = order == SortOrder::Descending;
    // Folders always come first regardless of sort direction.
    if column == SortColumn::Name {
        entries.sort_by(|a, b| {
            if a.is_dir != b.is_dir {
                return if a.is_dir { Ordering::Less } else { Ordering::Greater };
            }
            let ord = natural_cmp(&a.name, &b.name);
            if desc { ord.reverse() } else { ord }
        });
        return;
    }
    entries.sort_by(|a, b| {
        if a.is_dir != b.is_dir {
            return if a.is_dir { Ordering::Less } else { Ordering::Greater };
        }
        let primary = match column {
            SortColumn::DateModified => a.modified.cmp(&b.modified),
            SortColumn::Type => natural_cmp(&a.file_type, &b.file_type),
            SortColumn::Size => a.size.cmp(&b.size),
            SortColumn::Name => unreachable!(),
        };
        let ordered = if desc { primary.reverse() } else { primary };
        ordered.then_with(|| natural_cmp(&a.name, &b.name))
    });
}

/// Flattened display element for virtualized rendering when grouping is active or inactive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DisplayItem {
    GroupHeader { title: String, count: usize },
    Entry(usize),
}

/// Builds the display order, optionally grouping sorted entries into labeled sections.
/// Allocation-free per entry for Name/Date/Size groupings (fixed rank buckets).
pub fn build_display_items(entries: &[FileEntry], group_by: GroupBy, now_filetime: u64) -> Vec<DisplayItem> {
    if group_by == GroupBy::None {
        return (0..entries.len()).map(DisplayItem::Entry).collect();
    }

    match group_by {
        GroupBy::None => unreachable!(),
        GroupBy::Name => {
            const LABELS: &[&str] = &["0 - 9", "A - H", "I - P", "Q - Z", "Other"];
            build_fixed_buckets(entries, LABELS, |e| name_group_rank(e))
        }
        GroupBy::DateModified => {
            const LABELS: &[&str] = &[
                "Today",
                "Yesterday",
                "Earlier this week",
                "Earlier this month",
                "Earlier this year",
                "A long time ago",
                "Unspecified",
            ];
            build_fixed_buckets(entries, LABELS, |e| date_group_rank(e, now_filetime))
        }
        GroupBy::Size => {
            const LABELS: &[&str] = &[
                "Folders",
                "Empty (0 KB)",
                "Tiny (0 - 16 KB)",
                "Small (16 KB - 1 MB)",
                "Medium (1 - 128 MB)",
                "Large (128 MB - 1 GB)",
                "Huge (> 1 GB)",
            ];
            build_fixed_buckets(entries, LABELS, |e| size_group_rank(e))
        }
        GroupBy::Type => {
            // Type labels vary by extension/file type, so map distinct labels once instead of
            // allocating a label String for every entry.
            let mut groups: Vec<(u8, String, Vec<usize>)> = Vec::new();
            let mut by_label: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
            for (idx, entry) in entries.iter().enumerate() {
                let label = if entry.file_type.is_empty() {
                    if entry.is_dir { "File folder" } else { "File" }
                } else {
                    &entry.file_type
                };
                let rank = if entry.is_dir { 0 } else { 1 };
                if let Some(&gi) = by_label.get(label) {
                    groups[gi].2.push(idx);
                } else {
                    let gi = groups.len();
                    let owned = label.to_string();
                    by_label.insert(owned.clone(), gi);
                    groups.push((rank, owned, vec![idx]));
                }
            }
            groups.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| natural_cmp(&a.1, &b.1)));

            let mut out = Vec::with_capacity(entries.len() + groups.len());
            for (_, title, indices) in groups {
                out.push(DisplayItem::GroupHeader { title, count: indices.len() });
                for idx in indices {
                    out.push(DisplayItem::Entry(idx));
                }
            }
            out
        }
    }
}

fn build_fixed_buckets<F: Fn(&FileEntry) -> usize>(
    entries: &[FileEntry],
    labels: &[&str],
    rank_of: F,
) -> Vec<DisplayItem> {
    // Counting sort: count ranks, compute disjoint bucket offsets in one index buffer, then
    // fill in rank order without per-bucket Vec growth.
    let bucket_count = labels.len();
    let mut counts = vec![0usize; bucket_count];
    for entry in entries {
        counts[rank_of(entry)] += 1;
    }
    let non_empty = counts.iter().filter(|&&c| c > 0).count();
    let mut offsets = vec![0usize; bucket_count];
    let mut running = 0usize;
    for (i, &c) in counts.iter().enumerate() {
        offsets[i] = running;
        running += c;
    }
    let mut order = vec![0usize; entries.len()];
    let mut cursors = offsets.clone();
    for (idx, entry) in entries.iter().enumerate() {
        let rank = rank_of(entry);
        order[cursors[rank]] = idx;
        cursors[rank] += 1;
    }
    // Reuse `order` directly as the flat entry sequence in bucket order, and walk the
    // buckets in rank order while inserting group headers.
    let mut out = Vec::with_capacity(entries.len() + non_empty);
    let mut order_pos = 0usize;
    for (i, &count) in counts.iter().enumerate() {
        if count == 0 {
            continue;
        }
        out.push(DisplayItem::GroupHeader { title: labels[i].to_string(), count });
        let end = order_pos + count;
        for &idx in &order[order_pos..end] {
            out.push(DisplayItem::Entry(idx));
        }
        order_pos = end;
    }
    out
}

fn name_group_rank(entry: &FileEntry) -> usize {
    if let Some(&b) = entry.name.as_bytes().first() {
        if b.is_ascii() {
            let c = if b.is_ascii_lowercase() { b - 32 } else { b };
            return if c.is_ascii_digit() {
                0
            } else if (b'A'..=b'H').contains(&c) {
                1
            } else if (b'I'..=b'P').contains(&c) {
                2
            } else if (b'Q'..=b'Z').contains(&c) {
                3
            } else {
                4
            };
        }
    }
    let first = entry
        .name
        .chars()
        .next()
        .map(|c| c.to_uppercase().next().unwrap_or(c))
        .unwrap_or(' ');
    if first.is_ascii_digit() {
        0
    } else if ('A'..='H').contains(&first) {
        1
    } else if ('I'..='P').contains(&first) {
        2
    } else if ('Q'..='Z').contains(&first) {
        3
    } else {
        4
    }
}

fn date_group_rank(entry: &FileEntry, now_ft: u64) -> usize {
    const DAY_100NS: u64 = 86_400 * 10_000_000;
    if entry.modified == 0 || now_ft == 0 {
        6
    } else {
        let age_days = now_ft.saturating_sub(entry.modified) / DAY_100NS;
        match age_days {
            0 => 0,
            1 => 1,
            2..=7 => 2,
            8..=30 => 3,
            31..=365 => 4,
            _ => 5,
        }
    }
}

fn size_group_rank(entry: &FileEntry) -> usize {
    if entry.is_dir {
        0
    } else if entry.size == 0 {
        1
    } else if entry.size < 16 * 1024 {
        2
    } else if entry.size < 1024 * 1024 {
        3
    } else if entry.size < 128 * 1024 * 1024 {
        4
    } else if entry.size < 1024 * 1024 * 1024 {
        5
    } else {
        6
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn make(name: &str, is_dir: bool, size: u64, modified: u64) -> FileEntry {
        FileEntry {
            name: name.to_string(),
            path: PathBuf::from(name),
            parsing_name: String::new(),
            key: name.to_string(),
            is_dir,
            is_container: is_dir,
            is_hidden: false,
            is_system: false,
            is_readonly: false,
            is_reparse_point: false,
            size,
            modified,
            created: 0,
            file_type: if is_dir { "File folder" } else { "Text Document" }.into(),
            extension: "txt".into(),
            original_location: String::new(),
            date_deleted: 0,
            is_virtual: false,
        }
    }

    #[test]
    fn natural_sort_handles_numbers_case_and_unicode() {
        let mut names = vec![
            "file10.txt",
            "file2.txt",
            "File1.txt",
            "file20.txt",
            "file02.txt",
            "ឯកសារ 10.txt",
            "ឯកសារ 2.txt",
            "文档2.txt",
            "文档11.txt",
        ];
        names.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            names,
            vec![
                "File1.txt",
                "file2.txt",
                "file02.txt",
                "file10.txt",
                "file20.txt",
                "ឯកសារ 2.txt",
                "ឯកសារ 10.txt",
                "文档2.txt",
                "文档11.txt",
            ]
        );
    }

    #[test]
    fn folders_always_sort_before_files() {
        let mut items = vec![
            make("alpha.txt", false, 100, 10),
            make("zeta", true, 0, 5),
            make("beta.txt", false, 200, 20),
            make("aardvark", true, 0, 1),
        ];
        sort_entries(&mut items, SortColumn::Name, SortOrder::Descending);
        assert_eq!(
            items.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            vec!["zeta", "aardvark", "beta.txt", "alpha.txt"]
        );
    }

    #[test]
    fn group_by_size_buckets_entries() {
        let items = vec![
            make("dir", true, 0, 0),
            make("empty.txt", false, 0, 0),
            make("small.txt", false, 50_000, 0),
            make("huge.iso", false, 2_000_000_000, 0),
        ];
        let grouped = build_display_items(&items, GroupBy::Size, 0);
        let headers: Vec<&str> = grouped
            .iter()
            .filter_map(|d| match d {
                DisplayItem::GroupHeader { title, .. } => Some(title.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            headers,
            vec!["Folders", "Empty (0 KB)", "Small (16 KB - 1 MB)", "Huge (> 1 GB)"]
        );
    }

    #[test]
    fn natural_cmp_digit_runs_and_case_edges() {
        // Leading-zero tie-break: fewer zeros first; numeric equality across zero padding.
        assert_eq!(natural_cmp("file2", "file02"), Ordering::Less);
        assert_eq!(natural_cmp("file02", "file002"), Ordering::Less);
        assert_eq!(natural_cmp("file0", "file00"), Ordering::Less);
        assert_eq!(natural_cmp("a0b", "a00b"), Ordering::Less);
        // Long digit runs beyond u64 still compare by length then lexicographically.
        assert_eq!(
            natural_cmp("x123456789012345678901234567890", "x123456789012345678901234567891"),
            Ordering::Less
        );
        assert_eq!(natural_cmp("x100", "x99"), Ordering::Greater);
        // Unicode case-insensitive and expansion behavior.
        assert_eq!(natural_cmp("Ä", "ä"), Ordering::Equal);
        assert_eq!(natural_cmp("straße", "STRASSE"), Ordering::Greater);
        assert_eq!(natural_cmp("é", "f"), Ordering::Greater);
        assert_eq!(natural_cmp("", "a"), Ordering::Less);
    }

    #[test]
    fn lowercase_starts_with_matches_allocating_reference() {
        let cases = [
            ("File10.txt", "file10"),
            ("Report.PDF", "rep"),
            ("ឯកសារ 10.txt", "ឯកសារ"),
            ("文档2.txt", "文档"),
            ("Straße", "straße"),
            ("İstanbul", &"İstanbul".to_lowercase()),
            ("Short", "shorter"),
            ("", "a"),
            ("Alpha", ""),
        ];
        for (name, needle) in cases {
            let expected = name.to_lowercase().starts_with(needle);
            assert_eq!(lowercase_starts_with(name, needle), expected, "name={name:?} needle={needle:?}");
        }
    }

    #[test]
    fn group_by_name_and_type_preserve_headers_and_counts() {
        let items = vec![
            make("10.txt", false, 1, 0),
            make("apple.txt", false, 1, 0),
            make("Zed.txt", false, 1, 0),
            make("beta.iso", false, 1, 0),
            make("folder", true, 0, 0),
            make("ឯកសារ.txt", false, 1, 0),
        ];
        let grouped = build_display_items(&items, GroupBy::Name, 0);
        let headers: Vec<(String, usize)> = grouped
            .iter()
            .filter_map(|d| match d {
                DisplayItem::GroupHeader { title, count } => Some((title.clone(), *count)),
                _ => None,
            })
            .collect();
        assert_eq!(
            headers,
            vec![
                ("0 - 9".to_string(), 1),
                ("A - H".to_string(), 3),
                ("Q - Z".to_string(), 1),
                ("Other".to_string(), 1),
            ]
        );
        let type_grouped = build_display_items(&items, GroupBy::Type, 0);
        let type_headers: Vec<(String, usize)> = type_grouped
            .iter()
            .filter_map(|d| match d {
                DisplayItem::GroupHeader { title, count } => Some((title.clone(), *count)),
                _ => None,
            })
            .collect();
        assert_eq!(
            type_headers,
            vec![("File folder".to_string(), 1), ("Text Document".to_string(), 5)]
        );
    }
}
