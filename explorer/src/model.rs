//! Core pure data types shared across Kimpor's Explorer.

use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Where a tab is currently navigated.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Location {
    /// Quick access: pinned folders + recent files.
    Home,
    /// Devices and drives with space bars.
    ThisPc,
    /// Windows Recycle Bin (virtual shell folder).
    RecycleBin,
    /// Windows Network (virtual shell folder).
    Network,
    /// Standard filesystem folder (including UNC and `\\?\` long paths).
    Path(PathBuf),
    /// Virtual shell container (e.g. `.zip` folder, MTP device, `shell:...`, `::{CLSID}`).
    Shell {
        display_name: String,
        parsing_name: String,
    },
}

impl Location {
    pub fn title(&self) -> String {
        match self {
            Location::Home => "Home".to_string(),
            Location::ThisPc => "This PC".to_string(),
            Location::RecycleBin => "Recycle Bin".to_string(),
            Location::Network => "Network".to_string(),
            Location::Path(p) => {
                if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                    if !name.is_empty() {
                        return name.to_string();
                    }
                }
                let s = strip_verbatim_prefix(p);
                if s.len() == 3 && s.ends_with(":\\") {
                    format!("Local Disk ({})", &s[..2])
                } else {
                    s
                }
            }
            Location::Shell { display_name, parsing_name } => {
                if !display_name.is_empty() {
                    display_name.clone()
                } else {
                    parsing_name.clone()
                }
            }
        }
    }

    pub fn address_text(&self) -> String {
        match self {
            Location::Home => "Home".to_string(),
            Location::ThisPc => "This PC".to_string(),
            Location::RecycleBin => "Recycle Bin".to_string(),
            Location::Network => "Network".to_string(),
            Location::Path(p) => strip_verbatim_prefix(p),
            Location::Shell { parsing_name, .. } => parsing_name.clone(),
        }
    }

    pub fn parent(&self) -> Option<Location> {
        match self {
            Location::Home => None,
            Location::ThisPc | Location::RecycleBin | Location::Network => Some(Location::Home),
            Location::Path(p) => {
                let clean = PathBuf::from(strip_verbatim_prefix(p));
                if let Some(parent) = clean.parent() {
                    let s = parent.to_string_lossy();
                    if !s.is_empty() && parent != clean {
                        return Some(Location::Path(parent.to_path_buf()));
                    }
                }
                Some(Location::ThisPc)
            }
            Location::Shell { parsing_name, .. } => {
                // If this is a path inside a zip or MTP device, strip last segment.
                let trimmed = parsing_name.trim_end_matches('\\');
                if let Some(idx) = trimmed.rfind('\\') {
                    let up = &trimmed[..idx];
                    if !up.is_empty() && !up.ends_with(':') {
                        let up_path = PathBuf::from(up);
                        if up_path.is_dir() {
                            return Some(Location::Path(up_path));
                        }
                        let name = up.rsplit('\\').next().unwrap_or(up).to_string();
                        return Some(Location::Shell {
                            display_name: name,
                            parsing_name: up.to_string(),
                        });
                    }
                    if up.ends_with(':') {
                        return Some(Location::Path(PathBuf::from(format!("{up}\\"))));
                    }
                }
                Some(Location::ThisPc)
            }
        }
    }

    pub fn as_path(&self) -> Option<&Path> {
        match self {
            Location::Path(p) => Some(p.as_path()),
            _ => None,
        }
    }
}

/// Removes Windows `\\?\` or `\\?\UNC\` prefix for user-facing display.
pub fn strip_verbatim_prefix(path: &Path) -> String {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        s.into_owned()
    }
}

/// Ensures paths longer than 240 chars use `\\?\` extended-length syntax for Win32 file APIs.
pub fn to_long_path(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if s.starts_with(r"\\?\") {
        return path.to_path_buf();
    }
    if s.len() < 240 {
        return path.to_path_buf();
    }
    if let Some(rest) = s.strip_prefix(r"\\") {
        PathBuf::from(format!(r"\\?\UNC\{rest}"))
    } else {
        PathBuf::from(format!(r"\\?\{s}"))
    }
}

