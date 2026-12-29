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
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ,
    FILE_SHARE_WRITE, MOVEFILE_COPY_ALLOWED, OPEN_EXISTING,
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

/// Stable NTFS/FAT file identity used to verify an item has not been swapped before Undo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileIdentity {
    pub volume_serial: u32,
    pub index_high: u32,
    pub index_low: u32,
}

/// Queries the OS file identity of a file or folder without following reparse points.
pub fn query_file_identity(path: &Path) -> Option<FileIdentity> {
    let long = to_long_path(path);
    let wide: Vec<u16> = OsStr::new(&long).encode_wide().chain([0]).collect();
    unsafe {
        let h = CreateFileW(
            PCWSTR(wide.as_ptr()),
            0, // metadata-only query, requires no read/write access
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
pub fn is_same_or_descendant(src: &Path, dst_dir: &Path) -> bool {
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
        for src in sources {
            let sp = Path::new(src);
            let same_parent = sp
                .parent()
                .map(|p| normalize_cmp_path(p) == normalize_cmp_path(dest_dir))
                .unwrap_or(false);
            let dst = copy_long_path_safe(sp, dest_dir, same_parent)?;
            let src_id = query_file_identity(sp);
            let dst_id = query_file_identity(&dst);
            created.push(VerifiedPath { path: dst, identity: dst_id, forbidden_identity: src_id });
        }
        return Ok(OpOutcome {
            undo: Some(UndoAction::Copy { created }),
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
            perf?;

            let rec = records.lock().unwrap();
            let undo = if !aborted && !rec.ambiguous && rec.copied.len() == sources.len() {
                Some(UndoAction::Copy {
                    created: rec
                        .copied
                        .iter()
                        .map(|(src_id, p, dst_id)| VerifiedPath {
                            path: p.clone(),
                            identity: *dst_id,
                            forbidden_identity: *src_id,
                        })
                        .collect(),
                })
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
        perf.map_err(|e| format!("Paste failed: {e}"))?;

        let rec = records.lock().unwrap();
        let undo = if !aborted && !rec.ambiguous {
            if is_move && rec.moved.len() == count {
                Some(UndoAction::Move {
                    items: rec
                        .moved
                        .iter()
                        .map(|(cur, orig_parent, id)| (VerifiedPath { path: cur.clone(), identity: *id, forbidden_identity: None }, orig_parent.clone()))
                        .collect(),
                })
            } else if !is_move && rec.copied.len() == count {
                Some(UndoAction::Copy {
                    created: rec
                        .copied
                        .iter()
                        .map(|(src_id, p, dst_id)| VerifiedPath {
                            path: p.clone(),
                            identity: *dst_id,
                            forbidden_identity: *src_id,
                        })
                        .collect(),
                })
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
            let id = query_file_identity(&dst);
            moved.push((VerifiedPath { path: dst, identity: id, forbidden_identity: None }, orig_parent));
        }
        return Ok(OpOutcome {
            undo: Some(UndoAction::Move { items: moved }),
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
            perf?;

            let rec = records.lock().unwrap();
            let undo = if !aborted && !rec.ambiguous && rec.moved.len() == sources.len() {
                Some(UndoAction::Move {
                    items: rec
                        .moved
                        .iter()
                        .map(|(cur, orig_parent, id)| {
                            (
                                VerifiedPath { path: cur.clone(), identity: *id, forbidden_identity: None },
                                orig_parent.clone(),
                            )
                        })
                        .collect(),
                })
            } else {
                None
            };
            Ok(OpOutcome { undo, aborted })
        })();
        CoUninitialize();
        res.map_err(|e| format!("Move failed: {e}"))
    }
}

/// Renames a file or folder via `IFileOperation::RenameItem` (never silently overwrites).
pub fn rename_item(source: &Path, new_name: &str, opts: OpOptions) -> Result<(PathBuf, Option<UndoAction>), String> {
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
        let id = query_file_identity(&new_path);
        return Ok((
            new_path.clone(),
            Some(UndoAction::Rename {
                target: VerifiedPath { path: new_path, identity: id, forbidden_identity: None },
                old_name,
            }),
        ));
    }

    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let res = (|| -> windows::core::Result<(PathBuf, Option<UndoAction>)> {
            let item = create_shell_item(&source.to_string_lossy())?;
            let (op, records, cookie) = create_file_op(opts, FOF_ALLOWUNDO | FOFX_ADDUNDORECORD)?;
            op.RenameItem(&item, &HSTRING::from(trimmed), None)?;
            let perf = op.PerformOperations();
            let aborted = op.GetAnyOperationsAborted().map(|b| b.as_bool()).unwrap_or(true);
            let _ = op.Unadvise(cookie);
            perf?;

            let rec = records.lock().unwrap();
            if !aborted && !rec.ambiguous && rec.renamed.len() == 1 {
                let (actual_path, recorded_old, id) = &rec.renamed[0];
                Ok((
                    actual_path.clone(),
                    Some(UndoAction::Rename {
                        target: VerifiedPath { path: actual_path.clone(), identity: *id, forbidden_identity: None },
                        old_name: recorded_old.clone(),
                    }),
                ))
            } else {
                Ok((new_path, None))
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
            perf?;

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
        let id = query_file_identity(&created);
        return Ok((
            created.clone(),
            Some(UndoAction::Create {
                target: VerifiedPath { path: created, identity: id, forbidden_identity: None },
            }),
        ));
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
            let (actual, id) = rec
                .created
                .first()
                .cloned()
                .unwrap_or_else(|| (created.clone(), query_file_identity(&created)));
            let undo = if !aborted && !rec.ambiguous {
                Some(UndoAction::Create {
                    target: VerifiedPath { path: actual.clone(), identity: id, forbidden_identity: None },
                })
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
        let id = query_file_identity(&created);
        return Ok((
            created.clone(),
            Some(UndoAction::Create {
                target: VerifiedPath { path: created, identity: id, forbidden_identity: None },
            }),
        ));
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
            let (actual, id) = rec
                .created
                .first()
                .cloned()
                .unwrap_or_else(|| (created.clone(), query_file_identity(&created)));
            let undo = if !aborted && !rec.ambiguous {
                Some(UndoAction::Create {
                    target: VerifiedPath { path: actual.clone(), identity: id, forbidden_identity: None },
                })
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
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let res = (|| -> windows::core::Result<()> {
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
                menu.InvokeCommand(&ici)?;
            }
            Ok(())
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
                continue; // Never traverse symlinks/junctions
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

// --- Identity-verified Undo stack (fixes #14 + adds Recycle Bin undo) ---

#[derive(Clone, Debug)]
pub struct VerifiedPath {
    pub path: PathBuf,
    pub identity: Option<FileIdentity>,
    /// For copies: if current target has the same identity as the original source, NEVER undo!
    pub forbidden_identity: Option<FileIdentity>,
}

impl VerifiedPath {
    fn verify_unchanged(&self) -> Result<(), String> {
        if !to_long_path(&self.path).exists() {
            return Err(format!("Undo skipped: \"{}\" no longer exists.", self.path.display()));
        }
        let cur = query_file_identity(&self.path);
        if self.forbidden_identity.is_some() && cur == self.forbidden_identity {
            return Err("Undo blocked: target matches original source identity.".to_string());
        }
        if let Some(expected) = self.identity {
            if cur != Some(expected) {
                return Err(format!("Undo skipped: \"{}\" was modified or replaced.", self.path.display()));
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
}

/// Executes an `UndoAction` off the UI thread after verifying file identities.
pub fn execute_undo(action: UndoAction, opts: OpOptions) -> Result<(), String> {
    match action {
        UndoAction::Rename { target, old_name } => {
            target.verify_unchanged()?;
            rename_item(&target.path, &old_name, opts).map(|_| ())
        }
        UndoAction::Move { items } => {
            for (cur, _) in &items {
                cur.verify_unchanged()?;
            }
            for (cur, orig_parent) in items {
                move_items(&[cur.path.to_string_lossy().into_owned()], &orig_parent, opts)?;
            }
            Ok(())
        }
        UndoAction::Copy { created } => {
            for vp in &created {
                vp.verify_unchanged()?;
            }
            let targets: Vec<String> = created
                .into_iter()
                .map(|vp| vp.path.to_string_lossy().into_owned())
                .collect();
            delete_items(&targets, false, opts).map(|_| ())
        }
        UndoAction::Create { target } => {
            target.verify_unchanged()?;
            delete_items(&[target.path.to_string_lossy().into_owned()], false, opts).map(|_| ())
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
            let names: Vec<String> = items.into_iter().map(|r| r.bin_parsing_name).collect();
            restore_from_recycle_bin(opts.hwnd.unwrap_or_default(), &names)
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
}
