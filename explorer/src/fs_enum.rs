//! Off-UI-thread filesystem enumeration, Shell COM virtual folder enumeration (Zip, MTP,
//! Recycle Bin, Network), This PC drive enumeration, Known Folders, Recent items, and recursive search.

use crate::model::{strip_verbatim_prefix, to_long_path, DriveInfo, DriveKind, FileEntry, Location};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use windows::core::{Interface, HSTRING, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_NO_MORE_FILES, FILETIME, HANDLE, MAX_PATH,
    PROPERTYKEY, RtlNtStatusToDosError,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FindClose, FindExInfoBasic, FindExSearchNameMatch, FindFirstFileExW,
    FindNextFileW, GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDriveStringsW,
    GetVolumeInformationW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN,
    FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SYSTEM,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FIND_FIRST_EX_LARGE_FETCH, OPEN_EXISTING, WIN32_FIND_DATAW,
};
use windows::Win32::System::IO::IO_STATUS_BLOCK;
use windows::Wdk::Storage::FileSystem::{
    FileFullDirectoryInformation, NtQueryDirectoryFile, FILE_FULL_DIR_INFORMATION,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile,
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, STGM_READ,
};
use windows::Win32::System::SystemServices::{
    SFGAO_FILESYSTEM, SFGAO_FOLDER, SFGAO_HIDDEN, SFGAO_READONLY, SFGAO_STREAM, SFGAO_SYSTEM,
};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music,
    FOLDERID_NetworkFolder, FOLDERID_Pictures, FOLDERID_Recent, FOLDERID_RecycleBinFolder,
    FOLDERID_Videos, IEnumShellItems, IShellItem, IShellItem2, IShellLinkW,
    SHCreateItemFromParsingName, SHGetKnownFolderItem, SHGetKnownFolderPath, ShellLink,
    KF_FLAG_DEFAULT, SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH, SIGDN_NORMALDISPLAY,
};

const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_REMOTE: u32 = 4;
const DRIVE_CDROM: u32 = 5;
const DRIVE_RAMDISK: u32 = 6;

#[derive(Clone, Debug, Default)]
pub struct KnownFolders {
    pub desktop: Option<PathBuf>,
    pub downloads: Option<PathBuf>,
    pub documents: Option<PathBuf>,
    pub pictures: Option<PathBuf>,
    pub music: Option<PathBuf>,
    pub videos: Option<PathBuf>,
    pub recent: Option<PathBuf>,
}

impl KnownFolders {
    pub fn resolve() -> Self {
        let get = |id: &windows::core::GUID| -> Option<PathBuf> {
            unsafe {
                let raw = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
                let s = raw.to_string().ok();
                CoTaskMemFree(Some(raw.0.cast()));
                s.map(PathBuf::from)
            }
        };
        Self {
            desktop: get(&FOLDERID_Desktop),
            downloads: get(&FOLDERID_Downloads),
            documents: get(&FOLDERID_Documents),
            pictures: get(&FOLDERID_Pictures),
            music: get(&FOLDERID_Music),
            videos: get(&FOLDERID_Videos),
            recent: get(&FOLDERID_Recent),
        }
    }
}

fn ft_to_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64)
}

/// Fast extension-to-type lookup so enumerating 100,000 files never calls `SHGetFileInfoW` per file.
pub fn fast_file_type(ext: &str, is_dir: bool) -> Arc<str> {
    if is_dir {
        return "File folder".into();
    }
    if ext.is_empty() {
        return "File".into();
    }
    // Lowercase only when actually needed; common all-lowercase extensions avoid an allocation.
    let owned;
    let ext_l = if ext.bytes().any(|b| b.is_ascii_uppercase()) {
        owned = ext.to_ascii_lowercase();
        owned.as_str()
    } else {
        ext
    };
    match ext_l {
        "txt" => "Text Document".into(),
        "md" => "Markdown File".into(),
        "pdf" => "PDF Document".into(),
        "doc" | "docx" => "Word Document".into(),
        "xls" | "xlsx" => "Excel Worksheet".into(),
        "ppt" | "pptx" => "PowerPoint Presentation".into(),
        "png" => "PNG image".into(),
        "jpg" | "jpeg" => "JPEG image".into(),
        "gif" => "GIF image".into(),
        "webp" => "WebP image".into(),
        "bmp" => "Bitmap image".into(),
        "svg" => "SVG Document".into(),
        "ico" => "Icon".into(),
        "mp3" => "MP3 Audio".into(),
        "wav" => "WAV Audio".into(),
        "flac" => "FLAC Audio".into(),
        "mp4" => "MP4 Video".into(),
        "mkv" => "MKV Video".into(),
        "mov" => "MOV Video".into(),
        "zip" => "Compressed (zipped) Folder".into(),
        "7z" => "7Z Archive".into(),
        "rar" => "RAR Archive".into(),
        "exe" => "Application".into(),
        "msi" => "Windows Installer Package".into(),
        "dll" => "Application extension".into(),
        "lnk" => "Shortcut".into(),
        "rs" => "Rust Source File".into(),
        "toml" => "TOML File".into(),
        "json" => "JSON File".into(),
        "xml" => "XML Document".into(),
        "html" | "htm" => "HTML Document".into(),
        "css" => "Cascading Style Sheet".into(),
        "js" => "JavaScript File".into(),
        "ts" => "TypeScript File".into(),
        "py" => "Python File".into(),
        "ps1" => "PowerShell Script".into(),
        "bat" | "cmd" => "Windows Batch File".into(),
        "ini" | "cfg" => "Configuration settings".into(),
        "log" => "Text Document".into(),
        "csv" => "CSV File".into(),
        other => format!("{} File", other.to_ascii_uppercase()).into(),
    }
}

struct OwnedDirHandle(HANDLE);
impl Drop for OwnedDirHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

fn utf16_name_to_string(units: &[u16]) -> String {
    if units.iter().all(|&u| u < 0x80) {
        let mut s = String::with_capacity(units.len());
        // SAFETY: every unit was verified to be ASCII, which is valid UTF-8.
        unsafe {
            s.as_mut_vec().extend(units.iter().map(|&u| u as u8));
        }
        return s;
    }
    String::from_utf16_lossy(units)
}

