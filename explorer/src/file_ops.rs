//! Real Windows file operations via `IFileOperation` with `IFileOperationProgressSink` tracking
//! real created destinations, `GetAnyOperationsAborted` checks, file identity verification before
//! Undo (`Ctrl+Z`), Recycle Bin restore/empty + undo, safe non-overwriting long-path fallback,
//! and Open / Properties / Open With / Windows Share UI.

use crate::model::{strip_verbatim_prefix, to_long_path, FileEntry};
use std::collections::VecDeque;
use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use windows::core::{implement, w, Interface, Ref, HRESULT, HSTRING, PCSTR, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, S_OK};
use windows::Win32::Storage::FileSystem::{
    CopyFileExW, CreateFileW, GetFileInformationByHandle, MoveFileExW,
    BY_HANDLE_FILE_INFORMATION, COPY_FILE_FAIL_IF_EXISTS, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, MOVEFILE_COPY_ALLOWED, OPEN_EXISTING,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::{
    BHID_SFUIObject, FileOperation, IContextMenu, IDataTransferManagerInterop, IFileOperation,
    IFileOperationProgressSink, IFileOperationProgressSink_Impl, IShellItem, IShellItemArray,
    SHCreateItemFromParsingName, SHEmptyRecycleBinW, SHOpenWithDialog, SHParseDisplayName,
    ShellExecuteExW, CMINVOKECOMMANDINFO, COPYENGINE_S_DONT_PROCESS_CHILDREN,
    COPYENGINE_S_KEEP_BOTH, FILEOPERATION_FLAGS, FOFX_ADDUNDORECORD, FOFX_RECYCLEONDELETE,
    FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_RENAMEONCOLLISION, FOF_SILENT,
    OAIF_ALLOW_REGISTRATION, OAIF_EXEC, OPENASINFO, SEE_MASK_IDLIST, SEE_MASK_INVOKEIDLIST,
    SHELLEXECUTEINFOW, SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_YESNO, SW_SHOWNORMAL,
};

/// Flags controlling UI dialogs during file operations (`silent` is used only in headless tests).
#[derive(Clone, Copy, Debug, Default)]
pub struct OpOptions {
    pub hwnd: Option<HWND>,
    pub silent: bool,
}

/// Stable NTFS/FAT file identity used to verify an item has not been swapped before Rename/Undo.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileIdentity {
    pub volume_serial: u32,
    pub index_high: u32,
    pub index_low: u32,
}

/// Full on-disk metadata fingerprint used to detect any content modification before destructive Undo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileFingerprint {
    pub identity: FileIdentity,
    pub is_dir: bool,
    pub size: u64,
    pub modified: u64,
}

