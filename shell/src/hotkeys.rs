//! Global low-level keyboard hook for real shell mode.
//!
//! Shell / Dock key ownership contract:
//! - `Taskbar::Windows11`: shell owns solo Win tap (Start), Win+S, Win+E, Win+D, Win+R, Win+I,
//!   and Win+1..9.
//! - `Taskbar::Kimpor`: the dock alone owns solo Win tap and Alt+Tab; the shell hooks neither
//!   solo Win tap nor Win+1..9, and owns only Win+E, Win+D, Win+R, Win+I.
//! - Key-down and key-up are ALWAYS passed in balanced pairs (never swallow Win-up after letting
//!   Win-down through without injecting a matching tagged Win-up after a benign 0xE8 tap).
//! - NEVER intercepts `Ctrl+Shift+Esc` so Task Manager never depends on our UI thread being alive.
//! - NEVER started in `--preview` mode.

use kimpor_common::Taskbar;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, AtomicU8, Ordering::Relaxed};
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
/// `HK_TASKBAR_BASE + n` for Win+1..9 (n = 0..8), `HK_TASKBAR_NEW_BASE + n` with Shift.
pub const HK_TASKBAR_BASE: usize = 100;
pub const HK_TASKBAR_NEW_BASE: usize = 200;

const WIN_UP: u8 = 0;
const WIN_ALONE: u8 = 1;
const WIN_USED: u8 = 2;

const MODE_WIN11: u8 = 0;
const MODE_KIMPOR: u8 = 1;

/// Marks synthetic `SendInput` events we generate so our own hook passes them straight through.
const INJECT_TAG: usize = 0x4B53_484C; // "KSHL"

static TARGET_HWND: AtomicIsize = AtomicIsize::new(0);
static WIN_STATE: AtomicU8 = AtomicU8::new(WIN_UP);
static TASKBAR_MODE: AtomicU8 = AtomicU8::new(MODE_WIN11);
static ENABLED: AtomicBool = AtomicBool::new(false);
static WORKER: Mutex<Option<(JoinHandle<()>, u32)>> = Mutex::new(None);
/// Bitset of keys whose key-down we swallowed, so we swallow ONLY their paired key-up.
static EATEN: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn mark_eaten(vk: VIRTUAL_KEY) {
    let idx = (vk.0 as usize / 64) % 4;
    let bit = 1u64 << (vk.0 % 64);
    EATEN[idx].fetch_or(bit, Relaxed);
}

fn take_eaten(vk: VIRTUAL_KEY) -> bool {
    let idx = (vk.0 as usize / 64) % 4;
    let bit = 1u64 << (vk.0 % 64);
    (EATEN[idx].fetch_and(!bit, Relaxed) & bit) != 0
}

fn clear_all_eaten() {
    for word in &EATEN {
        word.store(0, Relaxed);
    }
}

/// Switches key ownership immediately when toggling between Windows 11 taskbar and Kimpor's Dock.
pub fn set_mode(mode: Taskbar) {
    TASKBAR_MODE.store(
        match mode {
            Taskbar::Windows11 => MODE_WIN11,
            Taskbar::Kimpor => MODE_KIMPOR,
        },
        Relaxed,
    );
    WIN_STATE.store(WIN_UP, Relaxed);
}

/// Starts the low-level keyboard hook thread. Must NEVER be called in `--preview` mode.
pub fn start(target_hwnd: HWND, mode: Taskbar) {
    TARGET_HWND.store(target_hwnd.0 as isize, Relaxed);
    set_mode(mode);
    clear_all_eaten();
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
    clear_all_eaten();
    WIN_STATE.store(WIN_UP, Relaxed);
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

fn send_keys(seq: &[(VIRTUAL_KEY, bool)]) -> bool {
    let inputs: Vec<INPUT> = seq
        .iter()
        .map(|&(vk, up)| {
            let mut flags = if up {
                KEYEVENTF_KEYUP
            } else {
                KEYBD_EVENT_FLAGS(0)
            };
            if matches!(vk, VK_LWIN | VK_RWIN) {
                flags |= KEYEVENTF_EXTENDEDKEY;
            }
            let scan = unsafe { MapVirtualKeyW(vk.0 as u32, MAPVK_VK_TO_VSC) } as u16;
            INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 {
                    ki: KEYBDINPUT {
                        wVk: vk,
                        wScan: scan,
                        dwFlags: flags,
                        dwExtraInfo: INJECT_TAG,
                        ..Default::default()
                    },
                },
            }
        })
        .collect();
    unsafe { SendInput(&inputs, std::mem::size_of::<INPUT>() as i32) as usize == inputs.len() }
}

unsafe extern "system" fn ll_keyboard_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && ENABLED.load(Relaxed) {
        let info = &*(lp.0 as *const KBDLLHOOKSTRUCT);
        if info.dwExtraInfo != INJECT_TAG {
            let down = (info.flags.0 & LLKHF_UP.0) == 0;
            let vk = VIRTUAL_KEY(info.vkCode as u16);
            if handle_key(vk, down) {
                return LRESULT(1);
            }
        }
    }
    CallNextHookEx(None, code, wp, lp)
}

