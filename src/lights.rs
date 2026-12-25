//! Red, yellow and green lights in place of every window's own three buttons.
//!
//! Apps draw those buttons themselves, each its own way, so nothing can change them from outside. But
//! an app has to tell Windows where they are, and tells us as well. A small window goes right on top
//! of them and passes clicks on.
//!
//! All of it happens on a thread of its own so a slow app never holds up the dock.

use crate::apps;
use crate::gfx::Color;
use crate::paper::{self, Paper};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Mutex;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const CLASS: PCWSTR = w!("KimporsDockLights");
/// The turn, which goes up with every start and stop, and the thread whose turn it is (0 = none).
static STATE: Mutex<(u32, u32)> = Mutex::new((0, 0));
/// The last one started. The next waits for it to be gone.
static WORKER: Mutex<Option<JoinHandle<()>>> = Mutex::new(None);
static PAUSED: AtomicBool = AtomicBool::new(false);

// All in dips.
const RADIUS: f32 = 6.0;
/// From one light to the next, and from the last one to the edge of the window.
const STEP: f32 = 20.0;
/// How far from the right edge of a window its buttons may begin.
const REACH: f32 = 300.0;

/// Windows opens, maximises and restores windows with an animation, and only the result is known, ms.
const SETTLE: u64 = 230;
const FADE: f32 = 0.12;
/// How often to see whether anything is out of place, while someone is there and while not, ms.
const TICK: u64 = 500;
const IDLE: u64 = 3000;
/// The most time one window gets to say where its buttons are, ms.
const PATIENCE: u64 = 150;

/// Does nothing if they are on already.
pub fn start() {
    let turn = {
        let mut s = STATE.lock().unwrap();
        if s.1 != 0 {
            return;
        }
        s.0 += 1;
        s.1 = u32::MAX; // on its way
        s.0
    };
    let mut worker = WORKER.lock().unwrap();
    let before = worker.take();
    let run = move || unsafe {
        if let Some(t) = before {
            let _ = t.join(); // it may still be waiting for an app
        }
        let mut m = MSG::default();
        // Creates this thread's message queue, so that a quit message cannot get lost.
        let _ = PeekMessageW(&mut m, None, 0, 0, PM_NOREMOVE);
        {
            let mut s = STATE.lock().unwrap();
            if s.0 != turn {
                return; // overtaken by a later stop
            }
            s.1 = GetCurrentThreadId();
        }
        Lights::default().run();
    };
    *worker = std::thread::Builder::new().name("lights".into()).stack_size(256 << 10).spawn(run).ok();
    if worker.is_none() {
        STATE.lock().unwrap().1 = 0;
    }
}

pub fn stop() {
    let mut s = STATE.lock().unwrap();
    s.0 += 1;
    send(std::mem::take(&mut s.1), WM_QUIT);
}

/// Takes them away for a while.
pub fn pause(on: bool) {
    if PAUSED.swap(on, Relaxed) != on {
        send(STATE.lock().unwrap().1, WM_APP);
    }
}

fn send(thread: u32, msg: u32) {
    if thread != 0 && thread != u32::MAX {
        unsafe {
            let _ = PostThreadMessageW(thread, msg, WPARAM(0), LPARAM(0));
        }
    }
}

// ---------------------------------------------------------------- finding the buttons

#[derive(Clone, Debug, PartialEq)]
struct Found {
    /// Everything the buttons cover, in screen px.
    all: RECT,
    /// Close, minimise, maximise: which of them there are.
    has: [bool; 3],
    /// Only the one in the middle is known for sure.
    guess: bool,
    /// How much further to the left they are drawn than the window says.
    extra: i32,
}

/// In the order of the lights: what a window says of a point on the button.
const HITS: [u32; 3] = [HTCLOSE, HTMINBUTTON, HTMAXBUTTON];

/// Asks for points along the top right of a window what they are. `hit` gives `None` when there is no
/// point in going on.
fn find(frame: RECT, s: f32, mut hit: impl FnMut(i32, i32) -> Option<u32>) -> Option<Found> {
    let px = |d: f32| (d * s).round() as i32;
    let button = |h: u32| HITS.iter().position(|b| *b == h);
    let first = frame.left.max(frame.right - px(REACH));
    for y in [12.0, 20.0, 6.0].map(|d| frame.top + px(d)) {
        if y >= frame.bottom {
            continue;
        }
        // Leftmost and rightmost point that is a button, coming from the right.
        let (mut has, mut ends, mut close, mut blank, mut lone) = ([false; 3], None, 0, 0, None);
        let mut x = frame.right - 1;
        while x >= first {
            match button(hit(x, y)?) {
                // The other buttons are next to it.
                Some(b) if b == 0 || has[0] => {
                    if b == 0 && !has[0] {
                        close = x;
                    }
                    has[b] = true;
                    ends = Some((x, ends.map_or(x, |e: (i32, i32)| e.1)));
                    blank = 0;
                }
                b => {
                    if b == Some(2) {
                        lone = Some((x, lone.map_or(x, |l: (i32, i32)| l.1)));
                    }
                    blank += 1;
                    // Past them, or there are none where they would be.
                    if has[0] && blank * px(6.0) > px(20.0) || !has[0] && blank * px(6.0) > px(130.0) {
                        break;
                    }
                }
            }
            x -= px(6.0).max(1);
        }
        // Some draw theirs themselves and only tell which one maximises, for the snap layouts.
        let guess = !has[0] && lone.is_some();
        let Some((a, b)) = ends.or(lone) else { continue };
        let down = if guess { (a + b) / 2 } else { close };
        // To the pixel. Each time one point is on a button and the other is not, or outside.
        let mut edge = |mut on: (i32, i32), mut off: (i32, i32)| {
            while (on.0 - off.0).abs() + (on.1 - off.1).abs() > 1 {
                let mid = ((on.0 + off.0) / 2, (on.1 + off.1) / 2);
                *(if button(hit(mid.0, mid.1)?).is_some() { &mut on } else { &mut off }) = mid;
            }
            Some(on)
        };
        let step = px(6.0).max(1);
        let left = edge((a, y), ((a - step).max(frame.left - 1), y))?.0;
        let right = edge((b, y), ((b + step).min(frame.right), y))?.0 + 1;
        let top = edge((down, y), (down, frame.top - 1))?.1;
        let bottom = edge((down, y), (down, (frame.top + px(64.0)).min(frame.bottom)))?.1 + 1;
        let w = right - left;
        // Anything smaller is not a button.
        if w < px(16.0) || bottom - top < px(12.0) {
            continue;
        }
        if !guess {
            return Some(Found { all: RECT { left, top, right, bottom }, has, guess, extra: 0 });
        }
        // The others are as wide, if there is just enough room for one of them in the corner.
        if (frame.right - right - w).abs() <= w / 5 {
            return Some(Found { all: RECT { left: left - w, top, right: frame.right, bottom }, has: [true; 3], guess, extra: 0 });
        }
    }
    None
}