/// Queries the OS file identity & metadata fingerprint without following reparse points.
pub fn query_file_fingerprint(path: &Path) -> Option<FileFingerprint> {
    let long = to_long_path(path);
    let wide: Vec<u16> = OsStr::new(&long).encode_wide().chain([0]).collect();
    unsafe {
        let h = CreateFileW(
            PCWSTR(wide.as_ptr()),
            0, // metadata-only query, requires no read/write access
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
        .ok()?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        let ok = GetFileInformationByHandle(h, &mut info).is_ok();
        let _ = CloseHandle(h);
        if !ok {
            return None;
        }
        let is_dir = (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
        let size = if is_dir {
            0
        } else {
            ((info.nFileSizeHigh as u64) << 32) | (info.nFileSizeLow as u64)
        };
        let modified = ((info.ftLastWriteTime.dwHighDateTime as u64) << 32)
            | (info.ftLastWriteTime.dwLowDateTime as u64);
        Some(FileFingerprint {
            identity: FileIdentity {
                volume_serial: info.dwVolumeSerialNumber,
                index_high: info.nFileIndexHigh,
                index_low: info.nFileIndexLow,
            },
            is_dir,
            size,
            modified,
        })
    }
}

/// Queries the OS file identity of a file or folder without following reparse points.
pub fn query_file_identity(path: &Path) -> Option<FileIdentity> {
    query_file_fingerprint(path).map(|f| f.identity)
}

/// Queries the resolved OS file identity by FOLLOWING reparse points (junctions/symlinks),
/// used to detect when a destination path aliases or descends into a source directory (fixes E8).
pub fn query_resolved_file_identity(path: &Path) -> Option<FileIdentity> {
    let long = to_long_path(path);
    let wide: Vec<u16> = OsStr::new(&long).encode_wide().chain([0]).collect();
    unsafe {
        let h = CreateFileW(
            PCWSTR(wide.as_ptr()),
            0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
        .ok()?;
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        let ok = GetFileInformationByHandle(h, &mut info).is_ok();
        let _ = CloseHandle(h);
        if !ok {
            return None;
        }
        Some(FileIdentity {
            volume_serial: info.dwVolumeSerialNumber,
            index_high: info.nFileIndexHigh,
            index_low: info.nFileIndexLow,
        })
    }
}

/// Returns true if `dst_dir` is the same folder as `src` or a descendant of `src`.
/// Compares by resolved OS `FileIdentity` across every ancestor (catching junctions, symlinks,
/// subst drives, and 8.3 short names) and falls back to normalized paths when not on disk (fixes E8).
pub fn is_same_or_descendant(src: &Path, dst_dir: &Path) -> bool {
    if let Some(src_id) = query_resolved_file_identity(src) {
        let mut cur = Some(dst_dir);
        while let Some(anc) = cur {
            if query_resolved_file_identity(anc) == Some(src_id) {
                return true;
            }
            cur = anc.parent();
        }
    }
    let s = normalize_cmp_path(src);
    let d = normalize_cmp_path(dst_dir);
    if s.is_empty() || d.is_empty() {
        return false;
    }
    if s == d {
        return true;
    }
    let prefix = if s.ends_with('\\') { s } else { format!("{s}\\") };
    d.starts_with(&prefix)
}

fn normalize_cmp_path(p: &Path) -> String {
    let clean = strip_verbatim_prefix(p).replace('/', "\\");
    let trimmed = clean.trim_end_matches('\\');
    if trimmed.len() == 2 && trimmed.ends_with(':') {
        format!("{}\\", trimmed.to_ascii_lowercase())
    } else {
        trimmed.to_ascii_lowercase()
    }
}

/// True when a path is long enough that Win32 Shell COM (`IShellItem`) should be bypassed
/// in favor of our safe extended-length `\\?\` implementation.
fn is_long_fs_path(path: &Path) -> bool {
    strip_verbatim_prefix(path).len() >= 248
}

/// Result of a file operation, carrying an exact verified `UndoAction` ONLY when unambiguous.
#[derive(Clone, Debug, Default)]
pub struct OpOutcome {
    pub undo: Option<UndoAction>,
    pub aborted: bool,
}

#[derive(Default)]
struct SinkRecords {
    copied: Vec<(Option<FileIdentity>, PathBuf, Option<FileIdentity>)>,
    moved: Vec<(PathBuf, PathBuf, Option<FileIdentity>)>,
    renamed: Vec<(PathBuf, String, Option<FileIdentity>)>,
    created: Vec<(PathBuf, Option<FileIdentity>)>,
    recycled: Vec<RecycledRecord>,
    pre_existing_targets: std::collections::HashSet<String>,
    ambiguous: bool,
}

fn is_clean_op_hr(hr: HRESULT) -> bool {
    hr == S_OK || hr == COPYENGINE_S_DONT_PROCESS_CHILDREN || hr == COPYENGINE_S_KEEP_BOTH
}

/// True when `IFileOperation` or `IContextMenu::InvokeCommand` ended because the user cancelled.
fn is_cancelled_hr(hr: HRESULT) -> bool {
    const COPYENGINE_E_USER_CANCELLED: i32 = 0x8027_0000u32 as i32;
    const HRESULT_ERROR_CANCELLED: i32 = 0x8007_04C7u32 as i32;
    hr.0 == COPYENGINE_E_USER_CANCELLED || hr.0 == HRESULT_ERROR_CANCELLED
}

#[derive(Clone, Debug)]
pub struct RecycledRecord {
    pub bin_parsing_name: String,
    pub original_path: PathBuf,
}

#[implement(IFileOperationProgressSink)]
struct ProgressTracker {
    records: Arc<Mutex<SinkRecords>>,
}

unsafe fn shell_item_fs_path(item: &IShellItem) -> Option<PathBuf> {
    let pw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
    let s = pw.to_string().ok();
    CoTaskMemFree(Some(pw.0.cast()));
    s.map(PathBuf::from)
}

unsafe fn shell_item_parsing_name(item: &IShellItem) -> Option<String> {
    let pw = item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING).ok()?;
    let s = pw.to_string().ok();
    CoTaskMemFree(Some(pw.0.cast()));
    s
}

#[allow(non_snake_case)]
impl IFileOperationProgressSink_Impl for ProgressTracker_Impl {
    fn StartOperations(&self) -> windows::core::Result<()> { Ok(()) }
    fn FinishOperations(&self, _hr: HRESULT) -> windows::core::Result<()> { Ok(()) }
    fn PreRenameItem(&self, _flags: u32, _item: Ref<IShellItem>, _new_name: &PCWSTR) -> windows::core::Result<()> { Ok(()) }
    fn PostRenameItem(
        &self,
        _flags: u32,
        item: Ref<IShellItem>,
        new_name: &PCWSTR,
        hr_rename: HRESULT,
        newly_created: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        let mut rec = self.records.lock().unwrap();
        if !is_clean_op_hr(hr_rename) {
            rec.ambiguous = true;
            return Ok(());
        }
        unsafe {
            let old_path = item.as_ref().and_then(|i| shell_item_fs_path(i));
            let old_name = old_path
                .as_ref()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
            let new_path = newly_created
                .as_ref()
                .and_then(|i| shell_item_fs_path(i))
                .or_else(|| {
                    let nn = new_name.to_string().ok()?;
                    let parent = old_path.as_ref()?.parent()?;
                    Some(parent.join(nn))
                });
            if let (Some(old), Some(np)) = (old_name, new_path) {
                let id = query_file_identity(&np);
                rec.renamed.push((np, old, id));
            } else {
                rec.ambiguous = true;
            }
        }
        Ok(())
    }

    fn PreMoveItem(
        &self,
        _flags: u32,
        item: Ref<IShellItem>,
        dest_folder: Ref<IShellItem>,
        new_name: &PCWSTR,
    ) -> windows::core::Result<()> {
        unsafe {
            if let Some(df) = dest_folder.as_ref().and_then(|d| shell_item_fs_path(d)) {
                let name = new_name
                    .to_string()
                    .ok()
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        item.as_ref()
                            .and_then(|i| shell_item_fs_path(i))
                            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                    });
                if let Some(n) = name {
                    let candidate = df.join(n);
                    if to_long_path(&candidate).exists() {
                        self.records.lock().unwrap().pre_existing_targets.insert(normalize_cmp_path(&candidate));
                    }
                }
            }
        }
        Ok(())
    }

    fn PostMoveItem(
        &self,
        _flags: u32,
        item: Ref<IShellItem>,
        _dest_folder: Ref<IShellItem>,
        _new_name: &PCWSTR,
        hr_move: HRESULT,
        newly_created: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        let mut rec = self.records.lock().unwrap();
        if !is_clean_op_hr(hr_move) {
            rec.ambiguous = true;
            return Ok(());
        }
        unsafe {
            let orig_parent = item
                .as_ref()
                .and_then(|i| shell_item_fs_path(i))
                .and_then(|p| p.parent().map(Path::to_path_buf));
            let new_path = newly_created.as_ref().and_then(|i| shell_item_fs_path(i));
            if let (Some(parent), Some(np)) = (orig_parent, new_path) {
                if rec.pre_existing_targets.contains(&normalize_cmp_path(&np)) {
                    rec.ambiguous = true;
                    return Ok(());
                }
                let id = query_file_identity(&np);
                rec.moved.push((np, parent, id));
            } else {
                rec.ambiguous = true;
            }
        }
        Ok(())
    }

    fn PreCopyItem(
        &self,
        _flags: u32,
        item: Ref<IShellItem>,
        dest_folder: Ref<IShellItem>,
        new_name: &PCWSTR,
    ) -> windows::core::Result<()> {
        unsafe {
            if let Some(df) = dest_folder.as_ref().and_then(|d| shell_item_fs_path(d)) {
                let name = new_name
                    .to_string()
                    .ok()
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        item.as_ref()
                            .and_then(|i| shell_item_fs_path(i))
                            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
                    });
                if let Some(n) = name {
                    let candidate = df.join(n);
                    if to_long_path(&candidate).exists() {
                        self.records.lock().unwrap().pre_existing_targets.insert(normalize_cmp_path(&candidate));
                    }
                }
            }
        }
        Ok(())
    }

    fn PostCopyItem(
        &self,
        _flags: u32,
        item: Ref<IShellItem>,
        _dest_folder: Ref<IShellItem>,
        _new_name: &PCWSTR,
        hr_copy: HRESULT,
        newly_created: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        let mut rec = self.records.lock().unwrap();
        if !is_clean_op_hr(hr_copy) {
            rec.ambiguous = true;
            return Ok(());
        }
        unsafe {
            let src_path = item.as_ref().and_then(|i| shell_item_fs_path(i));
            let dst_path = newly_created.as_ref().and_then(|i| shell_item_fs_path(i));
            if let Some(dp) = dst_path {
                // Reject overwrite/merge onto pre-existing path OR collision with original source!
                if rec.pre_existing_targets.contains(&normalize_cmp_path(&dp)) {
                    rec.ambiguous = true;
                    return Ok(());
                }
                if let Some(ref sp) = src_path {
                    if normalize_cmp_path(sp) == normalize_cmp_path(&dp) {
                        rec.ambiguous = true;
                        return Ok(());
                    }
                }
                let src_id = src_path.as_deref().and_then(query_file_identity);
                let dst_id = query_file_identity(&dp);
                if src_id.is_some() && src_id == dst_id {
                    rec.ambiguous = true;
                    return Ok(());
                }
                rec.copied.push((src_id, dp, dst_id));
            } else {
                rec.ambiguous = true;
            }
        }
        Ok(())
    }

    fn PreDeleteItem(&self, _flags: u32, _item: Ref<IShellItem>) -> windows::core::Result<()> { Ok(()) }

    fn PostDeleteItem(
        &self,
        _flags: u32,
        item: Ref<IShellItem>,
        hr_delete: HRESULT,
        newly_created: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        let mut rec = self.records.lock().unwrap();
        if !is_clean_op_hr(hr_delete) {
            rec.ambiguous = true;
            return Ok(());
        }
        unsafe {
            let orig_path = item.as_ref().and_then(|i| shell_item_fs_path(i));
            let bin_parsing = newly_created.as_ref().and_then(|i| shell_item_parsing_name(i));
            if let (Some(op), Some(bp)) = (orig_path, bin_parsing) {
                rec.recycled.push(RecycledRecord {
                    bin_parsing_name: bp,
                    original_path: op,
                });
            }
        }
        Ok(())
    }

    fn PreNewItem(&self, _flags: u32, _dest_folder: Ref<IShellItem>, _new_name: &PCWSTR) -> windows::core::Result<()> { Ok(()) }

    fn PostNewItem(
        &self,
        _flags: u32,
        _dest_folder: Ref<IShellItem>,
        _new_name: &PCWSTR,
        _template: &PCWSTR,
        _file_attrs: u32,
        hr_new: HRESULT,
        new_item: Ref<IShellItem>,
    ) -> windows::core::Result<()> {
        let mut rec = self.records.lock().unwrap();
        if !is_clean_op_hr(hr_new) {
            rec.ambiguous = true;
            return Ok(());
        }
        unsafe {
            if let Some(np) = new_item.as_ref().and_then(|i| shell_item_fs_path(i)) {
                let id = query_file_identity(&np);
                rec.created.push((np, id));
            } else {
                rec.ambiguous = true;
            }
        }
        Ok(())
    }

    fn UpdateProgress(&self, _work_total: u32, _work_sofar: u32) -> windows::core::Result<()> { Ok(()) }
    fn ResetTimer(&self) -> windows::core::Result<()> { Ok(()) }
    fn PauseTimer(&self) -> windows::core::Result<()> { Ok(()) }
    fn ResumeTimer(&self) -> windows::core::Result<()> { Ok(()) }
}

fn create_shell_item(path_or_parsing: &str) -> windows::core::Result<IShellItem> {
    unsafe { SHCreateItemFromParsingName(&HSTRING::from(path_or_parsing), None) }
}

fn create_file_op(
    opts: OpOptions,
    extra_flags: FILEOPERATION_FLAGS,
) -> windows::core::Result<(IFileOperation, Arc<Mutex<SinkRecords>>, u32)> {
    unsafe {
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
        if let Some(hwnd) = opts.hwnd {
            if !hwnd.0.is_null() {
                let _ = op.SetOwnerWindow(hwnd);
            }
        }
        let mut flags = extra_flags;
        if opts.silent {
            flags |= FOF_SILENT | FOF_NOCONFIRMATION | FOF_NOERRORUI;
        }
        op.SetOperationFlags(flags)?;
        let records = Arc::new(Mutex::new(SinkRecords::default()));
        let sink: IFileOperationProgressSink = ProgressTracker { records: records.clone() }.into();
        let cookie = op.Advise(&sink)?;
        Ok((op, records, cookie))
    }
}

