//! OLE Drag & Drop (`IDropTarget`, `IDropSource`, Shell `IDataObject` + `DoDragDrop`).
//! Fixes #21 and #23:
//! - Computes drop effect BEFORE clearing cached drag info, strictly respecting `*pdw_effect` allowed effects.
//! - Rejects dropping a folder onto itself or a descendant.
//! - Supports BOTH `SHCreateShellItemArrayFromDataObject` (virtual items like `.zip`/MTP) and `CF_HDROP`.
//! - Multi-item drag uses `IShellFolder::GetUIObjectOf` / `SHCreateShellItemArrayFromIDLists` for ALL items
//!   (never truncating to 1 item!).

use crate::file_ops::is_same_or_descendant;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use windows::core::{implement, Ref, Result, HSTRING};
use windows::Win32::Foundation::{
    GlobalFree, DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, E_FAIL, HGLOBAL,
    HWND, POINT, POINTL, S_OK,
};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Com::{
    CoTaskMemFree, IDataObject, DVASPECT_CONTENT, FORMATETC, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GHND};
use windows::Win32::System::Ole::{
    DoDragDrop, IDropSource, IDropSource_Impl, IDropTarget, IDropTarget_Impl, RegisterDragDrop,
    ReleaseStgMedium, RevokeDragDrop, CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK,
    DROPEFFECT_MOVE, DROPEFFECT_NONE,
};
use windows::Win32::System::SystemServices::{
    MK_CONTROL, MK_LBUTTON, MK_RBUTTON, MK_SHIFT, MODIFIERKEYS_FLAGS,
};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    DragQueryFileW, ILClone, ILIsEqual, ILRemoveLastID, IShellFolder, IShellItemArray,
    SHBindToParent, SHCreateDataObject, SHCreateShellItemArrayFromDataObject,
    SHCreateShellItemArrayFromIDLists, SHParseDisplayName, BHID_DataObject,
    CFSTR_LOGICALPERFORMEDDROPEFFECT, CFSTR_PERFORMEDDROPEFFECT, HDROP, SIGDN_FILESYSPATH,
};

/// Callback bridge between the COM `IDropTarget` and our window state.
pub trait DropHost {
    fn target_dir_at(&mut self, client_x: i32, client_y: i32) -> Option<PathBuf>;
    fn set_drop_hover(&mut self, client_pos: Option<(i32, i32)>);
    /// Executes drop; returns `true` if the operation actually completed (not cancelled/failed).
    fn handle_drop_paths(&mut self, paths: Vec<PathBuf>, dest_dir: PathBuf, is_move: bool) -> bool;
    fn handle_drop_shell(&mut self, array: IShellItemArray, dest_dir: PathBuf, is_move: bool) -> bool;
}

/// Pure drop-effect computation respecting allowed effects, Shift/Ctrl modifiers, same-drive Move
/// vs cross-drive Copy, and rejecting dropping a folder onto itself or a descendant (fixes #21).
pub fn select_drop_effect(
    sources: &[PathBuf],
    dest: &Path,
    allowed: DROPEFFECT,
    ctrl: bool,
    shift: bool,
) -> DROPEFFECT {
    if allowed == DROPEFFECT_NONE {
        return DROPEFFECT_NONE;
    }
    // Never allow dropping a folder into itself or a subfolder.
    for s in sources {
        if is_same_or_descendant(s, dest) {
            return DROPEFFECT_NONE;
        }
    }

    let allow_copy = (allowed.0 & DROPEFFECT_COPY.0) != 0;
    let allow_move = (allowed.0 & DROPEFFECT_MOVE.0) != 0;

    let preferred_move = if ctrl {
        false
    } else if shift {
        true
    } else if let Some(first) = sources.first() {
        let s_drive = first.to_string_lossy().chars().take(2).collect::<String>();
        let d_drive = dest.to_string_lossy().chars().take(2).collect::<String>();
        s_drive.ends_with(':') && s_drive.eq_ignore_ascii_case(&d_drive)
    } else {
        false
    };

    if preferred_move {
        if allow_move {
            DROPEFFECT_MOVE
        } else if allow_copy {
            DROPEFFECT_COPY
        } else {
            DROPEFFECT_NONE
        }
    } else if allow_copy {
        DROPEFFECT_COPY
    } else if allow_move {
        DROPEFFECT_MOVE
    } else {
        DROPEFFECT_NONE
    }
}

