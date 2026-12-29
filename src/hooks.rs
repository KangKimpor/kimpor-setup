//! The Windows key, Alt+Tab, Win+A, the volume keys and Win+E.
//!
//! Explorer (or Kimpor Shell) owns global shortcuts, so these need a low-level hook on its own
//! tiny thread. Under Kimpor Shell, Win+E/D/R/I belong to the shell and pass through untouched;
//! Ctrl+Shift+Esc is never touched; every swallowed key-down is paired with its key-up.
//!
//! The hook runs for as long as the dock does. While the dock is not replacing the taskbar it takes
//! only Win+E, and that only while Kimpor's Explorer is switched on: Windows builds that window
//! itself, without asking the registered folder handlers.

use crate::wnd::{self, WM_HOOK};
use std::sync::atomic::{AtomicBool, Ordering::{Relaxed, SeqCst}};
use std::sync::Mutex;
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

/// The turn, which goes up with every start and stop, and the thread whose turn it is (0 = none).
static STATE: Mutex<(u32, u32)> = Mutex::new((0, 0));
/// Pure hook state machine guarded by a fast uncontended mutex (touched on key events / stop).
static KEYS: Mutex<KeyState> = Mutex::new(KeyState::new());

const UP: u8 = 0;
const ALONE: u8 = 1;
const USED: u8 = 2;

/// Whether the Windows key and Alt+Tab are ours; not while a game has the screen, for one.
pub static OURS: AtomicBool = AtomicBool::new(false);

/// Whether we stand in for the taskbar, and so its keys are wanted at all.
static REPLACING: AtomicBool = AtomicBool::new(false);

/// The choice was made some other way.
pub fn done_switching() {
    KEYS.lock().unwrap_or_else(|e| e.into_inner()).switching = false;
}

/// Marks input we generate ourselves.
const TAG: usize = 0x4b44_4f43;