/// Copies one or more filesystem paths or shell parsing names into `dest_dir` via `IFileOperation`.
/// Records REAL destination paths & identities via `IFileOperationProgressSink` (fixes #14, #18).
pub fn copy_items(sources: &[String], dest_dir: &Path, opts: OpOptions) -> Result<OpOutcome, String> {
    if sources.is_empty() {
        return Ok(OpOutcome::default());
    }
    for src in sources {
        let sp = Path::new(src);
        if is_dir_not_reparse(sp) && is_same_or_descendant(sp, dest_dir) {
            // Allow copying a folder into its own parent (creates "Folder - Copy"), but NEVER into itself or a child.
            if normalize_cmp_path(sp) == normalize_cmp_path(dest_dir)
                || is_same_or_descendant(sp, dest_dir)
            {
                return Err(format!("Cannot copy \"{}\" into itself or a subfolder.", src));
            }
        }
    }

    // Long-path (>248 chars) pure-filesystem route BEFORE calling IFileOperation (never retries cancelled ops).
    let needs_long = is_long_fs_path(dest_dir)
        || sources.iter().any(|s| {
            let sp = Path::new(s);
            is_long_fs_path(sp)
                || sp.file_name().map(|n| is_long_fs_path(&dest_dir.join(n))).unwrap_or(false)
        });
    if needs_long && sources.iter().all(|s| to_long_path(Path::new(s)).exists()) {
        let mut created = Vec::new();
        let mut all_verified = true;
        for src in sources {
            let sp = Path::new(src);
            let same_parent = sp
                .parent()
                .map(|p| normalize_cmp_path(p) == normalize_cmp_path(dest_dir))
                .unwrap_or(false);
            let dst = copy_long_path_safe(sp, dest_dir, same_parent)?;
            let src_id = query_file_identity(sp);
            if let Some(vp) = VerifiedPath::capture_copy(dst, src_id) {
                created.push(vp);
            } else {
                all_verified = false;
            }
        }
        return Ok(OpOutcome {
            undo: if all_verified && created.len() == sources.len() {
                Some(UndoAction::Copy { created })
            } else {
                None
            },
            aborted: false,
        });
    }

    let same_dir = sources.iter().all(|s| {
        Path::new(s)
            .parent()
            .map(|p| normalize_cmp_path(p) == normalize_cmp_path(dest_dir))
            .unwrap_or(false)
    });
    let mut flags = FOF_ALLOWUNDO | FOFX_ADDUNDORECORD;
    if same_dir {
        flags |= FOF_RENAMEONCOLLISION;
    }

    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let res = (|| -> windows::core::Result<OpOutcome> {
            let dst = create_shell_item(&dest_dir.to_string_lossy())?;
            let (op, records, cookie) = create_file_op(opts, flags)?;
            for src in sources {
                let item = create_shell_item(src)?;
                op.CopyItem(&item, &dst, PCWSTR::null(), None)?;
            }
            let perf = op.PerformOperations();
            let aborted = op.GetAnyOperationsAborted().map(|b| b.as_bool()).unwrap_or(true);
            let _ = op.Unadvise(cookie);
            if let Err(e) = perf {
                if aborted || is_cancelled_hr(e.code()) {
                    return Ok(OpOutcome { undo: None, aborted: true });
                }
                return Err(e);
            }

            let rec = records.lock().unwrap();
            let undo = if !aborted && !rec.ambiguous && rec.copied.len() == sources.len() {
                let verified: Option<Vec<VerifiedPath>> = rec
                    .copied
                    .iter()
                    .map(|(src_id, p, _)| VerifiedPath::capture_copy(p.clone(), *src_id))
                    .collect();
                verified.map(|created| UndoAction::Copy { created })
            } else {
                None
            };
            Ok(OpOutcome { undo, aborted })
        })();
        CoUninitialize();
        res.map_err(|e| format!("Copy failed: {e}"))
    }
}

/// Copies or moves an `IShellItemArray` (e.g. pasted from a Shell `IDataObject`, including `.zip` or MTP devices!).
pub fn paste_shell_array(
    arr: &IShellItemArray,
    dest_dir: &Path,
    is_move: bool,
    opts: OpOptions,
) -> Result<OpOutcome, String> {
    unsafe {
        let count = arr.GetCount().unwrap_or(0) as usize;
        if count == 0 {
            return Ok(OpOutcome::default());
        }
        // Check if all items share dest_dir as parent for same-folder Copy collision renaming.
        let mut same_dir = !is_move;
        for i in 0..count {
            if let Ok(item) = arr.GetItemAt(i as u32) {
                if let Some(sp) = shell_item_fs_path(&item) {
                    if is_dir_not_reparse(&sp) && is_same_or_descendant(&sp, dest_dir) {
                        return Err(format!("Cannot {} \"{}\" into itself.", if is_move { "move" } else { "copy" }, sp.display()));
                    }
                    let par_same = sp
                        .parent()
                        .map(|p| normalize_cmp_path(p) == normalize_cmp_path(dest_dir))
                        .unwrap_or(false);
                    if !par_same {
                        same_dir = false;
                    }
                } else {
                    same_dir = false;
                }
            }
        }

        let mut flags = FOF_ALLOWUNDO | FOFX_ADDUNDORECORD;
        if same_dir && !is_move {
            flags |= FOF_RENAMEONCOLLISION;
        }
        let dst = create_shell_item(&dest_dir.to_string_lossy()).map_err(|e| format!("{e}"))?;
        let (op, records, cookie) = create_file_op(opts, flags).map_err(|e| format!("{e}"))?;
        let unknown: windows::core::IUnknown = arr.cast().map_err(|e| format!("{e}"))?;
        if is_move {
            op.MoveItems(&unknown, &dst).map_err(|e| format!("{e}"))?;
        } else {
            op.CopyItems(&unknown, &dst).map_err(|e| format!("{e}"))?;
        }
        let perf = op.PerformOperations();
        let aborted = op.GetAnyOperationsAborted().map(|b| b.as_bool()).unwrap_or(true);
        let _ = op.Unadvise(cookie);
        if let Err(e) = perf {
            if aborted || is_cancelled_hr(e.code()) {
                return Ok(OpOutcome { undo: None, aborted: true });
            }
            return Err(format!("Paste failed: {e}"));
        }

        let rec = records.lock().unwrap();
        let undo = if !aborted && !rec.ambiguous {
            if is_move && rec.moved.len() == count {
                let verified: Option<Vec<(VerifiedPath, PathBuf)>> = rec
                    .moved
                    .iter()
                    .map(|(cur, orig_parent, _)| {
                        VerifiedPath::capture_identity_only(cur.clone()).map(|vp| (vp, orig_parent.clone()))
                    })
                    .collect();
                verified.map(|items| UndoAction::Move { items })
            } else if !is_move && rec.copied.len() == count {
                let verified: Option<Vec<VerifiedPath>> = rec
                    .copied
                    .iter()
                    .map(|(src_id, p, _)| VerifiedPath::capture_copy(p.clone(), *src_id))
                    .collect();
                verified.map(|created| UndoAction::Copy { created })
            } else {
                None
            }
        } else {
            None
        };
        Ok(OpOutcome { undo, aborted })
    }
}

/// Moves one or more filesystem paths or shell items into `dest_dir` via `IFileOperation`.
pub fn move_items(sources: &[String], dest_dir: &Path, opts: OpOptions) -> Result<OpOutcome, String> {
    if sources.is_empty() {
        return Ok(OpOutcome::default());
    }
    for src in sources {
        let sp = Path::new(src);
        if is_dir_not_reparse(sp) && is_same_or_descendant(sp, dest_dir) {
            return Err(format!("Cannot move \"{}\" into itself or a subfolder.", src));
        }
    }

    let needs_long = is_long_fs_path(dest_dir)
        || sources.iter().any(|s| {
            let sp = Path::new(s);
            is_long_fs_path(sp)
                || sp.file_name().map(|n| is_long_fs_path(&dest_dir.join(n))).unwrap_or(false)
        });
    if needs_long && sources.iter().all(|s| to_long_path(Path::new(s)).exists()) {
        let mut moved = Vec::new();
        for src in sources {
            let sp = Path::new(src);
            let Some(name) = sp.file_name() else { continue };
            let orig_parent = sp.parent().map(Path::to_path_buf).unwrap_or_default();
            let dst = dest_dir.join(name);
            if to_long_path(&dst).exists() {
                return Err(format!("Destination already exists: {}", dst.display()));
            }
            move_long_path_safe(sp, &dst)?;
            if let Some(vp) = VerifiedPath::capture_identity_only(dst) {
                moved.push((vp, orig_parent));
            }
        }
        return Ok(OpOutcome {
            undo: if moved.len() == sources.len() {
                Some(UndoAction::Move { items: moved })
            } else {
                None
            },
            aborted: false,
        });
    }

    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let res = (|| -> windows::core::Result<OpOutcome> {
            let dst = create_shell_item(&dest_dir.to_string_lossy())?;
            let (op, records, cookie) = create_file_op(opts, FOF_ALLOWUNDO | FOFX_ADDUNDORECORD)?;
            for src in sources {
                let item = create_shell_item(src)?;
                op.MoveItem(&item, &dst, PCWSTR::null(), None)?;
            }
            let perf = op.PerformOperations();
            let aborted = op.GetAnyOperationsAborted().map(|b| b.as_bool()).unwrap_or(true);
            let _ = op.Unadvise(cookie);
            if let Err(e) = perf {
                if aborted || is_cancelled_hr(e.code()) {
                    return Ok(OpOutcome { undo: None, aborted: true });
                }
                return Err(e);
            }

            let rec = records.lock().unwrap();
            let undo = if !aborted && !rec.ambiguous && rec.moved.len() == sources.len() {
                let verified: Option<Vec<(VerifiedPath, PathBuf)>> = rec
                    .moved
                    .iter()
                    .map(|(cur, orig_parent, _)| {
                        VerifiedPath::capture_identity_only(cur.clone()).map(|vp| (vp, orig_parent.clone()))
                    })
                    .collect();
                verified.map(|items| UndoAction::Move { items })
            } else {
                None
            };
            Ok(OpOutcome { undo, aborted })
        })();
        CoUninitialize();
        res.map_err(|e| format!("Move failed: {e}"))
    }
}

