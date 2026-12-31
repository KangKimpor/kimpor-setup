//! Recycle Bin through the shell namespace (list / restore / empty / info).
//! Blocking + COM: call off the UI thread.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{HWND, PROPERTYKEY, S_OK};
use windows::Win32::Storage::FileSystem::{GetDriveTypeW, GetLogicalDrives};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::Common::{ITEMIDLIST, STRRET};
use windows::Win32::System::SystemServices::{SFGAO_FOLDER, SFGAO_STREAM};
use windows::Win32::System::Variant::{PSTF_UTC, VARIANT, VariantToFileTime, VariantToStringAlloc, VariantToUInt64};
use windows::Win32::UI::Shell::{
    CMF_NORMAL, CMINVOKECOMMANDINFO, FOLDERID_RecycleBinFolder, IContextMenu, IEnumIDList, IShellFolder, IShellFolder2,
    KF_FLAG_DEFAULT, SHBindToObject, SHCONTF_FOLDERS, SHCONTF_INCLUDEHIDDEN, SHCONTF_NONFOLDERS,
    SHEmptyRecycleBinW, SHERB_NOCONFIRMATION, SHERB_NOPROGRESSUI, SHERB_NOSOUND, SHGDN_FORPARSING, SHGDN_NORMAL,
    FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOFX_SHOWELEVATIONPROMPT, SHCreateShellItemArray, SHGetKnownFolderIDList, SHQUERYRBINFO, SHQueryRecycleBinW, StrRetToBufW,
};
use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, DestroyMenu, SW_SHOWNORMAL};
use windows::core::{GUID, Interface, PCSTR, PCWSTR, s};

use crate::shell::ensure_com;

/// One item in the Recycle Bin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecycleItem {
    /// Original file name as shown by Explorer.
    pub name: String,
    /// Folder the item was deleted from.
    pub original_location: String,
    /// Deletion time, Unix milliseconds (UTC); 0 when unknown.
    pub deleted_ms: i64,
    pub size: u64,
    /// Real location inside `$Recycle.Bin\<SID>\$R...`; also the key used by [`restore`].
    pub parsing_path: String,
    pub is_dir: bool,
}

// {9B174B33-40FF-11D2-A27E-00C04FC30871}: pid 2 = original location, pid 3 = date deleted.
const FMTID_DISPLACED: GUID = GUID::from_u128(0x9B174B33_40FF_11D2_A27E_00C04FC30871);
const PKEY_DELETED_FROM: PROPERTYKEY = PROPERTYKEY { fmtid: FMTID_DISPLACED, pid: 2 };
const PKEY_DATE_DELETED: PROPERTYKEY = PROPERTYKEY { fmtid: FMTID_DISPLACED, pid: 3 };
// System.Size
const PKEY_SIZE: PROPERTYKEY =
    PROPERTYKEY { fmtid: GUID::from_u128(0xB725F130_47EF_101A_A5F1_02608C9EEBAC), pid: 12 };

struct Pidl(*mut ITEMIDLIST);
impl Drop for Pidl {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CoTaskMemFree(Some(self.0 as *const _)) }
        }
    }
}

fn bin_folder() -> anyhow::Result<IShellFolder2> {
    ensure_com();
    unsafe {
        let pidl = Pidl(SHGetKnownFolderIDList(&FOLDERID_RecycleBinFolder, KF_FLAG_DEFAULT.0 as u32, None)?);
        Ok(SHBindToObject::<_, _, IShellFolder2>(None, pidl.0, None)?)
    }
}

/// Calls `f(folder, relative_pidl)` for each item in the bin.
fn for_each_item(folder: &IShellFolder2, mut f: impl FnMut(&IShellFolder2, *mut ITEMIDLIST)) -> anyhow::Result<()> {
    unsafe {
        let mut en: Option<IEnumIDList> = None;
        let flags = (SHCONTF_FOLDERS.0 | SHCONTF_NONFOLDERS.0 | SHCONTF_INCLUDEHIDDEN.0) as u32;
        let hr = folder.EnumObjects(HWND::default(), flags, &mut en);
        if hr != S_OK {
            hr.ok()?; // S_FALSE with no enumerator = empty bin
            return Ok(());
        }
        let Some(en) = en else { return Ok(()) };
        loop {
            let mut item = [std::ptr::null_mut::<ITEMIDLIST>()];
            let mut fetched = 0u32;
            if en.Next(&mut item, Some(&mut fetched)) != S_OK || fetched == 0 {
                break;
            }
            let p = Pidl(item[0]);
            f(folder, p.0);
        }
    }
    Ok(())
}

fn display_name(folder: &IShellFolder2, pidl: *mut ITEMIDLIST, flags: windows::Win32::UI::Shell::SHGDNF) -> String {
    unsafe {
        let mut sr = STRRET::default();
        if folder.GetDisplayNameOf(pidl as *const _, flags, &mut sr).is_err() {
            return String::new();
        }
        let mut buf = [0u16; 1024];
        if StrRetToBufW(&mut sr, Some(pidl as *const _), &mut buf).is_ok() {
            crate::wide::from_wide(&buf)
        } else {
            String::new()
        }
    }
}

fn detail(folder: &IShellFolder2, pidl: *mut ITEMIDLIST, key: &PROPERTYKEY) -> Option<VARIANT> {
    unsafe { folder.GetDetailsEx(pidl as *const _, key).ok() }
}

fn read_item(folder: &IShellFolder2, pidl: *mut ITEMIDLIST) -> RecycleItem {
    // The bin reports the full original path as the "normal" name; keep only the file name.
    let full = display_name(folder, pidl, SHGDN_NORMAL);
    let name = full.rsplit('\\').next().unwrap_or(&full).to_string();
    let parsing_path = display_name(folder, pidl, SHGDN_FORPARSING);
    let original_location = detail(folder, pidl, &PKEY_DELETED_FROM)
        .and_then(|v| unsafe { VariantToStringAlloc(&v).ok() })
        .map(|p| unsafe {
            let s = p.to_string().unwrap_or_default();
            CoTaskMemFree(Some(p.0 as *const _));
            s
        })
        .unwrap_or_default();
    let deleted_ms = detail(folder, pidl, &PKEY_DATE_DELETED)
        .and_then(|v| unsafe { VariantToFileTime(&v, PSTF_UTC).ok() })
        .map(|ft| rf_core::format::filetime_to_unix_ms(((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64))
        .unwrap_or(0);
    let size = detail(folder, pidl, &PKEY_SIZE).and_then(|v| unsafe { VariantToUInt64(&v).ok() }).unwrap_or(0);
    // A compressed (zip) folder is a folder to the shell but also a stream (a file); only a folder the file system agrees is one is
    // drawn as one. The file system is asked only for what the shell calls a folder (the rest cost no extra call).
    let mut attrs: u32 = SFGAO_FOLDER.0 | SFGAO_STREAM.0;
    let shell_ok = unsafe { folder.GetAttributesOf(&[pidl as *const _], &mut attrs) }.is_ok();
    let shell_folder = shell_ok && attrs & SFGAO_FOLDER.0 != 0;
    let shell_stream = shell_ok && attrs & SFGAO_STREAM.0 != 0;
    // (a junction or a directory link is not a directory to a look that does not follow links: for those the shell decides)
    let fs_is_dir = if shell_folder {
        std::fs::symlink_metadata(&parsing_path).ok().and_then(|m| rf_core::recycle_bin::fs_dir_answer(m.is_dir(), m.file_type().is_symlink()))
    } else {
        None
    };
    let is_dir = shell_folder && rf_core::recycle_bin::is_real_folder(shell_folder, shell_stream, fs_is_dir);
    RecycleItem { name, original_location, deleted_ms, size, parsing_path, is_dir }
}

/// Counts of what the shell says about the bin's items against what the file system says (a read-only probe, counts only):
/// `(items, shell says folder, shell says folder and stream, file system says directory, shell says folder but the file system a file)`.
pub fn attribute_survey() -> anyhow::Result<(usize, usize, usize, usize, usize)> {
    let folder = bin_folder()?;
    let mut s = (0usize, 0usize, 0usize, 0usize, 0usize);
    for_each_item(&folder, |f, p| {
        s.0 += 1;
        let mut attrs: u32 = SFGAO_FOLDER.0 | SFGAO_STREAM.0;
        let ok = unsafe { f.GetAttributesOf(&[p as *const _], &mut attrs) }.is_ok();
        let (shell_folder, stream) = (ok && attrs & SFGAO_FOLDER.0 != 0, ok && attrs & SFGAO_STREAM.0 != 0);
        let fs_dir = std::fs::symlink_metadata(display_name(f, p, SHGDN_FORPARSING)).ok().map(|m| m.is_dir());
        s.1 += usize::from(shell_folder);
        s.2 += usize::from(shell_folder && stream);
        s.3 += usize::from(fs_dir == Some(true));
        s.4 += usize::from(shell_folder && fs_dir == Some(false));
    })?;
    Ok(s)
}

/// The keys as the shell lists them, for comparison with the direct listing.
pub fn list_keys_only() -> anyhow::Result<Vec<String>> {
    let folder = bin_folder()?;
    let mut out = Vec::new();
    for_each_item(&folder, |f, p| out.push(rf_core::recycle_bin::key_of(&display_name(f, p, SHGDN_FORPARSING))))?;
    Ok(out)
}

/// The bin's own verbs (restore, delete) are carried out by the shell's file engine; with no shell window they are refused with a true
/// message (`engine_guard::NoShellEngine`) instead of being started. There is no time limit on the verb itself once it runs: it has no
/// sign of life to wait for, and its conflict prompts wait for the user.
fn refuse_without_shell(op: crate::engine_guard::Op) -> anyhow::Result<()> {
    use crate::engine_guard::{NoShellEngine, Plan, plan, shell_present};
    match plan(op, shell_present()) {
        Plan::Shell => Ok(()),
        _ => Err(NoShellEngine { op }.into()),
    }
}

/// Lists everything in the Recycle Bin (all drives), in shell order.
pub fn list() -> anyhow::Result<Vec<RecycleItem>> {
    let folder = bin_folder()?;
    let mut out = Vec::new();
    for_each_item(&folder, |f, p| out.push(read_item(f, p)))?;
    Ok(out)
}

/// Restores `items` to their original locations by invoking the shell's "undelete" verb
/// (name-collision prompts come from the shell). Do not silently restore only part of a selection.
pub fn restore(items: &[RecycleItem]) -> anyhow::Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    // the bin's verb runs the shell's file engine: with no shell window it would sit in its own progress window for ever
    refuse_without_shell(crate::engine_guard::Op::RestoreFromBin)?;
    invoke_on(items, s!("undelete"))
}

/// What [`restore_moved`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Restored {
    /// Put back where they were deleted from.
    pub done: Vec<(std::path::PathBuf, std::path::PathBuf)>,
    /// No longer in the bin (emptied, restored, or deleted for good meanwhile).
    pub gone: usize,
    /// Their old place is taken: left in the bin for the shell's restore, which asks what to do (original, item in the bin).
    pub taken: Vec<(std::path::PathBuf, std::path::PathBuf)>,
}

/// Puts items the app itself deleted back where they were, by moving each one's `$R` entry back to its old path and removing the
/// `$I` record beside it: what the bin's "undelete" does, without the shell's engine. `pairs` are (original path, path in the bin), as
/// the delete recorded them. Checked between items, `cancel` stops it.
///
/// Issue 571: the undo of a delete ran the shell's verb, which never came back when the items were no longer in the bin (it waited on
/// something nobody saw), and Cancel could not reach into it; the Status Center showed the restore running for ever.
pub fn restore_moved(pairs: &[(std::path::PathBuf, std::path::PathBuf)], cancel: &dyn Fn() -> bool) -> Restored {
    let mut out = Restored::default();
    for (orig, bin) in pairs {
        if cancel() {
            break;
        }
        if std::fs::symlink_metadata(bin).is_err() {
            out.gone += 1;
            continue;
        }
        if std::fs::symlink_metadata(orig).is_ok() {
            out.taken.push((orig.clone(), bin.clone()));
            continue;
        }
        if let Some(dir) = orig.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        match std::fs::rename(bin, orig) {
            Ok(()) => {
                out.done.push((orig.clone(), bin.clone()));
                if let Some(info) = info_record_of(bin) {
                    let _ = std::fs::remove_file(info);
                }
            }
            // (another volume, a lock: the shell's restore may still manage it)
            Err(e) => {
                log::warn!("restore {}: {e}", orig.display());
                out.taken.push((orig.clone(), bin.clone()));
            }
        }
    }
    if !out.done.is_empty() {
        // (the bin may be empty now: its icon and views are told, as after a fast recycle)
        crate::fastrecycle::notify_bin();
    }
    out
}

/// The `$I` record of a bin entry `$R…` (same folder, same rest of the name).
fn info_record_of(bin: &std::path::Path) -> Option<std::path::PathBuf> {
    let name = bin.file_name()?.to_string_lossy().into_owned();
    let rest = strip_bin_prefix(&name, "$R")?;
    Some(bin.with_file_name(format!("$I{rest}")))
}

/// Cuts `items` to the clipboard with the bin's own "cut" verb, as Explorer's Ctrl+X in the bin does: a paste then restores them into
/// the folder pasted into, under their own names, and the bin forgets them (a Discord request, 2026-11-29: "use Ctrl + X on a file or
/// folder directly in the Recycle Bin, rather than having to restore it, locate it in its original folder, and then move it"). The
/// paste must be the shell's too (`ctxmenu::invoke_verb` "paste" on the folder): the clipboard holds the bin's `$R` names.
pub fn cut(items: &[RecycleItem]) -> anyhow::Result<()> {
    if items.is_empty() {
        return Ok(());
    }
    invoke_on(items, s!("cut"))
}

/// The bin's own data object for its items whose keys (`rf_core::recycle_bin::key_of` of the parsing path) are `keys`: what File
/// Explorer drags out of the bin. Dropped on a folder it restores the items there under their own names; its file list (`CF_HDROP`)
/// holds their `$R` names, which is all a window that only reads paths sees (ours: [`drop_into`]).
fn data_object(keys: &[String]) -> anyhow::Result<windows::Win32::System::Com::IDataObject> {
    let folder = bin_folder()?;
    let found = find_by_keys(&folder, keys)?;
    anyhow::ensure!(!found.is_empty() && found.len() == keys.len(), crate::tr::tr("Öğeler Geri Dönüşüm Kutusu'nda bulunamadı"));
    let raw: Vec<*const ITEMIDLIST> = found.iter().map(|p| p.0 as *const _).collect();
    Ok(unsafe { folder.GetUIObjectOf(HWND::default(), &raw, None)? })
}

/// Drags items of the bin out of the app, as File Explorer drags them out of its bin (issue 1817: "Cannot drag files from Recycle
/// Bin to another folder"): let go over a folder, they are restored there under their own names. A move only, as Explorer's bin
/// allows. Runs the modal drag on the calling thread, the drag thread (`sta::run_drag`), like `dnd::drag_out`.
pub fn drag_out(owner: HWND, ui_thread: u32, keys: &[String]) -> anyhow::Result<windows::Win32::System::Ole::DROPEFFECT> {
    let data = data_object(keys)?;
    crate::dnd::drag_data(owner, ui_thread, data, windows::Win32::System::Ole::DROPEFFECT_MOVE)
}

/// Items of the bin dropped on one of our windows, given as the `$R` paths of the drop's file list: the bin's own data object for
/// them is dropped on `dir` with the shell, which restores them there under their own names. Moving the `$R` paths with our own
/// engine would leave them named `$R…` and leave their `$I` records in the bin. Call on the shell STA thread (`sta::run`).
pub fn drop_into(owner: HWND, dir: &std::path::Path, bin_paths: &[std::path::PathBuf]) -> anyhow::Result<()> {
    // (the shell's file engine does the move: with no shell window it would sit in its own progress window for ever)
    refuse_without_shell(crate::engine_guard::Op::RestoreFromBin)?;
    let keys: Vec<String> = bin_paths.iter().map(|p| p.to_string_lossy().into_owned()).collect();
    let data = data_object(&keys)?;
    crate::sendto::drop_data(owner, dir, &data, windows::Win32::System::Ole::DROPEFFECT_MOVE)
}

/// Whether `path` lies inside a Recycle Bin (`X:\$Recycle.Bin\...`): what the bin's "cut" puts on the clipboard.
pub fn in_bin(path: &std::path::Path) -> bool {
    path.to_string_lossy().to_lowercase().contains("\\$recycle.bin\\")
}

