//! The Windows key, Alt+Tab, Win+A and the volume keys.
//!
//! Explorer already owns these, so they need a low-level hook. It lives on its own tiny thread:
//! typing latency must never depend on what the UI is doing.

use crate::wnd::{self, WM_HOOK};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering::Relaxed};
use std::sync::Mutex;
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// The turn, which goes up with every start and stop, and the thread whose turn it is (0 = none).
static STATE: Mutex<(u32, u32)> = Mutex::new((0, 0));
static A_SWALLOWED: AtomicBool = AtomicBool::new(false);
static E_SWALLOWED: AtomicBool = AtomicBool::new(false);

/// The Windows key: up, down by itself so far, or down as part of a shortcut.
static WIN: AtomicU8 = AtomicU8::new(UP);
const UP: u8 = 0;
const ALONE: u8 = 1;
const USED: u8 = 2;

/// Whether the Windows key and Alt+Tab are ours; not while a game has the screen, for one.
pub static OURS: AtomicBool = AtomicBool::new(false);
/// Whether Win+E should open Kimpor's Files directly (when Files is registered as default file manager).
pub static FILES_WIN_E: AtomicBool = AtomicBool::new(false);
/// Alt is down and the switcher is up.
static SWITCHING: AtomicBool = AtomicBool::new(false);

/// The choice was made some other way.
pub fn done_switching() {
    SWITCHING.store(false, Relaxed);
}

/// Marks input we generate ourselves.
const TAG: usize = 0x4b44_4f43;

pub fn start() {
    if crate::managed::active() {
        return;
    }
    let turn = next();
    let _ = std::thread::Builder::new().name("keys".into()).stack_size(64 << 10).spawn(move || unsafe {
        let mut m = MSG::default();
        // Creates this thread's message queue, so that a quit message cannot get lost.
        let _ = PeekMessageW(&mut m, None, 0, 0, PM_NOREMOVE);
        {
            let mut s = STATE.lock().unwrap();
            if s.0 != turn {
                return; // overtaken by a later start or stop
            }
            s.1 = GetCurrentThreadId();
        }
        let hook = GetModuleHandleW(None).and_then(|module| SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), Some(module.into()), 0));
        if let Ok(hook) = hook {
            while GetMessageW(&mut m, None, 0, 0).as_bool() {}
            let _ = UnhookWindowsHookEx(hook);
        }
        let mut s = STATE.lock().unwrap();
        if s.0 == turn {
            s.1 = 0;
        }
    });
}

pub fn stop() {
    next();
}