/// Renames a file or folder ONLY if its on-disk `FileIdentity` still matches `expected_identity` (fixes E1).
pub fn rename_item_verified(
    source: &Path,
    expected_identity: Option<FileIdentity>,
    new_name: &str,
    opts: OpOptions,
) -> Result<(PathBuf, Option<UndoAction>), String> {
    let Some(expected) = expected_identity else {
        return Err("Rename refused: original file identity could not be verified.".to_string());
    };
    let current = query_file_identity(source);
    if current != Some(expected) {
        return Err("Rename refused: file was replaced or removed before commit.".to_string());
    }
    rename_item(source, new_name, opts)
}

/// Renames a file or folder via `IFileOperation::RenameItem` (never silently overwrites).
pub fn rename_item(source: &Path, new_name: &str, opts: OpOptions) -> Result<(PathBuf, Option<UndoAction>), String> {
    let (p, undo, _aborted) = rename_item_with_abort(source, new_name, opts)?;
    Ok((p, undo))
}

fn rename_item_with_abort(
    source: &Path,
    new_name: &str,
    opts: OpOptions,
) -> Result<(PathBuf, Option<UndoAction>, bool), String> {
    let trimmed = new_name.trim();
    if trimmed.is_empty()
        || trimmed.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|'])
        || trimmed == "."
        || trimmed == ".."
    {
        return Err("File name contains invalid characters.".to_string());
    }
    let old_name = source
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let new_path = source
        .parent()
        .map(|p| p.join(trimmed))
        .unwrap_or_else(|| PathBuf::from(trimmed));

    if is_long_fs_path(source) || is_long_fs_path(&new_path) {
        let same_ci = normalize_cmp_path(source) == normalize_cmp_path(&new_path);
        if !same_ci && to_long_path(&new_path).exists() {
            return Err("A file or folder with that name already exists.".to_string());
        }
        move_long_path_safe(source, &new_path)?;
        let undo = VerifiedPath::capture_identity_only(new_path.clone())
            .map(|target| UndoAction::Rename { target, old_name });
        return Ok((new_path, undo, false));
    }

    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let res = (|| -> windows::core::Result<(PathBuf, Option<UndoAction>, bool)> {
            let item = create_shell_item(&source.to_string_lossy())?;
            let (op, records, cookie) = create_file_op(opts, FOF_ALLOWUNDO | FOFX_ADDUNDORECORD)?;
            op.RenameItem(&item, &HSTRING::from(trimmed), None)?;
            let perf = op.PerformOperations();
            let aborted = op.GetAnyOperationsAborted().map(|b| b.as_bool()).unwrap_or(true);
            let _ = op.Unadvise(cookie);
            if let Err(e) = perf {
                if aborted || is_cancelled_hr(e.code()) {
                    return Ok((source.to_path_buf(), None, true));
                }
                return Err(e);
            }

            let rec = records.lock().unwrap();
            if !aborted && !rec.ambiguous && rec.renamed.len() == 1 {
                let (actual_path, recorded_old, _) = &rec.renamed[0];
                let undo = VerifiedPath::capture_identity_only(actual_path.clone()).map(|target| {
                    UndoAction::Rename {
                        target,
                        old_name: recorded_old.clone(),
                    }
                });
                Ok((actual_path.clone(), undo, false))
            } else {
                Ok((new_path, None, aborted))
            }
        })();
        CoUninitialize();
        res.map_err(|e| format!("Rename failed: {e}"))
    }
}

/// Asks explicit user confirmation before permanently deleting files (Shift+Delete).
pub fn confirm_permanent_delete(hwnd: HWND, count: usize, first_name: &str) -> bool {
    let prompt = if count == 1 {
        format!(
            "Are you sure you want to permanently delete \"{first_name}\"?\n\nThis item cannot be recovered from the Recycle Bin."
        )
    } else {
        format!(
            "Are you sure you want to permanently delete these {count} items?\n\nThese items cannot be recovered from the Recycle Bin."
        )
    };
    let text = HSTRING::from(prompt);
    let title = w!("Delete Permanently");
    unsafe {
        MessageBoxW(
            Some(hwnd),
            &text,
            title,
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2,
        ) == IDYES
    }
}

/// Deletes items via `IFileOperation`.
/// - When `permanent == false`: sends to Recycle Bin (`FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE`) and
///   captures Recycle Bin item parsing names so `Ctrl+Z` can restore them!
/// - When `permanent == true`: deletes permanently (caller MUST confirm with user first!).
pub fn delete_items(sources: &[String], permanent: bool, opts: OpOptions) -> Result<OpOutcome, String> {
    if sources.is_empty() {
        return Ok(OpOutcome::default());
    }

    if permanent && sources.iter().any(|s| is_long_fs_path(Path::new(s))) {
        for src in sources {
            let p = to_long_path(Path::new(src));
            if !p.exists() {
                continue;
            }
            if is_reparse_point(&p) || p.is_file() {
                std::fs::remove_file(&p)
                    .or_else(|_| std::fs::remove_dir(&p))
                    .map_err(|e| format!("Delete failed: {e}"))?;
            } else if p.is_dir() {
                remove_dir_no_follow(&p)?;
            }
        }
        return Ok(OpOutcome { undo: None, aborted: false });
    }

    let flags = if permanent {
        FILEOPERATION_FLAGS(0)
    } else {
        FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE | FOFX_ADDUNDORECORD
    };

    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let res = (|| -> windows::core::Result<OpOutcome> {
            let (op, records, cookie) = create_file_op(opts, flags)?;
            for src in sources {
                let item = create_shell_item(src)?;
                op.DeleteItem(&item, None)?;
            }
            let perf = op.PerformOperations();
            let aborted = op.GetAnyOperationsAborted().map(|b| b.as_bool()).unwrap_or(true);
            let _ = op.Unadvise(cookie);
            if let Err(e) = perf {
                if aborted || is_cancelled_hr(e.code()) {
                    return Ok(OpOutcome { undo: None, aborted: true });
                }
                return Err(e);
            }

            let rec = records.lock().unwrap();
            let undo = if !permanent && !aborted && !rec.ambiguous && !rec.recycled.is_empty() {
                Some(UndoAction::Recycle { items: rec.recycled.clone() })
            } else {
                None
            };
            Ok(OpOutcome { undo, aborted })
        })();
        CoUninitialize();
        res.map_err(|e| format!("Delete failed: {e}"))
    }
}

/// Finds a unique child name (`New folder`, `New folder (2)`, ...) in `parent`.
pub fn unique_child_name(parent: &Path, base: &str, ext: Option<&str>) -> String {
    let make = |n: usize| match (n, ext) {
        (0, Some(e)) => format!("{base}.{e}"),
        (0, None) => base.to_string(),
        (k, Some(e)) => format!("{base} ({k}).{e}"),
        (k, None) => format!("{base} ({k})"),
    };
    let mut n = 0usize;
    loop {
        let candidate = make(n);
        if !to_long_path(&parent.join(&candidate)).exists() {
            return candidate;
        }
        n += 1;
        if n == 1 {
            n = 2;
        }
    }
}

/// Creates a new folder in `parent` via `IFileOperation::NewItem` (or non-overwriting long-path mkdir).
pub fn create_folder(parent: &Path, base_name: &str, opts: OpOptions) -> Result<(PathBuf, Option<UndoAction>), String> {
    let name = unique_child_name(parent, base_name, None);
    let created = parent.join(&name);

    if is_long_fs_path(&created) {
        std::fs::create_dir(to_long_path(&created))
            .map_err(|e| format!("Create folder failed: {e}"))?;
        let undo = VerifiedPath::capture_created(created.clone())
            .map(|target| UndoAction::Create { target });
        return Ok((created, undo));
    }

    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let res = (|| -> windows::core::Result<(PathBuf, Option<UndoAction>)> {
            let dst = create_shell_item(&parent.to_string_lossy())?;
            let (op, records, cookie) = create_file_op(opts, FOF_ALLOWUNDO | FOFX_ADDUNDORECORD)?;
            op.NewItem(
                &dst,
                FILE_ATTRIBUTE_DIRECTORY.0,
                &HSTRING::from(name.as_str()),
                PCWSTR::null(),
                None,
            )?;
            let perf = op.PerformOperations();
            let aborted = op.GetAnyOperationsAborted().map(|b| b.as_bool()).unwrap_or(true);
            let _ = op.Unadvise(cookie);
            perf?;

            let rec = records.lock().unwrap();
            let actual = rec
                .created
                .first()
                .map(|(p, _)| p.clone())
                .unwrap_or_else(|| created.clone());
            let undo = if !aborted && !rec.ambiguous {
                VerifiedPath::capture_created(actual.clone()).map(|target| UndoAction::Create { target })
            } else {
                None
            };
            Ok((actual, undo))
        })();
        CoUninitialize();
        res.map_err(|e| format!("Create folder failed: {e}"))
    }
}