/// Invokes the bin's verb `verb` on the items of the bin that are `items`.
fn invoke_on(items: &[RecycleItem], verb: PCSTR) -> anyhow::Result<()> {
    let folder = bin_folder()?;
    let wanted: Vec<String> = items.iter().map(|i| i.parsing_path.clone()).collect();
    // (the ID lists are kept alive past the lookup: the verb is invoked on them)
    let found = find_by_keys(&folder, &wanted)?;
    anyhow::ensure!(!found.is_empty() && found.len() == wanted.len(), crate::tr::tr("Öğeler Geri Dönüşüm Kutusu'nda bulunamadı"));
    unsafe {
        let raw: Vec<*const ITEMIDLIST> = found.iter().map(|p| p.0 as *const _).collect();
        let cm: IContextMenu = folder.GetUIObjectOf(HWND::default(), &raw, None)?;
        let menu = CreatePopupMenu()?;
        let res = (|| -> anyhow::Result<()> {
            cm.QueryContextMenu(menu, 0, 1, 0x7FFF, CMF_NORMAL).ok()?;
            let info = CMINVOKECOMMANDINFO {
                cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32,
                lpVerb: verb,
                nShow: SW_SHOWNORMAL.0,
                ..Default::default()
            };
            cm.InvokeCommand(&info)?;
            Ok(())
        })();
        let _ = DestroyMenu(menu);
        res
    }
}

/// Keep the spelling for ParseDisplayName (issue 2113). Unicode lowercasing can change a path's length.
fn find_by_keys(folder: &IShellFolder2, wanted: &[String]) -> anyhow::Result<Vec<Pidl>> {
    let bin: IShellFolder = folder.cast()?;
    let mut asked = HashSet::new();
    let mut found = Vec::new();
    for path in wanted {
        let key = rf_core::recycle_bin::key_of(path);
        if path.is_empty() || !asked.insert(key.clone()) {
            continue;
        }
        let w: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
        let mut child = std::ptr::null_mut();
        let result = unsafe { bin.ParseDisplayName(HWND::default(), None, PCWSTR(w.as_ptr()), None, &mut child, std::ptr::null_mut()) };
        if let Err(e) = result {
            // Only a missing item may be skipped. A partial selection on a shell error would silently omit files.
            if std::fs::symlink_metadata(path).is_err_and(|err| err.kind() == std::io::ErrorKind::NotFound) {
                continue;
            }
            return Err(e.into());
        }
        let pidl = Pidl(child);
        anyhow::ensure!(!child.is_null() && rf_core::recycle_bin::key_of(&display_name(folder, child, SHGDN_FORPARSING)) == key,
            crate::tr::tr("Öğeler Geri Dönüşüm Kutusu'nda bulunamadı"));
        found.push(pidl);
    }
    Ok(found)
}

/// The items of the bin whose keys are `keys`, as the shell's listing shows them, found from the keys themselves. A key the bin
/// does not have any more is left out. What the undo of a delete asks for instead of listing the whole bin and keeping the items
/// whose path matched (issue 2113: that listing asks the file system for every item one after the other, minutes for a big bin).
pub fn items_by_keys(keys: &[String]) -> anyhow::Result<Vec<RecycleItem>> {
    let folder = bin_folder()?;
    let found = find_by_keys(&folder, keys)?;
    Ok(found.iter().map(|p| read_item(&folder, p.0)).collect())
}

/// Flags for the first (quiet) pass of deleting items from the Recycle Bin: suppresses duplicate confirmations and
/// keeps the empty, frozen shell progress window away (issue #870).
const BIN_DELETE_QUIET_FLAGS: u32 = FOF_NOCONFIRMATION.0 | FOF_NOERRORUI.0 | FOF_SILENT.0;

/// Flags for the elevation retry pass when the quiet pass hit an access-denied / elevation-required error on a
/// protected item (such as a folder originally from `C:\ProgramData`, issue #4819): keeps `FOF_NOCONFIRMATION`
/// because rustyfiles already confirmed, enables `FOFX_SHOWELEVATIONPROMPT`, and omits `FOF_NOERRORUI`/`FOF_SILENT`
/// so Windows can present its administrator / UAC elevation prompt.
const BIN_DELETE_ELEVATE_FLAGS: u32 = FOF_NOCONFIRMATION.0 | FOFX_SHOWELEVATIONPROMPT.0;

/// Deletes exactly the items whose keys are given, for good: the shell's file engine deletes the bin's own items (built from the
/// bin's ID list and theirs), so the item's `$R` data and `$I` record go together, and its scope is only the items found by key.
/// No keys, or none found: an error, nothing is deleted.
pub fn delete_by_keys(keys: &[String]) -> anyhow::Result<()> {
    anyhow::ensure!(!keys.is_empty(), "no items to delete");
    refuse_without_shell(crate::engine_guard::Op::DeleteFromBin)?;
    let folder = bin_folder()?;
    let found = find_by_keys(&folder, keys)?;
    anyhow::ensure!(!found.is_empty(), crate::tr::tr("Öğeler Geri Dönüşüm Kutusu'nda bulunamadı"));
    anyhow::ensure!(found.len() <= keys.len(), "more items matched than were asked for");
    // Through the shell's file engine, told not to ask: our own dialog has asked already. The bin's "delete" verb asked again in a
    // window of its own whatever the flags said (seen 2026-12-03: SEE_MASK_FLAG_NO_UI did not keep it away), with no owner, so it
    // could open behind rustyfiles and look like an empty, frozen dialog (issue 870). The engine's own progress window is left out
    // too (FOF_SILENT): it still came up empty and frozen, as it opened on the shell thread, which does not paint while the engine
    // works, and it took the foreground from rustyfiles (issue 870 again in 1.1.6; measured with the test below).
    // If that quiet pass hits an access-denied / elevation-required failure (e.g. a folder from ProgramData, issue #4819),
    // retry only the remaining items with `BIN_DELETE_ELEVATE_FLAGS` so Windows can ask for administrator rights.
    let root = Pidl(unsafe { SHGetKnownFolderIDList(&FOLDERID_RecycleBinFolder, KF_FLAG_DEFAULT.0 as u32, None)? });
    let mut initial = Some(found);
    run_delete_passes(
        |flags| {
            let pidls = match initial.take() {
                Some(first) => first,
                None => {
                    let remaining = find_by_keys(&folder, keys)?;
                    if remaining.is_empty() {
                        return Ok(None);
                    }
                    remaining
                }
            };
            let children: Vec<*const ITEMIDLIST> = pidls.iter().map(|p| p.0 as *const _).collect();
            let items = unsafe { SHCreateShellItemArray(Some(root.0), None, Some(&children))? };
            crate::fileops::delete_array_pass(&items, flags).map(Some)
        },
        crate::fastrecycle::notify_bin,
    )
}

/// Runs the quiet Recycle Bin delete pass first, retrying remaining items with [`BIN_DELETE_ELEVATE_FLAGS`] only when
/// the quiet pass recorded an access-denied or elevation-required error (issue #4819).
fn run_delete_passes(
    mut run_pass: impl FnMut(u32) -> anyhow::Result<Option<crate::fileops::DeleteArrayPass>>,
    notify: impl FnOnce(),
) -> anyhow::Result<()> {
    let Some(first) = run_pass(BIN_DELETE_QUIET_FLAGS)? else {
        return finish_delete_items(false, notify);
    };
    let needs_elevation = first.failures.iter().any(|&hr| crate::fileops::needs_rights(hr));
    if !needs_elevation {
        if let Some(err) = first.perform_err {
            notify();
            return Err(err.into());
        }
        return finish_delete_items(first.aborted, notify);
    }
    match run_pass(BIN_DELETE_ELEVATE_FLAGS)? {
        Some(second) => {
            if let Some(err) = second.perform_err {
                notify();
                return Err(err.into());
            }
            finish_delete_items(second.aborted, notify)
        }
        None => finish_delete_items(false, notify),
    }
}

fn finish_delete_items(aborted: bool, notify: impl FnOnce()) -> anyhow::Result<()> {
    // Deleting bin items through IFileOperation does not update the shell's Recycle Bin icon state on its own (issue 1844).
    notify();
    anyhow::ensure!(!aborted, "the deletion was cancelled");
    Ok(())
}

/// Keep the same directories for both checks (issue 2113). A disconnected drive must make verification
/// fail, not turn every item on it into a successful deletion. Only the selected drives can be affected.
pub struct ShellBin {
    dirs: Vec<PathBuf>,
    paths: HashMap<String, String>,
}

impl ShellBin {
    pub fn new(paths: &[String]) -> Self {
        let dirs: HashSet<_> = paths.iter().filter_map(|p| Path::new(p).parent().map(Path::to_owned)).collect();
        let paths = paths.iter().map(|p| (rf_core::recycle_bin::key_of(p), p.clone())).collect();
        Self { dirs: dirs.into_iter().collect(), paths }
    }
}

const SHELL_LIMIT: std::time::Duration = std::time::Duration::from_secs(600);

impl rf_core::recycle_bin::BinBackend for ShellBin {
    fn list_keys(&self) -> anyhow::Result<Vec<String>> {
        keys_of_dirs(&self.dirs)
    }
    fn delete_keys(&self, keys: &[String]) -> anyhow::Result<()> {
        let paths = keys.iter().map(|k| self.paths.get(k).cloned()).collect::<Option<Vec<_>>>()
            .ok_or_else(|| anyhow::anyhow!(crate::tr::tr("Öğeler Geri Dönüşüm Kutusu'nda bulunamadı")))?;
        crate::sta::call(SHELL_LIMIT, move || delete_by_keys(&paths)).unwrap_or_else(|| Err(anyhow::Error::new(rf_core::recycle_bin::TimedOut)))
    }
}

/// Empties the bin on all drives. With `confirm == false` no confirmation dialog, progress UI or
/// sound is shown (the caller is expected to have asked already).
pub fn empty(confirm: bool) -> anyhow::Result<()> {
    ensure_com();
    let flags = if confirm { 0 } else { SHERB_NOCONFIRMATION | SHERB_NOPROGRESSUI | SHERB_NOSOUND };
    unsafe { SHEmptyRecycleBinW(crate::fileops::dialog_owner(), PCWSTR::null(), flags)? };
    Ok(())
}

pub use rf_core::recycle_bin::FastDeleteOutcome;

/// A Recycle Bin folder belonging to the user, tagged with whether our direct engine may act on it.
#[derive(Debug, Clone)]
struct BinRoot {
    dir: PathBuf,
    /// False for FAT/exFAT (`X:\$Recycle.Bin` is shared by all users) or when `$Recycle.Bin` or the
    /// SID folder fails `fastrecycle::safe_bin_dir` (reparse point or wrong owner).
    direct_allowed: bool,
}

/// Empties the bin on all drives and verifies the result (issue 5160).
/// When `confirm == false` the user already confirmed, so this snapshots valid bin items with
/// `load_records`-style listing and runs the direct parallel engine with per-item [`delete_by_keys`]
/// fallback (never calling `SHEmptyRecycleBinW`, so items recycled after the snapshot stay untouched).
pub fn empty_verified(confirm: bool) -> rf_core::recycle_bin::EmptyReport {
    if confirm {
        struct SystemEmpty;
        impl rf_core::recycle_bin::EmptyBackend for SystemEmpty {
            fn count(&self) -> anyhow::Result<u64> {
                info().map(|(n, _)| n)
            }
            fn empty(&self) -> anyhow::Result<()> {
                empty(true)
            }
        }
        return rf_core::recycle_bin::empty_through(&SystemEmpty);
    }
    let (roots, complete) = match user_dirs_classified() {
        Ok(v) => v,
        Err(e) => {
            return rf_core::recycle_bin::EmptyReport {
                unknown: true,
                error: Some(format!("{e:#}")),
                ..Default::default()
            };
        }
    };
    let dirs: Vec<PathBuf> = roots.iter().map(|r| r.dir.clone()).collect();
    let mut items = Vec::new();
    let listing = visit_records(&dirs, &|| false, |item| {
        items.push(item);
        true
    });
    let complete = complete && listing.errors == 0;
    if items.is_empty() {
        return if complete {
            rf_core::recycle_bin::EmptyReport::default()
        } else {
            rf_core::recycle_bin::EmptyReport {
                unknown: true,
                error: Some("incomplete recycle bin listing".to_string()),
                ..Default::default()
            }
        };
    }
    let sid = crate::dock::startuser::current_sid();
    let outcome = delete_fast_in_roots(
        &items,
        &roots,
        sid.as_deref(),
        default_shell_fallback,
        std::sync::Arc::new(crate::fastrecycle::notify_bin),
    );
    let mut report = empty_report_of(&outcome);
    if !complete {
        report.unknown = true;
        report.error.get_or_insert_with(|| "incomplete recycle bin listing".to_string());
    }
    report
}

/// Empties only the confirmed `items` (taken when the user confirmed), using our parallel direct
/// engine and checked per-item shell fallback for whatever remains.
pub fn empty_bin_for_items(items: &[RecycleItem]) -> FastDeleteOutcome {
    delete_fast(items)
}

fn empty_report_of(outcome: &FastDeleteOutcome) -> rf_core::recycle_bin::EmptyReport {
    rf_core::recycle_bin::EmptyReport {
        before: outcome.report.requested as u64,
        deleted: outcome.report.deleted as u64,
        left: outcome.report.left as u64,
        error: outcome.report.error.clone(),
        unknown: outcome.report.unknown,
    }
}

fn all_left_outcome(items: &[RecycleItem], error: String) -> FastDeleteOutcome {
    let mut asked: Vec<String> = items.iter().map(|i| rf_core::recycle_bin::key_of(&i.parsing_path)).collect();
    asked.sort();
    asked.dedup();
    let count = asked.len();
    FastDeleteOutcome {
        report: rf_core::recycle_bin::DeleteReport {
            requested: count,
            deleted: 0,
            left: count,
            collateral: 0,
            error: Some(error),
            unknown: false,
        },
        failed_keys: asked,
    }
}

const FALLBACK_NOT_STARTED: u8 = 0;
const FALLBACK_STARTED: u8 = 1;
const FALLBACK_GIVEN_UP: u8 = 2;

/// Coordinates a queued shell fallback job with its caller's timeout so a job that has not
/// started yet does nothing after timeout, and a late-finishing job still notifies once.
struct FallbackGate {
    state: std::sync::atomic::AtomicU8,
    caller_gave_up: std::sync::atomic::AtomicBool,
}

