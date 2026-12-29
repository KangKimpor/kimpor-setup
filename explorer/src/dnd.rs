//! OLE Drag & Drop (`IDropTarget`, `IDropSource`, `SHCreateDataObject` + `DoDragDrop`)
//! that interoperates with Windows Explorer, Desktop, browsers, VS Code, and our own windows.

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
use windows::Win32::System::SystemServices::{MK_CONTROL, MK_LBUTTON, MK_RBUTTON, MK_SHIFT, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    DragQueryFileW, SHCreateDataObject, SHCreateShellItemArrayFromIDLists, SHParseDisplayName,
    BHID_DataObject, HDROP,
};

/// Callback bridge between the COM `IDropTarget` and our window state.
pub trait DropHost {
    /// Returns the destination folder path under client coordinates `(x, y)` if dropping is allowed.
    fn target_dir_at(&mut self, client_x: i32, client_y: i32) -> Option<PathBuf>;
    fn set_drop_hover(&mut self, client_pos: Option<(i32, i32)>);
    fn handle_drop(&mut self, paths: Vec<PathBuf>, dest_dir: PathBuf, is_move: bool);
}

#[implement(IDropTarget)]
struct ExplorerDropTarget {
    hwnd: HWND,
    host: Rc<RefCell<Box<dyn DropHost>>>,
    cached_paths: RefCell<Vec<PathBuf>>,
}

impl ExplorerDropTarget {
    fn compute_effect(&self, grf_key_state: MODIFIERKEYS_FLAGS, pt: &POINTL, dest: &Path) -> DROPEFFECT {
        let ctrl = (grf_key_state.0 & MK_CONTROL.0) != 0;
        let shift = (grf_key_state.0 & MK_SHIFT.0) != 0;
        let _ = pt;
        if ctrl {
            return DROPEFFECT_COPY;
        }
        if shift {
            return DROPEFFECT_MOVE;
        }
        // Standard Windows Explorer rule: Move on same drive, Copy across different drives.
        let paths = self.cached_paths.borrow();
        if let Some(first) = paths.first() {
            let s_drive = first.to_string_lossy().chars().take(2).collect::<String>();
            let d_drive = dest.to_string_lossy().chars().take(2).collect::<String>();
            if s_drive.eq_ignore_ascii_case(&d_drive) && s_drive.ends_with(':') {
                return DROPEFFECT_MOVE;
            }
        }
        DROPEFFECT_COPY
    }

    fn client_pt(&self, pt: &POINTL) -> (i32, i32) {
        let mut p = POINT { x: pt.x, y: pt.y };
        unsafe {
            let _ = ScreenToClient(self.hwnd, &mut p);
        }
        (p.x, p.y)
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
        let paths = data_obj.as_ref().map(extract_hdrop).unwrap_or_default();
        let has_files = !paths.is_empty();
        *self.cached_paths.borrow_mut() = paths;
        let (cx, cy) = self.client_pt(pt);

        let effect = if has_files {
            let mut host = self.host.borrow_mut();
            host.set_drop_hover(Some((cx, cy)));
            if let Some(dest) = host.target_dir_at(cx, cy) {
                self.compute_effect(grf_key_state, pt, &dest)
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
        let (cx, cy) = self.client_pt(pt);
        let has_files = !self.cached_paths.borrow().is_empty();
        let effect = if has_files {
            let mut host = self.host.borrow_mut();
            host.set_drop_hover(Some((cx, cy)));
            if let Some(dest) = host.target_dir_at(cx, cy) {
                self.compute_effect(grf_key_state, pt, &dest)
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
        let paths = data_obj
            .as_ref()
            .map(extract_hdrop)
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| self.cached_paths.borrow().clone());
        self.cached_paths.borrow_mut().clear();

        let (cx, cy) = self.client_pt(pt);
        let mut host = self.host.borrow_mut();
        host.set_drop_hover(None);

        let effect = if !paths.is_empty() {
            if let Some(dest) = host.target_dir_at(cx, cy) {
                let eff = self.compute_effect(grf_key_state, pt, &dest);
                if eff != DROPEFFECT_NONE {
                    let is_move = (eff.0 & DROPEFFECT_MOVE.0) != 0;
                    host.handle_drop(paths, dest, is_move);
                }
                eff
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

/// Initiates a real Windows OLE drag-and-drop operation for the selected paths/parsing names.
/// Works when dragging into Windows Explorer, Desktop, VS Code, browsers, or our own windows.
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

unsafe fn create_shell_data_object(parsing_names: &[String]) -> Result<IDataObject> {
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
    let res = SHCreateShellItemArrayFromIDLists(&const_pidls)
        .and_then(|arr| arr.BindToHandler::<_, IDataObject>(None, &BHID_DataObject))
        .or_else(|_| SHCreateDataObject(None, Some(&const_pidls[..1]), None));
    for p in pidls {
        CoTaskMemFree(Some(p.cast()));
    }
    res
}