/// What a window says is at a point on screen. `None` if it does not answer.
fn ask(h: HWND, x: i32, y: i32) -> Option<u32> {
    let hit = ask_one(h, x, y)?;
    if hit != HTCLIENT {
        return Some(hit);
    }
    // Some, like Explorer, have a window for the title bar within the window.
    unsafe {
        let mut p = POINT { x, y };
        let _ = ScreenToClient(h, &mut p);
        let within = ChildWindowFromPointEx(h, p, CWP_SKIPINVISIBLE | CWP_SKIPDISABLED | CWP_SKIPTRANSPARENT);
        if within.is_invalid() || within == h { Some(hit) } else { ask_one(within, x, y) }
    }
}

fn ask_one(h: HWND, x: i32, y: i32) -> Option<u32> {
    unsafe {
        // For apps that know nothing of dense displays, Windows converts this on the way.
        let at = LPARAM(((y as u16 as u32) << 16 | x as u16 as u32) as i32 as isize);
        let mut out = 0usize;
        let ok = SendMessageTimeoutW(h, WM_NCHITTEST, WPARAM(0), at, SMTO_ABORTIFHUNG, 50, Some(&mut out));
        (ok.0 != 0).then_some(out as u32)
    }
}

fn probe(h: HWND, frame: RECT, s: f32) -> Option<Found> {
    let since = Instant::now();
    let mut f = find(frame, s, |x, y| if since.elapsed().as_millis() as u64 > PATIENCE { None } else { ask(h, x, y) })?;
    if let Some(wide) = drawn(h, f.all) {
        let left = f.all.left.min(frame.right - wide).max(frame.left);
        (f.extra, f.all.left) = (f.all.left - left, left);
    }
    Some(f)
}

/// Whether the buttons are somewhere else than at `at` by now, going by the first and the last. An app
/// that is too busy to answer has not moved them.
fn moved(h: HWND, f: &Found, at: RECT, s: f32) -> bool {
    let y = (at.top + at.bottom) / 2;
    let other = |x, b: usize| ask(h, x, y).is_some_and(|hit| hit != HITS[b]);
    if f.guess {
        return other((at.left + at.right) / 2, 2);
    }
    let last = [1, 2, 0].into_iter().find(|b| f.has[*b]).unwrap_or(0);
    let d = (8.0 * s) as i32;
    other(at.right - d, 0) || other(at.left + f.extra + d, last)
}

/// How wide the buttons are if Windows draws them. It makes them wider than they used to be, and lets
/// apps believe otherwise. Of those that draw their own it knows nothing.
fn drawn(h: HWND, at: RECT) -> Option<i32> {
    let (mut inside, mut r) = (POINT::default(), RECT::default());
    unsafe {
        let theirs = !ClientToScreen(h, &mut inside).as_bool() || inside.y < (at.top + at.bottom) / 2;
        let known = DwmGetWindowAttribute(h, DWMWA_CAPTION_BUTTON_BOUNDS, (&mut r as *mut RECT).cast(), size_of::<RECT>() as u32).is_ok();
        (!theirs && known).then_some(r.right - r.left)
    }
}

// ------------------------------------------------------------------- looks

const COLORS: [Color; 3] = [[1.0, 0.373, 0.341, 1.0], [0.996, 0.737, 0.180, 1.0], [0.157, 0.784, 0.251, 1.0]];

/// How far a light is from the right edge of the window, in steps, with `n` of them.
fn place(i: usize, n: usize) -> f32 {
    (n - i) as f32
}

/// Which of `n` lights is at a point, `right` dips away from the right edge of the window and `down`
/// from their middle.
fn light_at(right: f32, down: f32, n: usize) -> Option<usize> {
    (0..n).find(|i| (right - place(*i, n) * STEP).hypot(down) < RADIUS + 1.0)
}

/// Whether a point is on or between them, which is where they show what they do.
fn among(right: f32, down: f32, n: usize) -> bool {
    down.abs() < STEP * 0.5 && right > STEP * 0.5 && right < (n as f32 + 0.5) * STEP
}

