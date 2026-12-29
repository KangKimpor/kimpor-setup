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
    DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, E_FAIL, HWND, POINT,
    POINTL, S_OK,
};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Com::{
    CoTaskMemFree, IDataObject, DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL,
};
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
    DragQueryFileW, IShellFolder, IShellItemArray, SHBindToParent, SHCreateDataObject,
    SHCreateShellItemArrayFromDataObject, SHCreateShellItemArrayFromIDLists, SHParseDisplayName,
    BHID_DataObject, HDROP, SIGDN_FILESYSPATH,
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
                let started = if !paths.is_empty() {
                    host.handle_drop_paths(paths, dest, is_move)
                } else if let Some(arr) = shell_arr {
                    host.handle_drop_shell(arr, dest, is_move)
                } else {
                    false
                };
                // Because file ops run asynchronously off the UI thread (and IFileOperation::MoveItem
                // performs an optimized move itself), return DROPEFFECT_NONE so the drag source NEVER
                // prematurely deletes files before our async operation succeeds (fixes #21).
                let _ = started;
                DROPEFFECT_NONE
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

fn inspect_data_object(data_obj: &IDataObject) -> (Vec<PathBuf>, bool) {
    let mut paths = extract_hdrop(data_obj);
    let mut has_shell = false;
    unsafe {
        if let Ok(arr) = SHCreateShellItemArrayFromDataObject::<_, IShellItemArray>(data_obj) {
            let count = arr.GetCount().unwrap_or(0);
            if count > 0 {
                has_shell = true;
                if paths.is_empty() {
                    for i in 0..count {
                        if let Ok(item) = arr.GetItemAt(i) {
                            if let Ok(pw) = item.GetDisplayName(SIGDN_FILESYSPATH) {
                                if let Ok(s) = pw.to_string() {
                                    paths.push(PathBuf::from(s));
                                }
                                CoTaskMemFree(Some(pw.0.cast()));
                            }
                        }
                    }
                }
            }
        }
    }
    (paths, has_shell)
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
        for i in 0..count {
            let len = DragQueryFileW(hdrop, i, None);
            if len == 0 {
                continue;
            }
            let mut buf = vec![0u16; (len + 1) as usize];
            let got = DragQueryFileW(hdrop, i, Some(&mut buf));
            if got > 0 {
                paths.push(PathBuf::from(String::from_utf16_lossy(&buf[..got as usize])));
            }
        }
        ReleaseStgMedium(&mut stg);
        paths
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

/// Builds a multi-item Windows Shell `IDataObject` from filesystem paths or shell parsing names
/// (works for `.zip` contents, MTP devices, and multiple items from the same or different folders!).
pub unsafe fn create_shell_data_object(parsing_names: &[String]) -> Result<IDataObject> {
    let mut pidls: Vec<*mut ITEMIDLIST> = Vec::with_capacity(parsing_names.len());
    for p in parsing_names {
        let mut pidl = std::ptr::null_mut();
        if SHParseDisplayName(&HSTRING::from(p.as_str()), None, &mut pidl, 0, None).is_ok()
            && !pidl.is_null()
        {
            pidls.push(pidl);
        }
    }
    if pidls.is_empty() {
        return Err(E_FAIL.into());
    }

    let const_pidls: Vec<*const ITEMIDLIST> = pidls.iter().map(|&p| p as *const ITEMIDLIST).collect();

    // Primary: IShellItemArray -> BHID_DataObject (handles arbitrary multi-item & cross-folder sets).
    let mut res = SHCreateShellItemArrayFromIDLists(&const_pidls)
        .and_then(|arr| arr.BindToHandler::<_, IDataObject>(None, &BHID_DataObject));

    // Fallback: SHBindToParent + GetUIObjectOf for ALL sibling child PIDLs (never truncates to 1!).
    if res.is_err() {
        let mut parent_folder: Option<IShellFolder> = None;
        let mut child_pidls: Vec<*const ITEMIDLIST> = Vec::with_capacity(pidls.len());
        for &pidl in &const_pidls {
            let mut child: *mut ITEMIDLIST = std::ptr::null_mut();
            if let Ok(pf) = SHBindToParent::<IShellFolder>(pidl, Some(&mut child)) {
                if !child.is_null() {
                    if parent_folder.is_none() {
                        parent_folder = Some(pf);
                    }
                    child_pidls.push(child as *const ITEMIDLIST);
                }
            }
        }
        if let Some(pf) = parent_folder {
            if !child_pidls.is_empty() {
                res = pf.GetUIObjectOf::<IDataObject>(HWND::default(), &child_pidls, None);
            }
        }
    }

    // Final single-item fallback ONLY when caller passed a single item.
    if res.is_err() && const_pidls.len() == 1 {
        res = SHCreateDataObject(None, Some(&const_pidls), None);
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
}
