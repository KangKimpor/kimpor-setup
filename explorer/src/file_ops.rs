//! Real Windows file operations via `IFileOperation`, Recycle Bin restore/empty, Undo stack,
//! Open / Properties / Open With / Windows Share UI.

use crate::model::{to_long_path, FileEntry};
use std::collections::VecDeque;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use windows::core::{w, Interface, HSTRING, PCSTR, PCWSTR};
use windows::Win32::Foundation::{HWND, MAX_PATH};
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::{
    BHID_SFUIObject, FileOperation, IContextMenu, IDataTransferManagerInterop, IFileOperation,
    IShellItem, SHCreateItemFromParsingName, SHEmptyRecycleBinW, SHOpenWithDialog,
    SHParseDisplayName, ShellExecuteExW, CMINVOKECOMMANDINFO, FILEOPERATION_FLAGS,
    FOFX_ADDUNDORECORD, FOFX_RECYCLEONDELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI,
    FOF_RENAMEONCOLLISION, FOF_SILENT, OAIF_ALLOW_REGISTRATION, OAIF_EXEC, OPENASINFO,
    SEE_MASK_IDLIST, SEE_MASK_INVOKEIDLIST, SHELLEXECUTEINFOW,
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

fn create_shell_item(path_or_parsing: &str) -> windows::core::Result<IShellItem> {
    unsafe { SHCreateItemFromParsingName(&HSTRING::from(path_or_parsing), None) }
}

fn create_file_op(
    opts: OpOptions,
    extra_flags: FILEOPERATION_FLAGS,
) -> windows::core::Result<IFileOperation> {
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
        Ok(op)
    }
}

/// Copies one or more filesystem paths or shell parsing names into `dest_dir` via `IFileOperation`.
pub fn copy_items(sources: &[String], dest_dir: &Path, opts: OpOptions) -> Result<(), String> {
    if sources.is_empty() {
        return Ok(());
    }
    let same_dir = sources.iter().all(|s| {
        Path::new(s)
            .parent()
            .map(|p| p.to_string_lossy().eq_ignore_ascii_case(&dest_dir.to_string_lossy()))
            .unwrap_or(false)
    });
    let mut flags = FOF_ALLOWUNDO | FOFX_ADDUNDORECORD;
    if same_dir {
        flags |= FOF_RENAMEONCOLLISION;
    }

    let mut fallback_needed = Vec::new();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let res = (|| -> windows::core::Result<()> {
            let dst_str = dest_dir.to_string_lossy().into_owned();
            let dst = create_shell_item(&dst_str)?;
            let op = create_file_op(opts, flags)?;
            let mut queued = 0usize;
            for src in sources {
                match create_shell_item(src) {
                    Ok(item) => {
                        op.CopyItem(&item, &dst, PCWSTR::null(), None)?;
                        queued += 1;
                    }
                    Err(_) => fallback_needed.push(src.clone()),
                }
            }
            if queued > 0 {
                op.PerformOperations()?;
            }
            Ok(())
        })();
        CoUninitialize();

        if res.is_err() && fallback_needed.is_empty() {
            // Try long-path fallback for >260 char paths if Shell COM rejects the path.
            if dest_dir.to_string_lossy().len() > 240 || sources.iter().any(|s| s.len() > 240) {
                fallback_needed.extend(sources.iter().cloned());
            } else {
                res.map_err(|e| format!("Copy failed: {e}"))?;
            }
        }
    }

    for src in fallback_needed {
        copy_long_path_recursive(Path::new(&src), dest_dir)?;
    }
    Ok(())
}

