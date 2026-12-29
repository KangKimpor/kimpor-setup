//! Natural sort order (`StrCmpLogicalW`-style, pure Rust & Unicode-safe) and Explorer grouping.

use crate::model::{FileEntry, GroupBy, SortColumn, SortOrder};
use std::cmp::Ordering;

/// Natural logical string comparison: embedded ASCII digit runs compare numerically
/// (`file2.txt` < `file10.txt`), non-digits compare case-insensitively across Unicode.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let mut ia = a.chars().peekable();
    let mut ib = b.chars().peekable();

    loop {
        match (ia.peek().copied(), ib.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(ca), Some(cb)) if ca.is_ascii_digit() && cb.is_ascii_digit() => {
                // Collect digit runs and compare numerically.
                let mut da = String::new();
                while let Some(&c) = ia.peek() {
                    if c.is_ascii_digit() {
                        da.push(c);
                        ia.next();
                    } else {
                        break;
                    }
                }
                let mut db = String::new();
                while let Some(&c) = ib.peek() {
                    if c.is_ascii_digit() {
                        db.push(c);
                        ib.next();
                    } else {
                        break;
                    }
                }
                let ta = da.trim_start_matches('0');
                let tb = db.trim_start_matches('0');
                let ord = ta.len().cmp(&tb.len()).then_with(|| ta.cmp(tb));
                if ord != Ordering::Equal {
                    return ord;
                }
                // Tie-break on leading zeros (fewer leading zeros first, matching Explorer).
                let z_ord = da.len().cmp(&db.len());
                if z_ord != Ordering::Equal {
                    return z_ord;
                }
            }
            (Some(ca), Some(cb)) => {
                ia.next();
                ib.next();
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
    }
}

/// Sorts entries in place with folders always before files (Windows Explorer behavior).
pub fn sort_entries(entries: &mut [FileEntry], column: SortColumn, order: SortOrder) {
    entries.sort_by(|a, b| {
        // Folders always come first regardless of sort direction.
        if a.is_dir != b.is_dir {
            return if a.is_dir { Ordering::Less } else { Ordering::Greater };
        }
        let primary = match column {
            SortColumn::Name => natural_cmp(&a.name, &b.name),
            SortColumn::DateModified => a.modified.cmp(&b.modified),
            SortColumn::Type => natural_cmp(&a.file_type, &b.file_type),
            SortColumn::Size => a.size.cmp(&b.size),
        };
        let ordered = match order {
            SortOrder::Ascending => primary,
            SortOrder::Descending => primary.reverse(),
        };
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
pub fn build_display_items(entries: &[FileEntry], group_by: GroupBy, now_filetime: u64) -> Vec<DisplayItem> {
    if group_by == GroupBy::None {
        return (0..entries.len()).map(DisplayItem::Entry).collect();
    }

    // Group entries while preserving order within each group.
    let mut groups: Vec<(i32, String, Vec<usize>)> = Vec::new();
    for (idx, entry) in entries.iter().enumerate() {
        let (rank, label) = group_key(entry, group_by, now_filetime);
        if let Some(g) = groups.iter_mut().find(|g| g.1 == label) {
            g.2.push(idx);
        } else {
            groups.push((rank, label, vec![idx]));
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

fn group_key(entry: &FileEntry, group_by: GroupBy, now_ft: u64) -> (i32, String) {
    match group_by {
        GroupBy::None => (0, String::new()),
        GroupBy::Name => {
            let first = entry.name.chars().next().unwrap_or(' ').to_uppercase().next().unwrap_or(' ');
            if first.is_ascii_digit() {
                (0, "0 - 9".to_string())
            } else if ('A'..='H').contains(&first) {
                (1, "A - H".to_string())
            } else if ('I'..='P').contains(&first) {
                (2, "I - P".to_string())
            } else if ('Q'..='Z').contains(&first) {
                (3, "Q - Z".to_string())
            } else {
                (4, "Other".to_string())
            }
        }
        GroupBy::DateModified => {
            const DAY_100NS: u64 = 86_400 * 10_000_000;
            if entry.modified == 0 || now_ft == 0 {
                (6, "Unspecified".to_string())
            } else {
                let age_days = now_ft.saturating_sub(entry.modified) / DAY_100NS;
                match age_days {
                    0 => (0, "Today".to_string()),
                    1 => (1, "Yesterday".to_string()),
                    2..=7 => (2, "Earlier this week".to_string()),
                    8..=30 => (3, "Earlier this month".to_string()),
                    31..=365 => (4, "Earlier this year".to_string()),
                    _ => (5, "A long time ago".to_string()),
                }
            }
        }
        GroupBy::Type => {
            let t = if entry.file_type.is_empty() {
                if entry.is_dir { "File folder" } else { "File" }
            } else {
                &entry.file_type
            };
            (if entry.is_dir { 0 } else { 1 }, t.to_string())
        }
        GroupBy::Size => {
            if entry.is_dir {
                (0, "Folders".to_string())
            } else if entry.size == 0 {
                (1, "Empty (0 KB)".to_string())
            } else if entry.size < 16 * 1024 {
                (2, "Tiny (0 - 16 KB)".to_string())
            } else if entry.size < 1024 * 1024 {
                (3, "Small (16 KB - 1 MB)".to_string())
            } else if entry.size < 128 * 1024 * 1024 {
                (4, "Medium (1 - 128 MB)".to_string())
            } else if entry.size < 1024 * 1024 * 1024 {
                (5, "Large (128 MB - 1 GB)".to_string())
            } else {
                (6, "Huge (> 1 GB)".to_string())
            }
        }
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
            file_type: if is_dir { "File folder" } else { "Text Document" }.to_string(),
            extension: "txt".to_string(),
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
}