fn build_entries_from_buffer(
    buf: &[u64],
    offsets: &[u32],
    display_dir: &str,
    dir_has_sep: bool,
    show_hidden: bool,
    cancel: &AtomicBool,
) -> Vec<FileEntry> {
    let base = buf.as_ptr().cast::<u8>();
    let mut type_cache: HashMap<String, (Arc<str>, Arc<str>)> = HashMap::new();
    let mut out = Vec::with_capacity(offsets.len());
    for &off in offsets {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let off = off as usize;
        unsafe {
            let info_ptr = base.add(off).cast::<FILE_FULL_DIR_INFORMATION>();
            let attrs = std::ptr::read_unaligned(std::ptr::addr_of!((*info_ptr).FileAttributes));
            let is_hidden = (attrs & FILE_ATTRIBUTE_HIDDEN.0) != 0;
            let is_system = (attrs & FILE_ATTRIBUTE_SYSTEM.0) != 0;
            if !show_hidden && (is_hidden || is_system) {
                continue;
            }
            let units_ptr = base
                .add(off + std::mem::offset_of!(FILE_FULL_DIR_INFORMATION, FileName))
                .cast::<u16>();
            let units_len =
                std::ptr::read_unaligned(std::ptr::addr_of!((*info_ptr).FileNameLength)) as usize
                    / 2;
            let units = std::slice::from_raw_parts(units_ptr, units_len);
            if is_dot_entry(units) {
                continue;
            }
            let end_of_file =
                std::ptr::read_unaligned(std::ptr::addr_of!((*info_ptr).EndOfFile));
            let last_write_time =
                std::ptr::read_unaligned(std::ptr::addr_of!((*info_ptr).LastWriteTime));
            let creation_time =
                std::ptr::read_unaligned(std::ptr::addr_of!((*info_ptr).CreationTime));
            out.push(build_raw_disk_entry(
                attrs,
                end_of_file,
                last_write_time,
                creation_time,
                units,
                display_dir,
                dir_has_sep,
                &mut type_cache,
            ));
        }
    }
    out
}

fn is_dot_entry(units: &[u16]) -> bool {
    (units.len() == 1 && units[0] == b'.' as u16)
        || (units.len() == 2 && units[0] == b'.' as u16 && units[1] == b'.' as u16)
}