/// Distance to a line of half width `w` between two points.
fn line(x: f32, y: f32, a: (f32, f32), b: (f32, f32), w: f32) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let t = (((x - a.0) * dx + (y - a.1) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
    (x - a.0 - t * dx).hypot(y - a.1 - t * dy) - w
}

/// What a light does: a cross, a dash, two arrowheads that point apart, or two that meet.
fn symbol(q: &mut Paper, b: usize, zoomed: bool, cx: f32, cy: f32, s: f32, c: Color) {
    let (h, w) = (2.5 * s, 0.62 * s);
    let r = 6.0 * s;
    match b {
        0 => q.sdf(cx, cy, r, c, |x, y| line(x, y, (-h, -h), (h, h), w).min(line(x, y, (-h, h), (h, -h), w))),
        1 => q.sdf(cx, cy, r, c, |x, y| line(x, y, (-3.0 * s, 0.0), (3.0 * s, 0.0), w)),
        _ => q.sdf(cx, cy, r, c, |x, y| {
            let (x, y) = if x + y < 0.0 { (-x, -y) } else { (x, y) };
            let slant = (x + y) * std::f32::consts::FRAC_1_SQRT_2;
            if zoomed {
                (0.4 * s - x).max(0.4 * s - y).max(slant - 2.6 * s)
            } else {
                (x - 2.8 * s).max(y - 2.8 * s).max(0.75 * s - slant)
            }
        }),
    }
}

/// The colour (BGR) of each row beside the buttons, from the column with the least going on in it.
fn calmest(px: &[[u8; 4]], w: usize) -> Vec<[u8; 3]> {
    let column = |x: usize| px.iter().skip(x).step_by(w).map(|p| [p[0], p[1], p[2]]);
    let apart = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).map(|(a, b)| a.abs_diff(b) as u32).sum::<u32>();
    let noise = |x: usize| column(x).zip(column(x).skip(1)).map(|(a, b)| apart(a, b)).sum::<u32>();
    // The nearest of equals.
    (0..w).rev().min_by_key(|x| noise(*x)).map(|x| column(x).collect()).unwrap_or_default()
}

/// What is on screen right now.
fn grab(r: RECT) -> Option<Vec<[u8; 4]>> {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    unsafe {
        let head = BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() };
        let mut bits = std::ptr::null_mut();
        let bmp = CreateDIBSection(None, &BITMAPINFO { bmiHeader: head, ..Default::default() }, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        let (screen, dc) = (GetDC(None), CreateCompatibleDC(None));
        let old = SelectObject(dc, bmp.into());
        let ok = BitBlt(dc, 0, 0, w, h, Some(screen), r.left, r.top, SRCCOPY).is_ok();
        let _ = GdiFlush();
        let px = ok.then(|| std::slice::from_raw_parts(bits.cast::<[u8; 4]>(), (w * h) as usize).to_vec());
        SelectObject(dc, old);
        let _ = DeleteDC(dc);
        let _ = DeleteObject(bmp.into());
        ReleaseDC(None, screen);
        px
    }
}

// ------------------------------------------------------------------ windows

fn styles(h: HWND) -> (WINDOW_STYLE, WINDOW_EX_STYLE) {
    unsafe { (WINDOW_STYLE(GetWindowLongPtrW(h, GWL_STYLE) as u32), WINDOW_EX_STYLE(GetWindowLongPtrW(h, GWL_EXSTYLE) as u32)) }
}

fn ours(h: HWND) -> bool {
    let mut pid = 0;
    unsafe {
        GetWindowThreadProcessId(h, Some(&mut pid));
        pid == GetCurrentProcessId()
    }
}

/// Whether a window is there to be seen and may have buttons.
fn eligible(h: HWND) -> bool {
    unsafe {
        if !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() {
            return false;
        }
        let (style, ex) = styles(h);
        let framed = style.contains(WS_CAPTION) || style.contains(WS_THICKFRAME);
        if !framed || style.contains(WS_CHILD) || ex.contains(WS_EX_TRANSPARENT) || ex.contains(WS_EX_LAYOUTRTL) || ex.contains(WS_EX_TOOLWINDOW) && !ex.contains(WS_EX_APPWINDOW) {
            return false;
        }
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, (&mut cloaked as *mut u32).cast(), 4);
        // The dock looks after its own display, but games and videos may be on any.
        let mut i = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let full = GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut i).as_bool() && apps::fills(h, i.rcMonitor);
        cloaked == 0 && !ours(h) && !full
    }
}

unsafe extern "system" fn collect(h: HWND, out: LPARAM) -> BOOL {
    if eligible(h) {
        (*(out.0 as *mut Vec<HWND>)).push(h);
    }
    true.into()
}

fn scale(h: HWND) -> f32 {
    let (mut x, mut y) = (96, 96);
    unsafe {
        let _ = GetDpiForMonitor(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), MDT_EFFECTIVE_DPI, &mut x, &mut y);
    }
    x as f32 / 96.0
}

/// Where something see-through begins that lies over a part of a window, coming from the left.
fn veil(h: HWND, r: RECT) -> Option<i32> {
    let mut left = None;
    let mut above = unsafe { GetWindow(h, GW_HWNDPREV) }.ok();
    while let Some(h) = above.filter(|h| !h.is_invalid()) {
        let mut v = RECT::default();
        unsafe {
            let sheer = IsWindowVisible(h).as_bool() && styles(h).1.contains(WS_EX_TRANSPARENT) && !ours(h);
            if sheer && GetWindowRect(h, &mut v).is_ok() && v.left < r.right && v.right > r.left && v.top < r.bottom && v.bottom > r.top {
                left = Some(left.map_or(v.left, |l: i32| l.min(v.left)));
            }
            above = GetWindow(h, GW_HWNDPREV).ok();
        }
    }
    left
}

/// Whether a window can be closed. Some switch that off while they are busy.
fn closes(h: HWND) -> bool {
    unsafe {
        let menu = GetSystemMenu(h, false);
        // No such menu, or nothing about it in there, says nothing.
        let state = if menu.is_invalid() { u32::MAX } else { GetMenuState(menu, SC_CLOSE, MF_BYCOMMAND) };
        GetClassLongPtrW(h, GCL_STYLE) as u32 & CS_NOCLOSE.0 == 0 && (state == u32::MAX || state & (MF_GRAYED | MF_DISABLED).0 == 0)
    }
}

/// The thread a window belongs to, 0 if it is gone.
fn thread(h: HWND) -> u32 {
    unsafe { GetWindowThreadProcessId(h, None) }
}

/// Seconds since anyone touched anything.
fn idle() -> f32 {
    let mut last = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    unsafe { if GetLastInputInfo(&mut last).as_bool() { GetTickCount().wrapping_sub(last.dwTime) as f32 / 1000.0 } else { 0.0 } }
}