/// Creates a new empty file exclusively (never truncates an existing file! Fixes #18).
pub fn create_file(
    parent: &Path,
    base_name: &str,
    ext: Option<&str>,
    opts: OpOptions,
) -> Result<(PathBuf, Option<UndoAction>), String> {
    let name = unique_child_name(parent, base_name, ext);
    let created = parent.join(&name);

    if is_long_fs_path(&created) {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(to_long_path(&created))
            .map_err(|e| format!("Create file failed: {e}"))?;
        let undo = VerifiedPath::capture_created(created.clone())
            .map(|target| UndoAction::Create { target });
        return Ok((created, undo));
    }

    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let res = (|| -> windows::core::Result<(PathBuf, Option<UndoAction>)> {
            let dst = create_shell_item(&parent.to_string_lossy())?;
            let (op, records, cookie) = create_file_op(opts, FOF_ALLOWUNDO | FOFX_ADDUNDORECORD)?;
            op.NewItem(&dst, 0, &HSTRING::from(name.as_str()), PCWSTR::null(), None)?;
            let perf = op.PerformOperations();
            let aborted = op.GetAnyOperationsAborted().map(|b| b.as_bool()).unwrap_or(true);
            let _ = op.Unadvise(cookie);
            perf?;

            let rec = records.lock().unwrap();
            let actual = rec
                .created
                .first()
                .map(|(p, _)| p.clone())
                .unwrap_or_else(|| created.clone());
            let undo = if !aborted && !rec.ambiguous {
                VerifiedPath::capture_created(actual.clone()).map(|target| UndoAction::Create { target })
            } else {
                None
            };
            Ok((actual, undo))
        })();
        CoUninitialize();
        res.map_err(|e| format!("Create file failed: {e}"))
    }
}

/// Restores items from the Windows Recycle Bin by invoking the shell `"undelete"` verb.
pub fn restore_from_recycle_bin(hwnd: HWND, parsing_names: &[String]) -> Result<(), String> {
    restore_from_recycle_bin_checked(hwnd, parsing_names).map(|_| ())
}

fn restore_from_recycle_bin_checked(hwnd: HWND, parsing_names: &[String]) -> Result<bool, String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let res = (|| -> windows::core::Result<bool> {
            for p in parsing_names {
                let item = create_shell_item(p)?;
                let menu: IContextMenu = item.BindToHandler(None, &BHID_SFUIObject)?;
                let verb = b"undelete\0";
                let ici = CMINVOKECOMMANDINFO {
                    cbSize: size_of::<CMINVOKECOMMANDINFO>() as u32,
                    hwnd,
                    lpVerb: PCSTR(verb.as_ptr()),
                    nShow: SW_SHOWNORMAL.0,
                    ..Default::default()
                };
                if let Err(e) = menu.InvokeCommand(&ici) {
                    if is_cancelled_hr(e.code()) {
                        return Ok(true);
                    }
                    return Err(e);
                }
            }
            Ok(false)
        })();
        CoUninitialize();
        res.map_err(|e| format!("Restore failed: {e}"))
    }
}

/// Empties the Windows Recycle Bin using Windows' native confirmation UI (never silent).
pub fn empty_recycle_bin(hwnd: HWND) -> Result<(), String> {
    unsafe {
        SHEmptyRecycleBinW(Some(hwnd), PCWSTR::null(), 0)
            .map_err(|e| format!("Empty Recycle Bin failed: {e}"))
    }
}

/// Launches a file or virtual shell item with its default Windows handler.
pub fn launch_item(hwnd: HWND, entry: &FileEntry) {
    unsafe {
        if !entry.path.as_os_str().is_empty() && !entry.is_virtual {
            let file = HSTRING::from(entry.path.as_os_str());
            let dir = entry
                .path
                .parent()
                .map(|p| HSTRING::from(p.as_os_str()))
                .unwrap_or_default();
            let mut sei = SHELLEXECUTEINFOW {
                cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
                hwnd,
                lpFile: PCWSTR(file.as_ptr()),
                lpDirectory: if dir.is_empty() { PCWSTR::null() } else { PCWSTR(dir.as_ptr()) },
                nShow: SW_SHOWNORMAL.0,
                ..Default::default()
            };
            let _ = ShellExecuteExW(&mut sei);
        } else if !entry.parsing_name.is_empty() {
            let mut pidl = std::ptr::null_mut();
            if SHParseDisplayName(&HSTRING::from(entry.parsing_name.as_str()), None, &mut pidl, 0, None)
                .is_ok()
                && !pidl.is_null()
            {
                let mut sei = SHELLEXECUTEINFOW {
                    cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
                    fMask: SEE_MASK_IDLIST,
                    hwnd,
                    lpIDList: pidl.cast(),
                    nShow: SW_SHOWNORMAL.0,
                    ..Default::default()
                };
                let _ = ShellExecuteExW(&mut sei);
                CoTaskMemFree(Some(pidl.cast()));
            }
        }
    }
}

/// Opens the native Windows Properties sheet for a file, folder, drive, or shell item.
pub fn open_properties(hwnd: HWND, target: &str) {
    unsafe {
        let mut pidl = std::ptr::null_mut();
        if SHParseDisplayName(&HSTRING::from(target), None, &mut pidl, 0, None).is_ok()
            && !pidl.is_null()
        {
            let mut sei = SHELLEXECUTEINFOW {
                cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
                fMask: SEE_MASK_INVOKEIDLIST | SEE_MASK_IDLIST,
                hwnd,
                lpVerb: w!("properties"),
                lpIDList: pidl.cast(),
                nShow: SW_SHOWNORMAL.0,
                ..Default::default()
            };
            let _ = ShellExecuteExW(&mut sei);
            CoTaskMemFree(Some(pidl.cast()));
            return;
        }
        let file = HSTRING::from(target);
        let mut sei = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_INVOKEIDLIST,
            hwnd,
            lpVerb: w!("properties"),
            lpFile: PCWSTR(file.as_ptr()),
            nShow: SW_SHOWNORMAL.0,
            ..Default::default()
        };
        let _ = ShellExecuteExW(&mut sei);
    }
}

/// Opens the native Windows "Open with" dialog for a file.
pub fn open_with(hwnd: HWND, path: &Path) {
    let wide: Vec<u16> = OsStr::new(path).encode_wide().chain([0]).collect();
    let info = OPENASINFO {
        pcszFile: PCWSTR(wide.as_ptr()),
        pcszClass: PCWSTR::null(),
        oaifInFlags: OAIF_ALLOW_REGISTRATION | OAIF_EXEC,
    };
    unsafe {
        let _ = SHOpenWithDialog(Some(hwnd), &info);
    }
}

/// Triggers the native Windows 11 Share sheet via `IDataTransferManagerInterop`.
pub fn share_items(hwnd: HWND, paths: &[PathBuf]) -> bool {
    use windows::ApplicationModel::DataTransfer::DataTransferManager;
    use windows::Foundation::TypedEventHandler;
    use windows::Storage::{IStorageItem, StorageFile, StorageFolder};

    if paths.is_empty() {
        return false;
    }

    let owned_paths: Vec<PathBuf> = paths.to_vec();
    let title = if paths.len() == 1 {
        paths[0]
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Share".to_string())
    } else {
        format!("{} items", paths.len())
    };

    unsafe {
        let Ok(interop) = windows::core::factory::<DataTransferManager, IDataTransferManagerInterop>()
        else {
            return false;
        };
        let Ok(dtm): windows::core::Result<DataTransferManager> = interop.GetForWindow(hwnd) else {
            return false;
        };

        let _ = dtm.DataRequested(&TypedEventHandler::new(
            move |_sender, args: windows::core::Ref<windows::ApplicationModel::DataTransfer::DataRequestedEventArgs>| {
                if let Some(args) = args.as_ref() {
                    if let Ok(req) = args.Request() {
                        if let Ok(data) = req.Data() {
                            if let Ok(props) = data.Properties() {
                                let _ = props.SetTitle(&HSTRING::from(title.as_str()));
                            }
                            let items: Vec<Option<IStorageItem>> = owned_paths
                                .iter()
                                .filter_map(|p| {
                                    let h = HSTRING::from(p.as_os_str());
                                    if p.is_dir() {
                                        StorageFolder::GetFolderFromPathAsync(&h)
                                            .ok()?
                                            .join()
                                            .ok()
                                            .and_then(|f| f.cast::<IStorageItem>().ok())
                                    } else {
                                        StorageFile::GetFileFromPathAsync(&h)
                                            .ok()?
                                            .join()
                                            .ok()
                                            .and_then(|f| f.cast::<IStorageItem>().ok())
                                    }
                                })
                                .map(Some)
                                .collect();
                            if !items.is_empty() {
                                let iterable = windows_collections::IIterable::from(items);
                                let _ = data.SetStorageItemsReadOnly(&iterable);
                            }
                        }
                    }
                }
                Ok(())
            },
        ));

        interop.ShowShareUIForWindow(hwnd).is_ok()
    }
}

// --- Safe extended-length (>248 chars) filesystem helpers (fixes #18) ---

