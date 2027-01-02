//! Managed mode for Kimpor's Dock (`kimpors-dock.exe --managed <pipe>`).
//!
//! When Kimpor's Files runs as the Windows shell (no Explorer), it launches this Dock with
//! `--managed <pipe>` and owns the taskbar/desktop/tray window/keyboard hook/appbars itself.
//! In managed mode this process:
//! - MUST NOT hide taskbars, change auto-hide, touch the desktop icon window, create
//!   `Shell_TrayWnd`, install a keyboard hook, register app bars, run crash rescue or tray peek,
//!   change sign-in settings, or react to `TaskbarCreated`.
//! - Receives tray icons, key actions, current-desktop windows, theme and quit over `<pipe>-h2d`.
//! - Sends hello/ready, icon clicks, icon rectangles, band sizes and "open Files at" over `<pipe>-d2h`.
//! - Exits cleanly when the pipe or host ends.

#[path = "../shared/managed_proto.rs"]
pub mod proto;

use std::fs::OpenOptions;
use std::io::BufWriter;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{mpsc, Mutex};
use std::time::{Duration, Instant};

use proto::{
    BandEdge, BandMsg, DockMsg, HostMsg, IconRectMsg, KeyAction, TrayClickKind,
    WindowEntry, PROTOCOL_VERSION,
};

static ACTIVE: AtomicBool = AtomicBool::new(false);
static OUT: Mutex<Option<mpsc::Sender<DockMsg>>> = Mutex::new(None);
static WINDOWS: Mutex<Option<Vec<WindowEntry>>> = Mutex::new(None);
static THEME_DARK: Mutex<Option<bool>> = Mutex::new(None);
static LAST_RECTS: Mutex<Vec<IconRectMsg>> = Mutex::new(Vec::new());
static LAST_BANDS: Mutex<Vec<BandMsg>> = Mutex::new(Vec::new());
static KEY_QUEUE: Mutex<Vec<KeyAction>> = Mutex::new(Vec::new());
static LAST_ALIVE: Mutex<Option<Instant>> = Mutex::new(None);
const ALIVE_INTERVAL: Duration = Duration::from_secs(2);

/// True when running under the Kimpor's Files shell host (`--managed <pipe>`).
pub fn active() -> bool {
    ACTIVE.load(Relaxed)
}

/// Starts managed mode and connects to `<pipe>-h2d` (read) and `<pipe>-d2h` (write).
pub fn start(pipe_base: String) {
    ACTIVE.store(true, Relaxed);
    let (tx, rx) = mpsc::channel::<DockMsg>();
    *OUT.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx.clone());

    let h2d_path = format!("{pipe_base}-h2d");
    let d2h_path = format!("{pipe_base}-d2h");

    // Writer thread: opens `<pipe>-d2h`, sends Hello, then streams outgoing messages.
    let _ = std::thread::Builder::new().name("managed-tx".into()).spawn(move || {
        let Some(file) = open_pipe_retry(&d2h_path, false, Duration::from_secs(5)) else {
            post_quit();
            return;
        };
        let mut writer = BufWriter::new(file);
        let hello = DockMsg::Hello { version: PROTOCOL_VERSION, pid: std::process::id() };
        if proto::write_dock_msg(&mut writer, &hello).is_err() {
            post_quit();
            return;
        }
        while let Ok(msg) = rx.recv() {
            if proto::write_dock_msg(&mut writer, &msg).is_err() {
                post_quit();
                return;
            }
        }
    });

    // Reader thread: opens `<pipe>-h2d`, receives HostMsg frames, and quits when the pipe closes.
    let _ = std::thread::Builder::new().name("managed-rx".into()).spawn(move || {
        let Some(mut file) = open_pipe_retry(&h2d_path, true, Duration::from_secs(5)) else {
            post_quit();
            return;
        };
        while let Ok(msg) = proto::read_host_msg(&mut file) {
            match msg {
                HostMsg::TraySnapshot { icons } => {
                    crate::tray::replace_managed(icons);
                    crate::wnd::post(crate::wnd::WM_TRAY, 0);
                }
                HostMsg::TrayUpsert { icon } => {
                    crate::tray::upsert_managed(icon);
                    crate::wnd::post(crate::wnd::WM_TRAY, 0);
                }
                HostMsg::TrayRemove { id } => {
                    crate::tray::remove_managed(id);
                    crate::wnd::post(crate::wnd::WM_TRAY, 0);
                }
                HostMsg::KeyAction(action) => {
                    KEY_QUEUE.lock().unwrap_or_else(|e| e.into_inner()).push(action);
                    crate::wnd::wake();
                }
                HostMsg::Windows { list } => {
                    *WINDOWS.lock().unwrap_or_else(|e| e.into_inner()) = Some(list);
                    crate::wnd::push(crate::wnd::Event::Shell(0, 0));
                    crate::wnd::wake();
                }
                HostMsg::Theme { dark } => {
                    *THEME_DARK.lock().unwrap_or_else(|e| e.into_inner()) = Some(dark);
                    crate::wnd::push(crate::wnd::Event::SettingsChanged);
                    crate::wnd::wake();
                }
                HostMsg::Quit => {
                    post_quit();
                    return;
                }
            }
        }
        // Pipe closed or host ended: exit immediately.
        post_quit();
    });
}