#[allow(clippy::too_many_arguments)]
fn build_raw_disk_entry(
    attrs: u32,
    end_of_file: i64,
    last_write_time: i64,
    creation_time: i64,
    units: &[u16],
    display_dir: &str,
    dir_has_sep: bool,
    type_cache: &mut HashMap<String, (Arc<str>, Arc<str>)>,
) -> FileEntry {
    let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
    let is_hidden = (attrs & FILE_ATTRIBUTE_HIDDEN.0) != 0;
    let is_system = (attrs & FILE_ATTRIBUTE_SYSTEM.0) != 0;
    let is_readonly = (attrs & FILE_ATTRIBUTE_READONLY.0) != 0;
    let is_reparse_point = (attrs & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0;

    let name = utf16_name_to_string(units);
    let mut key = String::with_capacity(display_dir.len() + 1 + name.len());
    key.push_str(display_dir);
    if !display_dir.is_empty() && !dir_has_sep {
        key.push('\\');
    }
    key.push_str(&name);
    let full_path = Path::new(&key).to_path_buf();
    // Extract extension directly from the filename (no Path parsing/allocation).
    let ext_slice = if is_dir {
        ""
    } else {
        match name.rfind('.') {
            Some(dot) if dot > 0 => &name[dot + 1..],
            _ => "",
        }
    };
    let ext_key_owned;
    let ext_key: &str = if ext_slice.bytes().any(|b| b.is_ascii_uppercase()) {
        ext_key_owned = ext_slice.to_ascii_lowercase();
        &ext_key_owned
    } else {
        ext_slice
    };
    let cache_key = if is_dir { "\0dir" } else { ext_key };
    let (ext, file_type) = if let Some((cached_ext, cached_type)) = type_cache.get(cache_key) {
        let ext: Arc<str> = if cached_ext.as_ref() == ext_slice {
            cached_ext.clone()
        } else {
            Arc::from(ext_slice)
        };
        (ext, cached_type.clone())
    } else {
        let ext: Arc<str> = Arc::from(ext_slice);
        let ty = fast_file_type(ext_slice, is_dir);
        type_cache.insert(cache_key.to_string(), (ext.clone(), ty.clone()));
        (ext, ty)
    };
    let size = if is_dir { 0 } else { end_of_file.max(0) as u64 };
    let is_zip = !is_dir && ext_key == "zip";
    FileEntry {
        name,
        path: full_path,
        // Regular disk items are addressed by `key`/`path`; consumers fall back to those when
        // this virtual-item parsing name is empty, avoiding a duplicate allocation per entry.
        parsing_name: String::new(),
        key,
        is_dir,
        is_container: is_dir || is_zip,
        is_hidden,
        is_system,
        is_readonly,
        is_reparse_point,
        size,
        modified: last_write_time as u64,
        created: creation_time as u64,
        file_type,
        extension: ext,
        original_location: String::new(),
        date_deleted: 0,
        is_virtual: false,
    }
}

/// Enumerates a filesystem directory with `\\?\` long-path support.
///
/// Uses a large-buffer `NtQueryDirectoryFile` scan (far fewer kernel transitions and no
/// fixed `WIN32_FIND_DATAW` conversion per entry, which is slow when a folder holds tens of
/// thousands of items) and builds the `FileEntry` values in parallel for large folders.
pub fn enumerate_directory(
    dir: &Path,
    show_hidden: bool,
    cancel: &AtomicBool,
) -> std::io::Result<Vec<FileEntry>> {
    let long_dir = to_long_path(dir);
    let wide: Vec<u16> = OsStr::new(&long_dir).encode_wide().chain([0]).collect();
    let handle = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            FILE_LIST_DIRECTORY.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    }
    .map_err(|e| std::io::Error::from_raw_os_error(e.code().0))?;
    let handle = OwnedDirHandle(handle);

    // The kernel returns at most ~64 KB of directory entries per call.
    const BUF_BYTES: usize = 64 * 1024;
    let display_dir = strip_verbatim_prefix(dir);
    let dir_has_sep = display_dir.ends_with('\\') || display_dir.ends_with('/');
    let display_dir = display_dir.as_str();

    struct Batch {
        index: usize,
        buf: Vec<u64>,
        offsets: Vec<u32>,
    }

    struct BatchJob {
        index: usize,
        sub: usize,
        buf: Arc<Vec<u64>>,
        offsets: Arc<Vec<u32>>,
        start: usize,
        end: usize,
    }

    // Query the directory and build entries concurrently: each additional buffer is handed to
    // worker threads while the next kernel query runs. Results are assembled in enumeration order.
    std::thread::scope(|scope| -> std::io::Result<Vec<FileEntry>> {
        // Jobs are split into small chunks so the final buffer's build work is also parallel and
        // no single worker has a long tail at the end of a large directory.
        const JOB_ENTRIES: usize = 128;
        let (tx, rx) = mpsc::channel::<BatchJob>();
        let rx = Arc::new(Mutex::new(rx));
        let (result_tx, result_rx) = mpsc::channel::<(usize, usize, Vec<FileEntry>)>();
        let mut handles = Vec::new();
        let mut pending_first: Option<Batch> = None;
        let mut next_index = 0usize;
        let mut first = true;
        loop {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let mut buf: Vec<u64> = vec![0u64; BUF_BYTES / 8];
            let mut iosb = IO_STATUS_BLOCK::default();
            let status = unsafe {
                NtQueryDirectoryFile(
                    handle.0,
                    None,
                    None,
                    None,
                    &mut iosb,
                    buf.as_mut_ptr().cast(),
                    BUF_BYTES as u32,
                    FileFullDirectoryInformation,
                    false,
                    None,
                    first,
                )
            };
            if status.0 < 0 {
                if first {
                    let code = unsafe { RtlNtStatusToDosError(status) };
                    if code == ERROR_NO_MORE_FILES.0 || code == ERROR_FILE_NOT_FOUND.0 {
                        return Ok(Vec::new());
                    }
                    return Err(std::io::Error::from_raw_os_error(code as i32));
                }
                break;
            }
            first = false;
            let used = iosb.Information.min(BUF_BYTES);
            if used == 0 {
                break;
            }
            let mut offsets: Vec<u32> = Vec::with_capacity(used / 128 + 1);
            unsafe {
                let base = buf.as_ptr().cast::<u8>();
                let mut off = 0usize;
                loop {
                    let header_end =
                        off + std::mem::offset_of!(FILE_FULL_DIR_INFORMATION, FileName);
                    if header_end > used {
                        break;
                    }
                    let info_ptr = base.add(off).cast::<FILE_FULL_DIR_INFORMATION>();
                    let name_bytes = std::ptr::read_unaligned(std::ptr::addr_of!(
                        (*info_ptr).FileNameLength
                    )) as usize;
                    // Names are read as UTF-16, so an entry has to start on an even address.
                    if header_end + name_bytes > used || off % 2 != 0 {
                        break;
                    }
                    offsets.push(off as u32);
                    let next = std::ptr::read_unaligned(std::ptr::addr_of!(
                        (*info_ptr).NextEntryOffset
                    )) as usize;
                    if next == 0 {
                        break;
                    }
                    off += next;
                    if off >= used {
                        break;
                    }
                }
            }
            if offsets.is_empty() {
                break;
            }
            let index = next_index;
            next_index += 1;
            let batch = Batch { index, buf, offsets };
            if handles.is_empty() && pending_first.is_none() {
                // Hold the first buffer: if it is the only one (a small directory) build it
                // inline without spawning threads; otherwise queue it alongside the next buffer.
                pending_first = Some(batch);
            } else {
                if handles.is_empty() {
                    let workers = std::thread::available_parallelism()
                        .map(|p| p.get())
                        .unwrap_or(1)
                        .min(4);
                    for _ in 0..workers {
                        let rx = Arc::clone(&rx);
                        let result_tx = result_tx.clone();
                        handles.push(scope.spawn(move || loop {
                            let job = {
                                let guard = rx.lock().unwrap_or_else(|e| e.into_inner());
                                guard.recv()
                            };
                            let Ok(job) = job else { break };
                            let entries = build_entries_from_buffer(
                                &job.buf,
                                &job.offsets[job.start..job.end],
                                display_dir,
                                dir_has_sep,
                                show_hidden,
                                cancel,
                            );
                            if result_tx.send((job.index, job.sub, entries)).is_err() {
                                break;
                            }
                        }));
                    }
                }
                let tx_ref = &tx;
                let send_batch = |batch: Batch| {
                    let buf = Arc::new(batch.buf);
                    let offsets = Arc::new(batch.offsets);
                    let total = offsets.len();
                    let mut start = 0usize;
                    let mut sub = 0usize;
                    while start < total {
                        let end = (start + JOB_ENTRIES).min(total);
                        let _ = tx_ref.send(BatchJob {
                            index: batch.index,
                            sub,
                            buf: Arc::clone(&buf),
                            offsets: Arc::clone(&offsets),
                            start,
                            end,
                        });
                        start = end;
                        sub += 1;
                    }
                };
                if let Some(first_batch) = pending_first.take() {
                    send_batch(first_batch);
                }
                send_batch(batch);
            }
        }
        drop(tx);
        drop(rx);
        if handles.is_empty() {
            return Ok(match pending_first {
                Some(batch) => build_entries_from_buffer(
                    &batch.buf,
                    &batch.offsets,
                    display_dir,
                    dir_has_sep,
                    show_hidden,
                    cancel,
                ),
                None => Vec::new(),
            });
        }
        for h in handles {
            let _ = h.join();
        }
        drop(result_tx);
        let mut parts: Vec<(usize, usize, Vec<FileEntry>)> = result_rx.iter().collect();
        parts.sort_unstable_by_key(|(index, sub, _)| (*index, *sub));
        let total: usize = parts.iter().map(|(_, _, v)| v.len()).sum();
        let mut out = Vec::with_capacity(total);
        for (_, _, mut part) in parts {
            out.append(&mut part);
        }
        Ok(out)
    })
}

