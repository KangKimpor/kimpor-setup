//! Background live directory watcher using overlapped `ReadDirectoryChangesW` with instant stop.

use crate::model::to_long_path;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    CloseHandle, HANDLE, HWND, LPARAM, WAIT_OBJECT_0, WPARAM,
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

/// RAII handle that stops the background watcher immediately when dropped.
pub struct DirWatcher {
    stop: Arc<AtomicBool>,
    stop_event: usize,
    join: Option<JoinHandle<()>>,
}

impl DirWatcher {
    pub fn start(dir: PathBuf, hwnd: HWND, msg: u32, tab_id: u64) -> Option<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let stop_event = unsafe { CreateEventW(None, true, false, None).ok()? };
        let stop_event_raw = stop_event.0 as usize;
        let hwnd_raw = hwnd.0 as usize;
        let stop_clone = stop.clone();

        let join = thread::Builder::new()
            .name("explorer-watch".into())
            .spawn(move || {
                watch_loop(dir, hwnd_raw, msg, tab_id, stop_clone, stop_event_raw);
                unsafe {
                    let _ = CloseHandle(HANDLE(stop_event_raw as *mut _));
                }
            })
            .ok()?;

        Some(Self {
            stop,
            stop_event: stop_event_raw,
            join: Some(join),
        })
    }
}

impl Drop for DirWatcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        unsafe {
            let _ = SetEvent(HANDLE(self.stop_event as *mut _));
        }
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

fn watch_loop(
    dir: PathBuf,
    hwnd_raw: usize,
    msg: u32,
    tab_id: u64,
    stop: Arc<AtomicBool>,
    stop_event_raw: usize,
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

        let mut buf = vec![0u8; 32 * 1024];
        let filter = FILE_NOTIFY_CHANGE_FILE_NAME
            | FILE_NOTIFY_CHANGE_DIR_NAME
            | FILE_NOTIFY_CHANGE_ATTRIBUTES
            | FILE_NOTIFY_CHANGE_SIZE
            | FILE_NOTIFY_CHANGE_LAST_WRITE;

        while !stop.load(Ordering::Acquire) {
            let mut ov = OVERLAPPED {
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
                Some(&mut ov),
                None,
            );
            if ok.is_err() {
                break;
            }

            let handles = [io_event, HANDLE(stop_event_raw as *mut _)];
            let wait = WaitForMultipleObjects(&handles, false, INFINITE);
            if wait == WAIT_OBJECT_0 {
                let mut bytes = 0u32;
                let _ = GetOverlappedResult(hdir, &ov, &mut bytes, false);
                if !stop.load(Ordering::Acquire) {
                    let hwnd = HWND(hwnd_raw as *mut _);
                    let _ = PostMessageW(Some(hwnd), msg, WPARAM(tab_id as usize), LPARAM(0));
                    // Brief coalesce delay so bulk writes don't flood the UI thread.
                    let _ = WaitForMultipleObjects(
                        &[HANDLE(stop_event_raw as *mut _)],
                        false,
                        180,
                    );
                }
            } else {
                let _ = CancelIoEx(hdir, Some(&ov));
                break;
            }
        }

        let _ = CloseHandle(io_event);
        let _ = CloseHandle(hdir);
    }
}