fn is_reparse_point(path: &Path) -> bool {
    std::fs::symlink_metadata(to_long_path(path))
        .map(|m| (m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0)
        .unwrap_or(false)
}

fn is_dir_not_reparse(path: &Path) -> bool {
    std::fs::symlink_metadata(to_long_path(path))
        .map(|m| m.is_dir() && (m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0) == 0)
        .unwrap_or(false)
}

fn copy_long_path_safe(src: &Path, dest_dir: &Path, rename_on_collision: bool) -> Result<PathBuf, String> {
    if is_reparse_point(src) {
        return Err("Refusing to follow symbolic link or junction in long-path copy.".to_string());
    }
    let Some(name_os) = src.file_name() else {
        return Err("Invalid source path".to_string());
    };
    let name_str = name_os.to_string_lossy();
    let dst_name = if rename_on_collision && to_long_path(&dest_dir.join(name_os)).exists() {
        let p = Path::new(name_str.as_ref());
        let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| name_str.to_string());
        let ext = p.extension().map(|e| e.to_string_lossy().into_owned());
        unique_child_name(dest_dir, &format!("{stem} - Copy"), ext.as_deref())
    } else {
        name_str.into_owned()
    };

    let dst = dest_dir.join(&dst_name);
    let src_long = to_long_path(src);
    let dst_long = to_long_path(&dst);

    if dst_long.exists() {
        return Err(format!("Destination already exists: {}", dst.display()));
    }

    let meta = std::fs::symlink_metadata(&src_long).map_err(|e| format!("Copy failed: {e}"))?;
    if meta.is_dir() {
        if is_same_or_descendant(src, dest_dir) {
            return Err("Cannot copy a folder into itself.".to_string());
        }
        std::fs::create_dir(&dst_long).map_err(|e| format!("Create dir failed: {e}"))?;
        let rd = std::fs::read_dir(&src_long).map_err(|e| format!("Read dir failed: {e}"))?;
        for entry in rd {
            let entry = entry.map_err(|e| format!("Read dir entry failed: {e}"))?;
            let child = entry.path();
            if is_reparse_point(&child) {
                // Report skipped reparse-point child as an explicit failure instead of silently omitting it (fixes E8).
                return Err(format!(
                    "Long-path copy refused: skipped symbolic link or junction \"{}\".",
                    child.display()
                ));
            }
            copy_long_path_safe(&child, &dst, false)?;
        }
    } else {
        let sw: Vec<u16> = OsStr::new(&src_long).encode_wide().chain([0]).collect();
        let dw: Vec<u16> = OsStr::new(&dst_long).encode_wide().chain([0]).collect();
        unsafe {
            CopyFileExW(
                PCWSTR(sw.as_ptr()),
                PCWSTR(dw.as_ptr()),
                None,
                None,
                None,
                COPY_FILE_FAIL_IF_EXISTS,
            )
            .map_err(|e| format!("Copy file failed: {e}"))?;
        }
    }
    Ok(dst)
}

fn move_long_path_safe(src: &Path, dst: &Path) -> Result<(), String> {
    let sw: Vec<u16> = OsStr::new(&to_long_path(src)).encode_wide().chain([0]).collect();
    let dw: Vec<u16> = OsStr::new(&to_long_path(dst)).encode_wide().chain([0]).collect();
    unsafe {
        // MOVEFILE_COPY_ALLOWED without MOVEFILE_REPLACE_EXISTING: never silently overwrites!
        MoveFileExW(PCWSTR(sw.as_ptr()), PCWSTR(dw.as_ptr()), MOVEFILE_COPY_ALLOWED)
            .map_err(|e| format!("Move failed: {e}"))
    }
}

fn remove_dir_no_follow(dir: &Path) -> Result<(), String> {
    let rd = std::fs::read_dir(dir).map_err(|e| format!("Delete failed: {e}"))?;
    for entry in rd {
        let entry = entry.map_err(|e| format!("Delete failed: {e}"))?;
        let p = entry.path();
        let meta = std::fs::symlink_metadata(&p).map_err(|e| format!("Delete failed: {e}"))?;
        if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
            if meta.is_dir() {
                std::fs::remove_dir(&p).map_err(|e| format!("Delete failed: {e}"))?;
            } else {
                std::fs::remove_file(&p).map_err(|e| format!("Delete failed: {e}"))?;
            }
        } else if meta.is_dir() {
            remove_dir_no_follow(&p)?;
        } else {
            std::fs::remove_file(&p).map_err(|e| format!("Delete failed: {e}"))?;
        }
    }
    std::fs::remove_dir(dir).map_err(|e| format!("Delete failed: {e}"))
}

// --- Identity- & content-verified Undo stack (fixes #14, E4 + adds Recycle Bin undo) ---

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContentGuard {
    /// Non-destructive undo (Rename / Move): requires exact FileIdentity match.
    IdentityOnly,
    /// Newly created folder: must still have exact FileIdentity AND zero entries.
    EmptyDir,
    /// Newly created or copied file: must still have exact FileIdentity, size, and modified time.
    UnmodifiedFile { size: u64, modified: u64 },
    /// Copied folder: must still have exact FileIdentity AND identical recursive contents.
    UnmodifiedDir { snapshot: Vec<(String, FileFingerprint)> },
}

#[derive(Clone, Debug)]
pub struct VerifiedPath {
    pub path: PathBuf,
    pub identity: Option<FileIdentity>,
    /// For copies: if current target has the same identity as the original source, NEVER undo!
    pub forbidden_identity: Option<FileIdentity>,
    pub guard: ContentGuard,
}