/// Enumerates drives for This PC and the navigation pane. Runs off the UI thread.
pub fn enumerate_drives() -> Vec<DriveInfo> {
    let mut buf = vec![0u16; 512];
    let len = unsafe { GetLogicalDriveStringsW(Some(&mut buf)) } as usize;
    if len == 0 {
        return Vec::new();
    }
    let slice = &buf[..len.min(buf.len())];
    let mut drives = Vec::new();

    for part in slice.split(|&c| c == 0) {
        if part.is_empty() {
            continue;
        }
        let root_str = String::from_utf16_lossy(part);
        let root_wide: Vec<u16> = part.iter().copied().chain([0]).collect();
        let kind = match unsafe { GetDriveTypeW(PCWSTR(root_wide.as_ptr())) } {
            DRIVE_FIXED => DriveKind::Fixed,
            DRIVE_REMOVABLE => DriveKind::Removable,
            DRIVE_REMOTE => DriveKind::Network,
            DRIVE_CDROM => DriveKind::CdRom,
            DRIVE_RAMDISK => DriveKind::RamDisk,
            _ => DriveKind::Unknown,
        };

        let mut vol_name = [0u16; MAX_PATH as usize];
        let mut fs_name = [0u16; 64];
        let got_vol = unsafe {
            GetVolumeInformationW(
                PCWSTR(root_wide.as_ptr()),
                Some(&mut vol_name),
                None,
                None,
                None,
                Some(&mut fs_name),
            )
            .is_ok()
        };
        let label = if got_vol {
            let n = vol_name.iter().position(|&c| c == 0).unwrap_or(0);
            String::from_utf16_lossy(&vol_name[..n])
        } else {
            String::new()
        };

        let (mut total, mut free) = (0u64, 0u64);
        unsafe {
            let _ = GetDiskFreeSpaceExW(
                PCWSTR(root_wide.as_ptr()),
                None,
                Some(&mut total),
                Some(&mut free),
            );
        }

        let letter = root_str.trim_end_matches('\\');
        let fallback_label = match kind {
            DriveKind::Fixed => "Local Disk",
            DriveKind::Removable => "USB Drive",
            DriveKind::Network => "Network Drive",
            DriveKind::CdRom => "DVD Drive",
            DriveKind::RamDisk => "RAM Disk",
            DriveKind::Unknown => "Drive",
        };
        let display_name = if label.is_empty() {
            format!("{fallback_label} ({letter})")
        } else {
            format!("{label} ({letter})")
        };

        drives.push(DriveInfo {
            root: PathBuf::from(&root_str),
            display_name,
            drive_type: kind,
            total_bytes: total,
            free_bytes: free,
        });
    }
    drives
}

/// Also enumerates non-drive devices under This PC (MTP phones, cameras, portable media) via Shell COM.
pub fn enumerate_portable_devices(cancel: &AtomicBool) -> Vec<FileEntry> {
    let mut out = Vec::new();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let result = (|| -> windows::core::Result<()> {
            let computer: IShellItem =
                SHCreateItemFromParsingName(&HSTRING::from("::{20D04FE0-3AEA-1069-A2D8-08002B30309D}"), None)?;
            let enum_items: IEnumShellItems = computer.BindToHandler(None, &BHID_EnumItems)?;
            let mut batch: [Option<IShellItem>; 1] = [None];
            let mut fetched = 0u32;
            while enum_items.Next(&mut batch, Some(&mut fetched)).is_ok() && fetched > 0 {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                if let Some(item) = batch[0].take() {
                    let attrs = item.GetAttributes(SFGAO_FILESYSTEM | SFGAO_FOLDER).unwrap_or_default();
                    let is_fs = (attrs.0 & SFGAO_FILESYSTEM.0) != 0;
                    // Skip normal drive letters (already listed with space bars).
                    if !is_fs {
                        if let Some(entry) = shell_item_to_entry(&item, false) {
                            out.push(entry);
                        }
                    }
                }
            }
            Ok(())
        })();
        let _ = result;
        CoUninitialize();
    }
    out
}

/// Enumerates a Shell COM folder: Recycle Bin, Network, `.zip` archive, MTP phone, `shell:...`, `::{CLSID}`.
pub fn enumerate_shell_location(
    loc: &Location,
    show_hidden: bool,
    cancel: &AtomicBool,
) -> Result<Vec<FileEntry>, String> {
    let mut out = Vec::new();
    let is_recycle = matches!(loc, Location::RecycleBin);
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let res = (|| -> windows::core::Result<()> {
            let folder: IShellItem = match loc {
                Location::RecycleBin => SHGetKnownFolderItem(
                    &FOLDERID_RecycleBinFolder,
                    KF_FLAG_DEFAULT,
                    None,
                )?,
                Location::Network => SHGetKnownFolderItem(
                    &FOLDERID_NetworkFolder,
                    KF_FLAG_DEFAULT,
                    None,
                )?,
                Location::Shell { parsing_name, .. } => {
                    SHCreateItemFromParsingName(&HSTRING::from(parsing_name.as_str()), None)?
                }
                Location::Path(p) => {
                    SHCreateItemFromParsingName(&HSTRING::from(p.as_os_str()), None)?
                }
                _ => return Ok(()),
            };

            let enum_items: IEnumShellItems = folder.BindToHandler(None, &BHID_EnumItems)?;
            let mut batch: [Option<IShellItem>; 1] = [None];
            let mut fetched = 0u32;
            while enum_items.Next(&mut batch, Some(&mut fetched)).is_ok() && fetched > 0 {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                if let Some(item) = batch[0].take() {
                    if let Some(entry) = shell_item_to_entry(&item, is_recycle) {
                        if show_hidden || (!entry.is_hidden && !entry.is_system) {
                            out.push(entry);
                        }
                    }
                }
            }
            Ok(())
        })();
        CoUninitialize();
        res.map_err(|e| format!("{e}"))?;
    }
    Ok(out)
}

const PKEY_SIZE: PROPERTYKEY = PROPERTYKEY {
    fmtid: windows::core::GUID::from_u128(0xb725f130_47ef_101a_a5f1_02608c9eebac),
    pid: 12,
};
const PKEY_DATE_MODIFIED: PROPERTYKEY = PROPERTYKEY {
    fmtid: windows::core::GUID::from_u128(0xb725f130_47ef_101a_a5f1_02608c9eebac),
    pid: 14,
};
const PKEY_ITEM_TYPE_TEXT: PROPERTYKEY = PROPERTYKEY {
    fmtid: windows::core::GUID::from_u128(0xb725f130_47ef_101a_a5f1_02608c9eebac),
    pid: 4,
};
const PKEY_RECYCLE_DELETED_FROM: PROPERTYKEY = PROPERTYKEY {
    fmtid: windows::core::GUID::from_u128(0x9b174b33_40ff_11d2_a27e_00c04fc30871),
    pid: 2,
};
const PKEY_RECYCLE_DATE_DELETED: PROPERTYKEY = PROPERTYKEY {
    fmtid: windows::core::GUID::from_u128(0x9b174b33_40ff_11d2_a27e_00c04fc30871),
    pid: 3,
};