/// The lights of one window.
struct Light {
    target: HWND,
    /// The thread that is from.
    thread: u32,
    hwnd: HWND,
    frame: RECT,
    zoomed: bool,
    /// Its corners are round.
    round: bool,
    s: f32,
    /// Counted from the top right corner of the frame.
    found: Option<Found>,
    /// How often it had no answer, and when to ask again.
    tries: u32,
    ask: Option<Instant>,
    /// Not to be seen before this.
    wait: Option<Instant>,
    shown: bool,
    /// 0 to 1 as it appears.
    vis: f32,
    /// One colour per row, empty until known.
    rows: Vec<[u8; 3]>,
    /// How many more times to look at the colour soon, and when.
    look: (u32, Instant),
    /// In front, and able to take clicks.
    lit: bool,
    /// Close, minimise, maximise: whether the window allows it.
    can: [bool; 3],
    hover: Option<usize>,
    /// The pointer is on or between them.
    near: bool,
    down: Option<usize>,
    dirty: bool,
}

impl Light {
    fn new(target: HWND, wait: Option<Instant>) -> Option<Self> {
        let ex = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED;
        let hwnd = unsafe { CreateWindowExW(ex, CLASS, w!("Traffic lights"), WS_POPUP, 0, 0, 1, 1, None, None, GetModuleHandleW(None).ok().map(Into::into), None).ok()? };
        Some(Self {
            target,
            thread: thread(target),
            hwnd,
            frame: RECT::default(),
            zoomed: false,
            round: false,
            s: 1.0,
            found: None,
            tries: 0,
            ask: Some(Instant::now()),
            wait,
            shown: false,
            vis: 0.0,
            rows: vec![],
            look: (3, Instant::now()),
            lit: false,
            can: [true; 3],
            hover: None,
            near: false,
            down: None,
            dirty: true,
        })
    }

    /// The buttons there are, in the order of the lights.
    fn lights(&self) -> Vec<usize> {
        self.found.as_ref().map_or(vec![], |f| (0..3).filter(|b| f.has[*b]).collect())
    }

    /// Where the window goes, on screen.
    fn at(&self) -> Option<RECT> {
        if self.away() {
            return None;
        }
        let (f, r) = (self.found.as_ref()?.all, self.frame);
        Some(RECT { left: r.right + f.left, right: r.right + f.right, top: r.top + f.top, bottom: r.top + f.bottom })
    }