/// Ends the current thread's turn and returns the number of the new one.
fn next() -> u32 {
    let mut s = STATE.lock().unwrap();
    s.0 += 1;
    SWITCHING.store(false, Relaxed);
    A_SWALLOWED.store(false, Relaxed);
    E_SWALLOWED.store(false, Relaxed);
    WIN.store(UP, Relaxed);
    let old = std::mem::take(&mut s.1);
    if old != 0 {
        unsafe {
            let _ = PostThreadMessageW(old, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
    s.0
}

unsafe extern "system" fn on_key(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        let k = &*(lp.0 as *const KBDLLHOOKSTRUCT);
        let down = k.flags.0 & LLKHF_UP.0 == 0;
        if k.dwExtraInfo != TAG && handle(VIRTUAL_KEY(k.vkCode as u16), down) {
            return LRESULT(1);
        }
    }
    CallNextHookEx(None, code, wp, lp)
}

/// Returns true to swallow the key.
fn handle(key: VIRTUAL_KEY, down: bool) -> bool {
    if down && !matches!(key, VK_LWIN | VK_RWIN) {
        // A shortcut then, so nothing has to be kept ready.
        if WIN.swap(USED, Relaxed) == ALONE {
            wnd::post(WM_HOOK, 10);
        }
    }
    // Every press starts anew: a release may have gone past us.
    let ate = eaten(key);
    if ate && !down {
        return true;
    }
    if SWITCHING.load(Relaxed) {
        if let Some(swallow) = switching(key, down) {
            return swallow;
        }
    }
    match key {
        VK_TAB if down && OURS.load(Relaxed) && held(VK_MENU) && ![VK_CONTROL, VK_LWIN, VK_RWIN].into_iter().any(held) => {
            eat(VK_TAB);
            SWITCHING.store(true, Relaxed);
            // Without another key press the app would open its menu when Alt is released.
            tap(&[VIRTUAL_KEY(0xE8)]);
            wnd::post(WM_HOOK, 6 + held(VK_SHIFT) as usize);
            true
        }
        VK_LWIN | VK_RWIN if down => {
            // Held keys repeat; only the first press counts.
            if !held(key) {
                let alone = OURS.load(Relaxed) && ![VK_CONTROL, VK_SHIFT, VK_MENU, VK_LBUTTON, VK_RBUTTON, VK_LWIN, VK_RWIN].into_iter().any(held);
                WIN.store(if alone { ALONE } else { USED }, Relaxed);
                if alone {
                    wnd::post(WM_HOOK, 5);
                }
            }
            false
        }
        VK_LWIN | VK_RWIN => {
            let tapped = WIN.swap(UP, Relaxed) == ALONE && ![VK_LBUTTON, VK_RBUTTON].into_iter().any(held);
            // Released again right after a key that means nothing, it does not open Start. Should
            // Windows not take that from us, the real release has to get through.
            let sent = tapped && send(&[(VIRTUAL_KEY(0xE8), false), (VIRTUAL_KEY(0xE8), true), (key, true)]);
            if sent {
                wnd::post(WM_HOOK, 4);
            }
            sent
        }
        VK_A if down && (held(VK_LWIN) || held(VK_RWIN)) && ![VK_CONTROL, VK_SHIFT, VK_MENU].into_iter().any(held) => {
            if !A_SWALLOWED.swap(true, Relaxed) {
                // Without another key press Windows would open Start when Win is released.
                tap(&[VIRTUAL_KEY(0xE8)]);
                wnd::post(WM_HOOK, 0);
            }
            true
        }
        VK_A if !down => A_SWALLOWED.swap(false, Relaxed),
        VK_A => {
            // This press reaches the app, so its release has to as well.
            A_SWALLOWED.store(false, Relaxed);
            false
        }
        VK_E if down && (E_SWALLOWED.load(Relaxed) || (FILES_WIN_E.load(Relaxed) && (held(VK_LWIN) || held(VK_RWIN)) && ![VK_CONTROL, VK_SHIFT, VK_MENU].into_iter().any(held))) => {
            if !E_SWALLOWED.swap(true, Relaxed) {
                if send(&[(VIRTUAL_KEY(0xE8), false), (VIRTUAL_KEY(0xE8), true)]) {
                    wnd::post(WM_HOOK, 11);
                } else {
                    E_SWALLOWED.store(false, Relaxed);
                    return false;
                }
            }
            true
        }
        VK_E if !down => E_SWALLOWED.swap(false, Relaxed),
        VK_E => {
            E_SWALLOWED.store(false, Relaxed);
            false
        }
        VK_VOLUME_UP | VK_VOLUME_DOWN | VK_VOLUME_MUTE => {
            if down {
                wnd::post(WM_HOOK, match key { VK_VOLUME_UP => 1, VK_VOLUME_DOWN => 2, _ => 3 });
            }
            true
        }
        _ => false,
    }
}

/// Keys while the switcher is up: whether to swallow them, or `None` if they are not for it.
fn switching(key: VIRTUAL_KEY, down: bool) -> Option<bool> {
    let alt = matches!(key, VK_MENU | VK_LMENU | VK_RMENU);
    if alt && !down || !held(VK_MENU) {
        SWITCHING.store(false, Relaxed);
        // Released where we could not see it, such as on the lock screen, it chooses nothing.
        wnd::post(WM_HOOK, if alt { 8 } else { 9 });
        return None;
    }
    let what = match key {
        VK_TAB => 6 + held(VK_SHIFT) as usize,
        VK_RIGHT | VK_DOWN => 6,
        VK_LEFT | VK_UP => 7,
        VK_RETURN | VK_SPACE => 8,
        VK_ESCAPE => 9,
        _ => return None,
    };
    if down {
        SWITCHING.store(what < 8, Relaxed);
        eat(key);
        wnd::post(WM_HOOK, what);
    }
    down.then_some(true)
}

/// Keys whose press no app has seen, so that it does not see them released either.
static EATEN: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];

fn eat(key: VIRTUAL_KEY) {
    EATEN[key.0 as usize / 64 % 4].fetch_or(1 << (key.0 % 64), Relaxed);
}

fn eaten(key: VIRTUAL_KEY) -> bool {
    let bit = 1u64 << (key.0 % 64);
    EATEN[key.0 as usize / 64 % 4].fetch_and(!bit, Relaxed) & bit != 0
}

/// Asks Windows instead of tracking key-ups, which go missing when the PC is locked with Win+L.
fn held(k: VIRTUAL_KEY) -> bool {
    unsafe { GetAsyncKeyState(k.0 as i32) < 0 }
}

/// Presses the keys in order and releases them in reverse, like a shortcut.
pub fn tap(keys: &[VIRTUAL_KEY]) {
    send(&keys.iter().map(|k| (*k, false)).chain(keys.iter().rev().map(|k| (*k, true))).collect::<Vec<_>>());
}

/// Key by key: which one, and whether it goes up.
fn send(keys: &[(VIRTUAL_KEY, bool)]) -> bool {
    let input = |&(vk, up): &(VIRTUAL_KEY, bool)| {
        // As the real key would say it, for virtual machines and remote desktops that look closer.
        let mut flags = if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) };
        if matches!(vk, VK_LWIN | VK_RWIN) {
            flags |= KEYEVENTF_EXTENDEDKEY;
        }
        let scan = unsafe { MapVirtualKeyW(vk.0 as u32, MAPVK_VK_TO_VSC) } as u16;
        INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: scan, dwFlags: flags, dwExtraInfo: TAG, ..Default::default() } } }
    };
    let all: Vec<INPUT> = keys.iter().map(input).collect();
    unsafe { SendInput(&all, size_of::<INPUT>() as i32) as usize == all.len() }
}