/// One item displayed in the file list (regular file/folder, search hit, zip entry, recycle item, device).
#[derive(Clone, Debug)]
pub struct FileEntry {
    pub name: String,
    /// Full filesystem path when backed by disk, otherwise empty.
    pub path: PathBuf,
    /// Shell parsing name for virtual items (zip contents, MTP, Recycle Bin, Network).
    pub parsing_name: String,
    /// Stable cache key for icons & selection preservation across refreshes.
    pub key: String,
    pub is_dir: bool,
    /// True if item can be opened as a folder in Explorer (folders, `.zip`, MTP storage).
    pub is_container: bool,
    pub is_hidden: bool,
    pub is_system: bool,
    pub is_readonly: bool,
    pub is_reparse_point: bool,
    pub size: u64,
    /// Windows FILETIME (100-ns intervals since 1601-01-01 UTC).
    pub modified: u64,
    pub created: u64,
    /// Shared display type label (e.g. "Text Document"); cache-friendly Arc since most entries
    /// in a folder share a handful of distinct types.
    pub file_type: Arc<str>,
    /// Shared lowercase-or-original extension string; Arc avoids per-entry string allocation.
    pub extension: Arc<str>,
    /// Relative folder hint (used in Search results & Recycle Bin original location).
    pub original_location: String,
    /// Deletion timestamp (Recycle Bin).
    pub date_deleted: u64,
    /// True when this entry is virtual (not a regular Win32 filesystem path).
    pub is_virtual: bool,
}

impl FileEntry {
    pub fn display_name(&self, show_extensions: bool) -> &str {
        if show_extensions || self.is_dir || self.is_virtual {
            return &self.name;
        }
        if let Some(dot) = self.name.rfind('.') {
            if dot > 0 {
                return &self.name[..dot];
            }
        }
        &self.name
    }

    pub fn is_zip(&self) -> bool {
        !self.is_dir && self.extension.eq_ignore_ascii_case("zip")
    }
}

/// Drive tile shown in This PC and the navigation pane.
#[derive(Clone, Debug)]
pub struct DriveInfo {
    pub root: PathBuf,
    pub display_name: String,
    pub drive_type: DriveKind,
    pub total_bytes: u64,
    pub free_bytes: u64,
}

impl DriveInfo {
    pub fn used_bytes(&self) -> u64 {
        self.total_bytes.saturating_sub(self.free_bytes)
    }

    pub fn used_ratio(&self) -> f32 {
        if self.total_bytes == 0 {
            0.0
        } else {
            (self.used_bytes() as f64 / self.total_bytes as f64).clamp(0.0, 1.0) as f32
        }
    }

    pub fn is_nearly_full(&self) -> bool {
        self.used_ratio() >= 0.90
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveKind {
    Fixed,
    Removable,
    Network,
    CdRom,
    RamDisk,
    Unknown,
}

/// All 8 standard Windows 11 File Explorer view modes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ViewMode {
    ExtraLargeIcons,
    LargeIcons,
    MediumIcons,
    SmallIcons,
    List,
    #[default]
    Details,
    Tiles,
    Content,
}

impl ViewMode {
    pub const ALL: [ViewMode; 8] = [
        ViewMode::ExtraLargeIcons,
        ViewMode::LargeIcons,
        ViewMode::MediumIcons,
        ViewMode::SmallIcons,
        ViewMode::List,
        ViewMode::Details,
        ViewMode::Tiles,
        ViewMode::Content,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ViewMode::ExtraLargeIcons => "Extra large icons",
            ViewMode::LargeIcons => "Large icons",
            ViewMode::MediumIcons => "Medium icons",
            ViewMode::SmallIcons => "Small icons",
            ViewMode::List => "List",
            ViewMode::Details => "Details",
            ViewMode::Tiles => "Tiles",
            ViewMode::Content => "Content",
        }
    }