impl FallbackGate {
    fn new() -> Self {
        Self {
            state: std::sync::atomic::AtomicU8::new(FALLBACK_NOT_STARTED),
            caller_gave_up: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn claim_start(&self) -> bool {
        use std::sync::atomic::Ordering;
        self.state.compare_exchange(FALLBACK_NOT_STARTED, FALLBACK_STARTED, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }

    fn give_up(&self) -> bool {
        use std::sync::atomic::Ordering;
        self.caller_gave_up.store(true, Ordering::Release);
        matches!(
            self.state.compare_exchange(FALLBACK_NOT_STARTED, FALLBACK_GIVEN_UP, Ordering::AcqRel, Ordering::Acquire),
            Err(FALLBACK_STARTED)
        )
    }

    fn caller_timed_out(&self) -> bool {
        self.caller_gave_up.load(std::sync::atomic::Ordering::Acquire)
    }
}

fn notify_once(notified: &std::sync::atomic::AtomicBool, notify: &(dyn Fn() + Send + Sync)) {
    if !notified.swap(true, std::sync::atomic::Ordering::AcqRel) {
        notify();
    }
}

#[derive(Debug, Default)]
struct CheckedFallbackResult {
    mismatched_keys: Vec<String>,
    unreachable_keys: Vec<String>,
    error: Option<String>,
    ran_any_pass: bool,
    timed_out: bool,
    skipped_given_up: bool,
}

fn filter_matching_for_pass(items: &[RecycleItem]) -> (Vec<RecycleItem>, Vec<String>, Vec<String>) {
    let mut matched = Vec::new();
    let mut mismatched = Vec::new();
    let mut unreachable = Vec::new();
    for it in items {
        let path = Path::new(&it.parsing_path);
        let (Some(parent), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str())) else {
            mismatched.push(rf_core::recycle_bin::key_of(&it.parsing_path));
            continue;
        };
        let Some(rest) = strip_bin_prefix(name, "$R") else {
            mismatched.push(rf_core::recycle_bin::key_of(&it.parsing_path));
            continue;
        };
        let i_path = parent.join(format!("$I{rest}"));
        match verify_record_matches(it, &i_path) {
            Ok(()) => matched.push(it.clone()),
            Err(false) => mismatched.push(rf_core::recycle_bin::key_of(&it.parsing_path)),
            Err(true) => unreachable.push(rf_core::recycle_bin::key_of(&it.parsing_path)),
        }
    }
    (matched, mismatched, unreachable)
}

/// Checks `$I` records immediately before the quiet pass and again before the elevation retry pass.
/// If `gate` shows the caller already gave up before starting, does nothing at all.
fn run_checked_fallback_passes(
    items: &[RecycleItem],
    gate: &FallbackGate,
    mut verify: impl FnMut(&[RecycleItem]) -> (Vec<RecycleItem>, Vec<String>, Vec<String>),
    mut run_pass: impl FnMut(&[String], u32) -> anyhow::Result<Option<crate::fileops::DeleteArrayPass>>,
) -> CheckedFallbackResult {
    if !gate.claim_start() {
        return CheckedFallbackResult { skipped_given_up: true, ..Default::default() };
    }
    let mut mismatched_keys = Vec::new();
    let mut unreachable_keys = Vec::new();

    let (matched1, mis1, unreach1) = verify(items);
    mismatched_keys.extend(mis1);
    unreachable_keys.extend(unreach1);
    if matched1.is_empty() {
        let error = (!mismatched_keys.is_empty()).then(record_mismatch_error);
        return CheckedFallbackResult { mismatched_keys, unreachable_keys, error, ..Default::default() };
    }
    let paths1: Vec<String> = matched1.iter().map(|i| i.parsing_path.clone()).collect();
    let first = match run_pass(&paths1, BIN_DELETE_QUIET_FLAGS) {
        Ok(Some(pass)) => pass,
        Ok(None) => {
            let error = (!mismatched_keys.is_empty()).then(record_mismatch_error);
            return CheckedFallbackResult { mismatched_keys, unreachable_keys, error, ran_any_pass: true, ..Default::default() };
        }
        Err(e) => {
            return CheckedFallbackResult { mismatched_keys, unreachable_keys, error: Some(format!("{e:#}")), ran_any_pass: true, ..Default::default() };
        }
    };

    let needs_elevation = first.failures.iter().any(|&hr| crate::fileops::needs_rights(hr));
    if !needs_elevation {
        let error = first
            .perform_err
            .map(|e| e.to_string())
            .or_else(|| first.aborted.then(|| "the deletion was cancelled".to_string()))
            .or_else(|| (!mismatched_keys.is_empty()).then(record_mismatch_error));
        return CheckedFallbackResult { mismatched_keys, unreachable_keys, error, ran_any_pass: true, ..Default::default() };
    }

    // What the quiet pass deleted has lost its record too: checked again it would read as changed, and an item that is gone would
    // be reported as left. Only what is still there is checked and tried again.
    let remaining: Vec<RecycleItem> = matched1.into_iter().filter(|i| probe_item_state(Path::new(&i.parsing_path)) != ItemState::Deleted).collect();
    let (matched2, mis2, unreach2) = verify(&remaining);
    mismatched_keys.extend(mis2);
    unreachable_keys.extend(unreach2);
    if matched2.is_empty() {
        let error = (!mismatched_keys.is_empty()).then(record_mismatch_error);
        return CheckedFallbackResult { mismatched_keys, unreachable_keys, error, ran_any_pass: true, ..Default::default() };
    }
    let paths2: Vec<String> = matched2.iter().map(|i| i.parsing_path.clone()).collect();
    let error = match run_pass(&paths2, BIN_DELETE_ELEVATE_FLAGS) {
        Ok(Some(second)) => second
            .perform_err
            .map(|e| e.to_string())
            .or_else(|| second.aborted.then(|| "the deletion was cancelled".to_string()))
            .or_else(|| (!mismatched_keys.is_empty()).then(record_mismatch_error)),
        Ok(None) => (!mismatched_keys.is_empty()).then(record_mismatch_error),
        Err(e) => Some(format!("{e:#}")),
    };
    CheckedFallbackResult { mismatched_keys, unreachable_keys, error, ran_any_pass: true, ..Default::default() }
}

fn finish_late_fallback_notify(
    items: &[RecycleItem],
    res: &CheckedFallbackResult,
    gate: &FallbackGate,
    notified: &std::sync::atomic::AtomicBool,
    notify: &(dyn Fn() + Send + Sync),
) {
    if !gate.caller_timed_out() || !res.ran_any_pass || res.skipped_given_up {
        return;
    }
    let skip: HashSet<String> = res
        .mismatched_keys
        .iter()
        .chain(res.unreachable_keys.iter())
        .cloned()
        .collect();
    let any_deleted = items.iter().any(|it| {
        let k = rf_core::recycle_bin::key_of(&it.parsing_path);
        !skip.contains(&k) && probe_item_state(Path::new(&it.parsing_path)) == ItemState::Deleted
    });
    if any_deleted {
        notify_once(notified, notify);
    }
}

fn default_shell_fallback(
    remaining: &[RecycleItem],
    notified: std::sync::Arc<std::sync::atomic::AtomicBool>,
    notify: std::sync::Arc<dyn Fn() + Send + Sync>,
) -> CheckedFallbackResult {
    // Only the fallback needs the shell; with no shell window the direct engine already ran.
    if !crate::engine_guard::shell_present() {
        return CheckedFallbackResult {
            error: Some(format!("{}", crate::engine_guard::NoShellEngine { op: crate::engine_guard::Op::DeleteFromBin })),
            ..Default::default()
        };
    }
    let gate = std::sync::Arc::new(FallbackGate::new());
    let gate_bg = std::sync::Arc::clone(&gate);
    let items_bg = remaining.to_vec();
    let res = crate::sta::call(SHELL_LIMIT, move || {
        let res = run_checked_fallback_passes(&items_bg, &gate_bg, filter_matching_for_pass, |paths, flags| {
            let folder = bin_folder()?;
            let found = find_by_keys(&folder, paths)?;
            if found.is_empty() {
                return Ok(None);
            }
            anyhow::ensure!(found.len() <= paths.len(), "more items matched than were asked for");
            let root = Pidl(unsafe { SHGetKnownFolderIDList(&FOLDERID_RecycleBinFolder, KF_FLAG_DEFAULT.0 as u32, None)? });
            let children: Vec<*const ITEMIDLIST> = found.iter().map(|p| p.0 as *const _).collect();
            let arr = unsafe { SHCreateShellItemArray(Some(root.0), None, Some(&children))? };
            crate::fileops::delete_array_pass(&arr, flags).map(Some)
        });
        finish_late_fallback_notify(&items_bg, &res, &gate_bg, &notified, &*notify);
        res
    });
    match res {
        Some(res) => res,
        None => {
            gate.give_up();
            CheckedFallbackResult {
                timed_out: true,
                error: Some(format!("{}", rf_core::recycle_bin::TimedOut)),
                ..Default::default()
            }
        }
    }
}

/// Deletes confirmed `items` directly from this user's Recycle Bin folders in parallel
/// (verifying each `$I` record before removing `$R` and removing its `$I` right after),
/// falling back to the checked shell passes only for remaining items and notifying once.
pub fn delete_fast(items: &[RecycleItem]) -> FastDeleteOutcome {
    let sid = crate::dock::startuser::current_sid();
    let (roots, _complete) = match user_dirs_classified() {
        Ok(v) => v,
        Err(e) => return all_left_outcome(items, format!("{e:#}")),
    };
    delete_fast_in_roots(
        items,
        &roots,
        sid.as_deref(),
        default_shell_fallback,
        std::sync::Arc::new(crate::fastrecycle::notify_bin),
    )
}

/// Single case-insensitive predicate for `$R`/`$I` bin entry names.
fn strip_bin_prefix<'a>(name: &'a str, prefix: &str) -> Option<&'a str> {
    if name.len() <= 2 || name.contains(['\\', '/', ':', '\0']) {
        return None;
    }
    name.get(..2).filter(|p| p.eq_ignore_ascii_case(prefix)).map(|_| &name[2..])
}

fn is_bin_data_name(name: &str) -> bool {
    strip_bin_prefix(name, "$R").is_some()
}

fn is_bin_info_name(name: &str) -> bool {
    strip_bin_prefix(name, "$I").is_some()
}

fn trim_root_slash(s: &str) -> &str {
    if s.len() > 3 { s.trim_end_matches('\\') } else { s }
}

fn split_original(original: &str) -> (String, String) {
    match original.rsplit_once('\\') {
        // (the shell shows the root of a drive with its backslash: "D:\", not "D:")
        Some((folder, name)) => (if folder.ends_with(':') { format!("{folder}\\") } else { folder.to_string() }, name.to_string()),
        None => (String::new(), original.to_string()),
    }
}

fn record_matches_item(item: &RecycleItem, rec: &InfoRecord) -> bool {
    let (rec_loc, rec_name) = split_original(&rec.original);
    rec_name == item.name
        && rec_loc == item.original_location
        && rf_core::format::filetime_to_unix_ms(rec.deleted) == item.deleted_ms
        && rec.size == item.size
}

fn root_reachable(parent: &Path) -> bool {
    std::fs::symlink_metadata(parent).is_ok()
}

/// Re-reads `i_path` and checks it still matches `item`.
/// `Err(true)` means the parent bin root is unreachable (unknown outcome); `Err(false)` means the
/// record is missing, unreadable, or mismatched (leave the item alone, do not send to fallback).
fn verify_record_matches(item: &RecycleItem, i_path: &Path) -> Result<(), bool> {
    let Some(parent) = i_path.parent() else { return Err(false) };
    let file = match std::fs::File::open(i_path) {
        Ok(f) => f,
        Err(_) => return Err(!root_reachable(parent)),
    };
    match read_record(file) {
        Ok(Some(rec)) if record_matches_item(item, &rec) => Ok(()),
        Ok(_) => Err(false),
        Err(_) => Err(!root_reachable(parent)),
    }
}

/// Pure scope check for direct Recycle Bin deletion: `raw` must be a direct child of one of
/// `bin_roots`, with a `$R...` name (case-insensitive, longer than `$R`), no `..`/`.` segments,
/// no trailing separators, no relative parts, no forward/double slashes, and no alternate data streams.
/// Returns `(data_path, matching_info_path)` when accepted.
fn validate_bin_item(raw: &str, bin_roots: &[PathBuf]) -> Option<(PathBuf, PathBuf)> {
    if raw.is_empty() || bin_roots.is_empty() {
        return None;
    }
    if raw.contains(['/', '\0']) || raw.ends_with('\\') {
        return None;
    }
    let bytes = raw.as_bytes();
    if bytes.len() < 3 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' || bytes[2] != b'\\' {
        return None;
    }
    if raw.split('\\').skip(1).any(|seg| seg.is_empty() || seg == "." || seg == "..") {
        return None;
    }
    let (parent, name) = raw.rsplit_once('\\')?;
    let rest = strip_bin_prefix(name, "$R")?;
    let parent_key = rf_core::recycle_bin::key_of(parent);
    let in_root = bin_roots.iter().any(|root| {
        let root_str = root.to_string_lossy();
        rf_core::recycle_bin::key_of(trim_root_slash(&root_str)) == parent_key
    });
    if !in_root {
        return None;
    }
    Some((PathBuf::from(raw), PathBuf::from(parent).join(format!("$I{rest}"))))
}

fn find_root<'a>(parent: &Path, roots: &'a [BinRoot]) -> Option<&'a BinRoot> {
    let parent_key = rf_core::recycle_bin::key_of(&parent.to_string_lossy());
    roots.iter().find(|r| {
        let root_str = r.dir.to_string_lossy();
        rf_core::recycle_bin::key_of(trim_root_slash(&root_str)) == parent_key
    })
}

fn refused_error() -> String {
    crate::tr::tr("Geçersiz Geri Dönüşüm Kutusu öğesi reddedildi").to_string()
}

fn record_mismatch_error() -> String {
    crate::tr::tr("Liste değişti. Öğeleri yeniden seçin.").to_string()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ItemState {
    Deleted,
    Left,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DirectStep {
    Deleted,
    NeedsFallback,
    Mismatch,
    Unknown,
}

/// Removes one validated `$R` entry directly without following links or junctions.
fn remove_one_data(r_path: &Path, tracker: &std::sync::Arc<crate::fileops::Tracker>, single_item: bool) {
    use std::os::windows::fs::MetadataExt;
    use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT};
    let Ok(m) = std::fs::symlink_metadata(r_path) else { return };
    let attrs = m.file_attributes();
    if attrs & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
        let res = if attrs & FILE_ATTRIBUTE_DIRECTORY.0 != 0 {
            crate::fastdelete::remove_link_or_dir(r_path)
        } else {
            crate::fastdelete::remove_file(r_path)
        };
        if let Err(e) = res {
            log::info!("recycle fastdelete: link {} ({e})", r_path.display());
        }
    } else if m.is_dir() {
        let threads = if single_item {
            crate::fastdelete::threads_for(std::slice::from_ref(&r_path.to_path_buf()))
        } else {
            1
        };
        if let Err(e) = crate::fastdelete::delete_without_shell(std::slice::from_ref(&r_path.to_path_buf()), std::sync::Arc::clone(tracker), threads) {
            log::info!("recycle fastdelete: dir {} ({e})", r_path.display());
        }
    } else if let Err(e) = crate::fastdelete::remove_file(r_path) {
        log::info!("recycle fastdelete: {} ({e})", r_path.display());
    }
}

/// Verifies a single `$R` item is gone; `NotFound` counts as gone only while its bin root is reachable.
fn probe_item_state(r_path: &Path) -> ItemState {
    let Some(parent) = r_path.parent() else { return ItemState::Left };
    match std::fs::symlink_metadata(r_path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            if root_reachable(parent) { ItemState::Deleted } else { ItemState::Unknown }
        }
        Err(_) => {
            if root_reachable(parent) { ItemState::Left } else { ItemState::Unknown }
        }
        Ok(_) => ItemState::Left,
    }
}

struct PreparedItem {
    key: String,
    item: RecycleItem,
    r_path: PathBuf,
    i_path: PathBuf,
}

/// True when `raw` is structurally a valid Recycle Bin entry path for `user_sid`
/// (`X:\$Recycle.Bin\<SID>\$R...` or FAT/exFAT `X:\$Recycle.Bin\$R...`). Used when a drive
/// disappears between confirmation and root discovery so it reports `unknown`, not `refused`.
fn is_valid_user_bin_path(raw: &str, user_sid: &str) -> bool {
    if raw.is_empty() || raw.contains(['/', '\0']) || raw.ends_with('\\') {
        return false;
    }
    let bytes = raw.as_bytes();
    if bytes.len() < 3 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' || bytes[2] != b'\\' {
        return false;
    }
    let parts: Vec<&str> = raw.split('\\').skip(1).collect();
    if parts.iter().any(|seg| seg.is_empty() || *seg == "." || *seg == "..") {
        return false;
    }
    match parts.as_slice() {
        [top, sid, name] => {
            top.eq_ignore_ascii_case("$Recycle.Bin")
                && sid.eq_ignore_ascii_case(user_sid)
                && is_bin_data_name(name)
        }
        [top, name] => top.eq_ignore_ascii_case("$Recycle.Bin") && is_bin_data_name(name),
        _ => false,
    }
}

