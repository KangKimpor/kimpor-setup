//! Explorer's folder types: which layout a folder gets when it has none of its own (Downloads grouped by date, pictures as a
//! grid), and the month by month list of the Gallery.
//!
//! Nothing here asks Windows where the known folders are or reads a disk: the caller passes both in.

use std::path::{Path, PathBuf};

use chrono::{Datelike, Local, NaiveDate, TimeZone};

use crate::col_filter::local_midnight_ms;
use crate::entry::Entry;
use crate::sort::{SortKey, natural_cmp};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum FolderTemplate {
    #[default]
    General,
    Downloads,
    Pictures,
    Videos,
    Music,
    Documents,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TemplateView {
    #[default]
    Details,
    Grid,
}

/// The layout a template suggests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TemplateLayout {
    pub view: TemplateView,
    pub sort_key: SortKey,
    pub sort_desc: bool,
    /// A stored name of rf-app's `GroupBy`: "none" or "modified".
    pub group_by: &'static str,
    /// A step of the grid's size slider (rf-app's `GRID_SIZES`; 2 is its default).
    pub grid_size: u8,
}

impl FolderTemplate {
    pub fn layout(self) -> TemplateLayout {
        let details = TemplateLayout { view: TemplateView::Details, sort_key: SortKey::Name, sort_desc: false, group_by: "none", grid_size: 2 };
        let grid = TemplateLayout { view: TemplateView::Grid, grid_size: 3, ..details };
        match self {
            FolderTemplate::Downloads => TemplateLayout { sort_key: SortKey::Modified, sort_desc: true, group_by: "modified", ..details },
            FolderTemplate::Pictures => TemplateLayout { sort_key: SortKey::Modified, sort_desc: true, ..grid },
            FolderTemplate::Videos => grid,
            FolderTemplate::General | FolderTemplate::Music | FolderTemplate::Documents => details,
        }
    }
}

/// Where the user's known folders are. More than one path each: OneDrive moves some of them, and Camera Roll or Screenshots may
/// lie elsewhere than under Pictures.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KnownDirsHint {
    pub downloads: Vec<PathBuf>,
    pub pictures: Vec<PathBuf>,
    pub videos: Vec<PathBuf>,
    pub music: Vec<PathBuf>,
    pub documents: Vec<PathBuf>,
}

impl KnownDirsHint {
    /// The folders under their usual names in a user profile, for when the system was not asked.
    pub fn from_profile(home: &Path) -> Self {
        let raw = home.to_string_lossy();
        let posix = raw.starts_with('/') && !raw.starts_with("//");
        let at = |name: &str| {
            if posix {
                vec![PathBuf::from(format!("{}/{name}", raw.trim_end_matches('/')))]
            } else {
                vec![home.join(name)]
            }
        };
        Self { downloads: at("Downloads"), pictures: at("Pictures"), videos: at("Videos"), music: at("Music"), documents: at("Documents") }
    }
}

/// A path's text for comparing: Windows paths (a drive or a share) without regard to case or the kind of separator.
fn path_key(p: &Path) -> String {
    let s = p.to_string_lossy();
    let windows = s.starts_with("\\\\") || (s.len() >= 2 && s.as_bytes()[1] == b':');
    let s = if windows { s.replace('/', "\\").to_lowercase() } else { s.into_owned() };
    let trimmed = s.trim_end_matches(['\\', '/']);
    if trimmed.is_empty() { s } else { trimmed.to_string() }
}