    fn hide(&mut self) {
        (self.vis, self.hover, self.near, self.down) = (0.0, None, false, None);
        if std::mem::take(&mut self.shown) {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
    }

    /// Its window is minimised, closed to the tray or on another desktop.
    fn leave(&mut self) {
        self.hide();
        (self.frame, self.wait, self.ask, self.look.0) = (RECT::default(), None, None, 0);
    }

    fn away(&self) -> bool {
        self.frame == RECT::default()
    }

    /// Everything may be different from now on.
    fn anew(&mut self, wait: u64) {
        self.hide();
        self.wait = (wait > 0).then(|| Instant::now() + Duration::from_millis(wait));
        (self.tries, self.ask) = (0, Some(Instant::now()));
        self.watch();
    }

    /// The title bar may be about to change colour.
    fn watch(&mut self) {
        if !self.away() {
            self.look = (3, Instant::now());
        }
    }

    /// Catches up with where the window is.
    fn follow(&mut self) {
        let Some(frame) = apps::bounds(self.target) else {
            return self.leave();
        };
        let (zoomed, arranged) = unsafe { (IsZoomed(self.target).as_bool(), IsWindowArranged(self.target).as_bool()) };
        let s = scale(self.target);
        if self.s != s || self.zoomed != zoomed {
            let first = self.away();
            (self.s, self.zoomed) = (s, zoomed);
            if !first {
                self.anew(SETTLE);
            }
        }
        self.dirty |= self.round == (zoomed || arranged);
        self.round = !zoomed && !arranged;
        if frame == self.frame {
            return;
        }
        self.frame = frame;
        if self.found.is_none() && self.ask.is_none() {
            (self.tries, self.ask) = (3, Some(Instant::now()));
        }
        if let Some(at) = self.at().filter(|_| self.shown) {
            unsafe {
                let _ = SetWindowPos(self.hwnd, None, at.left, at.top, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOREDRAW);
            }
        }
    }

    /// Asks the window for its buttons if it is time to.
    fn locate(&mut self) {
        if !self.ask.is_some_and(|t| t <= Instant::now()) || self.away() {
            return;
        }
        let r = self.frame;
        let found = probe(self.target, r, self.s).map(|f| Found { all: RECT { left: f.all.left - r.right, right: f.all.right - r.right, top: f.all.top - r.top, bottom: f.all.bottom - r.top }, ..f });
        if found.is_some() {
            (self.tries, self.ask) = (0, None);
        } else {
            // It may still be starting. If it has none, leave it alone until something changes.
            self.tries += 1;
            self.ask = (self.tries < 7).then(|| Instant::now() + Duration::from_millis(100 << self.tries));
        }
        if found != self.found {
            self.found = found;
            self.rows.clear();
            self.watch();
            self.dirty = true;
            self.hide(); // what is on screen no longer fits
        }
    }

    /// Finds the buttons again if they are not where they were.
    fn check(&mut self) {
        let (Some(f), Some(at)) = (&self.found, self.at()) else { return };
        if moved(self.target, f, at, self.s) {
            (self.tries, self.ask) = (0, Some(Instant::now()));
            self.locate();
        }
    }

    /// Looks at the title bar right beside the buttons, if it can be seen.
    fn color(&mut self) {
        let Some(at) = self.at() else { return };
        const WIDE: i32 = 8;
        let mut r = RECT { left: at.left - WIDE - 1, right: at.left - 1, ..at };
        // Readouts and the like that lie on top and let clicks through would tint the colour.
        if let Some(x) = veil(self.target, r).filter(|x| *x > self.frame.left + WIDE && ask(self.target, *x - WIDE, (r.top + r.bottom) / 2) == Some(HTCAPTION)) {
            (r.left, r.right) = (x - WIDE - 1, x - 1);
        }
        let seen = |x, y| unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) == self.target };
        // Not in the first row: the strip that brings in the bar lies there, and cannot be seen.
        let high = (r.bottom - r.top) / 4;
        if r.left < self.frame.left || !seen(r.left, r.top + high) || !seen(r.right, r.bottom - high) {
            return;
        }
        let Some(px) = grab(r) else { return };
        let rows = calmest(&px, WIDE as usize);
        let same = rows.len() == self.rows.len() && rows.iter().flatten().zip(self.rows.iter().flatten()).all(|(a, b)| a.abs_diff(*b) < 3);
        if !same {
            self.rows = rows;
            self.dirty = true;
        }
    }

    /// Right above its window and below whatever covers that.
    fn stack(&self) {
        unsafe {
            let top = |h| styles(h).1.contains(WS_EX_TOPMOST);
            let put = |after| _ = SetWindowPos(self.hwnd, Some(after), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER);
            let on_top = top(self.target);
            if top(self.hwnd) != on_top {
                put(if on_top { HWND_TOPMOST } else { HWND_NOTOPMOST });
            }
            let mut above = GetWindow(self.target, GW_HWNDPREV).ok();
            while let Some(h) = above.filter(|h| !h.is_invalid()) {
                if h == self.hwnd {
                    return;
                }
                if IsWindowVisible(h).as_bool() {
                    break;
                }
                above = GetWindow(h, GW_HWNDPREV).ok();
            }
            match above.filter(|h| !h.is_invalid() && top(*h) == on_top) {
                Some(h) => put(h),
                None => {
                    put(HWND_TOPMOST);
                    if !on_top {
                        // Only from there may it go above the window in front, which is not ours.
                        put(HWND_NOTOPMOST);
                    }
                }
            }
        }
    }

    /// What the window allows, and whether it is the one in front.
    fn state(&mut self, front: HWND) {
        let (style, _) = styles(self.target);
        let free = unsafe { IsWindowEnabled(self.target).as_bool() };
        let now = (self.target == front && free, [free && closes(self.target), free && style.contains(WS_MINIMIZEBOX), free && style.contains(WS_MAXIMIZEBOX)]);
        if now != (self.lit, self.can) {
            (self.lit, self.can) = now;
            self.dirty = true;
        }
    }

    /// Halfway down from the top of the window, whether or not that belongs to the buttons.
    fn middle(&self, at: RECT) -> f32 {
        ((at.bottom + self.frame.top) as f32 * 0.5).round()
    }

    fn paint(&mut self) {
        let Some(at) = self.at().filter(|a| self.rows.len() == (a.bottom - a.top) as usize) else { return };
        self.dirty = false;
        let (s, all, n) = (self.s, self.lights(), self.lights().len());
        let right = (self.frame.right - at.left) as f32;
        let cy = self.middle(at) - at.top as f32;
        let mid = self.rows[self.rows.len() / 2];
        let light = mid.iter().map(|c| *c as u32).sum::<u32>() > 380;
        let grey: Color = if light { [0.0, 0.0, 0.0, 0.17] } else { [1.0, 1.0, 1.0, 0.26] };
        let _ = paper::paint(self.hwnd, at, |q| {
            q.rows(&self.rows);
            for (i, b) in all.into_iter().enumerate() {
                let cx = (right - place(i, n) * STEP * s).round();
                let on = self.can[b] && (self.lit || self.near);
                let c = if on { COLORS[b] } else { grey };
                q.disc(cx, cy, RADIUS * s, c);
                let r = RADIUS * s;
                q.stroke(cx, cy, r, r, r, s.max(1.0) * 0.8, [0.0, 0.0, 0.0, 0.14]);
                if self.down == Some(b) && self.hover == Some(b) && on {
                    q.disc(cx, cy, r, [0.0, 0.0, 0.0, 0.22]);
                }
                if on && self.near {
                    symbol(q, b, self.zoomed, cx, cy, s, [c[0] * 0.32, c[1] * 0.28, c[2] * 0.25, 0.92]);
                }
            }
            if self.round {
                q.round_corner(right, (self.frame.top - at.top) as f32, 8.0 * s);
            }
            q.fade(self.vis);
        });
    }

    /// Shows, fades in and repaints as needed. True while it still moves.
    fn tick(&mut self, dt: f32) -> bool {
        if self.wait.is_some_and(|t| t > Instant::now()) {
            return false;
        }
        self.wait = None;
        self.locate();
        if self.found.is_none() || self.away() {
            return false;
        }
        if self.look.0 > 0 && self.look.1 <= Instant::now() {
            self.look = (self.look.0 - 1, Instant::now() + Duration::from_millis(110));
            self.color();
        }
        if self.rows.is_empty() {
            return false; // whatever hides its title bar hides the buttons as well
        }
        if self.vis < 1.0 {
            self.vis = (self.vis + dt / FADE).min(1.0);
            self.dirty = true;
        }
        if self.dirty {
            self.paint();
        }
        if !self.shown {
            self.shown = true;
            self.stack();
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_SHOWNA);
            }
        }
        self.vis < 1.0
    }

    /// When it next has something to do.
    fn due(&self) -> Option<Instant> {
        if self.away() {
            return None;
        }
        if self.wait.is_some() {
            return self.wait;
        }
        [self.ask, (self.look.0 > 0 && self.found.is_some()).then_some(self.look.1)].into_iter().flatten().min()
    }

    /// The pointer is at a point of our window, or outside of it while the button is held.
    fn aim(&mut self, x: i32, y: i32) {
        let Some(at) = self.at() else { return };
        let all = self.lights();
        let right = (self.frame.right - at.left - x) as f32 / self.s;
        let down = ((at.top + y) as f32 - self.middle(at)) / self.s;
        let now = (light_at(right, down, all.len()).map(|i| all[i]), among(right, down, all.len()));
        self.dirty |= now != (self.hover, self.near);
        (self.hover, self.near) = now;
    }

    /// A light was clicked.
    fn act(&mut self, b: usize, front: HWND) {
        // Windows gives the numbers of closed windows to new ones.
        if thread(self.target) != self.thread {
            return;
        }
        self.state(front);
        if !self.can[b] {
            return;
        }
        let tell = |c: u32| unsafe {
            let _ = PostMessageW(Some(self.target), WM_SYSCOMMAND, WPARAM(c as usize), LPARAM(0));
        };
        match b {
            0 => apps::close(self.target),
            1 => tell(SC_MINIMIZE),
            _ => {
                apps::activate(self.target);
                tell(if self.zoomed { SC_RESTORE } else { SC_MAXIMIZE });
            }
        }
    }
}