/// Moves one or more filesystem paths or shell items into `dest_dir` via `IFileOperation`.
pub fn move_items(sources: &[String], dest_dir: &Path, opts: OpOptions) -> Result<(), String> {
    if sources.is_empty() {
        return Ok(());
    }
    let mut fallback_needed = Vec::new();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let res = (|| -> windows::core::Result<()> {
            let dst = create_shell_item(&dest_dir.to_string_lossy())?;
            let op = create_file_op(opts, FOF_ALLOWUNDO | FOFX_ADDUNDORECORD)?;
            let mut queued = 0usize;
            for src in sources {
                match create_shell_item(src) {
                    Ok(item) => {
                        op.MoveItem(&item, &dst, PCWSTR::null(), None)?;
                        queued += 1;
                    }
                    Err(_) => fallback_needed.push(src.clone()),
                }
            }
            if queued > 0 {
                op.PerformOperations()?;
            }
            Ok(())
        })();
        CoUninitialize();

        if res.is_err() && fallback_needed.is_empty() {
            if dest_dir.to_string_lossy().len() > 240 || sources.iter().any(|s| s.len() > 240) {
                fallback_needed.extend(sources.iter().cloned());
            } else {
                res.map_err(|e| format!("Move failed: {e}"))?;
            }
        }
    }

    for src in fallback_needed {
        let src_path = Path::new(&src);
        let Some(name) = src_path.file_name() else { continue };
        let dst_path = dest_dir.join(name);
        std::fs::rename(to_long_path(src_path), to_long_path(&dst_path))
            .map_err(|e| format!("Move failed: {e}"))?;
    }
    Ok(())
}

/// Renames a file or folder via `IFileOperation::RenameItem`.
pub fn rename_item(source: &Path, new_name: &str, opts: OpOptions) -> Result<PathBuf, String> {
    let trimmed = new_name.trim();
    if trimmed.is_empty()
        || trimmed.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|'])
        || trimmed == "."
        || trimmed == ".."
    {
        return Err("File name contains invalid characters.".to_string());
    }
    let new_path = source
        .parent()
        .map(|p| p.join(trimmed))
        .unwrap_or_else(|| PathBuf::from(trimmed));

    let com_res: windows::core::Result<()> = unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let r = (|| -> windows::core::Result<()> {
            let item = create_shell_item(&source.to_string_lossy())?;
            let op = create_file_op(opts, FOF_ALLOWUNDO | FOFX_ADDUNDORECORD)?;
            op.RenameItem(&item, &HSTRING::from(trimmed), None)?;
            op.PerformOperations()?;
            Ok(())
        })();
        CoUninitialize();
        r
    };

    if com_res.is_err() {
        // Fallback for >260 character extended paths.
        if source.to_string_lossy().len() > 240 || new_path.to_string_lossy().len() > 240 {
            std::fs::rename(to_long_path(source), to_long_path(&new_path))
                .map_err(|e| format!("Rename failed: {e}"))?;
            return Ok(new_path);
        }
        com_res.map_err(|e| format!("Rename failed: {e}"))?;
    }
    Ok(new_path)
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
/// - When `permanent == false`: sends to Recycle Bin (`FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE`).
/// - When `permanent == true`: deletes permanently (caller MUST have confirmed with the user first!).
pub fn delete_items(sources: &[String], permanent: bool, opts: OpOptions) -> Result<(), String> {
    if sources.is_empty() {
        return Ok(());
    }
    let flags = if permanent {
        FILEOPERATION_FLAGS(0)
    } else {
        FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE | FOFX_ADDUNDORECORD
    };

    let mut fallback = Vec::new();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let res = (|| -> windows::core::Result<()> {
            let op = create_file_op(opts, flags)?;
            let mut queued = 0usize;
            for src in sources {
                match create_shell_item(src) {
                    Ok(item) => {
                        op.DeleteItem(&item, None)?;
                        queued += 1;
                    }
                    Err(_) => fallback.push(src.clone()),
                }
            }
            if queued > 0 {
                op.PerformOperations()?;
            }
            Ok(())
        })();
        CoUninitialize();

        if res.is_err() && fallback.is_empty() {
            if permanent && sources.iter().any(|s| s.len() > 240) {
                fallback.extend(sources.iter().cloned());
            } else {
                res.map_err(|e| format!("Delete failed: {e}"))?;
            }
        }
    }

    if permanent {
        for src in fallback {
            let p = to_long_path(Path::new(&src));
            if p.is_dir() {
                std::fs::remove_dir_all(&p).map_err(|e| format!("Delete failed: {e}"))?;
            } else if p.exists() {
                std::fs::remove_file(&p).map_err(|e| format!("Delete failed: {e}"))?;
            }
        }
    }
    Ok(())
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

