//! Background live directory watcher using overlapped `ReadDirectoryChangesW`.
//! Safety guarantees (fixes #19):
//! - Stop event handle is reference-counted via `Arc<OwnedHandle>` (never closed twice or while in use).
//! - `OVERLAPPED` and buffer stay pinned on the heap until cancelled I/O completes via
//!   `GetOverlappedResult(..., true)` — zero use-after-free.
//! - `Drop` signals the stop event and detaches immediately without joining on the UI thread,
//!   so switching away from a dead network share or removed USB drive never freezes the UI.

use crate::model::to_long_path;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_NOT_FOUND, HANDLE, HWND, LPARAM, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, ReadDirectoryChangesW, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OVERLAPPED,
    FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_ATTRIBUTES, FILE_NOTIFY_CHANGE_DIR_NAME,
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects, INFINITE};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

struct OwnedHandle(HANDLE);

// Safety: Win32 event handles can be signalled and closed from any thread.
unsafe impl Send for OwnedHandle {}
unsafe impl Sync for OwnedHandle {}

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// RAII handle that signals the background watcher to stop without blocking the UI thread.
pub struct DirWatcher {
    stop: Arc<AtomicBool>,
    stop_event: Arc<OwnedHandle>,
}

impl DirWatcher {
    pub fn start(dir: PathBuf, hwnd: HWND, msg: u32, tab_id: u64) -> Option<Self> {
        let raw_event = unsafe { CreateEventW(None, true, false, None).ok()? };
        let stop_event = Arc::new(OwnedHandle(raw_event));
        let stop = Arc::new(AtomicBool::new(false));
        let hwnd_raw = hwnd.0 as usize;

        let stop_bg = stop.clone();
        let event_bg = stop_event.clone();

        thread::Builder::new()
            .name("explorer-watch".into())
            .spawn(move || {
                watch_loop(dir, hwnd_raw, msg, tab_id, stop_bg, event_bg);
            })
            .ok()?;

        Some(Self { stop, stop_event })
    }
}

impl Drop for DirWatcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        unsafe {
            let _ = SetEvent(self.stop_event.0);
        }
        // Intentionally do NOT join() on the UI thread: a dead SMB share or pulled USB drive
        // can block CancelIoEx/CloseHandle; the worker owns its Arc<OwnedHandle> and exits cleanly.
    }
}

fn watch_loop(
    dir: PathBuf,
    hwnd_raw: usize,
    msg: u32,
    tab_id: u64,
    stop: Arc<AtomicBool>,
    stop_event: Arc<OwnedHandle>,
) {
    let long = to_long_path(&dir);
    let wide: Vec<u16> = OsStr::new(&long).encode_wide().chain([0]).collect();

    unsafe {
        let Ok(hdir) = CreateFileW(
            PCWSTR(wide.as_ptr()),
            FILE_LIST_DIRECTORY.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
            None,
        ) else {
            return;
        };

        let Ok(io_event) = CreateEventW(None, true, false, None) else {
            let _ = CloseHandle(hdir);
            return;
        };

        // Keep both buffer and OVERLAPPED pinned on the heap for the full lifetime of any in-flight I/O.
        let mut buf = vec![0u8; 32 * 1024];
        let mut ov = Box::new(OVERLAPPED::default());
        let filter = FILE_NOTIFY_CHANGE_FILE_NAME
            | FILE_NOTIFY_CHANGE_DIR_NAME
            | FILE_NOTIFY_CHANGE_ATTRIBUTES
            | FILE_NOTIFY_CHANGE_SIZE
            | FILE_NOTIFY_CHANGE_LAST_WRITE;

        while !stop.load(Ordering::Acquire) {
            *ov = OVERLAPPED {
                hEvent: io_event,
                ..Default::default()
            };
            let ok = ReadDirectoryChangesW(
                hdir,
                buf.as_mut_ptr().cast(),
                buf.len() as u32,
                false,
                filter,
                None,
                Some(&mut *ov),
                None,
            );
            if ok.is_err() {
                break;
            }

            let handles = [io_event, stop_event.0];
            let wait = WaitForMultipleObjects(&handles, false, INFINITE);
            if wait == WAIT_OBJECT_0 {
                let mut bytes = 0u32;
                let res = GetOverlappedResult(hdir, &*ov, &mut bytes, true);
                if res.is_err() {
                    break;
                }
                if !stop.load(Ordering::Acquire) {
                    let hwnd = HWND(hwnd_raw as *mut _);
                    let _ = PostMessageW(Some(hwnd), msg, WPARAM(tab_id as usize), LPARAM(0));
                    // Brief coalesce delay so bulk writes don't flood the UI thread.
                    let _ = WaitForMultipleObjects(&[stop_event.0], false, 180);
                }
            } else {
                // Stop requested: cancel the in-flight I/O and MUST wait for completion
                // before `ov` and `buf` are dropped (prevents kernel write UAF).
                let cancelled = CancelIoEx(hdir, Some(&*ov));
                if cancelled.is_ok() || GetLastError() != ERROR_NOT_FOUND {
                    let mut bytes = 0u32;
                    let _ = GetOverlappedResult(hdir, &*ov, &mut bytes, true);
                }
                break;
            }
        }

        let _ = CloseHandle(io_event);
        let _ = CloseHandle(hdir);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn watcher_drops_immediately_without_uaf_or_blocking() {
        let dir = std::env::temp_dir().join(format!("kimpor-watch-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        for _ in 0..5 {
            let w = DirWatcher::start(dir.clone(), HWND::default(), 0x8004, 1);
            assert!(w.is_some());
            std::thread::sleep(std::time::Duration::from_millis(10));
            let t0 = Instant::now();
            drop(w);
            assert!(t0.elapsed().as_millis() < 200, "drop blocked too long");
        }

        std::thread::sleep(std::time::Duration::from_millis(40));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