    pub fn config_name(self) -> &'static str {
        match self {
            ViewMode::ExtraLargeIcons => "extra_large",
            ViewMode::LargeIcons => "large",
            ViewMode::MediumIcons => "medium",
            ViewMode::SmallIcons => "small",
            ViewMode::List => "list",
            ViewMode::Details => "details",
            ViewMode::Tiles => "tiles",
            ViewMode::Content => "content",
        }
    }

    pub fn from_config(s: &str) -> Self {
        match s.trim() {
            "extra_large" => ViewMode::ExtraLargeIcons,
            "large" => ViewMode::LargeIcons,
            "medium" => ViewMode::MediumIcons,
            "small" => ViewMode::SmallIcons,
            "list" => ViewMode::List,
            "tiles" => ViewMode::Tiles,
            "content" => ViewMode::Content,
            _ => ViewMode::Details,
        }
    }

    pub fn step_zoom(self, delta: i32) -> Self {
        let idx = Self::ALL.iter().position(|&v| v == self).unwrap_or(5) as i32;
        let next = (idx - delta).clamp(0, (Self::ALL.len() - 1) as i32) as usize;
        Self::ALL[next]
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SortColumn {
    #[default]
    Name,
    DateModified,
    Type,
    Size,
}

impl SortColumn {
    pub fn label(self) -> &'static str {
        match self {
            SortColumn::Name => "Name",
            SortColumn::DateModified => "Date modified",
            SortColumn::Type => "Type",
            SortColumn::Size => "Size",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SortOrder {
    #[default]
    Ascending,
    Descending,
}

impl SortOrder {
    pub fn toggle(self) -> Self {
        match self {
            SortOrder::Ascending => SortOrder::Descending,
            SortOrder::Descending => SortOrder::Ascending,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GroupBy {
    #[default]
    None,
    Name,
    DateModified,
    Type,
    Size,
}

impl GroupBy {
    pub fn label(self) -> &'static str {
        match self {
            GroupBy::None => "(None)",
            GroupBy::Name => "Name",
            GroupBy::DateModified => "Date modified",
            GroupBy::Type => "Type",
            GroupBy::Size => "Size",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RightPane {
    #[default]
    None,
    Preview,
    Details,
}

/// Resizable Details view column definition.
#[derive(Clone, Debug)]
pub struct ColumnDef {
    pub kind: SortColumn,
    pub label: &'static str,
    pub width: f32,
    pub min_width: f32,
    pub align_right: bool,
}

impl ColumnDef {
    pub fn defaults() -> Vec<Self> {
        vec![
            ColumnDef { kind: SortColumn::Name, label: "Name", width: 255.0, min_width: 120.0, align_right: false },
            ColumnDef { kind: SortColumn::DateModified, label: "Date modified", width: 150.0, min_width: 100.0, align_right: false },
            ColumnDef { kind: SortColumn::Type, label: "Type", width: 145.0, min_width: 80.0, align_right: false },
            ColumnDef { kind: SortColumn::Size, label: "Size", width: 95.0, min_width: 70.0, align_right: true },
        ]
    }
}

/// One row in the left navigation pane.
#[derive(Clone, Debug)]
pub struct NavItem {
    pub label: String,
    pub location: Location,
    pub icon_glyph: char,
    pub indent: u8,
    pub expandable: bool,
    pub expanded: bool,
    pub is_separator: bool,
    pub is_pinned: bool,
    /// Parsing name whose shell icon the row shows; the glyph stands in until it loads.
    pub icon: Option<String>,
    /// The one row that is a button, not a place.
    pub opens_dock_settings: bool,
}

/// Human-readable file size matching Explorer conventions (KB/MB/GB/TB).
pub fn format_size(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    const TB: f64 = 1024.0 * 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if bytes == 0 {
        "0 KB".to_string()
    } else if b < KB {
        "1 KB".to_string()
    } else if b < MB {
        format!("{} KB", ((bytes + 1023) / 1024))
    } else if b < GB {
        format!("{:.1} MB", b / MB)
    } else if b < TB {
        format!("{:.2} GB", b / GB)
    } else {
        format!("{:.2} TB", b / TB)
    }
}

/// Exact readable size for status bar / details pane / drive capacity.
pub fn format_bytes_exact(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    const TB: f64 = 1024.0 * 1024.0 * 1024.0 * 1024.0;
    let b = bytes as f64;
    if bytes < 1024 {
        format!("{bytes} bytes")
    } else if b < MB {
        format!("{:.1} KB", b / KB)
    } else if b < GB {
        format!("{:.1} MB", b / MB)
    } else if b < TB {
        format!("{:.1} GB", b / GB)
    } else {
        format!("{:.2} TB", b / TB)
    }
}

/// Converts a Windows FILETIME (100-ns since 1601-01-01 UTC) to local `YYYY-MM-DD HH:MM`.
pub fn format_filetime(ft: u64) -> String {
    if ft == 0 {
        return String::new();
    }
    #[cfg(windows)]
    {
        use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
        use windows::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
        use windows::Win32::System::Time::FileTimeToSystemTime;
        let raw = FILETIME {
            dwLowDateTime: ft as u32,
            dwHighDateTime: (ft >> 32) as u32,
        };
        let mut local = FILETIME::default();
        let mut st = SYSTEMTIME::default();
        unsafe {
            if FileTimeToLocalFileTime(&raw, &mut local).is_ok()
                && FileTimeToSystemTime(&local, &mut st).is_ok()
            {
                return format!(
                    "{:04}-{:02}-{:02} {:02}:{:02}",
                    st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute
                );
            }
        }
    }
    String::new()
}