unsafe fn shell_item_to_entry(item: &IShellItem, is_recycle: bool) -> Option<FileEntry> {
    let display_pw = item.GetDisplayName(SIGDN_NORMALDISPLAY).ok()?;
    let name = display_pw.to_string().ok().unwrap_or_default();
    CoTaskMemFree(Some(display_pw.0.cast()));
    if name.is_empty() {
        return None;
    }

    let parsing_name = item
        .GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING)
        .ok()
        .map(|pw| {
            let s = pw.to_string().unwrap_or_default();
            CoTaskMemFree(Some(pw.0.cast()));
            s
        })
        .unwrap_or_default();

    let fs_path = item
        .GetDisplayName(SIGDN_FILESYSPATH)
        .ok()
        .map(|pw| {
            let s = pw.to_string().unwrap_or_default();
            CoTaskMemFree(Some(pw.0.cast()));
            PathBuf::from(s)
        })
        .unwrap_or_default();

    let attrs = item
        .GetAttributes(
            SFGAO_FOLDER | SFGAO_STREAM | SFGAO_HIDDEN | SFGAO_SYSTEM | SFGAO_READONLY | SFGAO_FILESYSTEM,
        )
        .unwrap_or_default();
    let is_folder = (attrs.0 & SFGAO_FOLDER.0) != 0;
    let is_stream = (attrs.0 & SFGAO_STREAM.0) != 0;
    let is_dir = is_folder && !is_stream;
    let is_container = is_folder;
    let is_hidden = (attrs.0 & SFGAO_HIDDEN.0) != 0;
    let is_system = (attrs.0 & SFGAO_SYSTEM.0) != 0;
    let is_readonly = (attrs.0 & SFGAO_READONLY.0) != 0;

    let mut size = 0u64;
    let mut modified = 0u64;
    let mut file_type_text = String::new();
    let mut original_location = String::new();
    let mut date_deleted = 0u64;

    if let Ok(item2) = item.cast::<IShellItem2>() {
        if let Ok(sz) = item2.GetUInt64(&PKEY_SIZE) {
            size = sz;
        }
        if let Ok(ft) = item2.GetFileTime(&PKEY_DATE_MODIFIED) {
            modified = ft_to_u64(ft);
        }
        if let Ok(pw) = item2.GetString(&PKEY_ITEM_TYPE_TEXT) {
            file_type_text = pw.to_string().unwrap_or_default();
            CoTaskMemFree(Some(pw.0.cast()));
        }
        if is_recycle {
            if let Ok(pw) = item2.GetString(&PKEY_RECYCLE_DELETED_FROM) {
                original_location = pw.to_string().unwrap_or_default();
                CoTaskMemFree(Some(pw.0.cast()));
            }
            if let Ok(ft) = item2.GetFileTime(&PKEY_RECYCLE_DATE_DELETED) {
                date_deleted = ft_to_u64(ft);
            }
        }
    }

    let ext = if is_dir {
        String::new()
    } else {
        Path::new(&name)
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_string()
    };
    let file_type: Arc<str> = if file_type_text.is_empty() {
        fast_file_type(&ext, is_dir)
    } else {
        Arc::from(file_type_text)
    };

    let key = if !parsing_name.is_empty() {
        parsing_name.clone()
    } else if !fs_path.as_os_str().is_empty() {
        fs_path.to_string_lossy().into_owned()
    } else {
        name.clone()
    };

    Some(FileEntry {
        name,
        path: fs_path,
        parsing_name,
        key,
        is_dir,
        is_container,
        is_hidden,
        is_system,
        is_readonly,
        is_reparse_point: false,
        size,
        modified: if date_deleted != 0 && modified == 0 {
            date_deleted
        } else {
            modified
        },
        created: 0,
        file_type,
        extension: Arc::from(ext),
        original_location,
        date_deleted,
        is_virtual: true,
    })
}