/// The known folder `path` is, or lies in (the nearest one when they nest): its template, and whether `path` is that folder itself.
fn known_folder(path: &Path, known: &KnownDirsHint) -> Option<(FolderTemplate, bool)> {
    let path = path_key(path);
    let lists = [
        (FolderTemplate::Downloads, &known.downloads),
        (FolderTemplate::Pictures, &known.pictures),
        (FolderTemplate::Videos, &known.videos),
        (FolderTemplate::Music, &known.music),
        (FolderTemplate::Documents, &known.documents),
    ];
    lists
        .into_iter()
        .flat_map(|(t, dirs)| dirs.iter().map(move |d| (t, path_key(d))))
        .filter(|(_, dir)| !dir.is_empty())
        .filter_map(|(t, dir)| {
            let below = path.strip_prefix(&dir)?;
            (below.is_empty() || below.starts_with(['\\', '/'])).then_some((t, dir.len(), below.is_empty()))
        })
        .max_by_key(|&(_, len, _)| len)
        .map(|(t, _, exact)| (t, exact))
}

/// The names that make a folder a project's, whatever else is in it.
fn is_project_marker(e: &Entry) -> bool {
    let name = e.name.to_ascii_lowercase();
    if e.is_dir() {
        matches!(name.as_str(), ".git" | ".hg" | ".svn" | "src" | "node_modules")
    } else {
        matches!(
            name.as_str(),
            ".git" | "cargo.toml" | "package.json" | "pyproject.toml" | "go.mod" | "makefile" | "cmakelists.txt" | "pom.xml" | "build.gradle"
        ) || matches!(&*e.ext, "sln" | "csproj" | "vcxproj")
    }
}

/// A folder of at least five files of which three in four are pictures, songs or videos.
fn by_content(entries: &[Entry]) -> Option<FolderTemplate> {
    let (mut files, mut pictures, mut songs, mut videos) = (0usize, 0usize, 0usize, 0usize);
    // (desktop.ini, Thumbs.db and the like say nothing of what the folder is for)
    for e in entries.iter().filter(|e| !e.is_dir() && !e.is_hidden() && !e.is_system()) {
        files += 1;
        if is_gallery_media(e) {
            pictures += 1;
        } else if matches!(&*e.ext, "mp3" | "wav" | "flac" | "aac" | "ogg" | "m4a" | "wma" | "opus" | "aiff" | "aif" | "mid") {
            songs += 1;
        } else if matches!(&*e.ext, "mp4" | "mov" | "mkv" | "avi" | "wmv" | "webm" | "m4v" | "mpg" | "mpeg" | "flv" | "mxf" | "m2ts" | "mts" | "3gp") {
            videos += 1;
        }
    }
    if files < 5 {
        return None;
    }
    [(pictures, FolderTemplate::Pictures), (songs, FolderTemplate::Music), (videos, FolderTemplate::Videos)]
        .into_iter()
        .find(|&(n, _)| n * 4 >= files * 3)
        .map(|(_, t)| t)
}

/// The template of the folder at `path` holding `entries`. A known folder is told by its path, whatever it holds. What lies inside
/// Pictures, Videos or Music is of that kind too; inside Documents or Downloads, and anywhere else, the content decides. A project
/// folder is never taken for a media folder.
pub fn detect_template(path: &Path, entries: &[Entry], known_dirs: &KnownDirsHint) -> FolderTemplate {
    use FolderTemplate::*;
    let known = known_folder(path, known_dirs);
    if let Some((template, true)) = known {
        return template;
    }
    if entries.iter().any(is_project_marker) {
        return General;
    }
    match known {
        Some((template @ (Pictures | Videos | Music), _)) => template,
        Some((Documents, _)) => by_content(entries).unwrap_or(Documents),
        _ => by_content(entries).unwrap_or(General),
    }
}

/// The key of the group of pictures with no date.
pub const UNDATED_KEY: &str = "unknown";

/// One month of the Gallery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GalleryGroup {
    /// 0 for the pictures with no date.
    pub year: i32,
    /// 1 to 12; 0 for the pictures with no date.
    pub month: u32,
    /// "2026-12", or [`UNDATED_KEY`].
    pub key: String,
    /// Indices into the entries passed in, newest first.
    pub items: Vec<usize>,
}