fn snapshot_dir_fingerprints(root: &Path, limit: usize) -> Option<Vec<(String, FileFingerprint)>> {
    let mut out = Vec::new();
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, rel_prefix)) = stack.pop() {
        let rd = std::fs::read_dir(to_long_path(&dir)).ok()?;
        for entry in rd {
            let entry = entry.ok()?;
            let child = entry.path();
            if is_reparse_point(&child) {
                return None;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let rel = if rel_prefix.is_empty() {
                name.to_ascii_lowercase()
            } else {
                format!("{rel_prefix}\\{}", name.to_ascii_lowercase())
            };
            let fp = query_file_fingerprint(&child)?;
            out.push((rel.clone(), fp));
            if out.len() > limit {
                return None;
            }
            if fp.is_dir {
                stack.push((child, rel));
            }
        }
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Some(out)
}

impl VerifiedPath {
    pub fn capture_identity_only(path: PathBuf) -> Option<Self> {
        let fp = query_file_fingerprint(&path)?;
        Some(Self {
            path,
            identity: Some(fp.identity),
            forbidden_identity: None,
            guard: ContentGuard::IdentityOnly,
        })
    }

    pub fn capture_created(path: PathBuf) -> Option<Self> {
        let fp = query_file_fingerprint(&path)?;
        let guard = if fp.is_dir {
            ContentGuard::EmptyDir
        } else {
            ContentGuard::UnmodifiedFile { size: fp.size, modified: fp.modified }
        };
        Some(Self {
            path,
            identity: Some(fp.identity),
            forbidden_identity: None,
            guard,
        })
    }

    pub fn capture_copy(path: PathBuf, forbidden_identity: Option<FileIdentity>) -> Option<Self> {
        let fp = query_file_fingerprint(&path)?;
        if forbidden_identity.is_some() && forbidden_identity == Some(fp.identity) {
            return None;
        }
        let guard = if fp.is_dir {
            let snapshot = snapshot_dir_fingerprints(&path, 2048)?;
            ContentGuard::UnmodifiedDir { snapshot }
        } else {
            ContentGuard::UnmodifiedFile { size: fp.size, modified: fp.modified }
        };
        Some(Self {
            path,
            identity: Some(fp.identity),
            forbidden_identity,
            guard,
        })
    }

    fn verify_unchanged(&self) -> Result<(), String> {
        // NEVER allow undo when recorded identity is unknown (fixes E4)!
        let Some(expected) = self.identity else {
            return Err("Undo refused: file identity was not recorded.".to_string());
        };
        if !to_long_path(&self.path).exists() {
            return Err(format!("Undo skipped: \"{}\" no longer exists.", self.path.display()));
        }
        let Some(cur) = query_file_fingerprint(&self.path) else {
            return Err(format!("Undo refused: cannot verify identity of \"{}\".", self.path.display()));
        };
        if self.forbidden_identity.is_some() && Some(cur.identity) == self.forbidden_identity {
            return Err("Undo blocked: target matches original source identity.".to_string());
        }
        if cur.identity != expected {
            return Err(format!("Undo skipped: \"{}\" was replaced.", self.path.display()));
        }
        match &self.guard {
            ContentGuard::IdentityOnly => {}
            ContentGuard::EmptyDir => {
                if !cur.is_dir {
                    return Err("Undo refused: expected folder.".to_string());
                }
                let mut rd = std::fs::read_dir(to_long_path(&self.path))
                    .map_err(|_| "Undo refused: cannot inspect folder contents.".to_string())?;
                if rd.next().is_some() {
                    return Err(format!(
                        "Undo refused: folder \"{}\" is no longer empty.",
                        self.path.display()
                    ));
                }
            }
            ContentGuard::UnmodifiedFile { size, modified } => {
                if cur.is_dir || cur.size != *size || cur.modified != *modified {
                    return Err(format!(
                        "Undo refused: \"{}\" was modified since creation/copy.",
                        self.path.display()
                    ));
                }
            }
            ContentGuard::UnmodifiedDir { snapshot } => {
                if !cur.is_dir {
                    return Err("Undo refused: expected folder.".to_string());
                }
                let current = snapshot_dir_fingerprints(&self.path, snapshot.len() + 1)
                    .ok_or_else(|| "Undo refused: folder contents grew or could not be verified.".to_string())?;
                if &current != snapshot {
                    return Err(format!(
                        "Undo refused: copied folder \"{}\" has been modified.",
                        self.path.display()
                    ));
                }
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub enum UndoAction {
    Rename { target: VerifiedPath, old_name: String },
    Move { items: Vec<(VerifiedPath, PathBuf)> },
    Copy { created: Vec<VerifiedPath> },
    Create { target: VerifiedPath },
    Recycle { items: Vec<RecycledRecord> },
}

#[derive(Default)]
pub struct UndoStack {
    stack: VecDeque<UndoAction>,
}

impl UndoStack {
    pub fn push(&mut self, action: UndoAction) {
        self.stack.push_back(action);
        if self.stack.len() > 32 {
            self.stack.pop_front();
        }
    }

    pub fn pop(&mut self) -> Option<UndoAction> {
        self.stack.pop_back()
    }

    pub fn is_empty(&self) -> bool {
        self.stack.is_empty()
    }

    /// Re-queues an undo record when an undo execution was cancelled/aborted by the user.
    pub fn restore_if_aborted(&mut self, remaining: Option<UndoAction>) {
        if let Some(action) = remaining {
            self.push(action);
        }
    }
}

/// Executes an `UndoAction` off the UI thread after verifying file identities and content guards.
/// Returns `Ok(None)` when fully undone, `Ok(Some(remaining))` when user aborted so the caller
/// preserves the undo record, or `Err(msg)` when refused/failed.
pub fn execute_undo(action: UndoAction, opts: OpOptions) -> Result<Option<UndoAction>, String> {
    match action {
        UndoAction::Rename { target, old_name } => {
            target.verify_unchanged()?;
            let (_, _, aborted) = rename_item_with_abort(&target.path, &old_name, opts)?;
            if aborted && to_long_path(&target.path).exists() {
                return Ok(Some(UndoAction::Rename { target, old_name }));
            }
            Ok(None)
        }
        UndoAction::Move { items } => {
            for (cur, _) in &items {
                cur.verify_unchanged()?;
            }
            for (idx, (cur, orig_parent)) in items.iter().enumerate() {
                let out = move_items(&[cur.path.to_string_lossy().into_owned()], orig_parent, opts)?;
                if out.aborted {
                    return Ok(Some(UndoAction::Move {
                        items: items[idx..].to_vec(),
                    }));
                }
            }
            Ok(None)
        }
        UndoAction::Copy { created } => {
            for vp in &created {
                vp.verify_unchanged()?;
            }
            let targets: Vec<String> = created
                .iter()
                .map(|vp| vp.path.to_string_lossy().into_owned())
                .collect();
            let out = delete_items(&targets, false, opts)?;
            if out.aborted {
                let remaining: Vec<VerifiedPath> = created
                    .into_iter()
                    .filter(|vp| to_long_path(&vp.path).exists())
                    .collect();
                if !remaining.is_empty() {
                    return Ok(Some(UndoAction::Copy { created: remaining }));
                }
            }
            Ok(None)
        }
        UndoAction::Create { target } => {
            target.verify_unchanged()?;
            let out = delete_items(&[target.path.to_string_lossy().into_owned()], false, opts)?;
            if out.aborted && to_long_path(&target.path).exists() {
                return Ok(Some(UndoAction::Create { target }));
            }
            Ok(None)
        }
        UndoAction::Recycle { items } => {
            for r in &items {
                if to_long_path(&r.original_path).exists() {
                    return Err(format!(
                        "Undo skipped: \"{}\" already exists at original location.",
                        r.original_path.display()
                    ));
                }
            }
            let names: Vec<String> = items.iter().map(|r| r.bin_parsing_name.clone()).collect();
            let aborted = restore_from_recycle_bin_checked(opts.hwnd.unwrap_or_default(), &names)?;
            if aborted {
                let remaining: Vec<RecycledRecord> = items
                    .into_iter()
                    .filter(|r| !to_long_path(&r.original_path).exists())
                    .collect();
                if !remaining.is_empty() {
                    return Ok(Some(UndoAction::Recycle { items: remaining }));
                }
            }
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_ops_khmer_and_300_char_path_in_temp() {
        let root = std::env::temp_dir().join(format!("kimpor-ops-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(to_long_path(&root));
        std::fs::create_dir_all(&root).unwrap();

        let opts = OpOptions { hwnd: None, silent: true };

        let (khmer_dir, _) = create_folder(&root, "ឯកសារ", opts).unwrap();
        assert!(khmer_dir.is_dir());

        let (khmer_file, _) = create_file(&khmer_dir, "សួស្តីពិភពលោក", Some("txt"), opts).unwrap();
        std::fs::write(&khmer_file, "សួស្តី ចិន 中文").unwrap();

        let (renamed, rename_undo) = rename_item(&khmer_file, "របាយការណ៍_២០២៦.txt", opts).unwrap();
        assert!(renamed.is_file());
        assert!(!khmer_file.exists());

        let (dest, _) = create_folder(&root, "គោលដៅ", opts).unwrap();
        let copy_res = copy_items(&[renamed.to_string_lossy().into_owned()], &dest, opts).unwrap();
        assert!(copy_res.undo.is_some());
        let copied = dest.join("របាយការណ៍_២០២៦.txt");
        assert_eq!(std::fs::read_to_string(&copied).unwrap(), "សួស្តី ចិន 中文");

        // Undo rename back to original name using exact tracked UndoAction
        execute_undo(rename_undo.unwrap(), opts).unwrap();
        assert!(khmer_file.is_file());

        // Move into dest
        let move_res = move_items(&[khmer_file.to_string_lossy().into_owned()], &dest, opts).unwrap();
        assert!(dest.join("សួស្តីពិភពលោក.txt").is_file());
        assert!(move_res.undo.is_some());

        // >300 character path test
        let mut deep = root.clone();
        for i in 0..8 {
            deep.push(format!("long_segment_{i:02}_abcdefghijklmnopqrstuvwxyz"));
        }
        assert!(deep.to_string_lossy().len() > 300);
        std::fs::create_dir_all(to_long_path(&deep)).unwrap();

        let (long_file, _) = create_file(&deep, "deep_document_ឯកសារ", Some("txt"), opts).unwrap();
        assert!(long_file.to_string_lossy().len() > 300);
        assert!(to_long_path(&long_file).is_file());

        let (long_renamed, _) = rename_item(&long_file, "deep_renamed_中文.txt", opts).unwrap();
        assert!(to_long_path(&long_renamed).is_file());

        delete_items(&[long_renamed.to_string_lossy().into_owned()], true, opts).unwrap();
        assert!(!to_long_path(&long_renamed).exists());

        let _ = std::fs::remove_dir_all(to_long_path(&root));
    }

    /// Regression test for #14: copying a file into the SAME folder and pressing Ctrl+Z
    /// MUST NEVER delete or recycle the original file — only the created copy!
    #[test]
    fn regression_14_same_folder_copy_undo_preserves_original_and_verifies_identity() {
        let root = std::env::temp_dir().join(format!("kimpor-reg14-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let orig = root.join("original.txt");
        std::fs::write(&orig, "precious original data").unwrap();
        let orig_id = query_file_identity(&orig).unwrap();

        let opts = OpOptions { hwnd: None, silent: true };
        let outcome = copy_items(&[orig.to_string_lossy().into_owned()], &root, opts).unwrap();
        let undo = outcome.undo.expect("expected exact undo action for same-folder copy");

        // Verify the recorded copy path is NOT the original path and NOT the original identity!
        let copy_path = match &undo {
            UndoAction::Copy { created } => {
                assert_eq!(created.len(), 1);
                assert_ne!(normalize_cmp_path(&created[0].path), normalize_cmp_path(&orig));
                assert_ne!(created[0].identity, Some(orig_id));
                assert_eq!(created[0].forbidden_identity, Some(orig_id));
                created[0].path.clone()
            }
            other => panic!("expected Copy undo, got {other:?}"),
        };
        assert!(copy_path.is_file());

        // Also test identity guard: if someone replaces copy_path with a different file, undo refuses!
        let decoy = root.join("decoy.txt");
        std::fs::write(&decoy, "decoy").unwrap();
        std::fs::remove_file(&copy_path).unwrap();
        std::fs::rename(&decoy, &copy_path).unwrap();
        assert!(execute_undo(undo.clone(), opts).is_err(), "undo must refuse when file identity changed");
        assert!(orig.is_file());
        assert_eq!(std::fs::read_to_string(&orig).unwrap(), "precious original data");

        // Overwriting an existing file in another folder is ambiguous -> NO undo action recorded!
        let dest = root.join("dest_overwrite");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("original.txt"), "existing content").unwrap();
        let overwrite_outcome = copy_items(&[orig.to_string_lossy().into_owned()], &dest, opts).unwrap();
        assert!(overwrite_outcome.undo.is_none(), "overwrite must not push an ambiguous undo record");

        let _ = std::fs::remove_dir_all(&root);
    }

    /// Regression test for #18: recursive copy rejected, exclusive file creation, no silent overwrite.
    #[test]
    fn regression_18_rejects_recursive_copy_and_no_silent_overwrite() {
        let root = std::env::temp_dir().join(format!("kimpor-reg18-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(to_long_path(&root));
        let parent = root.join("folder_a");
        let child = parent.join("sub");
        std::fs::create_dir_all(&child).unwrap();

        assert!(is_same_or_descendant(&parent, &parent));
        assert!(is_same_or_descendant(&parent, &child));
        assert!(!is_same_or_descendant(&parent, &root));

        let opts = OpOptions { hwnd: None, silent: true };
        assert!(copy_items(&[parent.to_string_lossy().into_owned()], &child, opts).is_err());
        assert!(move_items(&[parent.to_string_lossy().into_owned()], &child, opts).is_err());

        // Long-path copy must refuse to silently overwrite an existing destination file.
        let mut deep = root.clone();
        for i in 0..8 {
            deep.push(format!("seg_{i:02}_0123456789abcdef0123456789"));
        }
        let d1 = deep.join("d1");
        let d2 = deep.join("d2");
        std::fs::create_dir_all(to_long_path(&d1)).unwrap();
        std::fs::create_dir_all(to_long_path(&d2)).unwrap();
        let src = d1.join("doc.txt");
        let existing = d2.join("doc.txt");
        std::fs::write(to_long_path(&src), "new").unwrap();
        std::fs::write(to_long_path(&existing), "keep-me").unwrap();

        assert!(copy_items(&[src.to_string_lossy().into_owned()], &d2, opts).is_err());
        assert_eq!(std::fs::read_to_string(to_long_path(&existing)).unwrap(), "keep-me");

        let _ = std::fs::remove_dir_all(to_long_path(&root));
    }

    /// Regression test for E1: renaming `a.txt` after `a.txt` was replaced on disk by another file
    /// MUST be refused and leave the replacement file completely untouched.
    #[test]
    fn regression_e1_rename_refuses_when_file_replaced_on_disk() {
        let root = std::env::temp_dir().join(format!("kimpor-reg-e1-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        let a = root.join("a.txt");
        let replacement_src = root.join("replacement.tmp");
        std::fs::write(&a, "original A").unwrap();
        let captured_id = query_file_identity(&a);
        assert!(captured_id.is_some());

        // Externally replace a.txt with a brand-new file (different NTFS FileIdentity!)
        std::fs::write(&replacement_src, "brand new replacement").unwrap();
        std::fs::remove_file(&a).unwrap();
        std::fs::rename(&replacement_src, &a).unwrap();
        assert_ne!(query_file_identity(&a), captured_id);

        let opts = OpOptions { hwnd: None, silent: true };
        // Must refuse when identity does not match OR when identity is None!
        assert!(rename_item_verified(&a, captured_id, "renamed.txt", opts).is_err());
        assert!(rename_item_verified(&a, None, "renamed.txt", opts).is_err());
        assert!(a.is_file());
        assert!(!root.join("renamed.txt").exists());
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "brand new replacement");

        let _ = std::fs::remove_dir_all(&root);
    }

    /// Regression test for E4: undo refuses unknown identity, refuses non-empty created folder,
    /// refuses modified created/copied file, and refuses copied folder that gained new content.
    #[test]
    fn regression_e4_undo_requires_identity_and_refuses_modified_file_or_nonempty_folder() {
        let root = std::env::temp_dir().join(format!("kimpor-reg-e4-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let opts = OpOptions { hwnd: None, silent: true };

        // 1. Unknown identity is NEVER accepted for destructive undo
        let f = root.join("untracked.txt");
        std::fs::write(&f, "precious").unwrap();
        let bogus = UndoAction::Create {
            target: VerifiedPath {
                path: f.clone(),
                identity: None,
                forbidden_identity: None,
                guard: ContentGuard::IdentityOnly,
            },
        };
        assert!(execute_undo(bogus, opts).is_err());
        assert!(f.is_file());

        // 2. Created folder that gained a file -> undo REFUSES
        let (new_dir, dir_undo) = create_folder(&root, "New folder", opts).unwrap();
        let dir_undo = dir_undo.expect("empty new folder gets undo");
        let precious_inside = new_dir.join("work.txt");
        std::fs::write(&precious_inside, "do not lose").unwrap();
        assert!(execute_undo(dir_undo, opts).is_err());
        assert!(precious_inside.is_file());

        // 3. Created file that was edited -> undo REFUSES
        let (new_file, file_undo) = create_file(&root, "draft", Some("txt"), opts).unwrap();
        let file_undo = file_undo.expect("new file gets undo");
        std::fs::write(&new_file, "user typed valuable notes").unwrap();
        assert!(execute_undo(file_undo, opts).is_err());
        assert_eq!(std::fs::read_to_string(&new_file).unwrap(), "user typed valuable notes");

        // 4. Copied file that was edited -> undo REFUSES
        let src_file = root.join("orig.txt");
        std::fs::write(&src_file, "v1").unwrap();
        let copy_out = copy_items(&[src_file.to_string_lossy().into_owned()], &root, opts).unwrap();
        let copy_undo = copy_out.undo.expect("copy gets undo");
        let copy_path = match &copy_undo {
            UndoAction::Copy { created } => created[0].path.clone(),
            _ => panic!("expected Copy"),
        };
        std::fs::write(&copy_path, "v2 edited by user").unwrap();
        assert!(execute_undo(copy_undo, opts).is_err());
        assert_eq!(std::fs::read_to_string(&copy_path).unwrap(), "v2 edited by user");

        // 5. Copied folder that gained a new file -> undo REFUSES
        let src_dir = root.join("src_tree");
        let dst_parent = root.join("dst_parent");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_parent).unwrap();
        let copy_dir_out = copy_items(&[src_dir.to_string_lossy().into_owned()], &dst_parent, opts).unwrap();
        let copy_dir_undo = copy_dir_out.undo.expect("empty dir copy gets undo");
        let copied_dir = dst_parent.join("src_tree");
        std::fs::write(copied_dir.join("added.txt"), "new work").unwrap();
        assert!(execute_undo(copy_dir_undo, opts).is_err());
        assert!(copied_dir.join("added.txt").is_file());

        let _ = std::fs::remove_dir_all(&root);
    }

    /// Regression test for E8: ancestry check compares real OS FileIdentity (catching junctions),
    /// and long-path copy reports skipped reparse-point children as failure instead of silently omitting them.
    #[test]
    fn regression_e8_ancestry_checks_file_identity_and_long_copy_reports_reparse_failure() {
        let root = std::env::temp_dir().join(format!("kimpor-reg-e8-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();

        // 1. Ancestry check must detect a junction aliasing `src` and its descendants!
        let src = root.join("real_src");
        let sub = src.join("nested");
        let junc = root.join("alias_junction");
        std::fs::create_dir_all(&sub).unwrap();
        let mk = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &junc.to_string_lossy(),
                &src.to_string_lossy(),
            ])
            .output()
            .expect("invoke mklink");
        assert!(
            mk.status.success(),
            "mklink /J must succeed: {}",
            String::from_utf8_lossy(&mk.stderr)
        );
        assert!(is_same_or_descendant(&src, &junc), "junction pointing to src must be rejected");
        assert!(
            is_same_or_descendant(&src, &junc.join("nested")),
            "descendant through junction must be rejected"
        );
        let opts = OpOptions { hwnd: None, silent: true };
        assert!(
            copy_items(&[src.to_string_lossy().into_owned()], &junc.join("nested"), opts).is_err(),
            "copying into a junction descendant must fail"
        );
        let _ = std::fs::remove_dir(&junc);

        // 2. Long-path copy must report reparse-point child omission as an explicit failure.
        let deep_src = root
            .join("a".repeat(80))
            .join("b".repeat(80))
            .join("c".repeat(80))
            .join("tree_with_junc");
        let deep_dst = root
            .join("d".repeat(80))
            .join("e".repeat(80))
            .join("f".repeat(80))
            .join("out_dest");
        let target_outside = root.join("outside_target");
        std::fs::create_dir_all(to_long_path(&deep_src)).unwrap();
        std::fs::create_dir_all(to_long_path(&deep_dst)).unwrap();
        std::fs::create_dir_all(&target_outside).unwrap();
        std::fs::write(to_long_path(&deep_src.join("normal.txt")), "ok").unwrap();
        let child_junc = deep_src.join("child_link");
        let child_junc_long = to_long_path(&child_junc);
        let mk2 = std::process::Command::new("cmd")
            .args([
                "/C",
                "mklink",
                "/J",
                &child_junc_long.to_string_lossy(),
                &target_outside.to_string_lossy(),
            ])
            .output()
            .expect("invoke mklink for long-path child");
        assert!(
            mk2.status.success(),
            "mklink /J for long-path child must succeed: {}",
            String::from_utf8_lossy(&mk2.stderr)
        );

        let res = copy_items(&[deep_src.to_string_lossy().into_owned()], &deep_dst, opts);
        assert!(
            res.is_err(),
            "long-path copy encountering a reparse-point child must report failure, not silently skip it"
        );

        let _ = std::fs::remove_dir(&child_junc_long);
        let _ = remove_dir_no_follow(&to_long_path(&root));
    }

    #[test]
    fn regression_medium_aborted_undo_preserves_record_on_stack() {
        let mut stack = UndoStack::default();
        let action = UndoAction::Create {
            target: VerifiedPath {
                path: PathBuf::from(r"C:\Temp\aborted_item.txt"),
                identity: Some(FileIdentity { volume_serial: 1, index_high: 0, index_low: 42 }),
                forbidden_identity: None,
                guard: ContentGuard::UnmodifiedFile { size: 0, modified: 100 },
            },
        };
        stack.push(action.clone());
        let popped = stack.pop().unwrap();
        assert!(stack.is_empty());
        // Simulate aborted undo returning Some(remaining)
        stack.restore_if_aborted(Some(popped));
        assert!(!stack.is_empty(), "aborted undo must preserve its record on UndoStack");
        // Simulate completed undo returning None
        let _ = stack.pop();
        stack.restore_if_aborted(None);
        assert!(stack.is_empty());

        // Verify both Shell cancellation HRESULTs are classified as aborted (not hard error)
        assert!(is_cancelled_hr(HRESULT(0x8027_0000u32 as i32)));
        assert!(is_cancelled_hr(HRESULT(0x8007_04C7u32 as i32)));
        assert!(!is_cancelled_hr(S_OK));
    }
}