/// Resolves Windows Recent items from `FOLDERID_Recent` `.lnk` files off the UI thread.
pub fn enumerate_recent(limit: usize, cancel: &AtomicBool) -> Vec<FileEntry> {
    let Some(recent_dir) = KnownFolders::resolve().recent else {
        return Vec::new();
    };
    let mut lnks = scan_recent_links(&recent_dir, cancel);
    lnks.sort_by(|a, b| b.modified.cmp(&a.modified));

    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let n = lnks.len();
    if n > 0 {
        let workers = std::thread::available_parallelism()
            .map(|p| p.get())
            .unwrap_or(1)
            .min(8)
            .min(n);
        let next = std::sync::atomic::AtomicUsize::new(0);
        // Set once the list is full, so nobody resolves the rest of a long history.
        let enough = AtomicBool::new(false);
        let (tx, rx) = std::sync::mpsc::channel::<(usize, Option<PathBuf>)>();
        std::thread::scope(|scope| {
            for _ in 0..workers {
                let tx = tx.clone();
                let next = &next;
                let enough = &enough;
                let links = &lnks;
                scope.spawn(move || {
                    unsafe {
                        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                        let link = CoCreateInstance::<_, IShellLinkW>(
                            &ShellLink,
                            None,
                            CLSCTX_INPROC_SERVER,
                        )
                        .ok();
                        let persist = link.as_ref().and_then(|l| l.cast::<IPersistFile>().ok());
                        if let (Some(link), Some(persist)) = (&link, &persist) {
                            let mut buf = [0u16; MAX_PATH as usize * 2];
                            while !enough.load(Ordering::Relaxed) && !cancel.load(Ordering::Relaxed) {
                                let i = next.fetch_add(1, Ordering::Relaxed);
                                if i >= links.len() {
                                    break;
                                }
                                let recent = &links[i];
                                let target = match lnk_cache_lookup(recent.modified, &recent.path) {
                                    Some(cached) => cached,
                                    None => {
                                        let resolved = resolve_lnk_into(
                                            link,
                                            persist,
                                            &mut buf,
                                            &recent.path,
                                        );
                                        lnk_cache_store(recent.modified, &recent.path, &resolved);
                                        resolved
                                    }
                                };
                                if tx.send((i, target)).is_err() {
                                    break;
                                }
                            }
                        }
                        CoUninitialize();
                    }
                });
            }
            drop(tx);

            // Process results in order as workers resolve them, stopping as soon as enough
            // shortcuts have been resolved.
            let mut slots: Vec<Option<Option<PathBuf>>> = (0..n).map(|_| None).collect();
            let mut idx = 0usize;
            while idx < n && out.len() < limit && !cancel.load(Ordering::Relaxed) {
                while slots[idx].is_none() {
                    match rx.recv() {
                        Ok((i, target)) => {
                            if i < n {
                                slots[i] = Some(target);
                            }
                        }
                        Err(_) => break,
                    }
                }
                let lnk = &lnks[idx];
                idx += 1;
                let Some(Some(target)) = slots[idx - 1].take() else {
                    continue;
                };
                let key = target.to_string_lossy().into_owned();
                let key_lc = key.to_ascii_lowercase();
                if !seen.insert(key_lc) {
                    continue;
                }
                let Ok(meta) = std::fs::metadata(to_long_path(&target)) else {
                    continue;
                };
                let is_dir = meta.is_dir();
                let name = target
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| key.clone());
                let ext = if is_dir {
                    String::new()
                } else {
                    target
                        .extension()
                        .and_then(|e| e.to_str())
                        .unwrap_or("")
                        .to_string()
                };
                let parent_loc = target
                    .parent()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                out.push(FileEntry {
                    name,
                    path: target,
                    parsing_name: key.clone(),
                    key,
                    is_dir,
                    is_container: is_dir || ext.eq_ignore_ascii_case("zip"),
                    is_hidden: false,
                    is_system: false,
                    is_readonly: meta.permissions().readonly(),
                    is_reparse_point: false,
                    size: if is_dir { 0 } else { meta.len() },
                    modified: lnk.modified,
                    created: 0,
                    file_type: fast_file_type(&ext, is_dir),
                    extension: Arc::from(ext),
                    original_location: parent_loc,
                    date_deleted: 0,
                    is_virtual: false,
                });
            }
            enough.store(true, Ordering::Relaxed);
            drop(rx);
        });
    }
    out
}

struct RecentLink {
    path: PathBuf,
    modified: u64,
}

/// Process-wide cache of resolved shortcut targets, invalidated when a `.lnk`'s last-write
/// time changes. Shell link parsing (`IPersistFile::Load`) is the dominant startup cost and
/// the same shortcuts are re-read on every sidebar refresh.
fn lnk_cache() -> &'static std::sync::Mutex<HashMap<u64, HashMap<PathBuf, Option<PathBuf>>>> {
    static CACHE: OnceLock<std::sync::Mutex<HashMap<u64, HashMap<PathBuf, Option<PathBuf>>>>> =
        OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

fn lnk_cache_lookup(modified: u64, path: &Path) -> Option<Option<PathBuf>> {
    let guard = lnk_cache().lock().ok()?;
    guard.get(&modified)?.get(path).cloned()
}

fn lnk_cache_store(modified: u64, path: &Path, resolved: &Option<PathBuf>) {
    let Ok(mut guard) = lnk_cache().lock() else {
        return;
    };
    let total: usize = guard.values().map(|m| m.len()).sum();
    if total >= 1024 {
        guard.clear();
    }
    guard
        .entry(modified)
        .or_default()
        .insert(path.to_path_buf(), resolved.clone());
}

/// Scans the Recent folder for visible, non-directory `.lnk` files without building full
/// `FileEntry` values for skipped items.
fn scan_recent_links(dir: &Path, cancel: &AtomicBool) -> Vec<RecentLink> {
    let long_dir = to_long_path(dir);
    let mut pattern = long_dir;
    pattern.push("*");
    let wide: Vec<u16> = OsStr::new(&pattern).encode_wide().chain([0]).collect();
    let mut out = Vec::new();
    let mut data = WIN32_FIND_DATAW::default();
    unsafe {
        let handle = match FindFirstFileExW(
            PCWSTR(wide.as_ptr()),
            FindExInfoBasic,
            (&mut data as *mut WIN32_FIND_DATAW).cast(),
            FindExSearchNameMatch,
            None,
            FIND_FIRST_EX_LARGE_FETCH,
        ) {
            Ok(h) => h,
            Err(_) => return out,
        };
        let display_dir = strip_verbatim_prefix(dir);
        let dir_has_sep = display_dir.ends_with('\\') || display_dir.ends_with('/');
        loop {
            if cancel.load(Ordering::Relaxed) {
                break;
            }
            let len = data.cFileName.iter().position(|&c| c == 0).unwrap_or(data.cFileName.len());
            let name = String::from_utf16_lossy(&data.cFileName[..len]);
            if name != "." && name != ".." {
                let attrs = data.dwFileAttributes;
                let is_dir = (attrs & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
                let is_hidden = (attrs & FILE_ATTRIBUTE_HIDDEN.0) != 0;
                let is_system = (attrs & FILE_ATTRIBUTE_SYSTEM.0) != 0;
                let is_lnk = match name.rfind('.') {
                    Some(dot) if dot > 0 => name[dot + 1..].eq_ignore_ascii_case("lnk"),
                    _ => false,
                };
                if !is_dir && !is_hidden && !is_system && is_lnk {
                    let mut key = String::with_capacity(display_dir.len() + 1 + name.len());
                    key.push_str(&display_dir);
                    if !display_dir.is_empty() && !dir_has_sep {
                        key.push('\\');
                    }
                    key.push_str(&name);
                    out.push(RecentLink {
                        path: PathBuf::from(key),
                        modified: ft_to_u64(data.ftLastWriteTime),
                    });
                }
            }
            if FindNextFileW(handle, &mut data).is_err() {
                break;
            }
        }
        let _ = FindClose(handle);
    }
    out
}

unsafe fn resolve_lnk_into(
    link: &IShellLinkW,
    persist: &IPersistFile,
    buf: &mut [u16; MAX_PATH as usize * 2],
    path: &Path,
) -> Option<PathBuf> {
    persist.Load(&HSTRING::from(path.as_os_str()), STGM_READ).ok()?;
    buf.fill(0);
    link.GetPath(buf, std::ptr::null_mut(), 0).ok()?;
    let len = buf.iter().position(|&c| c == 0).unwrap_or(0);
    if len == 0 {
        return None;
    }
    Some(PathBuf::from(String::from_utf16_lossy(&buf[..len])))
}

/// Cancellable recursive filesystem search streaming batches off the UI thread.
/// Never traverses directory junctions or symlinks (`is_reparse_point`, fixes #22).
pub fn search_recursive<F>(
    root: &Path,
    query: &str,
    show_hidden: bool,
    cancel: &AtomicBool,
    mut on_batch: F,
) where
    F: FnMut(Vec<FileEntry>),
{
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return;
    }

    let mut stack = vec![root.to_path_buf()];
    let mut batch = Vec::with_capacity(64);

    while let Some(dir) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let Ok(entries) = enumerate_directory(&dir, show_hidden, cancel) else {
            continue;
        };
        for mut e in entries {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            if e.is_dir && !e.is_reparse_point {
                stack.push(e.path.clone());
            }
            if e.name.to_lowercase().contains(&needle) {
                e.original_location = dir.to_string_lossy().into_owned();
                batch.push(e);
                if batch.len() >= 64 {
                    on_batch(std::mem::take(&mut batch));
                }
            }
        }
    }

    if !batch.is_empty() && !cancel.load(Ordering::Relaxed) {
        on_batch(batch);
    }
}

