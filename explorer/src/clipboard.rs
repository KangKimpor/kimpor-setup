//! Win32 clipboard interoperability (`CF_HDROP` + `Preferred DropEffect`, plus `CF_UNICODETEXT`).

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::copy_nonoverlapping;
use windows::core::w;
use windows::Win32::Foundation::{HANDLE, HGLOBAL, HWND, POINT};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE, GMEM_ZEROINIT};
use windows::Win32::System::Ole::{CF_HDROP, CF_UNICODETEXT, DROPEFFECT_COPY, DROPEFFECT_MOVE};
use windows::Win32::UI::Shell::{DragQueryFileW, DROPFILES, HDROP};

fn drop_effect_format() -> u32 {
    unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) }
}

/// Places file paths on the system clipboard as `CF_HDROP` + `Preferred DropEffect` (Copy or Move).
/// Interoperates with Windows Explorer, Desktop, VS Code, browsers, and any Win32 app.
pub fn set_clipboard_files(hwnd: HWND, paths: &[PathBuf], is_cut: bool) -> bool {
    if paths.is_empty() {
        return false;
    }
    let mut wide_list: Vec<u16> = Vec::new();
    for p in paths {
        wide_list.extend(OsStr::new(p).encode_wide());
        wide_list.push(0);
    }
    wide_list.push(0); // double-null terminator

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
                        let effect = if is_cut { DROPEFFECT_MOVE.0 } else { DROPEFFECT_COPY.0 };
                        *(eptr.cast::<u32>()) = effect;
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

/// Reads file paths and cut/copy intent from the system clipboard (`CF_HDROP` + `Preferred DropEffect`).
pub fn get_clipboard_files(hwnd: HWND) -> Option<(Vec<PathBuf>, bool)> {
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
    unsafe { IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_ok() }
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