fn delete_fast_in_roots(
    items: &[RecycleItem],
    roots: &[BinRoot],
    user_sid: Option<&str>,
    shell_fallback: impl FnOnce(
        &[RecycleItem],
        std::sync::Arc<std::sync::atomic::AtomicBool>,
        std::sync::Arc<dyn Fn() + Send + Sync>,
    ) -> CheckedFallbackResult,
    notify: std::sync::Arc<dyn Fn() + Send + Sync>,
) -> FastDeleteOutcome {
    use rf_core::recycle_bin::{DeleteReport, key_of};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    let root_paths: Vec<PathBuf> = roots.iter().map(|r| r.dir.clone()).collect();
    let mut seen = HashSet::new();
    let mut direct_items: Vec<PreparedItem> = Vec::new();
    let mut root_refused_items: Vec<PreparedItem> = Vec::new();
    let mut refused_keys: Vec<String> = Vec::new();
    let mut unknown_keys: Vec<String> = Vec::new();

    for it in items {
        let key = key_of(&it.parsing_path);
        if it.parsing_path.is_empty() || !seen.insert(key.clone()) {
            continue;
        }
        let Some((r_path, i_path)) = validate_bin_item(&it.parsing_path, &root_paths) else {
            if user_sid.is_some_and(|sid| is_valid_user_bin_path(&it.parsing_path, sid)) {
                unknown_keys.push(key);
            } else {
                refused_keys.push(key);
            }
            continue;
        };
        let direct_allowed = r_path
            .parent()
            .and_then(|parent| find_root(parent, roots))
            .is_some_and(|r| r.direct_allowed);
        let prep = PreparedItem { key, item: it.clone(), r_path, i_path };
        if direct_allowed {
            direct_items.push(prep);
        } else {
            root_refused_items.push(prep);
        }
    }

    let requested = direct_items.len() + root_refused_items.len() + refused_keys.len() + unknown_keys.len();
    if requested == 0 {
        return FastDeleteOutcome::default();
    }

    let mut error: Option<String> = None;
    let mut deleted = 0usize;
    let mut left_keys: Vec<String> = refused_keys;
    if !left_keys.is_empty() {
        error = Some(refused_error());
    }
    if !unknown_keys.is_empty() {
        error.get_or_insert_with(|| crate::tr::tr("Geri Dönüşüm Kutusu'na ulaşılamıyor").to_string());
    }

    // Group direct-allowed items by parent drive so SSDs run wide and spinning disks stay at 2 threads.
    let mut group_order: Vec<PathBuf> = Vec::new();
    let mut groups: HashMap<PathBuf, Vec<PreparedItem>> = HashMap::new();
    for prep in direct_items {
        let parent = prep.r_path.parent().map(Path::to_owned).unwrap_or_default();
        groups.entry(parent.clone()).or_insert_with(|| {
            group_order.push(parent);
            Vec::new()
        }).push(prep);
    }

    let mut direct_fallback_candidates: Vec<PreparedItem> = Vec::new();
    let tracker = Arc::new(crate::fileops::Tracker::new(Box::new(|_, _, _| {}), Arc::new(AtomicBool::new(false))));

    for parent in group_order {
        let group = groups.remove(&parent).unwrap_or_default();
        let single_item = group.len() == 1;
        let sample_paths: Vec<PathBuf> = group.iter().map(|p| p.r_path.clone()).collect();
        let threads = crate::fastdelete::threads_for(&sample_paths).clamp(1, group.len().max(1));
        let next = AtomicUsize::new(0);
        let outcomes: Vec<std::sync::Mutex<DirectStep>> = (0..group.len()).map(|_| std::sync::Mutex::new(DirectStep::Mismatch)).collect();

        std::thread::scope(|s| {
            for _ in 0..threads {
                s.spawn(|| {
                    while let Some(idx) = {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        (i < group.len()).then_some(i)
                    } {
                        let prep = &group[idx];
                        // Each worker handles one item as an atomic unit: verify $I -> remove $R -> confirm gone -> remove $I.
                        let step = match verify_record_matches(&prep.item, &prep.i_path) {
                            Err(true) => DirectStep::Unknown,
                            Err(false) => DirectStep::Mismatch,
                            Ok(()) => {
                                remove_one_data(&prep.r_path, &tracker, single_item);
                                match probe_item_state(&prep.r_path) {
                                    ItemState::Deleted => {
                                        if let Err(e) = crate::fastdelete::remove_file(&prep.i_path) {
                                            log::info!("recycle fastdelete: info {} ({e})", prep.i_path.display());
                                        }
                                        DirectStep::Deleted
                                    }
                                    ItemState::Unknown => DirectStep::Unknown,
                                    ItemState::Left => DirectStep::NeedsFallback,
                                }
                            }
                        };
                        *outcomes[idx].lock().unwrap() = step;
                    }
                });
            }
        });

        for (prep, slot) in group.into_iter().zip(outcomes) {
            match *slot.lock().unwrap() {
                DirectStep::Deleted => deleted += 1,
                DirectStep::NeedsFallback => direct_fallback_candidates.push(prep),
                DirectStep::Mismatch => {
                    error.get_or_insert_with(record_mismatch_error);
                    left_keys.push(prep.key);
                }
                DirectStep::Unknown => {
                    unknown_keys.push(prep.key);
                }
            }
        }
    }

    // Re-check `$I` record immediately before handing direct-engine leftovers to the shell fallback.
    // Items from refused roots (FAT/exFAT, reparse point, wrong owner) bypass direct access entirely.
    let mut fallback_items: Vec<PreparedItem> = root_refused_items;
    for prep in direct_fallback_candidates {
        match verify_record_matches(&prep.item, &prep.i_path) {
            Ok(()) => fallback_items.push(prep),
            Err(true) => unknown_keys.push(prep.key),
            Err(false) => {
                error.get_or_insert_with(record_mismatch_error);
                left_keys.push(prep.key);
            }
        }
    }

    let notified = Arc::new(AtomicBool::new(false));
    if !fallback_items.is_empty() {
        let fb_items: Vec<RecycleItem> = fallback_items.iter().map(|p| p.item.clone()).collect();
        let fb_res = shell_fallback(&fb_items, Arc::clone(&notified), Arc::clone(&notify));
        if let Some(e) = fb_res.error {
            error.get_or_insert(e);
        }
        if fb_res.timed_out {
            for prep in fallback_items {
                unknown_keys.push(prep.key);
            }
        } else {
            let mismatched_set: HashSet<String> = fb_res.mismatched_keys.into_iter().collect();
            let unreachable_set: HashSet<String> = fb_res.unreachable_keys.into_iter().collect();
            for prep in fallback_items {
                if mismatched_set.contains(&prep.key) {
                    left_keys.push(prep.key);
                } else if unreachable_set.contains(&prep.key) {
                    unknown_keys.push(prep.key);
                } else {
                    match probe_item_state(&prep.r_path) {
                        ItemState::Deleted => deleted += 1,
                        ItemState::Left => left_keys.push(prep.key),
                        ItemState::Unknown => unknown_keys.push(prep.key),
                    }
                }
            }
        }
    }

    let unknown = !unknown_keys.is_empty();
    let left = left_keys.len();
    let mut failed_keys = left_keys;
    failed_keys.extend(unknown_keys);

    // Notify the shell exactly once per operation whenever anything was removed, whichever path removed it.
    if deleted > 0 {
        notify_once(&notified, &*notify);
    }

    FastDeleteOutcome {
        report: DeleteReport {
            requested,
            deleted,
            left,
            collateral: 0,
            error,
            unknown,
        },
        failed_keys,
    }
}

/// `(item_count, total_bytes)` across all drives.
pub fn info() -> anyhow::Result<(u64, u64)> {
    let mut i = SHQUERYRBINFO { cbSize: std::mem::size_of::<SHQUERYRBINFO>() as u32, ..Default::default() };
    unsafe { SHQueryRecycleBinW(PCWSTR::null(), &mut i)? };
    Ok((i.i64NumItems.max(0) as u64, i.i64Size.max(0) as u64))
}

// ---------------------------------------------------------------------------------------------------------------------
// Reading the bin from its own files
// ---------------------------------------------------------------------------------------------------------------------
//
// WHY (issue 2113): the shell's view of the bin asks the file system for every item one after the other (125,000 items took the shell thread
// half an hour of one core, and the shared shell thread is the one the start menu's app list, the dock's icons and the context
// menus wait on). The bin keeps the same facts in a small `$I...` record beside every item (`crate::fastrecycle` writes them
// itself), and listing the folders took 168 ms. So what only asks "what is in the bin" reads those records and never touches
// the shell thread; restore, delete and drag are still the shell's own verbs, but they no longer look their items up in a listing
// of the whole bin either: a key is the item's path inside the bin's storage, and the bin folder finds an item from it at once.

/// The longest a record is taken to be. The longest path Windows can write is 32,767 characters (65,534 bytes with the header).
const RECORD_MAX: u64 = 128 * 1024;

/// What a bin record (`$I...`) says about the item beside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InfoRecord {
    /// The item's size in bytes when it was recycled.
    pub size: u64,
    /// The deletion time as a FILETIME (UTC).
    pub deleted: u64,
    /// Where the item was deleted from, as a full path.
    pub original: String,
}

/// Reads a bin record, in either format Windows writes (`crate::fastrecycle::info_bytes` makes version 2). `None` when the
/// bytes are not a record of a version this knows, or say nothing about a path.
pub fn parse_info_record(bytes: &[u8]) -> Option<InfoRecord> {
    let word = |at: usize| -> Option<u64> { bytes.get(at..at + 8).map(|b| u64::from_le_bytes(b.try_into().unwrap())) };
    let version = word(0)?;
    let size = word(8)?;
    let deleted = word(16)?;
    let units: Vec<u16> = match version {
        // (the path's length in UTF-16 units comes first, the NUL at its end counted)
        2 => {
            let len = u32::from_le_bytes(bytes.get(24..28)?.try_into().ok()?) as usize;
            bytes.get(28..28usize.checked_add(len.checked_mul(2)?)?)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect()
        }
        // (Windows Vista and 7: no length, the path always takes 260 characters)
        1 => bytes.get(24..24 + 260 * 2)?.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect(),
        _ => return None,
    };
    let end = units.iter().position(|&u| u == 0).unwrap_or(units.len());
    let original = String::from_utf16_lossy(&units[..end]);
    (!original.is_empty()).then_some(InfoRecord { size, deleted, original })
}

fn read_record(input: impl std::io::Read) -> std::io::Result<Option<InfoRecord>> {
    use std::io::Read;
    let mut bytes = Vec::with_capacity(544);
    input.take(RECORD_MAX + 1).read_to_end(&mut bytes)?;
    Ok(if bytes.len() as u64 > RECORD_MAX { None } else { parse_info_record(&bytes) })
}

/// One-shot reads include removable disks (issue 622). Network drives may be offline. The second
/// result says whether all local folders could be checked, so a failed check cannot mean "empty".
fn user_dirs_classified() -> anyhow::Result<(Vec<BinRoot>, bool)> {
    let sid = crate::dock::startuser::current_sid().ok_or_else(|| anyhow::anyhow!("missing user SID"))?;
    let mask = unsafe { GetLogicalDrives() };
    anyhow::ensure!(mask != 0, std::io::Error::last_os_error());
    let letters: Vec<char> = (0..26u32)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| (b'A' + i as u8) as char)
        .filter(|c| {
            let root: Vec<u16> = format!("{c}:\\").encode_utf16().chain(std::iter::once(0)).collect();
            let kind = unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) };
            matches!(kind, 2 | 3 | 6) // removable, fixed or RAM disk
        })
        .collect();
    let mut complete = true;
    // a FAT or exFAT volume has no per-user bin folders: Windows puts the $I/$R files straight into X:\$Recycle.Bin (seen on an
    // exFAT disk here, 2026-12-21), and the bin looked empty in rustyfiles while Explorer's was full (issue 4722)
    let roots: Vec<BinRoot> = letters
        .iter()
        .map(|&l| {
            let fs = crate::drives::label_and_fs_of(Path::new(&format!("{l}:\\"))).map(|(_, fs)| fs).unwrap_or_default();
            let is_fat = is_fat_fs(&fs);
            let dir = bin_dir_for(l, &sid, &fs);
            // FAT/exFAT bins are shared across all users; direct deletion is only allowed inside
            // a safe per-user SID folder verified by fastrecycle's shared check.
            let direct_allowed = !is_fat && dir.parent().is_some_and(|top| crate::fastrecycle::safe_bin_dir(top, &dir, &sid));
            BinRoot { dir, direct_allowed }
        })
        .collect();
    let roots = roots.into_iter().filter(|r| match r.dir.try_exists() {
        Ok(exists) => exists,
        // Empty card readers can have a drive letter but no mounted medium.
        Err(e) if e.raw_os_error() == Some(windows::Win32::Foundation::ERROR_NOT_READY.0 as i32) => false,
        Err(e) => {
            complete = false;
            log::debug!("recycle bin {}: {e}", r.dir.display());
            false
        }
    }).collect();
    Ok((roots, complete))
}

fn user_dirs() -> anyhow::Result<(Vec<PathBuf>, bool)> {
    let (roots, complete) = user_dirs_classified()?;
    Ok((roots.into_iter().map(|r| r.dir).collect(), complete))
}

fn is_fat_fs(file_system: &str) -> bool {
    matches!(file_system.to_ascii_uppercase().as_str(), "FAT" | "FAT12" | "FAT16" | "FAT32" | "EXFAT")
}

/// The folder of a drive's Recycle Bin that holds this user's `$I`/`$R` files: `X:\$Recycle.Bin\<SID>` on NTFS and ReFS, the bin's own
/// root on FAT, FAT32 and exFAT, which have no per-user folders (issue 4722).
fn bin_dir_for(letter: char, sid: &str, file_system: &str) -> PathBuf {
    let root = PathBuf::from(format!("{letter}:\\$Recycle.Bin"));
    if is_fat_fs(file_system) { root } else { root.join(sid) }
}

fn directory_attribute(attributes: u32) -> bool {
    attributes & windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY.0 != 0
}

/// The bin item the record `record` (an `$I...` file's name) in the bin folder `dir` stands for, as the shell's listing shows it.
/// `None` when the item's own `$R...` file is not there any more (the bin no longer has it, and the shell does not show it).
fn item_of_record(dir: &Path, record: &str, rec: &InfoRecord) -> std::io::Result<Option<RecycleItem>> {
    use std::os::windows::fs::MetadataExt;
    let Some(rest) = strip_bin_prefix(record, "$I") else { return Ok(None) };
    let parsing = dir.join(format!("$R{rest}"));
    let meta = match std::fs::symlink_metadata(&parsing) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    // The directory attribute distinguishes file and directory links without following either target.
    let is_dir = directory_attribute(meta.file_attributes());
    let (original_location, name) = split_original(&rec.original);
    Ok(Some(RecycleItem {
        name,
        original_location,
        deleted_ms: rf_core::format::filetime_to_unix_ms(rec.deleted),
        size: rec.size,
        parsing_path: parsing.to_string_lossy().into_owned(),
        is_dir,
    }))
}

/// A broken pair is not a row. Keep read errors separate so an unavailable drive never counts as empty.
#[derive(Default)]
pub struct Listing {
    pub skipped: usize,
    pub errors: usize,
}

fn visit_records(dirs: &[PathBuf], cancel: &dyn Fn() -> bool, mut visit: impl FnMut(RecycleItem) -> bool) -> Listing {
    let mut result = Listing::default();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            result.errors += 1;
            continue;
        };
        for entry in entries {
            if cancel() {
                return result;
            }
            let Ok(e) = entry else {
                result.errors += 1;
                continue;
            };
            let record = e.file_name();
            let record = record.to_string_lossy();
            if !is_bin_info_name(&record) {
                continue;
            }
            match std::fs::File::open(e.path()).and_then(read_record).and_then(|rec| match rec {
                Some(rec) => item_of_record(dir, &record, &rec),
                None => Ok(None),
            }) {
                Ok(Some(item)) => if !visit(item) { return result; },
                Ok(None) => result.skipped += 1,
                Err(_) => result.errors += 1,
            }
        }
    }
    result
}

fn list_records(dirs: &[PathBuf], batch: usize, cancel: &dyn Fn() -> bool, on_batch: &mut dyn FnMut(Vec<RecycleItem>)) -> Listing {
    let mut out = Vec::new();
    let result = visit_records(dirs, cancel, |item| {
        out.push(item);
        if out.len() >= batch.max(1) {
            on_batch(std::mem::take(&mut out));
        }
        true
    });
    if !out.is_empty() && !cancel() {
        on_batch(out);
    }
    result
}

pub fn load_records(batch: usize, cancel: &dyn Fn() -> bool, on_batch: &mut dyn FnMut(Vec<RecycleItem>)) -> anyhow::Result<Listing> {
    let (dirs, complete) = user_dirs()?;
    if dirs.is_empty() && !complete {
        // If storage is unavailable, try the shell on the caller's background thread (issue 2113).
        let items = list()?;
        for chunk in items.chunks(batch.max(1)) {
            if cancel() { break; }
            on_batch(chunk.to_vec());
        }
        return Ok(Listing::default());
    }
    let mut result = list_records(&dirs, batch, cancel, on_batch);
    result.errors += usize::from(!complete);
    Ok(result)
}

fn has_records(dirs: &[PathBuf]) -> Option<bool> {
    let mut full = false;
    let result = visit_records(dirs, &|| false, |_| {
        full = true;
        false
    });
    (full || result.errors == 0).then_some(full)
}

/// A short read can include USB disks even though a permanent watch would prevent ejecting them (issue 622).
pub fn is_full() -> Option<bool> {
    let (dirs, complete) = user_dirs().ok()?;
    has_records(&dirs).filter(|full| *full || complete)
}

fn latest_in(dirs: &[PathBuf]) -> anyhow::Result<Option<RecycleItem>> {
    use std::io::{ErrorKind, Read};
    let folders = dirs.iter().map(std::fs::read_dir).collect::<std::io::Result<Vec<_>>>()?;
    let entries = std::sync::Mutex::new(folders.into_iter().flatten().enumerate());

    // Issue 2113: both record formats store the deletion FILETIME in bytes 16..24.
    // Only a possible winner needs its path decoded and its $R entry checked.
    let scan = || -> std::io::Result<Option<((u64, usize), RecycleItem)>> {
        let mut best = None;
        loop {
            let Some((index, entry)) = entries.lock().unwrap().next() else { break };
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !is_bin_info_name(&name) {
                continue;
            }
            let path = entry.path();
            let mut file = std::fs::File::open(&path)?;
            let mut header = [0u8; 24];
            if let Err(e) = file.read_exact(&mut header) {
                if e.kind() == ErrorKind::UnexpectedEof {
                    continue;
                }
                return Err(e);
            }
            // The last entry wins a tie, independent of which reader finished first.
            let rank = (u64::from_le_bytes(header[16..24].try_into().unwrap()), index);
            if best.as_ref().is_some_and(|(old, _)| *old >= rank) {
                continue;
            }
            if let Some(record) = read_record(header.as_slice().chain(file))?
                && let Some(item) = item_of_record(path.parent().unwrap(), &name, &record)?
            {
                best = Some((rank, item));
            }
        }
        Ok(best)
    };

    // Reading headers with one helper took 10 s for 145k records, down from 26 s for full records (issue 2113).
    std::thread::scope(|scope| {
        let helper = std::thread::Builder::new().spawn_scoped(scope, &scan).ok();
        let local = scan()?;
        let other = match helper {
            Some(handle) => handle.join().map_err(|_| anyhow::anyhow!("recycle bin reader failed"))??,
            None => None,
        };
        Ok(local.into_iter().chain(other).max_by_key(|(rank, _)| *rank).map(|(_, item)| item))
    })
}