/// Is this a picture the Gallery shows?
pub fn is_gallery_media(entry: &Entry) -> bool {
    !entry.is_dir()
        && matches!(
            &*entry.ext,
            "jpg" | "jpeg" | "jfif" | "png" | "webp" | "gif" | "bmp" | "heic" | "heif" | "avif" | "jxl" | "tif" | "tiff" | "raw" | "dng" | "cr2"
                | "cr3" | "nef" | "arw" | "svg"
        )
}

/// The local year and month of a time, and the moment that month began.
fn month_of(ms: i64) -> Option<(i32, u32, i64)> {
    let t = Local.timestamp_millis_opt(ms).single()?;
    let first = NaiveDate::from_ymd_opt(t.year(), t.month(), 1)?;
    Some((t.year(), t.month(), local_midnight_ms(first)))
}

/// The pictures among `entries` by the month they were last changed, the newest month and the newest picture first. Those of no
/// date come last.
pub fn group_gallery_entries(entries: &[Entry]) -> Vec<GalleryGroup> {
    let mut media: Vec<usize> = (0..entries.len()).filter(|&i| is_gallery_media(&entries[i])).collect();
    media.sort_by(|&a, &b| {
        let (a, b) = (&entries[a], &entries[b]);
        (a.modified_ms == 0).cmp(&(b.modified_ms == 0)).then_with(|| b.modified_ms.cmp(&a.modified_ms)).then_with(|| natural_cmp(a.shown(), b.shown()))
    });
    let mut groups: Vec<GalleryGroup> = Vec::new();
    // (newest first: a picture not older than its month's first moment is of the month before it in the list, so the calendar is
    // asked once a month, not once a picture)
    let mut from = None;
    for i in media {
        let ms = entries[i].modified_ms;
        if let Some(group) = groups.last_mut()
            && from.is_some_and(|f| ms >= f)
            && ms != 0
        {
            group.items.push(i);
            continue;
        }
        let month = (ms != 0).then(|| month_of(ms)).flatten();
        from = month.map(|m| m.2);
        let (year, month, key) = match month {
            Some((y, m, _)) => (y, m, format!("{y:04}-{m:02}")),
            None => (0, 0, UNDATED_KEY.to_string()),
        };
        match groups.last_mut() {
            Some(group) if group.key == key => group.items.push(i),
            _ => groups.push(GalleryGroup { year, month, key, items: vec![i] }),
        }
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::{EntryKind, attrs};

    fn file(name: &str) -> Entry {
        Entry::new(name, EntryKind::File, 1, 1, 0, 0)
    }

    fn dir(name: &str) -> Entry {
        Entry::new(name, EntryKind::Dir, 0, 1, 0, 0)
    }

    fn files(names: &[&str]) -> Vec<Entry> {
        names.iter().map(|n| file(n)).collect()
    }

    fn known() -> KnownDirsHint {
        KnownDirsHint {
            downloads: vec![r"C:\Users\ada\Downloads".into()],
            pictures: vec![r"C:\Users\ada\Pictures".into(), r"D:\Camera Roll".into()],
            videos: vec![r"C:\Users\ada\Videos".into()],
            music: vec![r"C:\Users\ada\Documents\Music".into()],
            documents: vec![r"C:\Users\ada\Documents".into()],
        }
    }

    fn detect(path: &str, entries: &[Entry]) -> FolderTemplate {
        detect_template(Path::new(path), entries, &known())
    }

    const SONGS: [&str; 5] = ["1.mp3", "2.flac", "3.m4a", "4.ogg", "5.wav"];

    #[test]
    fn known_folders_are_told_by_their_path() {
        use FolderTemplate::*;
        let songs = files(&SONGS);
        assert_eq!(detect(r"C:\Users\ada\Downloads", &songs), Downloads, "the path wins over the content");
        assert_eq!(detect(r"c:/users/ADA/downloads/", &[]), Downloads);
        assert_eq!(detect(r"C:\Users\ada\Pictures", &[dir(".git")]), Pictures);
        assert_eq!(detect(r"D:\Camera Roll", &[]), Pictures);
        assert_eq!(detect(r"C:\Users\ada\Videos", &[]), Videos);
        assert_eq!(detect(r"C:\Users\ada\Documents", &songs), Documents);
        assert_eq!(detect(r"C:\Users\ada\Documents\Music", &[]), Music);
        assert_eq!(detect(r"C:\Users\ada\Documents2", &[]), General, "a name that only starts the same");
    }

    #[test]
    fn folders_inside_known_ones() {
        use FolderTemplate::*;
        assert_eq!(detect(r"C:\Users\ada\Pictures\Screenshots", &[]), Pictures);
        assert_eq!(detect(r"C:\Users\ada\Documents\Music\Album", &[]), Music, "the nearer known folder");
        assert_eq!(detect(r"C:\Users\ada\Videos\clips", &[file("a.txt")]), Videos);
        assert_eq!(detect(r"C:\Users\ada\Documents\Letters", &[]), Documents);
        assert_eq!(detect(r"C:\Users\ada\Documents\Album", &files(&SONGS)), Music);
        assert_eq!(detect(r"C:\Users\ada\Downloads\unpacked", &[]), General);
        assert_eq!(detect(r"C:\Users\ada\Downloads\unpacked", &files(&SONGS)), Music);
        assert_eq!(detect(r"C:\Users\ada\Pictures\site", &[file("package.json")]), General);
    }

    #[test]
    fn content_decides_elsewhere() {
        use FolderTemplate::*;
        let shots = files(&["a.jpg", "b.PNG", "c.heic", "d.txt"]);
        assert_eq!(detect(r"E:\x", &shots), General, "four files are too few");
        assert_eq!(detect(r"E:\x", &files(&["a.jpg", "b.png", "c.heic", "d.cr2", "e.txt"])), Pictures, "four of five");
        assert_eq!(detect(r"E:\x", &files(&["a.jpg", "b.png", "c.gif", "d.webp", "e.avif", "f.txt", "g.txt", "h.txt"])), General, "five of eight");
        assert_eq!(detect(r"E:\x", &files(&["a.jpg", "b.png", "c.gif", "d.webp", "e.avif", "f.jpg", "g.txt", "h.txt"])), Pictures, "three in four");
        assert_eq!(detect(r"E:\x", &files(&SONGS)), Music);
        assert_eq!(detect(r"E:\x", &files(&["1.mp4", "2.mkv", "3.mov", "4.avi", "5.webm"])), Videos);
        assert_eq!(detect("/home/ada/shots", &files(&["1.jpg", "2.jpg", "3.jpg", "4.jpg", "5.jpg"])), Pictures);
        // hidden and system files are not counted, folders neither
        let mut mixed = files(&["a.jpg", "b.jpg", "c.jpg", "d.jpg", "e.jpg"]);
        mixed.push(Entry::new("Thumbs.db", EntryKind::File, 1, 1, 0, attrs::HIDDEN | attrs::SYSTEM));
        mixed.push(Entry::new("desktop.ini", EntryKind::File, 1, 1, 0, attrs::HIDDEN));
        mixed.push(dir("more"));
        assert_eq!(detect(r"E:\x", &mixed), Pictures);
        for marker in [dir(".git"), dir("src"), dir("node_modules"), file("Cargo.toml"), file("package.json"), file("App.sln"), file(".git")] {
            let mut project = files(&["a.png", "b.png", "c.png", "d.png", "e.png"]);
            project.push(marker.clone());
            assert_eq!(detect(r"E:\x", &project), General, "{}", marker.name);
        }
    }

    #[test]
    fn unix_paths_keep_their_case() {
        let k = KnownDirsHint::from_profile(Path::new("/home/ada"));
        assert_eq!(detect_template(Path::new("/home/ada/Downloads"), &[], &k), FolderTemplate::Downloads);
        assert_eq!(detect_template(Path::new("/home/ada/downloads"), &[], &k), FolderTemplate::General);
        assert_eq!(detect_template(Path::new("/anywhere"), &[], &KnownDirsHint::default()), FolderTemplate::General);
    }

    #[test]
    fn the_layouts() {
        use FolderTemplate::*;
        let l = Downloads.layout();
        assert_eq!((l.view, l.sort_key, l.sort_desc, l.group_by), (TemplateView::Details, SortKey::Modified, true, "modified"));
        let l = Pictures.layout();
        assert_eq!((l.view, l.sort_key, l.sort_desc, l.group_by, l.grid_size), (TemplateView::Grid, SortKey::Modified, true, "none", 3));
        let l = Videos.layout();
        assert_eq!((l.view, l.sort_key, l.sort_desc), (TemplateView::Grid, SortKey::Name, false));
        for t in [General, Music, Documents] {
            let l = t.layout();
            assert_eq!((l.view, l.sort_key, l.sort_desc, l.group_by), (TemplateView::Details, SortKey::Name, false, "none"), "{t:?}");
        }
    }

    #[test]
    fn what_the_gallery_shows() {
        for name in ["a.jpg", "a.JPEG", "a.png", "a.webp", "a.gif", "a.bmp", "a.heic", "a.heif", "a.avif", "a.jxl", "a.tiff", "a.raw", "a.dng", "a.cr2", "a.nef", "a.arw", "a.svg"] {
            assert!(is_gallery_media(&file(name)), "{name}");
        }
        for name in ["a.mp4", "a.pdf", "a.psd", "jpg", ".png"] {
            assert!(!is_gallery_media(&file(name)), "{name}");
        }
        assert!(!is_gallery_media(&dir("a.jpg")));
    }

    #[test]
    fn the_gallery_groups_by_local_month_newest_first() {
        let at = |y, m, d, h| Local.with_ymd_and_hms(y, m, d, h, 0, 0).earliest().unwrap().timestamp_millis();
        let shot = |name: &str, ms| Entry::new(name, EntryKind::File, 1, ms, 0, 0);
        let entries = [
            shot("old.jpg", at(2019, 7, 4, 12)),
            shot("b10.jpg", at(2026, 12, 1, 0)),
            shot("note.txt", at(2026, 12, 2, 12)),
            shot("undated.jpg", 0),
            shot("late.jpg", at(2026, 12, 31, 23)),
            shot("b2.jpg", at(2026, 12, 1, 0)),
            shot("nov.png", at(2026, 12, 1, 0) - 1),
            shot("dec25.jpg", at(2025, 12, 5, 12)),
            shot("scan.tif", -1),
        ];
        let groups = group_gallery_entries(&entries);
        let got: Vec<(&str, i32, u32, &[usize])> = groups.iter().map(|g| (g.key.as_str(), g.year, g.month, g.items.as_slice())).collect();
        // (the millisecond before 1970 is in December 1969 or January 1970 by the time zone)
        let early = month_of(-1).unwrap();
        let early_key = format!("{:04}-{:02}", early.0, early.1);
        let want: Vec<(&str, i32, u32, &[usize])> = vec![
            ("2026-12", 2026, 12, &[4, 5, 1]),
            ("2026-11", 2026, 11, &[6]),
            ("2025-12", 2025, 12, &[7]),
            ("2019-07", 2019, 7, &[0]),
            (&early_key, early.0, early.1, &[8]),
            (UNDATED_KEY, 0, 0, &[3]),
        ];
        assert_eq!(got, want);
        assert!(group_gallery_entries(&[]).is_empty());
        assert_eq!(group_gallery_entries(&[shot("u.jpg", 0), shot("v.jpg", 0)])[0].items, [0, 1]);
    }
}