impl Drop for Light {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

// ------------------------------------------------------------------- events

#[derive(Clone, Copy, PartialEq)]
enum Event {
    Front,
    /// This window came, or changed how it is shown.
    Came,
    Went(isize),
    /// Closed for good.
    Gone(isize),
    Moved(isize),
    /// Done being dragged.
    Dropped(isize),
    /// The pointer on one of ours.
    Move(isize, i32, i32),
    Leave(isize),
    Down(isize),
    Up(isize),
    Lost(isize),
}

thread_local! {
    static QUEUE: RefCell<VecDeque<Event>> = const { RefCell::new(VecDeque::new()) };
}

fn push(e: Event) {
    QUEUE.with_borrow_mut(|q| {
        let folds = match (e, q.back()) {
            (Event::Move(a, ..), Some(Event::Move(b, ..))) => a == *b,
            (a, Some(b)) => a == *b,
            _ => false,
        };
        if folds {
            q.pop_back();
        }
        q.push_back(e);
    });
}

unsafe extern "system" fn on_event(_: HWINEVENTHOOK, event: u32, h: HWND, object: i32, child: i32, _: u32, _: u32) {
    if object != OBJID_WINDOW.0 || child != 0 || h.is_invalid() {
        return;
    }
    let id = h.0 as isize;
    match event {
        EVENT_SYSTEM_FOREGROUND => push(Event::Front),
        EVENT_SYSTEM_MOVESIZEEND => push(Event::Dropped(id)),
        EVENT_OBJECT_LOCATIONCHANGE => push(Event::Moved(id)),
        EVENT_OBJECT_DESTROY => push(Event::Gone(id)),
        EVENT_SYSTEM_MINIMIZESTART | EVENT_OBJECT_HIDE | EVENT_OBJECT_CLOAKED => push(Event::Went(id)),
        EVENT_SYSTEM_MINIMIZEEND | EVENT_OBJECT_SHOW | EVENT_OBJECT_UNCLOAKED if eligible(h) => push(Event::Came),
        _ => {}
    }
}

unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let id = hwnd.0 as isize;
    let at = Event::Move(id, lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32);
    match msg {
        WM_MOUSEMOVE => {
            let mut t = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
            let _ = TrackMouseEvent(&mut t);
            push(at);
        }
        WM_MOUSELEAVE => push(Event::Leave(id)),
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            SetCapture(hwnd);
            push(at);
            push(Event::Down(id));
        }
        WM_LBUTTONUP => {
            push(at);
            push(Event::Up(id));
            let _ = ReleaseCapture();
        }
        WM_CAPTURECHANGED => push(Event::Lost(id)),
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_CLOSE => {}
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    LRESULT(0)
}

#[derive(Default)]
struct Lights {
    list: Vec<Light>,
    front: HWND,
    hooks: Vec<HWINEVENTHOOK>,
    /// Hears of every move of the window in front, and the thread that belongs to.
    near: (HWINEVENTHOOK, u32),
    /// When to look through all windows.
    scan: Option<Instant>,
    /// When to see whether anything went unannounced.
    tick: Option<Instant>,
}