#[implement(IDropTarget)]
struct ExplorerDropTarget {
    hwnd: HWND,
    host: Rc<RefCell<Box<dyn DropHost>>>,
    cached_paths: RefCell<Vec<PathBuf>>,
    has_shell_items: RefCell<bool>,
}

impl ExplorerDropTarget {
    fn client_pt(&self, pt: &POINTL) -> (i32, i32) {
        let mut p = POINT { x: pt.x, y: pt.y };
        unsafe {
            let _ = ScreenToClient(self.hwnd, &mut p);
        }
        (p.x, p.y)
    }

    fn effect_for(
        &self,
        sources: &[PathBuf],
        has_shell: bool,
        grf_key_state: MODIFIERKEYS_FLAGS,
        allowed: DROPEFFECT,
        dest: &Path,
    ) -> DROPEFFECT {
        if sources.is_empty() && !has_shell {
            return DROPEFFECT_NONE;
        }
        let ctrl = (grf_key_state.0 & MK_CONTROL.0) != 0;
        let shift = (grf_key_state.0 & MK_SHIFT.0) != 0;
        select_drop_effect(sources, dest, allowed, ctrl, shift)
    }
}

#[allow(non_snake_case)]
impl IDropTarget_Impl for ExplorerDropTarget_Impl {
    fn DragEnter(
        &self,
        data_obj: Ref<IDataObject>,
        grf_key_state: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdw_effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let allowed = unsafe { if pdw_effect.is_null() { DROPEFFECT_NONE } else { *pdw_effect } };
        let (paths, has_shell) = data_obj.as_ref().map(inspect_data_object).unwrap_or_default();
        *self.cached_paths.borrow_mut() = paths;
        *self.has_shell_items.borrow_mut() = has_shell;

        let (cx, cy) = self.client_pt(pt);
        let paths_ref = self.cached_paths.borrow();
        let effect = if !paths_ref.is_empty() || has_shell {
            let mut host = self.host.borrow_mut();
            host.set_drop_hover(Some((cx, cy)));
            if let Some(dest) = host.target_dir_at(cx, cy) {
                self.effect_for(&paths_ref, has_shell, grf_key_state, allowed, &dest)
            } else {
                DROPEFFECT_NONE
            }
        } else {
            DROPEFFECT_NONE
        };
        unsafe {
            if !pdw_effect.is_null() {
                *pdw_effect = effect;
            }
        }
        Ok(())
    }

    fn DragOver(
        &self,
        grf_key_state: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdw_effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let allowed = unsafe { if pdw_effect.is_null() { DROPEFFECT_NONE } else { *pdw_effect } };
        let (cx, cy) = self.client_pt(pt);
        let paths_ref = self.cached_paths.borrow();
        let has_shell = *self.has_shell_items.borrow();
        let effect = if !paths_ref.is_empty() || has_shell {
            let mut host = self.host.borrow_mut();
            host.set_drop_hover(Some((cx, cy)));
            if let Some(dest) = host.target_dir_at(cx, cy) {
                self.effect_for(&paths_ref, has_shell, grf_key_state, allowed, &dest)
            } else {
                DROPEFFECT_NONE
            }
        } else {
            DROPEFFECT_NONE
        };
        unsafe {
            if !pdw_effect.is_null() {
                *pdw_effect = effect;
            }
        }
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        self.cached_paths.borrow_mut().clear();
        *self.has_shell_items.borrow_mut() = false;
        self.host.borrow_mut().set_drop_hover(None);
        Ok(())
    }

    fn Drop(
        &self,
        data_obj: Ref<IDataObject>,
        grf_key_state: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        pdw_effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let allowed = unsafe { if pdw_effect.is_null() { DROPEFFECT_NONE } else { *pdw_effect } };
        let shell_arr: Option<IShellItemArray> = data_obj
            .as_ref()
            .and_then(|obj| unsafe { SHCreateShellItemArrayFromDataObject::<_, IShellItemArray>(obj).ok() })
            .filter(|a| unsafe { a.GetCount().unwrap_or(0) > 0 });
        let paths = data_obj
            .as_ref()
            .map(|o| inspect_data_object(o).0)
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| self.cached_paths.borrow().clone());
        let has_shell = shell_arr.is_some();

        // Compute drop effect BEFORE clearing cached state! (Fixes #21)
        let (cx, cy) = self.client_pt(pt);
        let mut host = self.host.borrow_mut();
        host.set_drop_hover(None);