/// Pure decision helper for Win+<key> shortcuts given the active taskbar mode.
pub fn resolve_win_combo(vk_code: u16, shift: bool, mode: Taskbar) -> Option<usize> {
    let vk = VIRTUAL_KEY(vk_code);
    match vk {
        VK_E if !shift => Some(HK_EXPLORER),
        VK_D if !shift => Some(HK_SHOW_DESKTOP),
        VK_R if !shift => Some(HK_RUN),
        VK_I if !shift => Some(HK_SETTINGS),
        VK_S if !shift && mode == Taskbar::Windows11 => Some(HK_SEARCH),
        v if mode == Taskbar::Windows11 && (0x31..=0x39).contains(&v.0) => {
            let idx = (v.0 - 0x31) as usize;
            Some(if shift {
                HK_TASKBAR_NEW_BASE + idx
            } else {
                HK_TASKBAR_BASE + idx
            })
        }
        _ => None,
    }
}

fn handle_key(vk: VIRTUAL_KEY, down: bool) -> bool {
    // Always consume ONLY the paired key-up of a key whose key-down we previously swallowed.
    if !down && take_eaten(vk) {
        return true;
    }

    let mode = if TASKBAR_MODE.load(Relaxed) == MODE_KIMPOR {
        Taskbar::Kimpor
    } else {
        Taskbar::Windows11
    };

    // Solo Win tap: owned ONLY in Windows11 mode; in Kimpor mode pass Win keys untouched to Dock!
    if matches!(vk, VK_LWIN | VK_RWIN) {
        if mode == Taskbar::Kimpor {
            WIN_STATE.store(WIN_UP, Relaxed);
            return false;
        }
        if down {
            if !is_down(vk) {
                let clean = ![VK_CONTROL, VK_SHIFT, VK_MENU, VK_LBUTTON, VK_RBUTTON]
                    .into_iter()
                    .any(is_down);
                WIN_STATE.store(if clean { WIN_ALONE } else { WIN_USED }, Relaxed);
            }
            return false;
        } else {
            let was_alone = WIN_STATE.swap(WIN_UP, Relaxed) == WIN_ALONE
                && ![VK_LBUTTON, VK_RBUTTON].into_iter().any(is_down);
            if was_alone {
                // Inject unassigned 0xE8 tap + paired tagged Win-up so Windows never leaves Win stuck!
                let injected = send_keys(&[
                    (VIRTUAL_KEY(0xE8), false),
                    (VIRTUAL_KEY(0xE8), true),
                    (vk, true),
                ]);
                if injected {
                    post(HK_START);
                    return true;
                }
            }
            return false;
        }
    }

    if down && WIN_STATE.load(Relaxed) == WIN_ALONE {
        WIN_STATE.store(WIN_USED, Relaxed);
    }

    // NOTE: Ctrl+Shift+Esc is intentionally NOT intercepted here so Task Manager stays native.

    if down && win_held() && !is_down(VK_CONTROL) && !is_down(VK_MENU) {
        let shift = is_down(VK_SHIFT);
        if let Some(act) = resolve_win_combo(vk.0, shift, mode) {
            WIN_STATE.store(WIN_USED, Relaxed);
            // Tap 0xE8 so releasing Win later does not trigger Start on either Shell or Dock.
            let _ = send_keys(&[(VIRTUAL_KEY(0xE8), false), (VIRTUAL_KEY(0xE8), true)]);
            mark_eaten(vk);
            post(act);
            return true;
        }
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_contract_respects_taskbar_mode() {
        // Both modes handle Win+E/D/R/I.
        for mode in [Taskbar::Windows11, Taskbar::Kimpor] {
            assert_eq!(resolve_win_combo(VK_E.0, false, mode), Some(HK_EXPLORER));
            assert_eq!(resolve_win_combo(VK_D.0, false, mode), Some(HK_SHOW_DESKTOP));
            assert_eq!(resolve_win_combo(VK_R.0, false, mode), Some(HK_RUN));
            assert_eq!(resolve_win_combo(VK_I.0, false, mode), Some(HK_SETTINGS));
        }
        // Only Windows11 mode handles Win+S and Win+1..9.
        assert_eq!(
            resolve_win_combo(VK_S.0, false, Taskbar::Windows11),
            Some(HK_SEARCH)
        );
        assert_eq!(resolve_win_combo(VK_S.0, false, Taskbar::Kimpor), None);
        assert_eq!(
            resolve_win_combo(0x31, false, Taskbar::Windows11),
            Some(HK_TASKBAR_BASE)
        );
        assert_eq!(
            resolve_win_combo(0x31, true, Taskbar::Windows11),
            Some(HK_TASKBAR_NEW_BASE)
        );
        assert_eq!(resolve_win_combo(0x31, false, Taskbar::Kimpor), None);
        assert_eq!(resolve_win_combo(0x39, true, Taskbar::Kimpor), None);
    }
}