fn should_visit_shell_container(
    visited: &mut std::collections::HashSet<String>,
    parsing_name: &str,
    limit: usize,
) -> bool {
    let key = parsing_name.trim().to_ascii_lowercase();
    if key.is_empty() || visited.len() >= limit {
        return false;
    }
    visited.insert(key)
}

/// Searches strictly inside a virtual shell container (Recycle Bin, Network, `.zip`, MTP)
/// without ever falling back to `%USERPROFILE%` (fixes #22) and guarding against cycles.
pub fn search_shell_location<F>(
    loc: &Location,
    query: &str,
    show_hidden: bool,
    cancel: &AtomicBool,
    mut on_batch: F,
) where
    F: FnMut(Vec<FileEntry>),
{
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return;
    }
    let recurse_children = matches!(loc, Location::Shell { .. });
    let mut visited = std::collections::HashSet::new();
    if let Location::Shell { parsing_name, .. } = loc {
        visited.insert(parsing_name.trim().to_ascii_lowercase());
    }
    let mut stack = vec![loc.clone()];
    let mut batch = Vec::with_capacity(64);

    while let Some(cur) = stack.pop() {
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let Ok(entries) = enumerate_shell_location(&cur, show_hidden, cancel) else {
            continue;
        };
        for e in entries {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            if recurse_children
                && e.is_dir
                && !e.is_reparse_point
                && should_visit_shell_container(&mut visited, &e.parsing_name, 4096)
            {
                stack.push(Location::Shell {
                    display_name: e.name.clone(),
                    parsing_name: e.parsing_name.clone(),
                });
            }
            if e.name.to_lowercase().contains(&needle) {
                batch.push(e);
                if batch.len() >= 64 {
                    on_batch(std::mem::take(&mut batch));
                }
            }
        }
    }

    if !batch.is_empty() && !cancel.load(Ordering::Relaxed) {
        on_batch(batch);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::fs::MetadataExt;
    use std::sync::Arc;
    use std::time::Instant;

    #[test]
    fn enumerates_10000_files_off_ui_thread() {
        let dir = std::env::temp_dir().join(format!("kimpor-enum-10k-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        for i in 0..10_000 {
            let p = dir.join(format!("item_{i:05}.txt"));
            std::fs::File::create(&p).unwrap();
        }

        let cancel = Arc::new(AtomicBool::new(false));
        let cancel_bg = cancel.clone();
        let dir_bg = dir.clone();
        let main_id = std::thread::current().id();

        let handle = std::thread::spawn(move || {
            assert_ne!(std::thread::current().id(), main_id);
            let start = Instant::now();
            let list = enumerate_directory(&dir_bg, false, &cancel_bg).unwrap();
            (list.len(), start.elapsed())
        });

        let (count, elapsed) = handle.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);

        assert_eq!(count, 10_000);
        assert!(elapsed.as_secs() < 10, "enumeration took {elapsed:?}");
    }

    #[test]
    fn enumerate_directory_preserves_extension_and_type_labels() {
        let dir = std::env::temp_dir().join(format!("kimpor-enum-ext-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("subdir")).unwrap();
        for name in ["A.TXT", "archive.tar.GZ", ".hidden", "noext", "b.ZIP"] {
            std::fs::File::create(dir.join(name)).unwrap();
        }
        let cancel = AtomicBool::new(false);
        let entries = enumerate_directory(&dir, false, &cancel).unwrap();
        let get = |name: &str| entries.iter().find(|e| e.name == name).unwrap();
        let by_ext = |name: &str, ext: &str, ty: &str, container: bool| {
            let e = get(name);
            assert_eq!(e.extension.as_ref(), ext, "extension for {name}");
            assert_eq!(e.file_type.as_ref(), ty, "type for {name}");
            assert_eq!(e.is_container, container, "container for {name}");
        };
        by_ext("A.TXT", "TXT", "Text Document", false);
        by_ext("archive.tar.GZ", "GZ", "GZ File", false);
        by_ext(".hidden", "", "File", false);
        by_ext("noext", "", "File", false);
        by_ext("b.ZIP", "ZIP", "Compressed (zipped) Folder", true);
        by_ext("subdir", "", "File folder", true);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn enumerate_directory_reports_metadata_unicode_names_and_hidden_filter() {
        use windows::Win32::Storage::FileSystem::{
            SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL,
        };
        let dir = std::env::temp_dir().join(format!("kimpor-enum-meta-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub dir")).unwrap();
        std::fs::write(dir.join("hello.TXT"), b"hello world").unwrap();
        std::fs::write(dir.join("café-日本.txt"), b"unicode").unwrap();
        let hidden = dir.join("secret.txt");
        std::fs::write(&hidden, b"hidden").unwrap();
        let hidden_wide: Vec<u16> = OsStr::new(&hidden).encode_wide().chain([0]).collect();
        unsafe {
            SetFileAttributesW(PCWSTR(hidden_wide.as_ptr()), FILE_ATTRIBUTE_HIDDEN).unwrap();
        }

        let cancel = AtomicBool::new(false);
        let visible = enumerate_directory(&dir, false, &cancel).unwrap();
        let mut names: Vec<&str> = visible.iter().map(|e| e.name.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, vec!["café-日本.txt", "hello.TXT", "sub dir"]);
        let all = enumerate_directory(&dir, true, &cancel).unwrap();
        assert!(all.iter().any(|e| e.name == "secret.txt" && e.is_hidden));
        assert_eq!(all.len(), 4);

        let hello = visible.iter().find(|e| e.name == "hello.TXT").unwrap();
        let meta = std::fs::metadata(dir.join("hello.TXT")).unwrap();
        assert_eq!(hello.size, meta.len());
        assert_eq!(hello.size, 11);
        assert!(!hello.is_dir && !hello.is_container && !hello.is_hidden);
        assert_eq!(hello.modified, meta.last_write_time());
        assert_eq!(hello.created, meta.creation_time());
        assert_eq!(hello.extension.as_ref(), "TXT");
        assert_eq!(hello.file_type.as_ref(), "Text Document");
        assert!(hello.path.ends_with("hello.TXT"));
        assert!(hello.key.ends_with("hello.TXT"));
        assert!(hello.parsing_name.is_empty());
        let sub = visible.iter().find(|e| e.name == "sub dir").unwrap();
        assert!(sub.is_dir && sub.is_container && sub.size == 0);
        assert_eq!(sub.file_type.as_ref(), "File folder");

        // Empty and missing directories.
        let empty = dir.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert!(enumerate_directory(&empty, false, &cancel).unwrap().is_empty());
        let missing = dir.join("does-not-exist");
        assert!(enumerate_directory(&missing, false, &cancel).is_err());
        unsafe {
            let _ = SetFileAttributesW(
                PCWSTR(hidden_wide.as_ptr()),
                FILE_ATTRIBUTE_NORMAL,
            );
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Regression test for #22: search must not follow directory junctions (prevents loops).
    #[test]
    fn regression_22_search_does_not_follow_junction() {
        let root = std::env::temp_dir().join(format!("kimpor-junc-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let sub = root.join("real_sub");
        let outside = std::env::temp_dir().join(format!("kimpor-junc-out-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&outside);
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(sub.join("target_in_sub.txt"), "ok").unwrap();
        std::fs::write(outside.join("target_in_junction.txt"), "must not visit").unwrap();

        // Create an NTFS junction inside `root` pointing to `outside` (and a loop junction to `root`).
        let junc = root.join("link_to_out");
        let loop_junc = sub.join("loop_to_root");
        let out1 = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J", &junc.to_string_lossy(), &outside.to_string_lossy()])
            .output()
            .expect("invoke mklink /J for outside junction");
        assert!(
            out1.status.success(),
            "mklink /J failed: {}",
            String::from_utf8_lossy(&out1.stderr)
        );
        let out2 = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J", &loop_junc.to_string_lossy(), &root.to_string_lossy()])
            .output()
            .expect("invoke mklink /J for loop junction");
        assert!(
            out2.status.success(),
            "mklink /J loop failed: {}",
            String::from_utf8_lossy(&out2.stderr)
        );
        // Verify both junctions were actually created as NTFS reparse points.
        let m1 = std::fs::symlink_metadata(&junc).expect("junc metadata");
        let m2 = std::fs::symlink_metadata(&loop_junc).expect("loop_junc metadata");
        assert_ne!(m1.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0, 0);
        assert_ne!(m2.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0, 0);

        let cancel = AtomicBool::new(false);
        let mut found = Vec::new();
        search_recursive(&root, "target_", false, &cancel, |b| found.extend(b));

        // Remove junctions safely before cleanup
        let _ = std::fs::remove_dir(&junc);
        let _ = std::fs::remove_dir(&loop_junc);
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&outside);

        let names: Vec<&str> = found.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, vec!["target_in_sub.txt"]);
    }

    #[test]
    fn scan_recent_links_filters_to_visible_lnk_files() {
        let dir = std::env::temp_dir().join(format!("kimpor-recent-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("folder.lnk")).unwrap();
        for name in ["One.lnk", "two.LNK", "notes.txt", ".invisible", "noext"] {
            std::fs::File::create(dir.join(name)).unwrap();
        }
        let cancel = AtomicBool::new(false);
        let mut links = scan_recent_links(&dir, &cancel);
        links.sort_by(|a, b| a.path.cmp(&b.path));
        let names: Vec<String> = links
            .iter()
            .map(|l| l.path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["One.lnk", "two.LNK"]);
        assert!(links.iter().all(|l| l.path.starts_with(&dir)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn shortcut_cache_is_keyed_by_modified_time_and_path() {
        let stamp = u64::MAX - 77;
        let path = PathBuf::from(r"C:\kimpor-test-cache\sample.lnk");
        assert_eq!(lnk_cache_lookup(stamp, &path), None);
        let target = Some(PathBuf::from(r"C:\Windows\notepad.exe"));
        lnk_cache_store(stamp, &path, &target);
        assert_eq!(lnk_cache_lookup(stamp, &path), Some(target.clone()));
        // A different last-write time must not reuse the stale entry.
        assert_eq!(lnk_cache_lookup(stamp - 1, &path), None);
        lnk_cache_store(stamp - 1, &path, &None);
        assert_eq!(lnk_cache_lookup(stamp - 1, &path), Some(None));
    }

    #[test]
    fn regression_medium_virtual_search_visited_set_blocks_cycles() {
        let mut visited = std::collections::HashSet::new();
        assert!(should_visit_shell_container(&mut visited, ":::{CLSID}\\FolderA", 16));
        // Duplicate / different case must be rejected to prevent virtual container cycles
        assert!(!should_visit_shell_container(&mut visited, ":::{clsid}\\foldera", 16));
        assert!(!should_visit_shell_container(&mut visited, "", 16));
        assert!(should_visit_shell_container(&mut visited, ":::{CLSID}\\FolderB", 16));
    }
}
