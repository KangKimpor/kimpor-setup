//! Shell-grade clipboard interoperability (fixes #23):
//! - Uses `OleSetClipboard` with real Windows Shell `IDataObject` (supports regular AND virtual
//!   shell items such as `.zip` entries and MTP phone files, plus multi-item copy/cut!).
//! - Sets `"Preferred DropEffect"` (`DROPEFFECT_COPY` or `DROPEFFECT_MOVE`).
//! - Reads BOTH `IShellItemArray` (via `SHCreateShellItemArrayFromDataObject`) AND `CF_HDROP`
//!   on paste, so pasting works from Windows Explorer, Desktop, zip folders, phones, and other apps.

use crate::dnd::create_shell_data_object;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::copy_nonoverlapping;
use windows::core::w;
use windows::Win32::Foundation::{HANDLE, HGLOBAL, HWND, POINT};
use windows::Win32::System::Com::{
    IDataObject, DVASPECT_CONTENT, FORMATETC, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT};
use windows::Win32::System::Ole::{
    OleFlushClipboard, OleGetClipboard, OleSetClipboard, ReleaseStgMedium, CF_HDROP,
    CF_UNICODETEXT, DROPEFFECT_COPY, DROPEFFECT_MOVE,
};
use windows::Win32::UI::Shell::{
    DragQueryFileW, IShellItemArray, SHCreateShellItemArrayFromDataObject, DROPFILES, HDROP,
};

fn drop_effect_format() -> u32 {
    unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) }
}

fn shell_idlist_format() -> u32 {
    unsafe { RegisterClipboardFormatW(w!("Shell IDList Array")) }
}

/// Copies or cuts filesystem paths or virtual shell parsing names onto the Windows clipboard
/// using a Shell `IDataObject` (`OleSetClipboard`) so `.zip`/MTP virtual items and external apps
/// all interoperate seamlessly. Falls back to `CF_HDROP` for extended-length paths if needed.
pub fn set_clipboard_items(hwnd: HWND, parsing_names: &[String], is_cut: bool) -> bool {
    if parsing_names.is_empty() {
        return false;
    }

    unsafe {
        if let Ok(data_obj) = create_shell_data_object(parsing_names) {
            attach_preferred_drop_effect(&data_obj, is_cut);
            if OleSetClipboard(&data_obj).is_ok() {
                let _ = OleFlushClipboard();
                return true;
            }
        }
    }

    // Fallback: CF_HDROP for raw filesystem paths (e.g. >260 char paths Shell COM couldn't parse).
    let fs_paths: Vec<PathBuf> = parsing_names.iter().map(PathBuf::from).collect();
    set_clipboard_hdrop(hwnd, &fs_paths, is_cut)
}

unsafe fn attach_preferred_drop_effect(data_obj: &IDataObject, is_cut: bool) {
    let fmt_id = drop_effect_format();
    if fmt_id == 0 {
        return;
    }
    let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, size_of::<u32>()) else {
        return;
    };
    let ptr = GlobalLock(hmem);
    if ptr.is_null() {
        return;
    }
    *(ptr.cast::<u32>()) = if is_cut { DROPEFFECT_MOVE.0 } else { DROPEFFECT_COPY.0 };
    let _ = GlobalUnlock(hmem);

    let fmt = FORMATETC {
        cfFormat: fmt_id as u16,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    let stg = STGMEDIUM {
        tymed: TYMED_HGLOBAL.0 as u32,
        u: STGMEDIUM_0 { hGlobal: hmem },
        pUnkForRelease: std::mem::ManuallyDrop::new(None),
    };
    // fRelease = true transfers ownership of hmem to data_obj on success.
    if data_obj.SetData(&fmt, &stg, true).is_err() {
        let mut owned = stg;
        ReleaseStgMedium(&mut owned);
    }
}

fn set_clipboard_hdrop(hwnd: HWND, paths: &[PathBuf], is_cut: bool) -> bool {
    let mut wide_list: Vec<u16> = Vec::new();
    for p in paths {
        wide_list.extend(OsStr::new(p).encode_wide());
        wide_list.push(0);
    }
    wide_list.push(0);

    let header_size = size_of::<DROPFILES>();
    let total_bytes = header_size + wide_list.len() * 2;

    unsafe {
        if OpenClipboard(Some(hwnd)).is_err() {
            return false;
        }
        let _ = EmptyClipboard();

        let ok = (|| -> bool {
            let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, total_bytes) else {
                return false;
            };
            let ptr = GlobalLock(hmem);
            if ptr.is_null() {
                return false;
            }
            let df = DROPFILES {
                pFiles: header_size as u32,
                pt: POINT { x: 0, y: 0 },
                fNC: false.into(),
                fWide: true.into(),
            };
            copy_nonoverlapping(&df as *const DROPFILES as *const u8, ptr.cast::<u8>(), header_size);
            copy_nonoverlapping(
                wide_list.as_ptr().cast::<u8>(),
                ptr.cast::<u8>().add(header_size),
                wide_list.len() * 2,
            );
            let _ = GlobalUnlock(hmem);

            if SetClipboardData(CF_HDROP.0 as u32, Some(HANDLE(hmem.0))).is_err() {
                return false;
            }

            let fmt = drop_effect_format();
            if fmt != 0 {
                if let Ok(heff) = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, size_of::<u32>()) {
                    let eptr = GlobalLock(heff);
                    if !eptr.is_null() {
                        *(eptr.cast::<u32>()) = if is_cut { DROPEFFECT_MOVE.0 } else { DROPEFFECT_COPY.0 };
                        let _ = GlobalUnlock(heff);
                        let _ = SetClipboardData(fmt, Some(HANDLE(heff.0)));
                    }
                }
            }
            true
        })();

        let _ = CloseClipboard();
        ok
    }
}