/// Creates a new folder in `parent` via `IFileOperation::NewItem` (with long-path fallback).
pub fn create_folder(parent: &Path, base_name: &str, opts: OpOptions) -> Result<PathBuf, String> {
    let name = unique_child_name(parent, base_name, None);
    let created = parent.join(&name);

    let com_res: windows::core::Result<()> = unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let r = (|| -> windows::core::Result<()> {
            let dst = create_shell_item(&parent.to_string_lossy())?;
            let op = create_file_op(opts, FOF_ALLOWUNDO | FOFX_ADDUNDORECORD)?;
            op.NewItem(
                &dst,
                FILE_ATTRIBUTE_DIRECTORY.0,
                &HSTRING::from(name.as_str()),
                PCWSTR::null(),
                None,
            )?;
            op.PerformOperations()?;
            Ok(())
        })();
        CoUninitialize();
        r
    };

    if com_res.is_err() || !to_long_path(&created).exists() {
        std::fs::create_dir_all(to_long_path(&created))
            .map_err(|e| format!("Create folder failed: {e}"))?;
    }
    Ok(created)
}

/// Creates a new empty file in `parent` via `IFileOperation::NewItem` (with long-path fallback).
pub fn create_file(
    parent: &Path,
    base_name: &str,
    ext: Option<&str>,
    opts: OpOptions,
) -> Result<PathBuf, String> {
    let name = unique_child_name(parent, base_name, ext);
    let created = parent.join(&name);

    let com_res: windows::core::Result<()> = unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let r = (|| -> windows::core::Result<()> {
            let dst = create_shell_item(&parent.to_string_lossy())?;
            let op = create_file_op(opts, FOF_ALLOWUNDO | FOFX_ADDUNDORECORD)?;
            op.NewItem(&dst, 0, &HSTRING::from(name.as_str()), PCWSTR::null(), None)?;
            op.PerformOperations()?;
            Ok(())
        })();
        CoUninitialize();
        r
    };

    if com_res.is_err() || !to_long_path(&created).exists() {
        std::fs::File::create(to_long_path(&created))
            .map_err(|e| format!("Create file failed: {e}"))?;
    }
    Ok(created)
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
/// Returns `true` if the Windows Share sheet opened, `false` otherwise.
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

fn copy_long_path_recursive(src: &Path, dest_dir: &Path) -> Result<(), String> {
    let Some(name) = src.file_name() else {
        return Err("Invalid source path".to_string());
    };
    let src_long = to_long_path(src);
    let dst = dest_dir.join(name);
    let dst_long = to_long_path(&dst);

    if src_long.is_dir() {
        std::fs::create_dir_all(&dst_long).map_err(|e| format!("Create dir failed: {e}"))?;
        let rd = std::fs::read_dir(&src_long).map_err(|e| format!("Read dir failed: {e}"))?;
        for entry in rd.flatten() {
            copy_long_path_recursive(&entry.path(), &dst)?;
        }
    } else {
        std::fs::copy(&src_long, &dst_long).map_err(|e| format!("Copy file failed: {e}"))?;
    }
    Ok(())
}