/// Both "restore last" menus need just one item (issue 2113). Never restore an older item on an incomplete scan.
pub fn latest_item() -> anyhow::Result<Option<RecycleItem>> {
    let (dirs, complete) = user_dirs()?;
    anyhow::ensure!(complete, "incomplete recycle bin listing");
    latest_in(&dirs)
}

fn keys_of_dirs(dirs: &[PathBuf]) -> anyhow::Result<Vec<String>> {
    let mut out = Vec::new();
    for dir in dirs {
        for entry in std::fs::read_dir(dir)? {
            let e = entry?;
            let name = e.file_name();
            if is_bin_data_name(&name.to_string_lossy()) {
                out.push(rf_core::recycle_bin::key_of(&e.path().to_string_lossy()));
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    fn write_test_item(dir: &Path, rest: &str, data: &[u8], orig: &str, deleted_ft: u64) -> RecycleItem {
        write_test_item_prefix(dir, "$R", "$I", rest, data, orig, deleted_ft)
    }

    fn write_test_item_prefix(dir: &Path, r_prefix: &str, i_prefix: &str, rest: &str, data: &[u8], orig: &str, deleted_ft: u64) -> RecycleItem {
        let r = dir.join(format!("{r_prefix}{rest}"));
        let i = dir.join(format!("{i_prefix}{rest}"));
        std::fs::write(&r, data).unwrap();
        std::fs::write(&i, crate::fastrecycle::info_bytes(data.len() as u64, deleted_ft, orig)).unwrap();
        let (original_location, name) = split_original(orig);
        RecycleItem {
            name,
            original_location,
            deleted_ms: rf_core::format::filetime_to_unix_ms(deleted_ft),
            size: data.len() as u64,
            parsing_path: r.to_string_lossy().into_owned(),
            is_dir: false,
        }
    }

    fn safe_root(dir: PathBuf) -> BinRoot {
        BinRoot { dir, direct_allowed: true }
    }

    #[test]
    fn scope_check_accepts_direct_bin_children_and_refuses_everything_else() {
        let ntfs = PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21-1001");
        let fat = PathBuf::from(r"F:\$Recycle.Bin");
        let roots = vec![ntfs.clone(), fat.clone()];

        assert_eq!(
            validate_bin_item(r"C:\$Recycle.Bin\S-1-5-21-1001\$RABC123.txt", &roots),
            Some((ntfs.join("$RABC123.txt"), ntfs.join("$IABC123.txt")))
        );
        assert_eq!(
            validate_bin_item(r"C:\$Recycle.Bin\S-1-5-21-1001\$RABCDEF", &roots),
            Some((ntfs.join("$RABCDEF"), ntfs.join("$IABCDEF")))
        );
        assert_eq!(
            validate_bin_item(r"F:\$Recycle.Bin\$R123456.bin", &roots),
            Some((fat.join("$R123456.bin"), fat.join("$I123456.bin")))
        );
        assert_eq!(
            validate_bin_item(r"c:\$recycle.bin\s-1-5-21-1001\$rAbC.TXT", &roots),
            Some((PathBuf::from(r"c:\$recycle.bin\s-1-5-21-1001\$rAbC.TXT"), PathBuf::from(r"c:\$recycle.bin\s-1-5-21-1001\$IAbC.TXT")))
        );
        assert_eq!(
            validate_bin_item(r"C:\$Recycle.Bin\S-1-5-21-1001\$Ra", &roots),
            Some((ntfs.join("$Ra"), ntfs.join("$Ia")))
        );
        assert_eq!(
            validate_bin_item(r"C:\$Recycle.Bin\S-1-5-21-1001\$Rğüşöç.İ", &roots),
            Some((ntfs.join("$Rğüşöç.İ"), ntfs.join("$Iğüşöç.İ")))
        );
        assert!(validate_bin_item(r"C:\$Recycle.Bin\S-1-5-21-1001\$R1.txt", &[PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21-1001\")]).is_some());

        let refused = [
            "",
            r"C:\$Recycle.Bin\S-1-5-21-1001\$R",
            r"C:\$Recycle.Bin\S-1-5-21-1001\$r",
            r"C:\$Recycle.Bin\S-1-5-21-1001\$IABC123.txt",
            r"C:\$Recycle.Bin\S-1-5-21-1001\desktop.ini",
            r"C:\$Recycle.Bin\S-1-5-21-1001\normal.txt",
            r"C:\$Recycle.Bin\S-1-5-21-9999\$RABC123.txt",
            r"C:\$Recycle.Bin",
            r"C:\$Recycle.Bin\S-1-5-21-1001",
            r"C:\$Recycle.Bin\$RABC123.txt",
            r"F:\$Recycle.Bin\S-1-5-21-1001\$RABC123.txt",
            r"C:\$Recycle.Bin\S-1-5-21-1001\sub\$RABC123.txt",
            r"C:\$Recycle.Bin\S-1-5-21-1001\$RABC123\child.txt",
            r"C:\$Recycle.Bin\S-1-5-21-1001\..\S-1-5-21-1001\$RABC123.txt",
            r"C:\$Recycle.Bin\S-1-5-21-1001\.\$RABC123.txt",
            r"C:\$Recycle.Bin\S-1-5-21-1001\$RABC123.txt\",
            r"C:\$Recycle.Bin\S-1-5-21-1001\$RABC123.txt/",
            r"C:/$Recycle.Bin/S-1-5-21-1001/$RABC123.txt",
            r"C:\$Recycle.Bin\S-1-5-21-1001\\$RABC123.txt",
            r"$RABC123.txt",
            r".\$RABC123.txt",
            r"..\$RABC123.txt",
            r"C:$RABC123.txt",
            r"C:\$Recycle.Bin\S-1-5-21-1001\$RABC123.txt:stream",
            r"C:\$Recycle.Bin\S-1-5-21-1001\$RABC123.txt::$DATA",
            r"C:\Windows\System32\$RABC123.txt",
            r"\\server\share\$RABC123.txt",
            r"\\?\C:\$Recycle.Bin\S-1-5-21-1001\$RABC123.txt",
            "C:\\$Recycle.Bin\\S-1-5-21-1001\\$RABC\0.txt",
        ];
        for bad in refused {
            assert_eq!(validate_bin_item(bad, &roots), None, "must refuse: {bad:?}");
        }
        assert_eq!(validate_bin_item(r"C:\$Recycle.Bin\S-1-5-21-1001\$RABC123.txt", &[]), None);
    }

    fn noop_notify() -> std::sync::Arc<dyn Fn() + Send + Sync> {
        std::sync::Arc::new(|| {})
    }

    fn counting_notify() -> (std::sync::Arc<std::sync::atomic::AtomicUsize>, std::sync::Arc<dyn Fn() + Send + Sync>) {
        let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let c = std::sync::Arc::clone(&count);
        (count, std::sync::Arc::new(move || { c.fetch_add(1, std::sync::atomic::Ordering::Relaxed); }))
    }

    #[test]
    fn fast_delete_removes_requested_files_folders_readonly_and_junction_link_only() {
        let root = std::env::temp_dir().join(format!("rf-binfast-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        let keep = root.join("keep");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(&keep).unwrap();
        std::fs::write(keep.join("precious.txt"), b"must survive").unwrap();

        let ft = 133_000_000_000_000_000u64;
        let f_plain = write_test_item(&bin, "PLAIN1.txt", b"hello", r"C:\plain.txt", ft);
        let f_ro = write_test_item(&bin, "READON.txt", b"ro", r"C:\ro.txt", ft);
        let mut perm = std::fs::metadata(&f_ro.parsing_path).unwrap().permissions();
        perm.set_readonly(true);
        std::fs::set_permissions(&f_ro.parsing_path, perm).unwrap();

        let dir_item = bin.join("$RFOLDER");
        std::fs::create_dir_all(dir_item.join("a/b")).unwrap();
        std::fs::write(dir_item.join("a/b/inner.txt"), b"nested").unwrap();
        std::fs::write(bin.join("$IFOLDER"), crate::fastrecycle::info_bytes(6, ft, r"C:\dir")).unwrap();
        let f_dir = RecycleItem {
            name: "dir".into(),
            original_location: r"C:\".into(),
            deleted_ms: rf_core::format::filetime_to_unix_ms(ft),
            size: 6,
            parsing_path: dir_item.to_string_lossy().into_owned(),
            is_dir: true,
        };

        let j_item = bin.join("$RJUNCT");
        let st = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&j_item).arg(&keep).output().unwrap();
        assert!(st.status.success(), "{}", String::from_utf8_lossy(&st.stderr));
        std::fs::write(bin.join("$IJUNCT"), crate::fastrecycle::info_bytes(0, ft, r"C:\j")).unwrap();
        let f_junc = RecycleItem {
            name: "j".into(),
            original_location: r"C:\".into(),
            deleted_ms: rf_core::format::filetime_to_unix_ms(ft),
            size: 0,
            parsing_path: j_item.to_string_lossy().into_owned(),
            is_dir: true,
        };

        let f_keep = write_test_item(&bin, "KEEP01.txt", b"stay", r"C:\keep.txt", ft);
        let orphan_i = bin.join("$IORPH01.txt");
        std::fs::write(&orphan_i, crate::fastrecycle::info_bytes(1, ft, r"C:\orphan.txt")).unwrap();

        let outside = keep.join("$ROUTSD.txt");
        std::fs::write(&outside, b"outside").unwrap();
        let f_outside = RecycleItem {
            name: "out.txt".into(),
            original_location: r"C:\".into(),
            deleted_ms: rf_core::format::filetime_to_unix_ms(ft),
            size: 7,
            parsing_path: outside.to_string_lossy().into_owned(),
            is_dir: false,
        };

        let mut shell_called = false;
        let (notified, notify) = counting_notify();
        let out = delete_fast_in_roots(
            &[f_plain, f_ro, f_dir, f_junc, f_outside.clone()],
            &[safe_root(bin.clone())],
            Some("S-1-5-21-1001"),
            |_, _, _| {
                shell_called = true;
                CheckedFallbackResult::default()
            },
            notify,
        );
        assert!(!shell_called);
        assert_eq!(notified.load(std::sync::atomic::Ordering::Relaxed), 1);
        assert_eq!(out.report.requested, 5);
        assert_eq!(out.report.deleted, 4);
        assert_eq!(out.report.left, 1);
        assert_eq!(out.report.collateral, 0);
        assert!(out.report.error.is_some());
        assert_eq!(out.failed_keys, vec![rf_core::recycle_bin::key_of(&f_outside.parsing_path)]);

        for gone in ["$RPLAIN1.txt", "$IPLAIN1.txt", "$RREADON.txt", "$IREADON.txt", "$RFOLDER", "$IFOLDER", "$RJUNCT", "$IJUNCT"] {
            assert!(!bin.join(gone).exists(), "{gone} must be removed");
        }
        assert!(Path::new(&f_keep.parsing_path).exists() && bin.join("$IKEEP01.txt").exists());
        assert!(orphan_i.exists(), "$I without $R must never be removed");
        assert_eq!(std::fs::read(keep.join("precious.txt")).unwrap(), b"must survive");
        assert!(outside.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn junction_bin_root_is_refused_by_shared_check_and_sent_to_shell() {
        let root = std::env::temp_dir().join(format!("rf-binjroot-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let top = root.join("$Recycle.Bin");
        let target = root.join("target");
        std::fs::create_dir_all(&top).unwrap();
        std::fs::create_dir_all(&target).unwrap();
        let sid = crate::dock::startuser::current_sid().unwrap_or_else(|| "S-1-5-21-1001".to_string());
        let link_bin = top.join(&sid);
        let st = std::process::Command::new("cmd").args(["/c", "mklink", "/J"]).arg(&link_bin).arg(&target).output().unwrap();
        assert!(st.status.success(), "{}", String::from_utf8_lossy(&st.stderr));

        let ft = 133_000_000_000_000_000u64;
        let _real_item = write_test_item(&target, "ITEM01.txt", b"data", r"C:\item.txt", ft);
        let item_via_link = RecycleItem {
            name: "item.txt".into(),
            original_location: r"C:\".into(),
            deleted_ms: rf_core::format::filetime_to_unix_ms(ft),
            size: 4,
            parsing_path: link_bin.join("$RITEM01.txt").to_string_lossy().into_owned(),
            is_dir: false,
        };

        let direct_allowed = crate::fastrecycle::safe_bin_dir(&top, &link_bin, &sid);
        assert!(!direct_allowed, "junction SID folder must be refused by fastrecycle::safe_bin_dir");

        let mut fallback_seen = Vec::new();
        let (notified, notify) = counting_notify();
        let out = delete_fast_in_roots(
            std::slice::from_ref(&item_via_link),
            &[BinRoot { dir: link_bin.clone(), direct_allowed }],
            Some(&sid),
            |rem, _, _| {
                let gate = FallbackGate::new();
                run_checked_fallback_passes(rem, &gate, filter_matching_for_pass, |paths, _| {
                    fallback_seen = paths.to_vec();
                    Err(anyhow::anyhow!("shell refused"))
                })
            },
            notify,
        );
        assert_eq!(fallback_seen, vec![item_via_link.parsing_path.clone()]);
        assert!(target.join("$RITEM01.txt").exists() && target.join("$IITEM01.txt").exists());
        assert_eq!(out.report.deleted, 0);
        assert_eq!(out.report.left, 1);
        assert_eq!(notified.load(std::sync::atomic::Ordering::Relaxed), 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn fat_root_never_uses_direct_engine_and_rejects_replaced_record_before_shell_pass() {
        let root = std::env::temp_dir().join(format!("rf-binfat-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let fat_bin = root.join("$Recycle.Bin");
        std::fs::create_dir_all(&fat_bin).unwrap();
        let ft = 133_000_000_000_000_000u64;
        let ok_item = write_test_item(&fat_bin, "FAT001.txt", b"fat", r"F:\fat.txt", ft);
        let mut replaced_item = write_test_item(&fat_bin, "FAT002.txt", b"new", r"F:\new.txt", ft + 50_000);
        replaced_item.name = "old.txt".into();
        replaced_item.deleted_ms = rf_core::format::filetime_to_unix_ms(ft);

        let mut pass_paths = Vec::new();
        let out = delete_fast_in_roots(
            &[ok_item.clone(), replaced_item.clone()],
            &[BinRoot { dir: fat_bin.clone(), direct_allowed: false }],
            Some("S-1-5-21-1001"),
            |rem, _, _| {
                let gate = FallbackGate::new();
                run_checked_fallback_passes(rem, &gate, filter_matching_for_pass, |paths, _| {
                    pass_paths = paths.to_vec();
                    for p in paths {
                        std::fs::remove_file(p).unwrap();
                    }
                    Ok(Some(crate::fileops::DeleteArrayPass { aborted: false, failures: Vec::new(), perform_err: None }))
                })
            },
            noop_notify(),
        );
        assert_eq!(pass_paths, vec![ok_item.parsing_path], "only matching FAT item may reach shell pass");
        assert!(Path::new(&replaced_item.parsing_path).exists() && fat_bin.join("$IFAT002.txt").exists());
        assert_eq!((out.report.requested, out.report.deleted, out.report.left), (2, 1, 1));
        assert_eq!(out.failed_keys, vec![rf_core::recycle_bin::key_of(&replaced_item.parsing_path)]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn checked_fallback_rechecks_record_before_quiet_and_elevation_passes() {
        let root = std::env::temp_dir().join(format!("rf-bincheckpass-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let ft = 133_000_000_000_000_000u64;

        let a = write_test_item(&bin, "AAA001.txt", b"a", r"C:\a.txt", ft);
        let b = write_test_item(&bin, "BBB001.txt", b"b", r"C:\b.txt", ft);
        // Replace b's record BEFORE the quiet pass.
        std::fs::write(bin.join("$IBBB001.txt"), crate::fastrecycle::info_bytes(1, ft + 999_000, r"C:\other.txt")).unwrap();

        let gate = FallbackGate::new();
        let mut seen_passes = Vec::new();
        let bin_for_pass = bin.clone();
        let res = run_checked_fallback_passes(
            &[a.clone(), b.clone()],
            &gate,
            filter_matching_for_pass,
            |paths, flags| {
                seen_passes.push((flags, paths.to_vec()));
                if seen_passes.len() == 1 {
                    // Replace a's record BETWEEN the quiet pass and the elevation retry pass!
                    std::fs::write(bin_for_pass.join("$IAAA001.txt"), crate::fastrecycle::info_bytes(1, ft + 777_000, r"C:\swapped.txt")).unwrap();
                    Ok(Some(crate::fileops::DeleteArrayPass {
                        aborted: true,
                        failures: vec![windows::Win32::UI::Shell::COPYENGINE_E_REQUIRES_ELEVATION],
                        perform_err: None,
                    }))
                } else {
                    panic!("elevation pass must not run when all records changed");
                }
            },
        );
        assert_eq!(seen_passes.len(), 1, "only quiet pass ran with item a");
        assert_eq!(seen_passes[0].0, BIN_DELETE_QUIET_FLAGS);
        assert_eq!(seen_passes[0].1, vec![a.parsing_path.clone()]);
        assert_eq!(res.mismatched_keys.len(), 2);
        assert!(res.mismatched_keys.contains(&rf_core::recycle_bin::key_of(&b.parsing_path)));
        assert!(res.mismatched_keys.contains(&rf_core::recycle_bin::key_of(&a.parsing_path)));
        assert!(res.error.is_some());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_item_the_quiet_pass_deleted_is_not_reported_when_another_needs_elevation() {
        let root = std::env::temp_dir().join(format!("rf-binmixedpass-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let ft = 133_000_000_000_000_000u64;
        let a = write_test_item(&bin, "AAA001.txt", b"a", r"C:\a.txt", ft);
        let b = write_test_item(&bin, "BBB001.txt", b"b", r"C:\b.txt", ft);
        let remove = |n: &str| {
            std::fs::remove_file(bin.join(format!("$R{n}"))).unwrap();
            std::fs::remove_file(bin.join(format!("$I{n}"))).unwrap();
        };

        let mut passes = Vec::new();
        // (a FAT root: the direct engine stays away, so both items take the shell's passes)
        let out = delete_fast_in_roots(
            &[a.clone(), b.clone()],
            &[BinRoot { dir: bin.clone(), direct_allowed: false }],
            Some("S-1-5-21-1001"),
            |rem, _, _| {
                run_checked_fallback_passes(rem, &FallbackGate::new(), filter_matching_for_pass, |paths, flags| {
                    passes.push((flags, paths.to_vec()));
                    let first = passes.len() == 1;
                    remove(if first { "AAA001.txt" } else { "BBB001.txt" });
                    Ok(Some(crate::fileops::DeleteArrayPass {
                        aborted: first,
                        failures: if first { vec![windows::Win32::UI::Shell::COPYENGINE_E_REQUIRES_ELEVATION] } else { Vec::new() },
                        perform_err: None,
                    }))
                })
            },
            noop_notify(),
        );
        assert_eq!(passes.len(), 2);
        assert_eq!(passes[1], (BIN_DELETE_ELEVATE_FLAGS, vec![b.parsing_path.clone()]), "only the item still there is tried again");
        assert!(out.report.all_done(), "{:?}", out.report);
        assert_eq!(out.report.deleted, 2);
        assert!(out.failed_keys.is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn fallback_job_starting_after_caller_gave_up_does_nothing() {
        let gate = FallbackGate::new();
        let started_after = gate.give_up();
        assert!(!started_after, "give_up before start claims the gate");
        let mut verified = false;
        let mut ran = false;
        let dummy = RecycleItem {
            name: "x.txt".into(),
            original_location: r"C:\".into(),
            deleted_ms: 0,
            size: 1,
            parsing_path: r"C:\$Recycle.Bin\S-1-5-21-1001\$R1.txt".into(),
            is_dir: false,
        };
        let res = run_checked_fallback_passes(
            &[dummy],
            &gate,
            |_| {
                verified = true;
                (Vec::new(), Vec::new(), Vec::new())
            },
            |_, _| {
                ran = true;
                Ok(None)
            },
        );
        assert!(res.skipped_given_up);
        assert!(!verified && !ran, "job after timeout must do nothing at all");
    }

    #[test]
    fn fallback_job_finishing_after_timeout_notifies_once() {
        let root = std::env::temp_dir().join(format!("rf-binlate-notify-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let ft = 133_000_000_000_000_000u64;
        let item = write_test_item(&bin, "LATE01.txt", b"ok", r"C:\late.txt", ft);

        let gate = FallbackGate::new();
        let notified = std::sync::atomic::AtomicBool::new(false);
        let (count, notify) = counting_notify();

        let res = run_checked_fallback_passes(
            std::slice::from_ref(&item),
            &gate,
            filter_matching_for_pass,
            |paths, _| {
                // Caller times out while the job is already running!
                assert!(gate.give_up(), "job already claimed start");
                std::fs::remove_file(&paths[0]).unwrap();
                Ok(Some(crate::fileops::DeleteArrayPass { aborted: false, failures: Vec::new(), perform_err: None }))
            },
        );
        finish_late_fallback_notify(std::slice::from_ref(&item), &res, &gate, &notified, &*notify);
        assert_eq!(count.load(std::sync::atomic::Ordering::Relaxed), 1, "late success notifies once");
        // Calling a second time must not double-notify.
        finish_late_fallback_notify(std::slice::from_ref(&item), &res, &gate, &notified, &*notify);
        assert_eq!(count.load(std::sync::atomic::Ordering::Relaxed), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_drive_root_reports_unknown_while_malformed_path_is_refused() {
        let sid = "S-1-5-21-1001";
        let unplugged = RecycleItem {
            name: "usb.txt".into(),
            original_location: r"Z:\".into(),
            deleted_ms: 0,
            size: 1,
            parsing_path: format!(r"Z:\$Recycle.Bin\{sid}\$RUSB01.txt"),
            is_dir: false,
        };
        let unplugged_fat = RecycleItem {
            name: "fat.txt".into(),
            original_location: r"Y:\".into(),
            deleted_ms: 0,
            size: 1,
            parsing_path: r"Y:\$Recycle.Bin\$RFAT01.txt".into(),
            is_dir: false,
        };
        let malformed = RecycleItem {
            name: "bad.txt".into(),
            original_location: r"C:\".into(),
            deleted_ms: 0,
            size: 1,
            parsing_path: r"C:\Windows\System32\$RBAD01.txt".into(),
            is_dir: false,
        };
        let other_sid = RecycleItem {
            name: "other.txt".into(),
            original_location: r"C:\".into(),
            deleted_ms: 0,
            size: 1,
            parsing_path: r"C:\$Recycle.Bin\S-1-5-21-9999\$ROTH01.txt".into(),
            is_dir: false,
        };

        let out = delete_fast_in_roots(
            &[unplugged.clone(), unplugged_fat.clone(), malformed.clone(), other_sid.clone()],
            &[],
            Some(sid),
            |_, _, _| panic!("must not call fallback for missing or refused roots"),
            noop_notify(),
        );
        assert!(out.report.unknown, "unplugged valid bin path must mark outcome unknown");
        assert_eq!(out.report.requested, 4);
        assert_eq!(out.report.deleted, 0);
        assert_eq!(out.report.left, 2, "only malformed and other-SID paths are refused/left");
        assert_eq!(out.failed_keys.len(), 4);
        assert!(out.failed_keys.contains(&rf_core::recycle_bin::key_of(&unplugged.parsing_path)));
        assert!(out.failed_keys.contains(&rf_core::recycle_bin::key_of(&unplugged_fat.parsing_path)));
        assert!(out.failed_keys.contains(&rf_core::recycle_bin::key_of(&malformed.parsing_path)));
        assert!(out.failed_keys.contains(&rf_core::recycle_bin::key_of(&other_sid.parsing_path)));
    }

    #[test]
    fn is_fat_fs_matches_only_known_fat_filesystems() {
        for fat in ["FAT", "fat", "FAT12", "FAT16", "FAT32", "exFAT", "EXFAT"] {
            assert!(is_fat_fs(fat), "expected FAT: {fat}");
        }
        for other in ["NTFS", "ReFS", "FATALFS", "MYFAT", ""] {
            assert!(!is_fat_fs(other), "must not match FAT: {other}");
        }
    }

    #[test]
    fn record_mismatch_and_missing_record_survive_and_never_reach_fallback() {
        let root = std::env::temp_dir().join(format!("rf-binmismatch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();

        let ft = 133_000_000_000_000_000u64;
        let mut stale = write_test_item(&bin, "REPL01.txt", b"new!", r"C:\replaced.txt", ft + 10_000_000);
        stale.name = "original.txt".into();
        stale.deleted_ms = rf_core::format::filetime_to_unix_ms(ft);

        let missing_r = bin.join("$RMISS01.txt");
        std::fs::write(&missing_r, b"keep").unwrap();
        let missing = RecycleItem {
            name: "miss.txt".into(),
            original_location: r"C:\".into(),
            deleted_ms: rf_core::format::filetime_to_unix_ms(ft),
            size: 4,
            parsing_path: missing_r.to_string_lossy().into_owned(),
            is_dir: false,
        };

        let mut shell_called = false;
        let (notified, notify) = counting_notify();
        let out = delete_fast_in_roots(
            &[stale.clone(), missing.clone()],
            &[safe_root(bin.clone())],
            Some("S-1-5-21-1001"),
            |_, _, _| {
                shell_called = true;
                CheckedFallbackResult::default()
            },
            notify,
        );
        assert!(!shell_called);
        assert_eq!(notified.load(std::sync::atomic::Ordering::Relaxed), 0);
        assert_eq!(out.report.requested, 2);
        assert_eq!(out.report.deleted, 0);
        assert_eq!(out.report.left, 2);
        assert!(out.report.error.is_some());
        assert!(Path::new(&stale.parsing_path).exists() && bin.join("$IREPL01.txt").exists());
        assert!(missing_r.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn lowercase_r_prefix_is_recognized_everywhere_and_never_miscounted() {
        let root = std::env::temp_dir().join(format!("rf-binlower-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let ft = 133_000_000_000_000_000u64;
        let item = write_test_item_prefix(&bin, "$r", "$i", "LOW001.txt", b"low!", r"C:\low.txt", ft);

        let keys = keys_of_dirs(std::slice::from_ref(&bin)).unwrap();
        assert_eq!(keys, vec![rf_core::recycle_bin::key_of(&item.parsing_path)]);

        let mut listed = Vec::new();
        let listing = visit_records(std::slice::from_ref(&bin), &|| false, |it| {
            listed.push(it);
            true
        });
        assert_eq!(listing.errors, 0);
        assert_eq!(listed.len(), 1);

        use std::os::windows::fs::OpenOptionsExt;
        let _guard = std::fs::OpenOptions::new().read(true).share_mode(0).open(&item.parsing_path).unwrap();
        let out = delete_fast_in_roots(
            std::slice::from_ref(&item),
            &[safe_root(bin.clone())],
            Some("S-1-5-21-1001"),
            |_, _, _| CheckedFallbackResult { error: Some("locked".into()), ..Default::default() },
            noop_notify(),
        );
        assert_eq!((out.report.requested, out.report.deleted, out.report.left), (1, 0, 1));
        drop(_guard);

        let out = delete_fast_in_roots(
            std::slice::from_ref(&item),
            &[safe_root(bin.clone())],
            Some("S-1-5-21-1001"),
            |_, _, _| panic!("unexpected fallback"),
            noop_notify(),
        );
        assert!(out.report.all_done());
        assert!(!bin.join("$rLOW001.txt").exists() && !bin.join("$iLOW001.txt").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn missing_bin_root_reports_unknown_instead_of_deleted() {
        let missing_bin = std::env::temp_dir().join(format!("rf-bingone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&missing_bin);
        let item = RecycleItem {
            name: "gone.txt".into(),
            original_location: r"C:\".into(),
            deleted_ms: 0,
            size: 1,
            parsing_path: missing_bin.join("$RGONE01.txt").to_string_lossy().into_owned(),
            is_dir: false,
        };
        let (notified, notify) = counting_notify();
        let out = delete_fast_in_roots(
            std::slice::from_ref(&item),
            &[safe_root(missing_bin)],
            Some("S-1-5-21-1001"),
            |_, _, _| panic!("unreachable root must not call fallback"),
            notify,
        );
        assert!(out.report.unknown && !out.report.all_done());
        assert_eq!(out.report.deleted, 0);
        assert_eq!(out.failed_keys.len(), 1);
        assert_eq!(notified.load(std::sync::atomic::Ordering::Relaxed), 0);
    }

    #[test]
    fn normal_direct_and_fallback_success_each_notify_once() {
        let root = std::env::temp_dir().join(format!("rf-binlock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let ft = 133_000_000_000_000_000u64;

        let ok_item = write_test_item(&bin, "OK0001.txt", b"ok", r"C:\ok.txt", ft);
        let lock_item = write_test_item(&bin, "LOCK01.txt", b"locked", r"C:\locked.txt", ft);
        use std::os::windows::fs::OpenOptionsExt;
        let _guard = std::fs::OpenOptions::new().read(true).share_mode(0).open(&lock_item.parsing_path).unwrap();

        let mut fallback_items = Vec::new();
        let (notified, notify) = counting_notify();
        let out = delete_fast_in_roots(
            &[ok_item.clone(), lock_item.clone()],
            &[safe_root(bin.clone())],
            Some("S-1-5-21-1001"),
            |rem, _, _| {
                fallback_items = rem.iter().map(|i| i.parsing_path.clone()).collect();
                CheckedFallbackResult { error: Some("in use".into()), ..Default::default() }
            },
            notify,
        );
        assert_eq!(fallback_items, vec![lock_item.parsing_path.clone()]);
        assert!(!Path::new(&ok_item.parsing_path).exists() && !bin.join("$IOK0001.txt").exists());
        assert!(Path::new(&lock_item.parsing_path).exists() && bin.join("$ILOCK01.txt").exists());
        assert_eq!((out.report.requested, out.report.deleted, out.report.left, out.report.collateral), (2, 1, 1, 0));
        assert_eq!(out.report.error.as_deref(), Some("in use"));
        assert_eq!(notified.load(std::sync::atomic::Ordering::Relaxed), 1);
        drop(_guard);

        let (notified_fb, notify_fb) = counting_notify();
        let out_fb = delete_fast_in_roots(
            std::slice::from_ref(&lock_item),
            &[BinRoot { dir: bin.clone(), direct_allowed: false }],
            Some("S-1-5-21-1001"),
            |rem, _, _| {
                std::fs::remove_file(&rem[0].parsing_path).unwrap();
                CheckedFallbackResult { ran_any_pass: true, ..Default::default() }
            },
            notify_fb,
        );
        assert!(out_fb.report.all_done());
        assert_eq!(notified_fb.load(std::sync::atomic::Ordering::Relaxed), 1);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn fast_delete_handles_timeout_from_shell_fallback_as_unknown() {
        let root = std::env::temp_dir().join(format!("rf-bintimeout-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let ft = 133_000_000_000_000_000u64;
        let item = write_test_item(&bin, "TO0001.txt", b"locked", r"C:\to.txt", ft);
        use std::os::windows::fs::OpenOptionsExt;
        let _guard = std::fs::OpenOptions::new().read(true).share_mode(0).open(&item.parsing_path).unwrap();
        let out = delete_fast_in_roots(
            std::slice::from_ref(&item),
            &[safe_root(bin.clone())],
            Some("S-1-5-21-1001"),
            |_, _, _| CheckedFallbackResult {
                timed_out: true,
                error: Some(format!("{}", rf_core::recycle_bin::TimedOut)),
                ..Default::default()
            },
            noop_notify(),
        );
        assert!(out.report.unknown && !out.report.all_done());
        assert_eq!((out.report.requested, out.report.deleted, out.report.left), (1, 0, 0));
        assert_eq!(out.failed_keys, vec![rf_core::recycle_bin::key_of(&item.parsing_path)]);
        drop(_guard);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn visit_records_snapshot_and_delete_preserve_desktop_ini_other_sid_orphans_and_late_items() {
        let root = std::env::temp_dir().join(format!("rf-binempty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let my_bin = root.join("S-1-5-21-1001");
        let other_bin = root.join("S-1-5-21-9999");
        std::fs::create_dir_all(&my_bin).unwrap();
        std::fs::create_dir_all(&other_bin).unwrap();
        let ft = 133_000_000_000_000_000u64;

        let r1 = write_test_item(&my_bin, "ONE001.txt", b"1", r"C:\one.txt", ft);
        let orphan_i = my_bin.join("$IORPHAN.txt");
        std::fs::write(&orphan_i, crate::fastrecycle::info_bytes(1, ft, r"C:\orphan.txt")).unwrap();
        let desktop_ini = my_bin.join("desktop.ini");
        std::fs::write(&desktop_ini, b"[.ShellClassInfo]").unwrap();
        let other_r = other_bin.join("$ROTHER1.txt");
        std::fs::write(&other_r, b"other").unwrap();

        let mut snap = Vec::new();
        visit_records(std::slice::from_ref(&my_bin), &|| false, |it| {
            snap.push(it);
            true
        });
        assert_eq!(snap.len(), 1);

        let late = write_test_item(&my_bin, "LATE01.txt", b"late", r"C:\late.txt", ft);

        let out = delete_fast_in_roots(
            &snap,
            &[safe_root(my_bin.clone())],
            Some("S-1-5-21-1001"),
            |_, _, _| panic!("unexpected fallback"),
            noop_notify(),
        );
        assert!(out.report.all_done());
        assert_eq!(out.report.deleted, 1);
        assert!(!Path::new(&r1.parsing_path).exists() && !my_bin.join("$IONE001.txt").exists());
        assert!(orphan_i.exists(), "orphan $I is never deleted");
        assert!(desktop_ini.exists());
        assert!(other_r.exists());
        assert!(Path::new(&late.parsing_path).exists() && my_bin.join("$ILATE01.txt").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn direct_delete_succeeds_without_shell_window() {
        let root = std::env::temp_dir().join(format!("rf-binnoshell-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let ft = 133_000_000_000_000_000u64;
        let item = write_test_item(&bin, "NS0001.txt", b"ok", r"C:\ns.txt", ft);
        let out = crate::engine_guard::with_no_shell(|| {
            delete_fast_in_roots(std::slice::from_ref(&item), &[safe_root(bin.clone())], Some("S-1-5-21-1001"), default_shell_fallback, noop_notify())
        });
        assert!(out.report.all_done());
        assert!(!Path::new(&item.parsing_path).exists() && !bin.join("$INS0001.txt").exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn fast_delete_benchmark_2000_files_and_nested_folder() {
        let root = std::env::temp_dir().join(format!("rf-binbench-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let seq_bin = root.join("seq");
        let par_bin = root.join("par");
        let ft = 133_000_000_000_000_000u64;
        let populate = |dir: &Path| -> Vec<RecycleItem> {
            std::fs::create_dir_all(dir).unwrap();
            let mut items = Vec::with_capacity(2001);
            for n in 0..2000usize {
                let rest = format!("{n:06}.txt");
                let orig = format!(r"C:\f{n}.txt");
                items.push(write_test_item(dir, &rest, b"x", &orig, ft));
            }
            let nested = dir.join("$RNESTED");
            std::fs::create_dir_all(nested.join("a/b/c")).unwrap();
            for n in 0..100usize {
                std::fs::write(nested.join(format!("a/b/c/f{n}.txt")), b"y").unwrap();
            }
            std::fs::write(dir.join("$INESTED"), crate::fastrecycle::info_bytes(100, ft, r"C:\nested")).unwrap();
            items.push(RecycleItem {
                name: "nested".into(),
                original_location: r"C:\".into(),
                deleted_ms: rf_core::format::filetime_to_unix_ms(ft),
                size: 100,
                parsing_path: nested.to_string_lossy().into_owned(),
                is_dir: true,
            });
            items
        };

        let seq_items = populate(&seq_bin);
        let t0 = std::time::Instant::now();
        for it in &seq_items {
            let p = Path::new(&it.parsing_path);
            if p.is_dir() {
                std::fs::remove_dir_all(p).unwrap();
            } else {
                std::fs::remove_file(p).unwrap();
            }
            let name = p.file_name().unwrap().to_string_lossy();
            std::fs::remove_file(p.with_file_name(format!("$I{}", &name[2..]))).unwrap();
        }
        let seq_ms = t0.elapsed();

        let par_items = populate(&par_bin);
        let t1 = std::time::Instant::now();
        let out = delete_fast_in_roots(
            &par_items,
            &[safe_root(par_bin.clone())],
            Some("S-1-5-21-1001"),
            |_, _, _| panic!("unexpected fallback"),
            noop_notify(),
        );
        let par_ms = t1.elapsed();
        eprintln!(
            "bin delete bench (2000 files + 100-file nested folder, $R+$I pairs + per-item record check): seq={seq_ms:?}, parallel={par_ms:?} (deleted={})",
            out.report.deleted
        );
        assert!(out.report.all_done());
        assert_eq!(out.report.deleted, 2001);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Issue 4722: on FAT and exFAT the bin's files stand in the bin's root, on NTFS in the user's own folder.
    #[test]
    fn a_fat_volume_keeps_its_bin_files_in_the_bin_root() {
        use std::path::PathBuf;
        assert_eq!(super::bin_dir_for('F', "S-1-5-21-1", "exFAT"), PathBuf::from(r"F:\$Recycle.Bin"));
        assert_eq!(super::bin_dir_for('G', "S-1-5-21-1", "FAT32"), PathBuf::from(r"G:\$Recycle.Bin"));
        assert_eq!(super::bin_dir_for('C', "S-1-5-21-1", "NTFS"), PathBuf::from(r"C:\$Recycle.Bin\S-1-5-21-1"));
        assert_eq!(super::bin_dir_for('D', "S-1-5-21-1", ""), PathBuf::from(r"D:\$Recycle.Bin\S-1-5-21-1"), "unknown: as before");
    }

    use super::*;

    /// Items of the bin dropped on a folder (issue 1817), as a drop on one of our windows hands them over (their `$R` paths): they
    /// arrive there under their own names and leave the bin. Changes the user's bin (one file of this test goes in and out), so it
    /// runs only when asked: `cargo test -p rf-win --lib dropped_from_the_bin -- --ignored`.
    #[test]
    #[ignore]
    fn dropped_from_the_bin_on_a_folder_it_is_restored_there() {
        let root = std::env::temp_dir().join(format!("rf-bindrop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (from, to) = (root.join("from"), root.join("to"));
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(&to).unwrap();
        let name = format!("rf-bindrop-{}.txt", std::process::id());
        std::fs::write(from.join(&name), b"drop me").unwrap();
        crate::fileops::delete(&[from.join(&name)], false).unwrap();
        let item = list().unwrap().into_iter().find(|i| i.name == name).expect("the file is in the bin");
        let bin_path = std::path::PathBuf::from(&item.parsing_path);
        let dir = to.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        crate::sta::run(move |owner| {
            let _ = tx.send(drop_into(owner, &dir, &[bin_path]).map_err(|e| format!("{e:#}")));
        });
        rx.recv_timeout(std::time::Duration::from_secs(20)).unwrap().unwrap();
        let arrived = to.join(&name);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !arrived.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert_eq!(std::fs::read(&arrived).ok().as_deref(), Some(&b"drop me"[..]), "restored under its own name");
        assert!(!list().unwrap().iter().any(|i| i.name == name), "it left the bin");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Issue 870: deleting items from the bin opens no window of the shell's engine. Its progress window, owned by ours, came up
    /// empty and frozen (the engine runs on the shell thread, which does not paint while it works) and took the foreground.
    /// Changes the user's bin (one file of this test goes in and is deleted), so it runs only when asked.
    #[test]
    #[ignore = "uses the real shell engine and the user's bin"]
    fn deleting_from_the_bin_opens_no_progress_window() {
        let dir = std::env::temp_dir().join(format!("rf-bindel-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let name = format!("rf-bindel-{}.txt", std::process::id());
        std::fs::write(dir.join(&name), b"delete me").unwrap();
        crate::fileops::delete(&[dir.join(&name)], false).unwrap();
        let item = list().unwrap().into_iter().find(|i| i.name == name).expect("the file is in the bin");
        let key = rf_core::recycle_bin::key_of(&item.parsing_path);
        let (r, seen) = crate::fileops::probe::engine_windows_during(move || {
            crate::sta::call(std::time::Duration::from_secs(60), move || delete_by_keys(&[key])).map(|r| r.map_err(|e| format!("{e:#}")))
        });
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(r, Some(Ok(())));
        assert!(!list().unwrap().iter().any(|i| i.name == name), "it left the bin");
        assert!(!crate::fileops::probe::opened(&seen, "OperationStatusWindow"), "the engine showed its progress window: {seen:?}");
    }

    /// Cut in the bin, paste into a folder: the item arrives there under its own name and leaves the bin. Changes the user's bin
    /// (one file of this test goes in and out), so it runs only when asked: `cargo test -p rf-win --lib cut_from_the_bin -- --ignored`.
    #[test]
    #[ignore]
    fn cut_from_the_bin_and_paste_restores_it_there() {
        let root = std::env::temp_dir().join(format!("rf-bincut-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (from, to) = (root.join("from"), root.join("to"));
        std::fs::create_dir_all(&from).unwrap();
        std::fs::create_dir_all(&to).unwrap();
        let name = format!("rf-bincut-{}.txt", std::process::id());
        std::fs::write(from.join(&name), b"cut me").unwrap();
        crate::fileops::delete(&[from.join(&name)], false).unwrap();
        let item = list().unwrap().into_iter().find(|i| i.name == name).expect("the file is in the bin");
        // (on the shell thread, as the app does: the clipboard wants a thread that pumps messages)
        let (ctx, crx) = std::sync::mpsc::channel();
        crate::sta::run(move |_| {
            let _ = ctx.send(cut(&[item]).map_err(|e| format!("{e:#}")));
        });
        crx.recv_timeout(std::time::Duration::from_secs(20)).unwrap().unwrap();
        let target = crate::ctxmenu::ShellTarget::Background(to.clone());
        let (tx, rx) = std::sync::mpsc::channel();
        crate::sta::run(move |owner| {
            let _ = tx.send(crate::ctxmenu::invoke_verb(owner, &target, "paste", (0, 0)).map_err(|e| format!("{e:#}")));
        });
        rx.recv_timeout(std::time::Duration::from_secs(20)).unwrap().unwrap();
        let landed = to.join(&name);
        for _ in 0..50 {
            if landed.exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        assert!(landed.exists(), "pasted under its own name");
        assert_eq!(std::fs::read(&landed).unwrap(), b"cut me");
        assert!(!list().unwrap().iter().any(|i| i.name == name), "gone from the bin");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Hundreds of items deleted from the bin as the page does, with no second question from the shell (issue 870: the verb asked
    /// again and waited for a click; this route ends in well under a second). Changes the user's bin (its own files go in and out),
    /// so it runs only when asked: `cargo test -p rf-win --lib many_deleted_from_the_bin -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn many_deleted_from_the_bin_at_once() {
        let root = std::env::temp_dir().join(format!("rf-binmany-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let tag = format!("rf-binmany-{}-", std::process::id());
        let files: Vec<std::path::PathBuf> = (0..300).map(|i| root.join(format!("{tag}{i}.txt"))).collect();
        for f in &files {
            std::fs::write(f, b"x").unwrap();
        }
        crate::fileops::delete(&files, false).unwrap();
        let all = list().unwrap();
        let keys: Vec<String> = all.iter().filter(|i| i.name.starts_with(&tag)).map(|i| rf_core::recycle_bin::key_of(&i.parsing_path)).collect();
        eprintln!("{} in the bin, {} of them ours; deleting", all.len(), keys.len());
        let t = std::time::Instant::now();
        let r = rf_core::recycle_bin::BinBackend::delete_keys(&ShellBin::new(&keys), &keys);
        eprintln!("delete_keys: {r:?} after {:?}", t.elapsed());
        let after = list().unwrap();
        eprintln!("{} in the bin after", after.len());
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(after.iter().filter(|i| i.name.starts_with(&tag)).count(), 0);
    }

    #[test]
    fn items_are_put_back_without_the_shell_and_missing_ones_are_counted() {
        let root = std::env::temp_dir().join(format!("rf-restore-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        // one in the bin with its record, one gone, one whose old place is taken, one into a folder that is gone too
        std::fs::write(bin.join("$RA1.txt"), b"a").unwrap();
        std::fs::write(bin.join("$IA1.txt"), b"info").unwrap();
        std::fs::write(bin.join("$RC3.txt"), b"c").unwrap();
        std::fs::create_dir_all(root.join("here")).unwrap();
        std::fs::write(root.join("here").join("c.txt"), b"new c").unwrap();
        std::fs::write(bin.join("$RD4.txt"), b"d").unwrap();
        let pairs = vec![
            (root.join("here").join("a.txt"), bin.join("$RA1.txt")),
            (root.join("here").join("b.txt"), bin.join("$RB2.txt")),
            (root.join("here").join("c.txt"), bin.join("$RC3.txt")),
            (root.join("gone").join("d.txt"), bin.join("$RD4.txt")),
        ];
        let r = restore_moved(&pairs, &|| false);
        assert_eq!(r.done, vec![pairs[0].clone(), pairs[3].clone()]);
        assert_eq!(r.gone, 1);
        assert_eq!(r.taken, vec![(root.join("here").join("c.txt"), bin.join("$RC3.txt"))]);
        assert_eq!(std::fs::read(root.join("here").join("a.txt")).unwrap(), b"a");
        assert!(!bin.join("$IA1.txt").exists(), "the record goes with it");
        assert_eq!(std::fs::read(root.join("gone").join("d.txt")).unwrap(), b"d", "its folder is made again");
        assert_eq!(std::fs::read(root.join("here").join("c.txt")).unwrap(), b"new c", "a taken place is left alone");
        // cancelled before the first item: nothing moves
        std::fs::write(bin.join("$RE5.txt"), b"e").unwrap();
        let r = restore_moved(&[(root.join("here").join("e.txt"), bin.join("$RE5.txt"))], &|| true);
        assert_eq!(r, Restored::default());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn info_works() {
        let (count, bytes) = info().unwrap();
        println!("recycle bin: {count} items, {bytes} bytes");
    }

    #[test]
    fn list_is_ok_and_consistent() {
        let items = list().unwrap();
        for i in &items {
            assert!(!i.parsing_path.is_empty() && !i.name.contains('\\'));
        }
        println!("{items:#?}");
    }

    /// The keys-only listing the deletion uses sees exactly the items the full listing sees (read-only; counts only).
    #[test]
    fn the_keys_only_listing_matches_the_full_one() {
        let mut full: Vec<String> = list().unwrap().iter().map(|i| rf_core::recycle_bin::key_of(&i.parsing_path)).collect();
        let mut keys = list_keys_only().unwrap();
        full.sort();
        keys.sort();
        assert_eq!(keys, full);
        println!("bin keys: {}", keys.len());
    }

    #[test]
    fn restore_empty_slice_is_noop() {
        restore(&[]).unwrap();
    }

    /// With no shell window the bin's verbs are refused before anything is looked up or invoked (the real bin is not touched).
    #[test]
    fn without_a_shell_restoring_and_deleting_in_the_bin_are_refused() {
        use crate::engine_guard::{NoShellEngine, Op, with_no_shell};
        let item = RecycleItem { name: "x".into(), original_location: String::new(), deleted_ms: 0, size: 0, parsing_path: "no-such-item".into(), is_dir: false };
        let e = with_no_shell(|| restore(&[item])).expect_err("refused");
        assert_eq!(e.downcast_ref::<NoShellEngine>().map(|n| n.op), Some(Op::RestoreFromBin));
        let e = with_no_shell(|| delete_by_keys(&["no-such-key".to_string()])).expect_err("refused");
        assert_eq!(e.downcast_ref::<NoShellEngine>().map(|n| n.op), Some(Op::DeleteFromBin));
    }

    #[test]
    fn permanent_bin_delete_notifies_shell_icon_on_completion_or_partial_abort() {
        let mut notified = false;
        super::finish_delete_items(false, || notified = true).unwrap();
        assert!(notified);

        let mut aborted_notified = false;
        let err = super::finish_delete_items(true, || aborted_notified = true).expect_err("aborted returns error");
        assert!(err.to_string().contains("cancelled"));
        assert!(aborted_notified);
    }

    /// Issue #4819: normal Recycle Bin deletes stay strictly on the single quiet pass (keeping issue #870's silent flags),
    /// while access-denied / elevation-required failures retry remaining items with `FOFX_SHOWELEVATIONPROMPT`.
    #[test]
    fn bin_delete_retries_with_elevation_only_on_access_denied_or_elevation_required() {
        use windows::Win32::Foundation::E_FAIL;
        use windows::Win32::UI::Shell::{COPYENGINE_E_ACCESS_DENIED_SRC, COPYENGINE_E_REQUIRES_ELEVATION};
        use crate::fileops::DeleteArrayPass;

        // 1. Clean delete: only the quiet pass runs.
        let mut seen = Vec::new();
        let mut notified = false;
        run_delete_passes(
            |flags| {
                seen.push(flags);
                Ok(Some(DeleteArrayPass { aborted: false, failures: Vec::new(), perform_err: None }))
            },
            || notified = true,
        )
        .unwrap();
        assert_eq!(seen, vec![BIN_DELETE_QUIET_FLAGS]);
        assert!(notified);

        // 2. Protected folder from ProgramData: quiet pass hits COPYENGINE_E_ACCESS_DENIED_SRC (and aborts),
        //    so a second pass runs with FOF_NOCONFIRMATION | FOFX_SHOWELEVATIONPROMPT (without FOF_NOERRORUI / FOF_SILENT).
        for rights_hr in [COPYENGINE_E_ACCESS_DENIED_SRC, COPYENGINE_E_REQUIRES_ELEVATION, windows::core::HRESULT(0x80070005_u32 as i32)] {
            let mut seen = Vec::new();
            let mut notified = false;
            run_delete_passes(
                |flags| {
                    seen.push(flags);
                    if seen.len() == 1 {
                        Ok(Some(DeleteArrayPass { aborted: true, failures: vec![rights_hr], perform_err: None }))
                    } else {
                        Ok(Some(DeleteArrayPass { aborted: false, failures: Vec::new(), perform_err: None }))
                    }
                },
                || notified = true,
            )
            .unwrap();
            assert_eq!(seen, vec![BIN_DELETE_QUIET_FLAGS, BIN_DELETE_ELEVATE_FLAGS]);
            assert_eq!(BIN_DELETE_ELEVATE_FLAGS & FOF_NOERRORUI.0, 0);
            assert_eq!(BIN_DELETE_ELEVATE_FLAGS & FOF_SILENT.0, 0);
            assert_ne!(BIN_DELETE_ELEVATE_FLAGS & FOFX_SHOWELEVATIONPROMPT.0, 0);
            assert_ne!(BIN_DELETE_ELEVATE_FLAGS & FOF_NOCONFIRMATION.0, 0);
            assert!(notified);
        }

        // 3. User cancels the UAC prompt on the elevation pass: returns cancellation error and still notifies bin state.
        let mut seen = Vec::new();
        let mut notified = false;
        let err = run_delete_passes(
            |flags| {
                seen.push(flags);
                if seen.len() == 1 {
                    Ok(Some(DeleteArrayPass { aborted: true, failures: vec![COPYENGINE_E_ACCESS_DENIED_SRC], perform_err: None }))
                } else {
                    Ok(Some(DeleteArrayPass { aborted: true, failures: Vec::new(), perform_err: None }))
                }
            },
            || notified = true,
        )
        .expect_err("declined UAC must return cancelled");
        assert_eq!(seen, vec![BIN_DELETE_QUIET_FLAGS, BIN_DELETE_ELEVATE_FLAGS]);
        assert!(err.to_string().contains("cancelled"));
        assert!(notified);

        // 4. Non-rights failure does NOT run an elevation pass and propagates the error.
        let mut seen = Vec::new();
        let mut notified = false;
        let err = run_delete_passes(
            |flags| {
                seen.push(flags);
                Ok(Some(DeleteArrayPass { aborted: false, failures: vec![E_FAIL], perform_err: Some(windows::core::Error::from(E_FAIL)) }))
            },
            || notified = true,
        )
        .expect_err("non-rights error propagates");
        assert_eq!(seen, vec![BIN_DELETE_QUIET_FLAGS]);
        assert!(notified);
        let _ = err;
    }

    #[test]
    fn checked_delete_never_treats_an_unavailable_drive_as_success() {
        use rf_core::recycle_bin::{BinBackend, delete_through};
        struct LostDrive {
            bin: ShellBin,
            calls: std::cell::Cell<usize>,
            missing: PathBuf,
        }
        impl BinBackend for LostDrive {
            fn list_keys(&self) -> anyhow::Result<Vec<String>> {
                if self.calls.get() == 0 {
                    self.bin.list_keys()
                } else {
                    keys_of_dirs(&[self.bin.dirs[0].clone(), self.missing.clone()])
                }
            }
            fn delete_keys(&self, _: &[String]) -> anyhow::Result<()> {
                self.calls.set(self.calls.get() + 1);
                Ok(())
            }
        }
        let root = std::env::temp_dir().join(format!("rf-verify-{}", std::process::id()));
        let a = root.join("a");
        let b = root.join("b");
        std::fs::create_dir(&root).unwrap();
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        let paths = [a.join("$RABCDEF.İ"), b.join("$RAAAAAA.txt")].map(|p| {
            std::fs::write(&p, b"data").unwrap();
            p.to_string_lossy().into_owned()
        });
        let fake = LostDrive { bin: ShellBin::new(&paths), calls: 0.into(), missing: root.join("unavailable") };
        assert_eq!(fake.bin.paths[&rf_core::recycle_bin::key_of(&paths[0])], paths[0]);
        let report = delete_through(&fake, &paths);
        assert!(report.unknown && report.error.is_some());
        assert_eq!((report.deleted, report.collateral, fake.calls.get()), (0, 0, 1));
        let unavailable = fake.missing.join("$RABCDEF.İ").to_string_lossy().into_owned();
        let before = LostDrive { bin: ShellBin::new(&[paths[0].clone(), unavailable]), calls: 0.into(), missing: fake.missing };
        let report = delete_through(&before, &paths);
        assert!(report.error.is_some());
        assert_eq!(before.calls.get(), 0);
        for p in paths {
            std::fs::remove_file(p).unwrap();
        }
        for d in [a, b, root] {
            std::fs::remove_dir(d).unwrap();
        }
    }

    #[test]
    fn record_links_use_the_directory_bit_without_following_the_target() {
        use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT};
        assert!(!directory_attribute(FILE_ATTRIBUTE_REPARSE_POINT.0));
        assert!(directory_attribute(FILE_ATTRIBUTE_REPARSE_POINT.0 | FILE_ATTRIBUTE_DIRECTORY.0));
    }

    #[test]
    fn record_latest_uses_the_full_filetime_and_breaks_ties_in_listing_order() {
        let root = std::env::temp_dir().join(format!("rf-latest-time-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let dirs = [root.join("first"), root.join("last")];
        for dir in &dirs {
            std::fs::create_dir(dir).unwrap();
            std::fs::write(dir.join("$Rtest"), b"data").unwrap();
        }
        let time = 133_000_000_000_000_000;
        let write = |i: usize, deleted| {
            let bytes = crate::fastrecycle::info_bytes(4, deleted, &format!(r"C:\item{i}"));
            std::fs::write(dirs[i].join("$Itest"), bytes).unwrap();
        };
        // The older item was written last. Both times round to the same millisecond.
        write(0, time + 1);
        write(1, time);
        assert_eq!(latest_in(&dirs).unwrap().unwrap().name, "item0");
        write(1, time + 1);
        assert_eq!(latest_in(&dirs).unwrap().unwrap().name, "item1");
        // A newer header with a truncated path must not displace a valid pair.
        let bytes = crate::fastrecycle::info_bytes(4, time + 2, r"C:\broken");
        std::fs::write(dirs[1].join("$Itest"), &bytes[..24]).unwrap();
        assert_eq!(latest_in(&dirs).unwrap().unwrap().name, "item0");
        for dir in &dirs {
            std::fs::remove_file(dir.join("$Itest")).unwrap();
            std::fs::remove_file(dir.join("$Rtest")).unwrap();
            std::fs::remove_dir(dir).unwrap();
        }
        std::fs::remove_dir(root).unwrap();
    }

    #[test]
    fn record_icons_and_restore_last_require_an_intact_pair() {
        let root = std::env::temp_dir().join(format!("rf-latest-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        let dirs = [root.join("a"), root.join("b")];
        for d in &dirs {
            std::fs::create_dir(d).unwrap();
        }
        let write = |drive: usize, suffix: &str, when: u64| {
            let bytes = crate::fastrecycle::info_bytes(1, 133_000_000_000_000_000 + when * 10_000, &format!(r"C:\{suffix}"));
            std::fs::write(dirs[drive].join(format!("$I{suffix}")), bytes).unwrap();
        };
        write(0, "orphan", 3);
        std::fs::write(dirs[0].join("$Ibad"), b"invalid").unwrap();
        std::fs::write(dirs[0].join("$Rbad"), b"data").unwrap();
        assert_eq!(has_records(&dirs), Some(false));
        assert_eq!(latest_in(&dirs).unwrap(), None);
        write(1, "new", 2);
        std::fs::write(dirs[1].join("$Rnew"), b"data").unwrap();
        assert_eq!(has_records(&dirs), Some(true));
        write(0, "old", 1);
        std::fs::write(dirs[0].join("$Rold"), b"data").unwrap();
        assert_eq!(latest_in(&dirs).unwrap().unwrap().name, "new");
        assert!(latest_in(&[dirs[0].clone(), root.join("missing")]).is_err());
        for file in ["$Iorphan", "$Ibad", "$Rbad", "$Iold", "$Rold"] {
            std::fs::remove_file(dirs[0].join(file)).unwrap();
        }
        for file in ["$Inew", "$Rnew"] {
            std::fs::remove_file(dirs[1].join(file)).unwrap();
        }
        for d in &dirs {
            std::fs::remove_dir(d).unwrap();
        }
        std::fs::remove_dir(root).unwrap();
    }

    /// A record reads back as what was written for it, in both formats Windows uses; anything else is not a record.
    #[test]
    fn a_record_reads_back_as_it_was_written_and_older_ones_too() {
        let bytes = crate::fastrecycle::info_bytes(78_391, 133_000_000_000_000_000, r"D:\a\b\c.o");
        assert_eq!(parse_info_record(&bytes), Some(InfoRecord { size: 78_391, deleted: 133_000_000_000_000_000, original: r"D:\a\b\c.o".into() }));

        // version 1: no length, the path always takes 260 characters
        let mut v1 = 1u64.to_le_bytes().to_vec();
        v1.extend_from_slice(&7u64.to_le_bytes());
        v1.extend_from_slice(&9u64.to_le_bytes());
        let mut path: Vec<u16> = r"C:\eski.txt".encode_utf16().collect();
        path.resize(260, 0);
        for u in path {
            v1.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(parse_info_record(&v1), Some(InfoRecord { size: 7, deleted: 9, original: r"C:\eski.txt".into() }));

        // not records
        assert_eq!(parse_info_record(&[]), None);
        assert_eq!(parse_info_record(&bytes[..20]), None, "shorter than a header");
        let mut other_version = bytes.clone();
        other_version[0] = 3;
        assert_eq!(parse_info_record(&other_version), None, "a version this does not know");
        let mut lying_length = bytes.clone();
        lying_length[24] = 200;
        assert_eq!(parse_info_record(&lying_length), None, "says the path is longer than the file");
        let mut no_path = 2u64.to_le_bytes().to_vec();
        no_path.extend_from_slice(&0u64.to_le_bytes());
        no_path.extend_from_slice(&0u64.to_le_bytes());
        no_path.extend_from_slice(&1u32.to_le_bytes());
        no_path.extend_from_slice(&0u16.to_le_bytes());
        assert_eq!(parse_info_record(&no_path), None, "says nothing about where the item came from");
    }

    /// The items of a bin folder are listed from their records, a batch at a time, as the shell's listing would show them.
    #[test]
    fn the_items_of_a_bin_folder_are_listed_from_their_records() {
        let root = std::env::temp_dir().join(format!("rf-binrecords-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let record = |rest: &str, size: u64, deleted: u64, original: &str| {
            std::fs::write(bin.join(format!("$I{rest}")), crate::fastrecycle::info_bytes(size, deleted, original)).unwrap();
        };
        record("AAAAAA.txt", 1234, 133_000_000_000_000_000, r"D:\İş\rapor.txt");
        std::fs::write(bin.join("$RAAAAAA.txt"), b"x").unwrap();
        record("BBBBBB", 0, 133_000_000_001_000_000, r"C:\klasör");
        std::fs::create_dir_all(bin.join("$RBBBBBB")).unwrap();
        // a record whose item is gone is not listed (the shell does not show it either), and one that is no record at all
        record("CCCCCC.txt", 5, 0, r"C:\gone.txt");
        std::fs::write(bin.join("$IDDDDDD.txt"), b"not a record").unwrap();
        std::fs::write(bin.join("$RDDDDDD.txt"), b"x").unwrap();

        let mut batches: Vec<Vec<RecycleItem>> = Vec::new();
        let unreadable = list_records(&[bin.clone()], 1, &|| false, &mut |b| batches.push(b));
        assert_eq!(unreadable.skipped, 2, "the record without its item and the one that is no record");
        assert_eq!(batches.len(), 2, "one item in a batch");
        let items: Vec<&RecycleItem> = batches.iter().flatten().collect();
        assert_eq!(items.len(), 2);

        let file = items.iter().find(|i| i.name == "rapor.txt").expect("the file");
        assert_eq!(file.original_location, r"D:\İş");
        assert_eq!(file.size, 1234);
        assert_eq!(file.deleted_ms, rf_core::format::filetime_to_unix_ms(133_000_000_000_000_000));
        assert_eq!(file.parsing_path, bin.join("$RAAAAAA.txt").to_string_lossy());
        assert!(!file.is_dir);

        let folder = items.iter().find(|i| i.name == "klasör").expect("the folder");
        assert_eq!(folder.original_location, r"C:\", "the root of a drive keeps its backslash");
        assert!(folder.is_dir);
        assert_eq!(folder.parsing_path, bin.join("$RBBBBBB").to_string_lossy());

        // asked to stop before the first item: nothing is handed over
        let calls = std::cell::Cell::new(0);
        let mut none: Vec<Vec<RecycleItem>> = Vec::new();
        let _ = list_records(&[bin.clone()], 10, &|| {
            calls.set(calls.get() + 1);
            calls.get() > 1
        }, &mut |b| none.push(b));
        assert!(none.is_empty(), "cancelled before the first item was handed over");

        // a folder that is not there holds nothing, and one without records is empty
        assert_eq!(has_records(&[bin.clone()]), Some(true), "it has records");
        let empty = root.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        assert_eq!(has_records(&[empty.clone()]), Some(false), "a folder without records is an empty bin");
        assert_eq!(has_records(&[empty.clone(), root.join("no-such-folder")]), None);
        assert_eq!(has_records(&[empty, bin.clone()]), Some(true));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// The keys of a bin folder are its `$R` entries (the items, not their records), and a missing folder fails verification.
    #[test]
    fn the_keys_of_a_bin_folder_are_its_items() {
        let root = std::env::temp_dir().join(format!("rf-binkeys-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("$RAAAAAA.txt"), b"x").unwrap();
        std::fs::write(bin.join("$IAAAAAA.txt"), b"info").unwrap();
        std::fs::create_dir_all(bin.join("$RBBBBBB")).unwrap();

        let mut keys = keys_of_dirs(&[bin.clone()]).unwrap();
        keys.sort();
        let mut wanted = vec![
            rf_core::recycle_bin::key_of(&bin.join("$RAAAAAA.txt").to_string_lossy()),
            rf_core::recycle_bin::key_of(&bin.join("$RBBBBBB").to_string_lossy()),
        ];
        wanted.sort();
        assert_eq!(keys, wanted);
        assert!(keys_of_dirs(&[root.join("no-such-folder")]).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// An item of the bin is found from its key alone, with nothing listed (issue 2113): the key the page holds is enough to read
    /// the item and to delete it for good, and a key the bin does not have is not found. Changes the user's bin (one file of this
    /// test goes in and is deleted), so it runs only when asked:
    /// `cargo test -p rf-win --lib found_by_its_key -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn an_item_is_found_by_its_key_without_listing_the_bin() {
        let dir = std::env::temp_dir().join(format!("rf-binkey-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let name = format!("rf-binkey-{}.txt", std::process::id());
        std::fs::write(dir.join(&name), b"find me").unwrap();

        // (what is in the bin's folders that was not there before is the item; its key is what the page holds)
        let dirs = user_dirs().unwrap().0;
        let before: HashSet<String> = keys_of_dirs(&dirs).unwrap().into_iter().collect();
        crate::fileops::delete(&[dir.join(&name)], false).unwrap();
        let key = keys_of_dirs(&dirs).unwrap().into_iter().find(|k| !before.contains(k)).expect("the file is in the bin");
        let not_there = "c:\\$recycle.bin\\no-such-user\\$rnosuchitem.txt".to_string();

        let (tx, rx) = std::sync::mpsc::channel();
        let (k, g, n) = (key.clone(), not_there.clone(), name.clone());
        crate::sta::run(move |_| {
            let out = (|| -> anyhow::Result<std::time::Duration> {
                let folder = bin_folder()?;
                let t = std::time::Instant::now();
                let found = find_by_keys(&folder, &[k.clone(), g.clone()])?;
                let took = t.elapsed();
                let names: Vec<String> = found.iter().map(|p| rf_core::recycle_bin::key_of(&display_name(&folder, p.0, SHGDN_FORPARSING))).collect();
                anyhow::ensure!(names.contains(&k), "the item asked for was not found");
                anyhow::ensure!(!names.contains(&g), "an item that is not in the bin was found");
                let items = items_by_keys(&[k.clone()])?;
                anyhow::ensure!(items.len() == 1 && items[0].name == n && rf_core::recycle_bin::key_of(&items[0].parsing_path) == k, "read back as the one item: {items:?}");
                delete_by_keys(&[k])?;
                Ok(took)
            })();
            let _ = tx.send(out.map_err(|e| format!("{e:#}")));
        });
        let r = rx.recv_timeout(std::time::Duration::from_secs(180)).unwrap();
        eprintln!("found by its key, read back and deleted: {r:?}");
        let _ = std::fs::remove_dir_all(&dir);
        r.unwrap();
        assert!(!keys_of_dirs(&user_dirs().unwrap().0).unwrap().contains(&key), "it left the bin");
    }
}