/// What the clipboard currently holds for Paste (`Ctrl+V`).
pub enum ClipboardPayload {
    /// Shell item array (works for filesystem, `.zip` contents, MTP phone items, etc.).
    ShellItems { array: IShellItemArray, is_cut: bool },
    /// Raw filesystem paths (`CF_HDROP` fallback, including >260-char paths).
    Paths { paths: Vec<PathBuf>, is_cut: bool },
}

/// Reads either a Shell `IDataObject` (`SHCreateShellItemArrayFromDataObject`) or `CF_HDROP`
/// from the clipboard, plus `"Preferred DropEffect"`.
pub fn get_clipboard_payload(hwnd: HWND) -> Option<ClipboardPayload> {
    unsafe {
        if let Ok(data_obj) = OleGetClipboard() {
            let is_cut = read_drop_effect_from_obj(&data_obj);
            if let Ok(array) = SHCreateShellItemArrayFromDataObject::<_, IShellItemArray>(&data_obj) {
                if array.GetCount().unwrap_or(0) > 0 {
                    return Some(ClipboardPayload::ShellItems { array, is_cut });
                }
            }
        }
    }
    get_clipboard_hdrop(hwnd).map(|(paths, is_cut)| ClipboardPayload::Paths { paths, is_cut })
}

unsafe fn read_drop_effect_from_obj(data_obj: &IDataObject) -> bool {
    let fmt_id = drop_effect_format();
    if fmt_id == 0 {
        return false;
    }
    let fmt = FORMATETC {
        cfFormat: fmt_id as u16,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    let Ok(mut stg) = data_obj.GetData(&fmt) else {
        return false;
    };
    let mut is_cut = false;
    let ptr = GlobalLock(stg.u.hGlobal);
    if !ptr.is_null() {
        let eff = *(ptr.cast::<u32>());
        is_cut = (eff & DROPEFFECT_MOVE.0) != 0 && (eff & DROPEFFECT_COPY.0) == 0;
        let _ = GlobalUnlock(stg.u.hGlobal);
    }
    ReleaseStgMedium(&mut stg);
    is_cut
}

fn get_clipboard_hdrop(hwnd: HWND) -> Option<(Vec<PathBuf>, bool)> {
    unsafe {
        if IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_err() {
            return None;
        }
        if OpenClipboard(Some(hwnd)).is_err() {
            return None;
        }
        let result = (|| -> Option<(Vec<PathBuf>, bool)> {
            let hdrop_handle = GetClipboardData(CF_HDROP.0 as u32).ok()?;
            let hdrop = HDROP(hdrop_handle.0);
            let count = DragQueryFileW(hdrop, 0xFFFF_FFFF, None);
            if count == 0 {
                return None;
            }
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
            if paths.is_empty() {
                return None;
            }

            let mut is_cut = false;
            let fmt = drop_effect_format();
            if fmt != 0 && IsClipboardFormatAvailable(fmt).is_ok() {
                if let Ok(heff) = GetClipboardData(fmt) {
                    let ptr = GlobalLock(HGLOBAL(heff.0));
                    if !ptr.is_null() {
                        let eff = *(ptr.cast::<u32>());
                        is_cut = (eff & DROPEFFECT_MOVE.0) != 0 && (eff & DROPEFFECT_COPY.0) == 0;
                        let _ = GlobalUnlock(HGLOBAL(heff.0));
                    }
                }
            }
            Some((paths, is_cut))
        })();
        let _ = CloseClipboard();
        result
    }
}

pub fn has_clipboard_files() -> bool {
    unsafe {
        if IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_ok() {
            return true;
        }
        let idl = shell_idlist_format();
        idl != 0 && IsClipboardFormatAvailable(idl).is_ok()
    }
}

/// Copies UTF-16 text (such as "Copy as path") onto the Windows clipboard.
pub fn set_clipboard_text(hwnd: HWND, text: &str) -> bool {
    let wide: Vec<u16> = text.encode_utf16().chain([0]).collect();
    let bytes = wide.len() * 2;
    unsafe {
        if OpenClipboard(Some(hwnd)).is_err() {
            return false;
        }
        let _ = EmptyClipboard();
        let ok = (|| -> bool {
            let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, bytes) else { return false };
            let ptr = GlobalLock(hmem);
            if ptr.is_null() {
                return false;
            }
            copy_nonoverlapping(wide.as_ptr().cast::<u8>(), ptr.cast::<u8>(), bytes);
            let _ = GlobalUnlock(hmem);
            SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(hmem.0))).is_ok()
        })();
        let _ = CloseClipboard();
        ok
    }
}

/// Formats paths for "Copy as path" (`"C:\foo\bar"` per line, matching Windows 11 Explorer).
pub fn format_copy_as_path(paths: &[&Path]) -> String {
    paths
        .iter()
        .map(|p| format!("\"{}\"", p.to_string_lossy()))
        .collect::<Vec<_>>()
        .join("\r\n")
}