        let effect = if let Some(dest) = host.target_dir_at(cx, cy) {
            let eff = self.effect_for(&paths, has_shell, grf_key_state, allowed, &dest);
            if eff != DROPEFFECT_NONE {
                let is_move = (eff.0 & DROPEFFECT_MOVE.0) != 0;
                // Wait for the operation to actually complete (pumping messages safely off RefMut)
                // so we neither report success early (#21) nor falsely report DROPEFFECT_NONE (fixes E7)!
                let completed = if !paths.is_empty() {
                    host.handle_drop_paths(paths, dest, is_move)
                } else if let Some(arr) = shell_arr {
                    host.handle_drop_shell(arr, dest, is_move)
                } else {
                    false
                };
                if completed {
                    if let Some(obj) = data_obj.as_ref() {
                        set_performed_drop_effect(obj, eff, is_move);
                    }
                    eff
                } else {
                    DROPEFFECT_NONE
                }
            } else {
                DROPEFFECT_NONE
            }
        } else {
            DROPEFFECT_NONE
        };

        self.cached_paths.borrow_mut().clear();
        *self.has_shell_items.borrow_mut() = false;

        unsafe {
            if !pdw_effect.is_null() {
                *pdw_effect = effect;
            }
        }
        Ok(())
    }
}

fn set_performed_drop_effect(data_obj: &IDataObject, eff: DROPEFFECT, is_move: bool) {
    // Official Shell protocol: for an optimized move (IFileOperation already moved the files),
    // advertise CFSTR_PERFORMEDDROPEFFECT = DROPEFFECT_NONE and CFSTR_LOGICALPERFORMEDDROPEFFECT = DROPEFFECT_MOVE.
    let performed = if is_move { DROPEFFECT_NONE.0 } else { eff.0 };
    let logical = eff.0;
    unsafe {
        let cf_perf = RegisterClipboardFormatW(CFSTR_PERFORMEDDROPEFFECT);
        if cf_perf != 0 {
            set_dword_on_data_object(data_obj, cf_perf as u16, performed);
        }
        let cf_log = RegisterClipboardFormatW(CFSTR_LOGICALPERFORMEDDROPEFFECT);
        if cf_log != 0 {
            set_dword_on_data_object(data_obj, cf_log as u16, logical);
        }
    }
}