fn post_quit() {
    crate::wnd::push(crate::wnd::Event::Quit);
    crate::wnd::wake();
}

fn open_pipe_retry(path: &str, read: bool, limit: Duration) -> Option<std::fs::File> {
    let deadline = Instant::now() + limit;
    loop {
        let mut opts = OpenOptions::new();
        if read {
            opts.read(true);
        } else {
            opts.write(true);
        }
        if let Ok(f) = opts.open(path) {
            return Some(f);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn send(msg: DockMsg) {
    if !active() {
        return;
    }
    if let Some(tx) = OUT.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
        let _ = tx.send(msg);
    }
}

pub fn send_ready() {
    *LAST_ALIVE.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    send(DockMsg::Ready { version: PROTOCOL_VERSION });
}

/// Called from the Dock's interface thread loop so the shell host knows the UI thread is responsive.
pub fn beat() {
    if !active() {
        return;
    }
    let now = Instant::now();
    let mut last = LAST_ALIVE.lock().unwrap_or_else(|e| e.into_inner());
    if last.is_none_or(|t| now.saturating_duration_since(t) >= ALIVE_INTERVAL) {
        *last = Some(now);
        drop(last);
        send(DockMsg::Alive);
    }
}

pub fn send_icon_click(id: u64, kind: TrayClickKind, x: i32, y: i32) {
    send(DockMsg::IconClick { id, kind, x, y });
}

pub fn send_icon_rects(rects: Vec<IconRectMsg>) {
    let mut last = LAST_RECTS.lock().unwrap_or_else(|e| e.into_inner());
    if *last == rects {
        return;
    }
    *last = rects.clone();
    drop(last);
    send(DockMsg::IconRects { rects });
}

pub fn send_bands(bands: Vec<BandMsg>) {
    let mut last = LAST_BANDS.lock().unwrap_or_else(|e| e.into_inner());
    if *last == bands {
        return;
    }
    *last = bands.clone();
    drop(last);
    send(DockMsg::Bands { bands });
}

pub fn send_band_edges(monitor: &str, top_px: i32, bottom_px: i32) {
    send_bands(band_edges(monitor, top_px, bottom_px));
}

fn band_edges(monitor: &str, top_px: i32, bottom_px: i32) -> Vec<BandMsg> {
    vec![
        BandMsg { monitor: monitor.to_string(), edge: BandEdge::Top, px: top_px.max(0) },
        BandMsg { monitor: monitor.to_string(), edge: BandEdge::Bottom, px: bottom_px.max(0) },
    ]
}

pub fn send_open_files(uri: String) {
    send(DockMsg::OpenFiles { uri });
}

pub fn pop_key_actions() -> Vec<KeyAction> {
    std::mem::take(&mut *KEY_QUEUE.lock().unwrap_or_else(|e| e.into_inner()))
}

pub fn current_windows() -> Option<Vec<WindowEntry>> {
    WINDOWS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

pub fn theme_dark() -> Option<bool> {
    *THEME_DARK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Converts straight-alpha RGBA (`src_w x src_h`) into premultiplied BGRA scaled to `dst x dst`.
/// Also reports whether the icon is monochrome (`plain`).
pub fn rgba_to_premul_bgra_sized(rgba: &[u8], src_w: u32, src_h: u32, dst: usize) -> (Vec<u8>, bool) {
    if dst == 0 || src_w == 0 || src_h == 0 || rgba.len() < (src_w as usize) * (src_h as usize) * 4 {
        return (Vec::new(), false);
    }
    let mut out = vec![0u8; dst * dst * 4];
    for dy in 0..dst {
        let sy = ((dy as u64 * src_h as u64) / dst as u64).min(src_h as u64 - 1) as usize;
        for dx in 0..dst {
            let sx = ((dx as u64 * src_w as u64) / dst as u64).min(src_w as u64 - 1) as usize;
            let si = (sy * src_w as usize + sx) * 4;
            let (r, g, b, a) = (rgba[si], rgba[si + 1], rgba[si + 2], rgba[si + 3]);
            let af = a as u16;
            let di = (dy * dst + dx) * 4;
            out[di] = ((b as u16 * af + 127) / 255) as u8;
            out[di + 1] = ((g as u16 * af + 127) / 255) as u8;
            out[di + 2] = ((r as u16 * af + 127) / 255) as u8;
            out[di + 3] = a;
        }
    }
    let plain = is_plain_bgra(&out);
    (out, plain)
}

fn is_plain_bgra(px: &[u8]) -> bool {
    let mut any = false;
    let mut light = false;
    let mut dark = false;
    for c in px.chunks_exact(4) {
        if c[3] < 40 {
            continue;
        }
        any = true;
        let a = c[3] as u32;
        let (b, g, r) = (c[0] as u32 * 255 / a, c[1] as u32 * 255 / a, c[2] as u32 * 255 / a);
        let spread = r.max(g).max(b) - r.min(g).min(b);
        if spread > 30 {
            return false;
        }
        let lum = (r + g + b) / 3;
        if lum > 170 {
            light = true;
        } else if lum < 85 {
            dark = true;
        } else {
            return false;
        }
    }
    any && light != dark
}

/// Pure guard: returns whether a forbidden shell operation may execute.
/// Always `false` in managed mode.
pub const fn shell_ops_allowed(managed: bool) -> bool {
    !managed
}

/// Pure helper: keeps only menu items allowed in managed mode.
pub fn allow_menu_action(managed: bool, action: &crate::menu::Do) -> bool {
    if !managed {
        return true;
    }
    !matches!(
        action,
        crate::menu::Do::Replace | crate::menu::Do::AtLogin | crate::menu::Do::Peek
    )
}

/// Parses `--managed <pipe>` from command-line arguments.
pub fn parse_arg(args: &[String]) -> Option<String> {
    if args.get(1).map(String::as_str) == Some("--managed") {
        args.get(2).filter(|s| !s.is_empty()).cloned()
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::menu::Do;

    #[test]
    fn bands_carry_the_monitor_device_name_on_both_edges() {
        let monitor = r"\\.\DISPLAY2";
        let bands = band_edges(monitor, 32, -1);
        assert_eq!(bands, [
            BandMsg { monitor: monitor.into(), edge: BandEdge::Top, px: 32 },
            BandMsg { monitor: monitor.into(), edge: BandEdge::Bottom, px: 0 },
        ]);
    }

    #[test]
    fn parses_managed_pipe_argument() {
        let a = vec!["kimpors-dock.exe".into(), "--managed".into(), r"\\.\pipe\kimpors-m-1".into()];
        assert_eq!(parse_arg(&a).as_deref(), Some(r"\\.\pipe\kimpors-m-1"));
        assert_eq!(parse_arg(&["kimpors-dock.exe".to_string(), "--managed".to_string()]), None);
        assert_eq!(parse_arg(&["kimpors-dock.exe".to_string(), "--autostart".to_string()]), None);
    }

    #[test]
    fn managed_mode_forbids_shell_ops_and_hides_switches() {
        assert!(!shell_ops_allowed(true));
        assert!(shell_ops_allowed(false));
        assert!(!allow_menu_action(true, &Do::Replace));
        assert!(!allow_menu_action(true, &Do::AtLogin));
        assert!(!allow_menu_action(true, &Do::Peek));
        assert!(allow_menu_action(true, &Do::AutoHide));
        assert!(allow_menu_action(true, &Do::FullScreen));
        assert!(allow_menu_action(true, &Do::ClearIcons));
        assert!(allow_menu_action(true, &Do::InCaptures));
        assert!(allow_menu_action(false, &Do::Replace));
        assert!(allow_menu_action(false, &Do::AtLogin));
        assert!(allow_menu_action(false, &Do::Peek));
    }

    #[test]
    fn converts_rgba_to_premultiplied_bgra_and_resizes() {
        // 1x1 red at ~50% alpha
        let (bgra, plain) = rgba_to_premul_bgra_sized(&[255, 0, 0, 128], 1, 1, 2);
        assert_eq!(bgra.len(), 16);
        assert_eq!(&bgra[0..4], &[0, 0, 128, 128]);
        assert!(!plain);
        // 1x1 white opaque -> plain
        let (white, plain) = rgba_to_premul_bgra_sized(&[255, 255, 255, 255], 1, 1, 1);
        assert_eq!(white, vec![255, 255, 255, 255]);
        assert!(plain);
    }

    #[test]
    fn forbidden_shell_entry_points_check_managed_mode() {
        let taskbar = include_str!("taskbar.rs");
        for fn_sig in ["pub fn hide_now()", "pub fn watch(on: bool)", "pub fn hide(&self)", "pub fn peek(&self)", "pub fn restore(&self, state: u32)", "pub fn reserve(&self,", "pub fn lower_icons(px: i32)", "pub fn rescue(force: bool)"] {
            let body = taskbar.split(fn_sig).nth(1).unwrap_or_else(|| panic!("missing {fn_sig}"));
            let head = &body[..body.len().min(200)];
            assert!(head.contains("managed::active()"), "{fn_sig} must guard on managed::active()");
        }
        let hooks = include_str!("hooks.rs");
        assert!(hooks.split("pub fn start()").nth(1).unwrap()[..120].contains("managed::active()"));
        let tray = include_str!("tray.rs");
        for fn_sig in ["pub fn start(size: u32)", "pub fn stop()", "pub fn stay_first()"] {
            assert!(tray.split(fn_sig).nth(1).unwrap()[..160].contains("managed::active()"), "{fn_sig}");
        }
        let login = include_str!("login.rs");
        for fn_sig in ["pub fn init()", "pub fn set(on: bool, exe: &Path)"] {
            assert!(login.split(fn_sig).nth(1).unwrap()[..120].contains("managed::active()"), "{fn_sig}");
        }
        let wnd = include_str!("wnd.rs");
        assert!(wnd.contains("!crate::managed::active() && !crate::tray::asked()"), "ExplorerRestarted must be skipped in managed mode");
    }
}