impl Lights {
    fn run(&mut self) {
        unsafe {
            let class = WNDCLASSW { lpfnWndProc: Some(proc), hInstance: GetModuleHandleW(None).unwrap_or_default().into(), hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(), lpszClassName: CLASS, ..Default::default() };
            RegisterClassW(&class); // fails the second time, and that is fine
            self.pause(PAUSED.load(Relaxed));
            let (mut last, mut moving) = (Instant::now(), false);
            loop {
                let now = Instant::now();
                let next = self.list.iter().filter_map(Light::due).chain(self.scan).chain(self.tick).min();
                let wait = if moving { 8 } else { next.map_or(u32::MAX, |t| t.saturating_duration_since(now).as_millis() as u32 + 1) };
                MsgWaitForMultipleObjectsEx(None, wait, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
                let mut m = MSG::default();
                while PeekMessageW(&mut m, None, 0, 0, PM_REMOVE).as_bool() {
                    match m.message {
                        WM_QUIT => {
                            self.pause(true);
                            return;
                        }
                        WM_APP if m.hwnd.is_invalid() => self.pause(PAUSED.load(Relaxed)),
                        _ => _ = DispatchMessageW(&m),
                    }
                }
                while let Some(e) = QUEUE.with_borrow_mut(|q| q.pop_front()) {
                    self.handle(e);
                }
                let now = Instant::now();
                if self.scan.is_some_and(|t| t <= now) {
                    self.look_around(SETTLE);
                }
                if self.tick.is_some_and(|t| t <= now) {
                    self.check();
                }
                let dt = if moving { (now - last).as_secs_f32().min(0.05) } else { 0.016 };
                last = now;
                moving = false;
                for l in &mut self.list {
                    moving |= l.tick(dt);
                }
            }
        }
    }

    fn pause(&mut self, on: bool) {
        for h in self.hooks.drain(..).chain([std::mem::take(&mut self.near).0]).filter(|h| !h.is_invalid()) {
            unsafe {
                let _ = UnhookWinEvent(h);
            }
        }
        self.list.clear();
        (self.scan, self.tick) = (None, None);
        QUEUE.with_borrow_mut(|q| q.clear());
        if on {
            return;
        }
        for (from, to) in [(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND), (EVENT_SYSTEM_MOVESIZEEND, EVENT_SYSTEM_MOVESIZEEND), (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND), (EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE), (EVENT_OBJECT_CLOAKED, EVENT_OBJECT_UNCLOAKED)] {
            self.hooks.push(unsafe { SetWinEventHook(from, to, None, Some(on_event), 0, 0, WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS) });
        }
        self.find_front();
        self.look_around(0); // they have all been there for a while
        self.tick = Some(Instant::now() + Duration::from_millis(TICK));
    }

    /// Finds out which window is in front. The dock and its menus do not count.
    fn find_front(&mut self) {
        let h = unsafe { GetForegroundWindow() };
        if h.is_invalid() || ours(h) {
            return;
        }
        self.front = h;
        // Games are not listened to.
        let thread = if eligible(h) { thread(h) } else { 0 };
        if thread != self.near.1 {
            unsafe {
                if !self.near.0.is_invalid() {
                    let _ = UnhookWinEvent(self.near.0);
                }
                self.near = (HWINEVENTHOOK::default(), thread);
                if thread != 0 {
                    self.near.0 = SetWinEventHook(EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE, None, Some(on_event), 0, thread, WINEVENT_OUTOFCONTEXT);
                }
            }
        }
    }

    /// Goes through all windows: which came, which went, and where they are. New ones have to wait.
    fn look_around(&mut self, wait: u64) {
        self.scan = None;
        let mut all: Vec<HWND> = Vec::with_capacity(32);
        unsafe {
            let _ = EnumWindows(Some(collect), LPARAM(&mut all as *mut _ as isize));
        }
        self.list.retain(|l| thread(l.target) == l.thread);
        for l in self.list.iter_mut().filter(|l| !all.contains(&l.target)) {
            l.leave(); // it comes back with an animation
        }
        for h in all {
            let i = self.list.iter().position(|l| l.target == h).or_else(|| {
                self.list.push(Light::new(h, None)?);
                Some(self.list.len() - 1)
            });
            let Some(l) = i.map(|i| &mut self.list[i]) else { continue };
            let back = l.away();
            l.follow();
            if back {
                l.anew(wait);
            }
            l.state(self.front);
            if l.shown {
                l.stack();
            }
        }
    }

    /// Not everything that windows do is announced.
    fn check(&mut self) {
        let idle = idle();
        self.tick = Some(Instant::now() + Duration::from_millis(if idle > 5.0 { IDLE } else { TICK }));
        self.find_front();
        self.look_around(SETTLE);
        for l in self.list.iter_mut().filter(|l| l.wait.is_none() && !l.away()) {
            if l.shown && l.target == self.front && idle < 5.0 {
                l.check();
                l.color();
            } else if !l.shown {
                l.color(); // something may have been in the way
            }
        }
    }

    fn of(&mut self, target: isize) -> Option<&mut Light> {
        self.list.iter_mut().find(|l| l.target.0 as isize == target)
    }

    fn mine(&mut self, id: isize) -> Option<&mut Light> {
        self.list.iter_mut().find(|l| l.hwnd.0 as isize == id)
    }

    fn handle(&mut self, e: Event) {
        match e {
            Event::Front => {
                self.find_front();
                self.look_around(SETTLE);
                self.list.iter_mut().for_each(Light::watch);
            }
            Event::Came => self.scan = Some(self.scan.unwrap_or_else(|| Instant::now() + Duration::from_millis(20))),
            Event::Went(h) => {
                if let Some(l) = self.of(h) {
                    l.leave();
                    self.scan = Some(Instant::now());
                }
            }
            Event::Gone(h) => self.list.retain(|l| l.target.0 as isize != h),
            Event::Moved(h) => {
                if let Some(l) = self.of(h).filter(|l| !l.away()) {
                    l.follow();
                }
            }
            Event::Dropped(h) => {
                if let Some(l) = self.of(h).filter(|l| !l.away()) {
                    l.follow();
                    l.check();
                    l.watch();
                }
            }
            Event::Move(h, x, y) => {
                if let Some(l) = self.mine(h) {
                    l.aim(x, y);
                }
            }
            Event::Leave(h) => {
                if let Some(l) = self.mine(h) {
                    l.dirty |= l.near;
                    (l.hover, l.near) = (None, false);
                }
            }
            Event::Down(h) => {
                if let Some(l) = self.mine(h) {
                    l.down = l.hover;
                    l.dirty = true;
                }
            }
            Event::Up(h) => {
                let front = self.front;
                if let Some(l) = self.mine(h) {
                    let b = l.down.take();
                    l.dirty = true;
                    if let Some(b) = b.filter(|_| b == l.hover) {
                        l.act(b, front);
                    }
                }
            }
            Event::Lost(h) => {
                if let Some(l) = self.mine(h) {
                    l.dirty |= l.down.take().is_some();
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: RECT = RECT { left: 100, top: 50, right: 1100, bottom: 700 };

    /// A window with buttons of the given kinds from right to left, each 46 wide and 32 high.
    fn window(kinds: &'static [u32], strip: i32) -> impl Fn(i32, i32) -> Option<u32> {
        move |x, y| {
            let (dx, dy) = (FRAME.right - 1 - x, y - FRAME.top);
            Some(match kinds.get((dx / 46) as usize) {
                _ if dy < strip => HTTOP,
                Some(k) if dx >= 0 && dy < 32 => *k,
                _ if dy < 32 => HTCAPTION,
                _ => HTCLIENT,
            })
        }
    }

    #[test]
    fn finds_three_buttons_to_the_pixel() {
        for s in [1.0, 1.25, 2.0] {
            let f = find(FRAME, s, window(&[HTCLOSE, HTMAXBUTTON, HTMINBUTTON], 0)).unwrap();
            assert_eq!(f, Found { all: RECT { left: 962, top: 50, right: 1100, bottom: 82 }, has: [true; 3], guess: false, extra: 0 }, "{s}");
        }
    }

    #[test]
    fn leaves_the_resize_strip_alone() {
        let f = find(FRAME, 1.0, window(&[HTCLOSE, HTMAXBUTTON, HTMINBUTTON], 5)).unwrap();
        assert_eq!((f.all.top, f.all.bottom), (55, 82));
    }

    #[test]
    fn dialogs_have_one() {
        let f = find(FRAME, 1.0, window(&[HTCLOSE, HTHELP], 0)).unwrap();
        assert_eq!(f, Found { all: RECT { left: 1054, top: 50, right: 1100, bottom: 82 }, has: [true, false, false], guess: false, extra: 0 });
    }

    #[test]
    fn one_button_can_speak_for_three() {
        for s in [1.0, 1.25] {
            let f = find(FRAME, s, window(&[HTCLIENT, HTMAXBUTTON, HTCLIENT], 0)).unwrap();
            assert_eq!(f, Found { all: RECT { left: 962, top: 50, right: 1100, bottom: 82 }, has: [true; 3], guess: true, extra: 0 }, "{s}");
        }
        // Not where it would be with a close button next to it.
        assert_eq!(find(FRAME, 1.0, window(&[HTMAXBUTTON], 0)), None);
        assert_eq!(find(FRAME, 1.0, window(&[HTCLIENT, HTCLIENT, HTMAXBUTTON], 0)), None);
    }

    #[test]
    fn leaves_others_alone() {
        assert_eq!(find(FRAME, 1.0, window(&[], 0)), None);
        assert_eq!(find(FRAME, 1.0, |_, _| Some(HTCLIENT)), None);
        assert_eq!(find(FRAME, 1.0, |_, _| None), None, "hangs");
        // Somewhere in the middle: whatever that is, it is not a title bar like the others.
        assert_eq!(find(FRAME, 1.0, |x, _| Some(if (850..900).contains(&x) { HTCLOSE } else { HTCLIENT })), None);
        // Smaller than the points that get asked for.
        assert_eq!(find(RECT { right: 110, bottom: 55, ..FRAME }, 1.0, |_, _| Some(HTCLIENT)), None);
    }

    #[test]
    fn asks_little() {
        let mut n = 0;
        let w = window(&[HTCLOSE, HTMAXBUTTON, HTMINBUTTON], 0);
        find(FRAME, 1.0, |x, y| {
            n += 1;
            w(x, y)
        });
        assert!(n < 60, "{n}");
    }

    #[test]
    fn color_comes_from_beside_the_text() {
        let (bar, ink) = ([30, 30, 30, 255], [250, 250, 250, 255]);
        let mut px = vec![bar; 4 * 6];
        // Text in the two columns next to the buttons.
        px[2 * 4 + 3] = ink;
        px[3 * 4 + 2] = ink;
        assert_eq!(calmest(&px, 4), vec![[30; 3]; 6]);
        // A line along the bottom belongs to the title bar.
        px[5 * 4..].fill([80, 80, 80, 255]);
        assert_eq!(calmest(&px, 4)[4..], [[30; 3], [80; 3]]);
    }

    /// What the windows on this PC say: `cargo test live -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live() {
        let mut all: Vec<HWND> = vec![];
        unsafe {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            let _ = EnumWindows(Some(collect), LPARAM(&mut all as *mut _ as isize));
        }
        for h in all {
            let (frame, s) = (apps::bounds(h).unwrap_or_default(), scale(h));
            let since = Instant::now();
            let found = probe(h, frame, s);
            println!("{} {frame:?} x{s} {:?} {found:?}", crate::taskbar::class(h), since.elapsed());
            if let Some(f) = &found {
                assert!(!moved(h, f, f.all, s), "would be looked for over and over");
            }
            if found.is_none() {
                println!("    {:?}", (1..30).map(|i| ask(h, frame.right - i * 8, frame.top + 15)).collect::<Vec<_>>());
            }
        }
    }

    #[test]
    fn the_corner_is_no_light() {
        assert_eq!(light_at(0.0, 0.0, 3), None);
        assert_eq!(light_at(9.0, 0.0, 3), None);
        assert_eq!([20.0, 40.0, 60.0].map(|x| light_at(x, 0.0, 3)), [Some(2), Some(1), Some(0)], "red is on the left");
        assert_eq!(light_at(75.0, 0.0, 3), None);
        assert_eq!(light_at(20.0, 0.0, 1), Some(0));
    }

    #[test]
    fn above_and_below_is_no_light_either() {
        assert_eq!([-300.0, -9.0, 9.0, 300.0].map(|y| light_at(60.0, y, 3)), [None; 4]);
        assert_eq!(light_at(60.0, 5.0, 3), Some(0));
        // Between two of them the symbols stay, and nothing can be pressed.
        assert_eq!((light_at(50.0, 0.0, 3), among(50.0, 0.0, 3)), (None, true));
        assert!(!among(50.0, 300.0, 3) && !among(3.0, 0.0, 3) && !among(75.0, 0.0, 3));
    }

    #[test]
    fn away_windows_stay_hidden_and_quiet() {
        let mut l = Light {
            target: HWND::default(),
            thread: 0,
            hwnd: HWND::default(),
            frame: FRAME,
            zoomed: false,
            round: true,
            s: 1.0,
            found: Some(Found { all: RECT { left: -138, top: 0, right: 0, bottom: 32 }, has: [true; 3], guess: false, extra: 0 }),
            tries: 0,
            ask: Some(Instant::now()),
            wait: None,
            shown: false,
            vis: 0.0,
            rows: vec![[30; 3]; 32],
            look: (3, Instant::now()),
            lit: true,
            can: [true; 3],
            hover: None,
            near: false,
            down: None,
            dirty: true,
        };
        l.leave();
        assert!(l.away());
        assert_eq!(l.at(), None);
        assert_eq!(l.due(), None);
        l.watch();
        assert_eq!(l.due(), None, "watching a minimised window must not schedule work");
        assert!(!l.tick(0.016));
        assert!(!l.shown);
    }
}