unsafe fn set_dword_on_data_object(data_obj: &IDataObject, cf: u16, value: u32) {
    let Ok(hmem) = GlobalAlloc(GHND, std::mem::size_of::<u32>()) else {
        return;
    };
    let ptr = GlobalLock(hmem) as *mut u32;
    if ptr.is_null() {
        let _ = GlobalFree(Some(hmem));
        return;
    }
    *ptr = value;
    let _ = GlobalUnlock(hmem);

    let fmt = FORMATETC {
        cfFormat: cf,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    let stg = STGMEDIUM {
        tymed: TYMED_HGLOBAL.0 as u32,
        u: STGMEDIUM_0 { hGlobal: HGLOBAL(hmem.0) },
        pUnkForRelease: std::mem::ManuallyDrop::new(None),
    };
    if data_obj.SetData(&fmt, &stg, true).is_err() {
        let _ = GlobalFree(Some(hmem));
    }
}

fn inspect_data_object(data_obj: &IDataObject) -> (Vec<PathBuf>, bool) {
    let hdrop = extract_hdrop(data_obj);
    unsafe {
        if let Ok(arr) = SHCreateShellItemArrayFromDataObject::<_, IShellItemArray>(data_obj) {
            let count = arr.GetCount().unwrap_or(0);
            if count > 0 {
                // Only use CF_HDROP when it represents ALL items in the shell array (fixes E6).
                if !hdrop.is_empty() && hdrop.len() == count as usize {
                    return (hdrop, true);
                }
                // Extract filesystem paths ONLY if EVERY item resolves to a real filesystem path;
                // otherwise return empty paths so Drop uses `IShellItemArray` without dropping virtual items!
                let mut fs_paths = Vec::with_capacity(count as usize);
                let mut all_fs = true;
                for i in 0..count {
                    let Ok(item) = arr.GetItemAt(i) else {
                        all_fs = false;
                        break;
                    };
                    let Ok(pw) = item.GetDisplayName(SIGDN_FILESYSPATH) else {
                        all_fs = false;
                        break;
                    };
                    let s = pw.to_string().ok();
                    CoTaskMemFree(Some(pw.0.cast()));
                    if let Some(s) = s {
                        fs_paths.push(PathBuf::from(s));
                    } else {
                        all_fs = false;
                        break;
                    }
                }
                if all_fs && fs_paths.len() == count as usize {
                    return (fs_paths, true);
                }
                return (Vec::new(), true);
            }
        }
    }
    (hdrop, false)
}

fn extract_hdrop(data_obj: &IDataObject) -> Vec<PathBuf> {
    let fmt = FORMATETC {
        cfFormat: CF_HDROP.0,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    unsafe {
        let Ok(mut stg) = data_obj.GetData(&fmt) else {
            return Vec::new();
        };
        let hdrop = HDROP(stg.u.hGlobal.0);
        let count = DragQueryFileW(hdrop, 0xFFFF_FFFF, None);
        let mut paths = Vec::with_capacity(count as usize);
        let mut ok = true;
        for i in 0..count {
            let len = DragQueryFileW(hdrop, i, None);
            if len == 0 {
                ok = false;
                break;
            }
            let mut buf = vec![0u16; (len + 1) as usize];
            let got = DragQueryFileW(hdrop, i, Some(&mut buf));
            if got > 0 {
                paths.push(PathBuf::from(String::from_utf16_lossy(&buf[..got as usize])));
            } else {
                ok = false;
                break;
            }
        }
        ReleaseStgMedium(&mut stg);
        if ok { paths } else { Vec::new() }
    }
}

pub fn register_drop_target(hwnd: HWND, host: Box<dyn DropHost>) -> bool {
    let target: IDropTarget = ExplorerDropTarget {
        hwnd,
        host: Rc::new(RefCell::new(host)),
        cached_paths: RefCell::new(Vec::new()),
        has_shell_items: RefCell::new(false),
    }
    .into();
    unsafe { RegisterDragDrop(hwnd, &target).is_ok() }
}

pub fn revoke_drop_target(hwnd: HWND) {
    unsafe {
        let _ = RevokeDragDrop(hwnd);
    }
}

#[implement(IDropSource)]
struct ExplorerDropSource;

#[allow(non_snake_case)]
impl IDropSource_Impl for ExplorerDropSource_Impl {
    fn QueryContinueDrag(
        &self,
        escape_pressed: windows::core::BOOL,
        grf_key_state: MODIFIERKEYS_FLAGS,
    ) -> windows::core::HRESULT {
        if escape_pressed.as_bool() {
            return DRAGDROP_S_CANCEL;
        }
        let buttons = grf_key_state.0 & (MK_LBUTTON.0 | MK_RBUTTON.0);
        if buttons == 0 {
            return DRAGDROP_S_DROP;
        }
        S_OK
    }

    fn GiveFeedback(&self, _dw_effect: DROPEFFECT) -> windows::core::HRESULT {
        DRAGDROP_S_USEDEFAULTCURSORS
    }
}

/// Initiates a real Windows OLE drag-and-drop operation for ALL selected items (filesystem or virtual).
pub fn start_drag(parsing_names: &[String]) -> DROPEFFECT {
    if parsing_names.is_empty() {
        return DROPEFFECT_NONE;
    }
    unsafe {
        let Ok(data_obj) = create_shell_data_object(parsing_names) else {
            return DROPEFFECT_NONE;
        };
        let source: IDropSource = ExplorerDropSource.into();
        let mut effect = DROPEFFECT_NONE;
        let _ = DoDragDrop(
            &data_obj,
            &source,
            DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK,
            &mut effect,
        );
        effect
    }
}

/// Builds a multi-item Windows Shell `IDataObject` from filesystem paths or shell parsing names.
/// Strictly refuses partial conversion: if ANY item fails to resolve, or if parents mismatch on
/// the sibling fallback, or if the resulting `IDataObject` contains fewer items than requested,
/// returns `Err` instead of silently dropping entries (fixes #23 & E6).
pub unsafe fn create_shell_data_object(parsing_names: &[String]) -> Result<IDataObject> {
    if parsing_names.is_empty() {
        return Err(E_FAIL.into());
    }
    let expected = parsing_names.len();
    let mut pidls: Vec<*mut ITEMIDLIST> = Vec::with_capacity(expected);
    for p in parsing_names {
        let mut pidl = std::ptr::null_mut();
        let ok = SHParseDisplayName(&HSTRING::from(p.as_str()), None, &mut pidl, 0, None).is_ok()
            && !pidl.is_null();
        if !ok {
            for prev in pidls {
                CoTaskMemFree(Some(prev.cast()));
            }
            return Err(E_FAIL.into());
        }
        pidls.push(pidl);
    }

    let const_pidls: Vec<*const ITEMIDLIST> = pidls.iter().map(|&p| p as *const ITEMIDLIST).collect();

    let verify_count = |obj: &IDataObject| -> bool {
        if let Ok(arr) = SHCreateShellItemArrayFromDataObject::<_, IShellItemArray>(obj) {
            if let Ok(cnt) = arr.GetCount() {
                return cnt as usize == expected;
            }
        }
        let hdrop = extract_hdrop(obj);
        !hdrop.is_empty() && hdrop.len() == expected
    };

    // Primary: IShellItemArray -> BHID_DataObject (supports arbitrary multi-item & cross-folder sets).
    let mut res = SHCreateShellItemArrayFromIDLists(&const_pidls)
        .and_then(|arr| arr.BindToHandler::<_, IDataObject>(None, &BHID_DataObject))
        .and_then(|obj| if verify_count(&obj) { Ok(obj) } else { Err(E_FAIL.into()) });

    // Fallback: SHBindToParent + GetUIObjectOf ONLY when ALL items exist and share the EXACT same parent!
    if res.is_err() {
        let mut first_parent_pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        let mut parent_folder: Option<IShellFolder> = None;
        let mut child_pidls: Vec<*const ITEMIDLIST> = Vec::with_capacity(expected);
        let mut all_same_parent = true;

        for &pidl in &const_pidls {
            let mut child: *mut ITEMIDLIST = std::ptr::null_mut();
            let Ok(pf) = SHBindToParent::<IShellFolder>(pidl, Some(&mut child)) else {
                all_same_parent = false;
                break;
            };
            if child.is_null() {
                all_same_parent = false;
                break;
            }
            let parent_clone = ILClone(pidl);
            if parent_clone.is_null() || !ILRemoveLastID(Some(parent_clone)).as_bool() {
                if !parent_clone.is_null() {
                    CoTaskMemFree(Some(parent_clone.cast()));
                }
                all_same_parent = false;
                break;
            }
            if first_parent_pidl.is_null() {
                first_parent_pidl = parent_clone;
                parent_folder = Some(pf);
            } else {
                let eq = ILIsEqual(first_parent_pidl, parent_clone).as_bool();
                CoTaskMemFree(Some(parent_clone.cast()));
                if !eq {
                    all_same_parent = false;
                    break;
                }
            }
            child_pidls.push(child as *const ITEMIDLIST);
        }

        if all_same_parent && child_pidls.len() == expected {
            if let Some(pf) = parent_folder {
                res = pf
                    .GetUIObjectOf::<IDataObject>(HWND::default(), &child_pidls, None)
                    .and_then(|obj| if verify_count(&obj) { Ok(obj) } else { Err(E_FAIL.into()) });
            }
        }
        if !first_parent_pidl.is_null() {
            CoTaskMemFree(Some(first_parent_pidl.cast()));
        }
    }

    // Final single-item fallback ONLY when caller passed a single item.
    if res.is_err() && expected == 1 {
        res = SHCreateDataObject(None, Some(&const_pidls), None)
            .and_then(|obj| if verify_count(&obj) { Ok(obj) } else { Err(E_FAIL.into()) });
    }

    for p in pidls {
        CoTaskMemFree(Some(p.cast()));
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regression_21_drop_effect_respects_drive_modifiers_allowed_and_recursion() {
        let src_c = vec![PathBuf::from(r"C:\Temp\folder_a")];
        let same_drive = PathBuf::from(r"C:\Temp\dest");
        let other_drive = PathBuf::from(r"D:\Dest");
        let child = PathBuf::from(r"C:\Temp\folder_a\inside");

        // Same drive defaults to Move when allowed
        assert_eq!(
            select_drop_effect(&src_c, &same_drive, DROPEFFECT_COPY | DROPEFFECT_MOVE, false, false),
            DROPEFFECT_MOVE
        );
        // Cross drive defaults to Copy
        assert_eq!(
            select_drop_effect(&src_c, &other_drive, DROPEFFECT_COPY | DROPEFFECT_MOVE, false, false),
            DROPEFFECT_COPY
        );
        // Ctrl forces Copy even on same drive
        assert_eq!(
            select_drop_effect(&src_c, &same_drive, DROPEFFECT_COPY | DROPEFFECT_MOVE, true, false),
            DROPEFFECT_COPY
        );
        // Shift forces Move on cross drive when Move allowed
        assert_eq!(
            select_drop_effect(&src_c, &other_drive, DROPEFFECT_COPY | DROPEFFECT_MOVE, false, true),
            DROPEFFECT_MOVE
        );
        // Allowed effects strictly respected: Copy-only source cannot produce Move
        assert_eq!(
            select_drop_effect(&src_c, &same_drive, DROPEFFECT_COPY, false, true),
            DROPEFFECT_COPY
        );
        // Dropping folder onto itself or child is rejected
        assert_eq!(
            select_drop_effect(&src_c, &child, DROPEFFECT_COPY | DROPEFFECT_MOVE, false, false),
            DROPEFFECT_NONE
        );
    }

    /// Regression test for #23: multi-item Shell IDataObject preserves ALL items (never drops to 1).
    #[test]
    fn regression_23_multi_item_shell_data_object_preserves_all_items() {
        let root = std::env::temp_dir().join(format!("kimpor-reg23-dnd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let files: Vec<String> = ["one.txt", "two.txt", "ឯកសារ_three.txt"]
            .iter()
            .map(|n| {
                let p = root.join(n);
                std::fs::write(&p, n).unwrap();
                p.to_string_lossy().into_owned()
            })
            .collect();

        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
            );
            let obj = create_shell_data_object(&files).expect("multi-item IDataObject");
            let arr: IShellItemArray = SHCreateShellItemArrayFromDataObject(&obj)
                .expect("IShellItemArray from IDataObject");
            assert_eq!(arr.GetCount().unwrap(), 3, "all 3 items must survive IDataObject round-trip");
            windows::Win32::System::Com::CoUninitialize();
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Regression test for E6: multi-item create_shell_data_object refuses partial conversions
    /// (missing entry or dropped mixed-parent item).
    #[test]
    fn regression_e6_multi_item_data_object_refuses_missing_or_partial() {
        let root = std::env::temp_dir().join(format!("kimpor-reg-e6-dnd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir_a = root.join("dir_a");
        let dir_b = root.join("dir_b");
        std::fs::create_dir_all(&dir_a).unwrap();
        std::fs::create_dir_all(&dir_b).unwrap();
        let f_a = dir_a.join("a.txt");
        let f_b = dir_b.join("b.txt");
        let missing = dir_a.join("does_not_exist.txt");
        std::fs::write(&f_a, "a").unwrap();
        std::fs::write(&f_b, "b").unwrap();

        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
            );
            // 1. Missing entry MUST fail instead of silently producing a 1-item IDataObject.
            let with_missing = vec![
                f_a.to_string_lossy().into_owned(),
                missing.to_string_lossy().into_owned(),
            ];
            assert!(
                create_shell_data_object(&with_missing).is_err(),
                "must refuse partial conversion when one entry is missing"
            );

            // 2. Mixed parents: either preserves ALL 2 items OR refuses with Err — NEVER drops to 1!
            let mixed = vec![
                f_a.to_string_lossy().into_owned(),
                f_b.to_string_lossy().into_owned(),
            ];
            match create_shell_data_object(&mixed) {
                Ok(obj) => {
                    let arr: IShellItemArray = SHCreateShellItemArrayFromDataObject(&obj)
                        .expect("IShellItemArray from mixed-parent IDataObject");
                    assert_eq!(arr.GetCount().unwrap(), 2, "must not silently drop an item");
                }
                Err(_) => {
                    // Refusing mixed-parent conversion cleanly is also compliant with E6.
                }
            }
            windows::Win32::System::Com::CoUninitialize();
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Regression test for E7: IDropTarget::Drop reports the REAL performed DROPEFFECT
    /// (DROPEFFECT_COPY / DROPEFFECT_MOVE on success, DROPEFFECT_NONE on failure/cancel).
    #[test]
    fn regression_e7_drop_reports_real_performed_effect() {
        struct RealDropHost {
            dest: PathBuf,
            force_fail: bool,
        }
        impl DropHost for RealDropHost {
            fn target_dir_at(&mut self, _x: i32, _y: i32) -> Option<PathBuf> {
                Some(self.dest.clone())
            }
            fn set_drop_hover(&mut self, _pos: Option<(i32, i32)>) {}
            fn handle_drop_paths(&mut self, paths: Vec<PathBuf>, dest_dir: PathBuf, is_move: bool) -> bool {
                if self.force_fail {
                    return false;
                }
                let opts = crate::file_ops::OpOptions { hwnd: None, silent: true };
                let sources: Vec<String> = paths.iter().map(|p| p.to_string_lossy().into_owned()).collect();
                let res = if is_move {
                    crate::file_ops::move_items(&sources, &dest_dir, opts)
                } else {
                    crate::file_ops::copy_items(&sources, &dest_dir, opts)
                };
                matches!(res, Ok(out) if !out.aborted)
            }
            fn handle_drop_shell(&mut self, _arr: IShellItemArray, _dest: PathBuf, _is_move: bool) -> bool {
                false
            }
        }

        let root = std::env::temp_dir().join(format!("kimpor-reg-e7-dnd-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let src_dir = root.join("src");
        let dst_dir = root.join("dst");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();
        let f1 = src_dir.join("copy_me.txt");
        let f2 = src_dir.join("move_me.txt");
        std::fs::write(&f1, "copy").unwrap();
        std::fs::write(&f2, "move").unwrap();

        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(
                None,
                windows::Win32::System::Com::COINIT_APARTMENTTHREADED,
            );
            let pt = POINTL { x: 10, y: 10 };

            // 1. Copy drop (Ctrl held) -> must report DROPEFFECT_COPY
            let target_ok: IDropTarget = ExplorerDropTarget {
                hwnd: HWND::default(),
                host: Rc::new(RefCell::new(Box::new(RealDropHost {
                    dest: dst_dir.clone(),
                    force_fail: false,
                }))),
                cached_paths: RefCell::new(Vec::new()),
                has_shell_items: RefCell::new(false),
            }
            .into();
            let obj1 = create_shell_data_object(&[f1.to_string_lossy().into_owned()]).unwrap();
            let mut eff = DROPEFFECT_COPY | DROPEFFECT_MOVE;
            target_ok.DragEnter(&obj1, MK_CONTROL, pt, &mut eff).unwrap();
            assert_eq!(eff, DROPEFFECT_COPY);
            eff = DROPEFFECT_COPY | DROPEFFECT_MOVE;
            target_ok.Drop(&obj1, MK_CONTROL, pt, &mut eff).unwrap();
            assert_eq!(eff, DROPEFFECT_COPY, "completed copy drop must report DROPEFFECT_COPY");
            assert!(f1.is_file() && dst_dir.join("copy_me.txt").is_file());

            // 2. Move drop (same drive, no Ctrl) -> must report DROPEFFECT_MOVE
            let obj2 = create_shell_data_object(&[f2.to_string_lossy().into_owned()]).unwrap();
            eff = DROPEFFECT_COPY | DROPEFFECT_MOVE;
            target_ok.DragEnter(&obj2, MODIFIERKEYS_FLAGS(0), pt, &mut eff).unwrap();
            assert_eq!(eff, DROPEFFECT_MOVE);
            eff = DROPEFFECT_COPY | DROPEFFECT_MOVE;
            target_ok.Drop(&obj2, MODIFIERKEYS_FLAGS(0), pt, &mut eff).unwrap();
            assert_eq!(eff, DROPEFFECT_MOVE, "completed move drop must report DROPEFFECT_MOVE");
            assert!(!f2.exists() && dst_dir.join("move_me.txt").is_file());

            // 3. Failed/aborted drop -> must report DROPEFFECT_NONE
            let target_fail: IDropTarget = ExplorerDropTarget {
                hwnd: HWND::default(),
                host: Rc::new(RefCell::new(Box::new(RealDropHost {
                    dest: dst_dir.clone(),
                    force_fail: true,
                }))),
                cached_paths: RefCell::new(Vec::new()),
                has_shell_items: RefCell::new(false),
            }
            .into();
            eff = DROPEFFECT_COPY | DROPEFFECT_MOVE;
            target_fail.DragEnter(&obj1, MK_CONTROL, pt, &mut eff).unwrap();
            eff = DROPEFFECT_COPY | DROPEFFECT_MOVE;
            target_fail.Drop(&obj1, MK_CONTROL, pt, &mut eff).unwrap();
            assert_eq!(eff, DROPEFFECT_NONE, "failed/aborted drop must report DROPEFFECT_NONE");

            windows::Win32::System::Com::CoUninitialize();
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
