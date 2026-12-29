//! Global low-level keyboard hook for real shell mode.
//!
//! Handles Win (solo tap -> Start menu), Win+E (Kimpor Explorer), Win+D (Show Desktop),
//! Win+R (Run dialog), Win+I (Settings), Win+S (Start search), Win+1..9 (taskbar apps),
//! and Ctrl+Shift+Esc (Task Manager safeguard).
//!
//! NEVER started in `--preview` mode so preview never installs a hook or swallows any keys.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU8, Ordering::Relaxed};
use std::sync::Mutex;
use std::thread::JoinHandle;
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

pub const WM_SHELL_HOTKEY: u32 = WM_APP + 40;

pub const HK_START: usize = 1;
pub const HK_SEARCH: usize = 2;
pub const HK_EXPLORER: usize = 3;
pub const HK_SHOW_DESKTOP: usize = 4;
pub const HK_RUN: usize = 5;
pub const HK_SETTINGS: usize = 6;
pub const HK_TASKMGR: usize = 7;
/// `HK_TASKBAR_BASE + n` for Win+1..9 (n = 0..8), `HK_TASKBAR_NEW_BASE + n` with Shift.
pub const HK_TASKBAR_BASE: usize = 100;
pub const HK_TASKBAR_NEW_BASE: usize = 200;

const WIN_UP: u8 = 0;
const WIN_ALONE: u8 = 1;
const WIN_USED: u8 = 2;

static TARGET_HWND: AtomicIsize = AtomicIsize::new(0);
static WIN_STATE: AtomicU8 = AtomicU8::new(WIN_UP);
static SWALLOWED_KEY: AtomicU8 = AtomicU8::new(0);
static ENABLED: AtomicBool = AtomicBool::new(false);
static WORKER: Mutex<Option<(JoinHandle<()>, u32)>> = Mutex::new(None);

/// Starts the low-level keyboard hook thread. Must NEVER be called in `--preview` mode.
pub fn start(target_hwnd: HWND) {
    TARGET_HWND.store(target_hwnd.0 as isize, Relaxed);
    ENABLED.store(true, Relaxed);
    let mut guard = WORKER.lock().unwrap_or_else(|e| e.into_inner());
    if guard.as_ref().is_some_and(|(h, _)| !h.is_finished()) {
        return;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("shell-hotkeys".into())
        .stack_size(64 << 10)
        .spawn(move || unsafe {
            let mut m = MSG::default();
            let _ = PeekMessageW(&mut m, None, WM_USER, WM_USER, PM_NOREMOVE);
            let _ = tx.send(GetCurrentThreadId());
            let Ok(hinst) = GetModuleHandleW(None) else {
                return;
            };
            let Ok(hook) =
                SetWindowsHookExW(WH_KEYBOARD_LL, Some(ll_keyboard_proc), Some(hinst.into()), 0)
            else {
                return;
            };
            while GetMessageW(&mut m, None, 0, 0).as_bool() {}
            let _ = UnhookWindowsHookEx(hook);
        });
    *guard = spawned.ok().and_then(|h| Some((h, rx.recv().ok()?)));
}

pub fn stop() {
    ENABLED.store(false, Relaxed);
    let mut guard = WORKER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((handle, tid)) = guard.take() {
        unsafe {
            let _ = PostThreadMessageW(tid, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        let _ = handle.join();
    }
}

fn post(action: usize) {
    let h = TARGET_HWND.load(Relaxed);
    if h != 0 {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(h as *mut c_void)),
                WM_SHELL_HOTKEY,
                WPARAM(action),
                LPARAM(0),
            );
        }
    }
}

fn is_down(vk: VIRTUAL_KEY) -> bool {
    unsafe { GetAsyncKeyState(vk.0 as i32) < 0 }
}

fn win_held() -> bool {
    is_down(VK_LWIN) || is_down(VK_RWIN)
}

unsafe extern "system" fn ll_keyboard_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && ENABLED.load(Relaxed) {
        let info = &*(lp.0 as *const KBDLLHOOKSTRUCT);
        let down = (info.flags.0 & LLKHF_UP.0) == 0;
        let vk = VIRTUAL_KEY(info.vkCode as u16);
        if handle_key(vk, down) {
            return LRESULT(1);
        }
    }
    CallNextHookEx(None, code, wp, lp)
}

fn handle_key(vk: VIRTUAL_KEY, down: bool) -> bool {
    // Release of a previously swallowed key.
    if !down && SWALLOWED_KEY.load(Relaxed) as u16 == vk.0 {
        SWALLOWED_KEY.store(0, Relaxed);
        return true;
    }

    // Track solo Win tap vs Win+Combo.
    if matches!(vk, VK_LWIN | VK_RWIN) {
        if down {
            if WIN_STATE.load(Relaxed) == WIN_UP {
                let clean = ![VK_CONTROL, VK_SHIFT, VK_MENU].into_iter().any(is_down);
                WIN_STATE.store(if clean { WIN_ALONE } else { WIN_USED }, Relaxed);
            }
            return false;
        } else {
            let was_alone = WIN_STATE.swap(WIN_UP, Relaxed) == WIN_ALONE;
            if was_alone {
                post(HK_START);
                return true;
            }
            return false;
        }
    }

    if down {
        if WIN_STATE.load(Relaxed) == WIN_ALONE {
            WIN_STATE.store(WIN_USED, Relaxed);
        }
    }

    // Ctrl + Shift + Esc -> Task Manager (safeguard when Explorer is not running).
    if down && vk == VK_ESCAPE && is_down(VK_CONTROL) && is_down(VK_SHIFT) && !is_down(VK_MENU) {
        SWALLOWED_KEY.store(vk.0 as u8, Relaxed);
        post(HK_TASKMGR);
        return true;
    }

    // Win + <key> shortcuts (when Alt and Ctrl are not held).
    if down && win_held() && !is_down(VK_CONTROL) && !is_down(VK_MENU) {
        let shift = is_down(VK_SHIFT);
        let action = match vk {
            VK_E if !shift => Some(HK_EXPLORER),
            VK_D if !shift => Some(HK_SHOW_DESKTOP),
            VK_R if !shift => Some(HK_RUN),
            VK_I if !shift => Some(HK_SETTINGS),
            VK_S if !shift => Some(HK_SEARCH),
            v if (0x31..=0x39).contains(&v.0) => {
                let idx = (v.0 - 0x31) as usize;
                Some(if shift {
                    HK_TASKBAR_NEW_BASE + idx
                } else {
                    HK_TASKBAR_BASE + idx
                })
            }
            _ => None,
        };
        if let Some(act) = action {
            WIN_STATE.store(WIN_USED, Relaxed);
            SWALLOWED_KEY.store(vk.0 as u8, Relaxed);
            post(act);
            return true;
        }
    }

    false
}