#[derive(Clone, Copy, Default)]
struct Modifiers {
    ctrl: bool,
    shift: bool,
    alt: bool,
    win: bool,
    mouse: bool,
    key_held: bool,
    /// Win+E is ours: Kimpor's Explorer is switched on and no Kimpor shell has the key.
    files: bool,
    /// We are not replacing the taskbar: every other key is left alone.
    only_files: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Inject {
    DummyTap,
    DummyThenWinUp(VIRTUAL_KEY),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Decision {
    swallow: bool,
    cancel_ready: bool,
    post: Option<usize>,
    inject: Option<Inject>,
}

struct KeyState {
    win: u8,
    switching: bool,
    a_active: bool,
    e_active: bool,
    /// Keys whose press no app has seen, so that it does not see them released either.
    eaten: [u64; 4],
}

impl KeyState {
    const fn new() -> Self {
        Self { win: UP, switching: false, a_active: false, e_active: false, eaten: [0; 4] }
    }

    fn reset(&mut self) {
        self.win = UP;
        self.switching = false;
        self.a_active = false;
        self.e_active = false;
        self.eaten = [0; 4];
    }

    fn eat(&mut self, key: VIRTUAL_KEY) {
        self.eaten[key.0 as usize / 64 % 4] |= 1u64 << (key.0 % 64);
    }

    fn take_eaten(&mut self, key: VIRTUAL_KEY) -> bool {
        let slot = &mut self.eaten[key.0 as usize / 64 % 4];
        let bit = 1u64 << (key.0 % 64);
        let was = *slot & bit != 0;
        *slot &= !bit;
        was
    }

    fn step(&mut self, key: VIRTUAL_KEY, down: bool, ours: bool, m: Modifiers) -> Decision {
        let mut cancel_ready = false;
        if down && !matches!(key, VK_LWIN | VK_RWIN) && self.win == ALONE {
            self.win = USED;
            cancel_ready = true;
        }
        // Never touch Ctrl+Shift+Esc (Task Manager safeguard).
        if key == VK_ESCAPE && m.ctrl && m.shift {
            return Decision { cancel_ready, ..Default::default() };
        }
        if !down && key == VK_A {
            self.a_active = false;
        }
        if !down && key == VK_E {
            self.e_active = false;
        }
        // Every press starts anew: a release may have gone past us.
        let ate = self.take_eaten(key);
        if ate && !down {
            return Decision { swallow: true, cancel_ready, ..Default::default() };
        }
        if key == VK_E && down && m.files && m.win && !m.ctrl && !m.shift && !m.alt {
            self.eat(VK_E);
            return if std::mem::replace(&mut self.e_active, true) {
                Decision { swallow: true, cancel_ready, ..Default::default() }
            } else {
                // Without another key press Windows would open Start when Win is released.
                Decision { swallow: true, cancel_ready, post: Some(11), inject: Some(Inject::DummyTap) }
            };
        }
        if m.only_files {
            return Decision { cancel_ready, ..Default::default() };
        }
        if self.switching {
            if let Some(d) = self.step_switching(key, down, m) {
                return Decision { cancel_ready, ..d };
            }
        }
        let mut d = match key {
            VK_TAB if down && ours && m.alt && !m.ctrl && !m.win => {
                self.eat(VK_TAB);
                self.switching = true;
                // Without another key press the app would open its menu when Alt is released.
                Decision { swallow: true, cancel_ready: false, post: Some(6 + m.shift as usize), inject: Some(Inject::DummyTap) }
            }
            VK_LWIN | VK_RWIN if down => {
                // Held keys repeat; only the first press counts.
                if !m.key_held {
                    let alone = ours && !m.ctrl && !m.shift && !m.alt && !m.mouse && !m.win;
                    self.win = if alone { ALONE } else { USED };
                    if alone {
                        return Decision { swallow: false, cancel_ready, post: Some(5), inject: None };
                    }
                }
                Decision::default()
            }
            VK_LWIN | VK_RWIN => {
                let was = std::mem::replace(&mut self.win, UP);
                let tapped = was == ALONE && !m.mouse;
                if tapped {
                    // Released again right after a key that means nothing, it does not open Start.
                    // The synthetic release keeps key-down/key-up paired for the rest of the system.
                    Decision { swallow: true, cancel_ready: false, post: Some(4), inject: Some(Inject::DummyThenWinUp(key)) }
                } else {
                    Decision::default()
                }
            }
            VK_A if down && m.win && !m.ctrl && !m.shift && !m.alt => {
                self.eat(VK_A);
                if !std::mem::replace(&mut self.a_active, true) {
                    // Without another key press Windows would open Start when Win is released.
                    Decision { swallow: true, cancel_ready: false, post: Some(0), inject: Some(Inject::DummyTap) }
                } else {
                    Decision { swallow: true, ..Default::default() }
                }
            }
            VK_A => {
                // This press reaches the app, so its release has to as well.
                self.a_active = false;
                Decision::default()
            }
            VK_VOLUME_UP | VK_VOLUME_DOWN | VK_VOLUME_MUTE if down => {
                self.eat(key);
                let code = match key {
                    VK_VOLUME_UP => 1,
                    VK_VOLUME_DOWN => 2,
                    _ => 3,
                };
                Decision { swallow: true, cancel_ready: false, post: Some(code), inject: None }
            }
            _ => Decision::default(),
        };
        d.cancel_ready |= cancel_ready;
        d
    }

    /// Keys while the switcher is up: whether to swallow them, or `None` if they are not for it.
    fn step_switching(&mut self, key: VIRTUAL_KEY, down: bool, m: Modifiers) -> Option<Decision> {
        let alt = matches!(key, VK_MENU | VK_LMENU | VK_RMENU);
        if alt && !down || !m.alt {
            self.switching = false;
            // Released where we could not see it, such as on the lock screen, it chooses nothing.
            return Some(Decision { swallow: false, cancel_ready: false, post: Some(if alt { 8 } else { 9 }), inject: None });
        }
        let what = match key {
            VK_TAB => 6 + m.shift as usize,
            VK_RIGHT | VK_DOWN => 6,
            VK_LEFT | VK_UP => 7,
            VK_RETURN | VK_SPACE => 8,
            VK_ESCAPE => 9,
            _ => return None,
        };
        if down {
            self.switching = what < 8;
            self.eat(key);
            Some(Decision { swallow: true, cancel_ready: false, post: Some(what), inject: None })
        } else {
            None
        }
    }
}

/// Listens for Win+E only, until `start` asks for the other keys too.
pub fn listen() {
    install();
}

/// The dock takes the taskbar's place: its keys are ours too.
pub fn start() {
    REPLACING.store(true, SeqCst);
    install();
}

/// Gives the taskbar's keys back.
pub fn stop() {
    REPLACING.store(false, SeqCst);
    install();
}

/// (Re)installs the hook, putting it in front of those installed since.
fn install() {
    let turn = next();
    let _ = std::thread::Builder::new().name("keys".into()).stack_size(64 << 10).spawn(move || unsafe {
        let mut m = MSG::default();
        // Creates this thread's message queue, so that a quit message cannot get lost.
        let _ = PeekMessageW(&mut m, None, WM_USER, WM_USER, PM_NOREMOVE);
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

/// Ends the current thread's turn and returns the number of the new one.
fn next() -> u32 {
    let mut s = STATE.lock().unwrap();
    s.0 += 1;
    KEYS.lock().unwrap_or_else(|e| e.into_inner()).reset();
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
    let win = held(VK_LWIN) || held(VK_RWIN);
    // Asked only for the press that needs it: the switch can be flipped from outside the dock.
    let files = key == VK_E && down && win && kimpor_common::file_manager::is_on() && !kimpor_common::shell_running();
    let m = Modifiers {
        files,
        only_files: !REPLACING.load(SeqCst),
        ctrl: held(VK_CONTROL),
        shift: held(VK_SHIFT),
        alt: held(VK_MENU),
        win,
        mouse: held(VK_LBUTTON) || held(VK_RBUTTON),
        key_held: held(key),
    };
    let d = KEYS.lock().unwrap_or_else(|e| e.into_inner()).step(key, down, OURS.load(Relaxed), m);
    if d.cancel_ready {
        wnd::post(WM_HOOK, 10);
    }
    match d.inject {
        Some(Inject::DummyTap) => tap(&[VIRTUAL_KEY(0xE8)]),
        Some(Inject::DummyThenWinUp(win_key)) => {
            if !send(&[(VIRTUAL_KEY(0xE8), false), (VIRTUAL_KEY(0xE8), true), (win_key, true)]) {
                return false;
            }
        }
        None => {}
    }
    if let Some(code) = d.post {
        wnd::post(WM_HOOK, code);
    }
    d.swallow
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_win_shortcuts_pass_through_in_pairs() {
        for chord in [VK_E, VK_D, VK_R, VK_I] {
            let mut st = KeyState::new();
            let d1 = st.step(VK_LWIN, true, true, Modifiers::default());
            assert!(!d1.swallow && d1.post == Some(5));
            let win_held = Modifiers { win: true, ..Default::default() };
            let d2 = st.step(chord, true, true, win_held);
            assert!(!d2.swallow && d2.cancel_ready && d2.post.is_none(), "key {chord:?} down must pass to shell");
            let d3 = st.step(chord, false, true, win_held);
            assert!(!d3.swallow && d3.post.is_none(), "key {chord:?} up must pass to shell");
            let d4 = st.step(VK_LWIN, false, true, Modifiers::default());
            assert!(!d4.swallow && d4.post.is_none(), "Win up after chord must pass to shell");
        }
    }

    #[test]
    fn solo_win_tap_win_a_alt_tab_and_volume_keep_down_up_paired() {
        let mut st = KeyState::new();
        // Solo Win tap: down passes through, up injects DummyThenWinUp so Win stays paired.
        let d = st.step(VK_LWIN, true, true, Modifiers::default());
        assert!(!d.swallow && d.post == Some(5));
        let d = st.step(VK_LWIN, false, true, Modifiers::default());
        assert!(d.swallow && d.post == Some(4) && d.inject == Some(Inject::DummyThenWinUp(VK_LWIN)));

        // Win+A: both down (including repeat) and up are swallowed, even if Win releases first.
        let win_held = Modifiers { win: true, ..Default::default() };
        assert!(!st.step(VK_LWIN, true, true, Modifiers::default()).swallow);
        let d = st.step(VK_A, true, true, win_held);
        assert!(d.swallow && d.post == Some(0) && d.inject == Some(Inject::DummyTap));
        let rep = st.step(VK_A, true, true, win_held);
        assert!(rep.swallow && rep.post.is_none());
        assert!(!st.step(VK_LWIN, false, true, Modifiers::default()).swallow);
        assert!(st.step(VK_A, false, true, Modifiers::default()).swallow);
        // Subsequent plain A passes through in a pair.
        assert!(!st.step(VK_A, true, true, Modifiers::default()).swallow);
        assert!(!st.step(VK_A, false, true, Modifiers::default()).swallow);

        // Alt+Tab: Tab down/up swallowed, Alt down/up pass through.
        let alt_held = Modifiers { alt: true, ..Default::default() };
        let d = st.step(VK_TAB, true, true, alt_held);
        assert!(d.swallow && d.post == Some(6) && d.inject == Some(Inject::DummyTap));
        assert!(st.step(VK_TAB, false, true, alt_held).swallow);
        let d = st.step(VK_MENU, false, true, Modifiers::default());
        assert!(!d.swallow && d.post == Some(8));

        // Volume keys: down/up swallowed in pairs; unpaired up passes through.
        assert!(!st.step(VK_VOLUME_UP, false, true, Modifiers::default()).swallow);
        let d = st.step(VK_VOLUME_UP, true, true, Modifiers::default());
        assert!(d.swallow && d.post == Some(1));
        assert!(st.step(VK_VOLUME_UP, false, true, Modifiers::default()).swallow);
    }

    #[test]
    fn win_e_opens_the_file_manager_once_while_switched_on() {
        let mut st = KeyState::new();
        let on = Modifiers { win: true, files: true, only_files: true, ..Default::default() };
        let d = st.step(VK_E, true, false, on);
        assert!(d.swallow && d.post == Some(11) && d.inject == Some(Inject::DummyTap));
        let repeat = st.step(VK_E, true, false, on);
        assert!(repeat.swallow && repeat.post.is_none());
        assert!(st.step(VK_E, false, false, Modifiers::default()).swallow);
        // Switched off, the press is Windows'. Not replacing the taskbar, so are the other keys.
        let off = Modifiers { win: true, only_files: true, ..Default::default() };
        for key in [VK_E, VK_A, VK_VOLUME_UP, VK_LWIN] {
            assert_eq!(st.step(key, true, false, off), Decision::default(), "{key:?}");
        }
    }

    #[test]
    fn never_touches_ctrl_shift_esc() {
        let mut st = KeyState::new();
        let cse = Modifiers { ctrl: true, shift: true, ..Default::default() };
        assert!(!st.step(VK_ESCAPE, true, true, cse).swallow);
        assert!(!st.step(VK_ESCAPE, false, true, cse).swallow);

        // Even while Alt+Tab switcher is active, Ctrl+Shift+Esc passes straight through.
        let alt = Modifiers { alt: true, ..Default::default() };
        assert!(st.step(VK_TAB, true, true, alt).swallow);
        let alt_cse = Modifiers { ctrl: true, shift: true, alt: true, ..Default::default() };
        assert!(!st.step(VK_ESCAPE, true, true, alt_cse).swallow);
        assert!(!st.step(VK_ESCAPE, false, true, alt_cse).swallow);
    }
}