/// Undoable file operation record for `Ctrl+Z`.
#[derive(Clone, Debug)]
pub enum UndoAction {
    /// Undoing a rename renames `new_path` back to `old_name`.
    Rename { new_path: PathBuf, old_name: String },
    /// Undoing a move moves each `(current_path, original_parent)` back.
    Move { items: Vec<(PathBuf, PathBuf)> },
    /// Undoing a copy recycles the created destination copies.
    Copy { created: Vec<PathBuf> },
    /// Undoing a new file/folder creation recycles the created item.
    Create { created: PathBuf },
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

/// Executes an `UndoAction` off the UI thread.
pub fn execute_undo(action: UndoAction, opts: OpOptions) -> Result<(), String> {
    match action {
        UndoAction::Rename { new_path, old_name } => {
            rename_item(&new_path, &old_name, opts).map(|_| ())
        }
        UndoAction::Move { items } => {
            for (cur, orig_parent) in items {
                if to_long_path(&cur).exists() {
                    move_items(&[cur.to_string_lossy().into_owned()], &orig_parent, opts)?;
                }
            }
            Ok(())
        }
        UndoAction::Copy { created } => {
            let existing: Vec<String> = created
                .into_iter()
                .filter(|p| to_long_path(p).exists())
                .map(|p| p.to_string_lossy().into_owned())
                .collect();
            delete_items(&existing, false, opts)
        }
        UndoAction::Create { created } => {
            if to_long_path(&created).exists() {
                delete_items(&[created.to_string_lossy().into_owned()], false, opts)
            } else {
                Ok(())
            }
        }
    }
}

/// Ensure MAX_PATH stays referenced cleanly if needed.
const _MAX_PATH_REF: u32 = MAX_PATH;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_ops_khmer_and_300_char_path_in_temp() {
        let root = std::env::temp_dir().join(format!("kimpor-ops-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(to_long_path(&root));
        std::fs::create_dir_all(&root).unwrap();

        let opts = OpOptions { hwnd: None, silent: true };

        // 1. Khmer folder & file: create, rename, copy, move, undo, permanent delete inside temp.
        let khmer_dir = create_folder(&root, "ឯកសារ", opts).unwrap();
        assert!(khmer_dir.is_dir());

        let khmer_file = create_file(&khmer_dir, "សួស្តីពិភពលោក", Some("txt"), opts).unwrap();
        std::fs::write(&khmer_file, "សួស្តី ចិន 中文").unwrap();

        let renamed = rename_item(&khmer_file, "របាយការណ៍_២០២៦.txt", opts).unwrap();
        assert!(renamed.is_file());
        assert!(!khmer_file.exists());

        let dest = create_folder(&root, "គោលដៅ", opts).unwrap();
        copy_items(&[renamed.to_string_lossy().into_owned()], &dest, opts).unwrap();
        let copied = dest.join("របាយការណ៍_២០២៦.txt");
        assert_eq!(std::fs::read_to_string(&copied).unwrap(), "សួស្តី ចិន 中文");

        // Undo rename back to original name
        execute_undo(
            UndoAction::Rename {
                new_path: renamed.clone(),
                old_name: "សួស្តីពិភពលោក.txt".to_string(),
            },
            opts,
        )
        .unwrap();
        assert!(khmer_file.is_file());

        // Move into dest
        move_items(&[khmer_file.to_string_lossy().into_owned()], &dest, opts).unwrap();
        assert!(dest.join("សួស្តីពិភពលោក.txt").is_file());

        // 2. >300 character path test
        let mut deep = root.clone();
        for i in 0..8 {
            deep.push(format!("long_segment_{i:02}_abcdefghijklmnopqrstuvwxyz"));
        }
        assert!(deep.to_string_lossy().len() > 300);
        std::fs::create_dir_all(to_long_path(&deep)).unwrap();

        let long_file = create_file(&deep, "deep_document_ឯកសារ", Some("txt"), opts).unwrap();
        assert!(long_file.to_string_lossy().len() > 300);
        assert!(to_long_path(&long_file).is_file());

        let long_renamed = rename_item(&long_file, "deep_renamed_中文.txt", opts).unwrap();
        assert!(to_long_path(&long_renamed).is_file());

        delete_items(&[long_renamed.to_string_lossy().into_owned()], true, opts).unwrap();
        assert!(!to_long_path(&long_renamed).exists());

        // Clean up temp root permanently (never touches user's Recycle Bin)
        let _ = std::fs::remove_dir_all(to_long_path(&root));
    }
}
