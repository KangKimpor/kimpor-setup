//! Task View (`shell::task_view`): Windows' own Task View beside Explorer, ours without Explorer.
//!
//! Public API:
//! - [`toggle`] (also called by `Win+Tab` and the Dock's Task View button)
//! - [`open`]
//! - [`close`]
//! - [`is_open`]
//! - [`show_switch_osd`] (brief slide/fade banner on `Win+Ctrl+Left/Right/D/F4`)
//! - [`open_cli_preview`] (`--task-view-preview [--light|--dark] [--osd]`, only with `KIMPORS_FILES_CONFIG_DIR` set)

pub mod layout;
mod osd;
mod view;
mod wallpaper_blur;

use gpui::*;
use rf_win::dock::layout::Rect;
use rf_win::shellhost::ShellMode;
use rf_win::switcher::{ComRoute, Options, SwitchItem};
use rf_win::vdesk::model::Desktop;
use rf_win::vdesk::{self, SwitchNotice};

pub use view::{CardEntry, CloseReason, TaskView};

/// Command-line flag to inspect Task View in an isolated test copy (`KIMPORS_FILES_CONFIG_DIR` required).
pub const ARG: &str = "--task-view-preview";

struct Active {
    windows: Vec<(WindowHandle<TaskView>, isize)>,
}
impl Global for Active {}

/// Whether Task View is currently open.
pub fn is_open(cx: &App) -> bool {
    cx.has_global::<Active>()
}

/// Closes Task View if open.
pub fn close(cx: &mut App) {
    close_all_windows(cx);
}

pub(crate) fn close_all_windows(cx: &mut App) {
    if let Some(active) = cx.try_global::<Active>() {
        let windows = active.windows.clone();
        cx.remove_global::<Active>();
        for (handle, hwnd) in windows {
            if hwnd != 0 {
                rf_win::switcher::unmark_shell_window(hwnd);
            }
            let _ = handle.update(cx, |_, window, _| window.remove_window());
        }
    }
}

/// Shows the short desktop-switch banner with the desktop's name.
pub fn show_switch_osd(notice: SwitchNotice, cx: &mut App) {
    osd::show(notice, cx);
}

/// Toggles Task View.
///
/// With Explorer as the shell (`ShellMode::Beside`), sends `Win+Tab` so Windows' own Task View
/// opens. Without Explorer (`ShellMode::Shell`), toggles our full-screen overlay.
pub fn toggle(cx: &mut App) -> bool {
    if is_open(cx) {
        close(cx);
        return true;
    }
    open(cx)
}

/// Opens Task View (see [`toggle`] for Explorer vs shell-mode behavior).
pub fn open(cx: &mut App) -> bool {
    if is_open(cx) {
        return true;
    }
    if super::live::current() != Some(ShellMode::Shell) {
        return rf_win::dock::triggers::send(&rf_win::dock::triggers::win_chord(Some(0x09)));
    }
    open_ours(cx)
}

/// Warms Task View's blurred wallpaper cache off the UI thread so the first opening has it on frame 0.
pub fn prewarm() {
    let displays = rf_win::dock::monitors::displays();
    let wall_monitors: Vec<(String, Rect)> = displays.iter().map(|d| (d.name.clone(), d.info.rect)).collect();
    if !wall_monitors.is_empty() {
        wallpaper_blur::prewarm(wall_monitors);
    }
}

/// Opens our Task View overlay directly (used in shell mode).
pub fn open_ours(cx: &mut App) -> bool {
    if is_open(cx) {
        return true;
    }
    let listing = rf_win::switcher::list(ComRoute::OwnThread, Options { other_desktops: true, ..Default::default() });
    let mut entries = Vec::with_capacity(listing.items.len());
    for item in listing.items {
        let real_rect = rect_of(item.hwnd);
        let source_size = (real_rect.width() > 0 && real_rect.height() > 0).then_some((real_rect.width(), real_rect.height()));
        entries.push(CardEntry { item, real_rect, source_size, preview_accent: None, preview_picture: None });
    }
    let snap = vdesk::snapshot();
    open_with_entries(entries, snap, rf_win::accent::system_is_dark(), false, cx)
}

/// Opens our Task View showing ONLY made-up windows and desktops (used by `--task-view-preview`).
/// Refuses unless `KIMPORS_FILES_CONFIG_DIR` is set so a real profile is never touched.
pub fn open_cli_preview(args: &[String], cx: &mut App) -> bool {
    if std::env::var_os("KIMPORS_FILES_CONFIG_DIR").is_none_or(|s| s.is_empty()) {
        log::warn!("task_view: --task-view-preview requires KIMPORS_FILES_CONFIG_DIR");
        return false;
    }
    let dark = if args.iter().any(|a| a == "--light") {
        false
    } else if args.iter().any(|a| a == "--dark") {
        true
    } else {
        rf_win::accent::system_is_dark()
    };
    if args.iter().any(|a| a == "--osd") {
        osd::show_themed(SwitchNotice { from: 1, to: 2, name: "Desktop 2 — Work".into(), direction: 1 }, dark, cx);
        return true;
    }
    // Synthetic BGRA kept picture simulating a captured window from another desktop.
    let synth_kept = {
        let (w, h) = (320u32, 200u32);
        let mut bgra = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                let (b, g, r) = if y < 24 {
                    (52u8, 44, 38) // simulated titlebar
                } else if x < 72 {
                    (46, 38, 32) // simulated sidebar
                } else if y > 44 && y < 60 && x > 92 && x < 280 {
                    (195, 175, 155) // header line
                } else if (y / 22) % 2 == 0 && y > 76 && x > 92 && x < 296 {
                    (92, 82, 74) // list row
                } else {
                    (66, 56, 48) // main pane
                };
                bgra[i] = b;
                bgra[i + 1] = g;
                bgra[i + 2] = r;
                bgra[i + 3] = 255;
            }
        }
        image::RgbaImage::from_raw(w, h, bgra)
            .map(|buf| std::sync::Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
    };
    let mk = |hwnd: isize, title: &str, x: i32, y: i32, w: i32, h: i32, tint: u32, sub: &'static str, pic: Option<std::sync::Arc<RenderImage>>| CardEntry {
        item: SwitchItem {
            hwnd,
            title: title.into(),
            pid: 0,
            exe: None,
            app_id: None,
            group: title.into(),
            minimized: false,
            suspended: false,
            other_desktop: false,
        },
        real_rect: Rect::from_xywh(x, y, w, h),
        source_size: Some((w, h)),
        preview_accent: Some((tint, sub)),
        preview_picture: pic,
    };
    let entries = vec![
        mk(1001, "Kimpor's Files — Kept Picture", 90, 70, 980, 620, 0x2B4C6F, "Documents · 24 items", synth_kept),
        mk(1002, "Visual Studio Code — vdesk", 520, 120, 1020, 680, 0x1E2633, "rf-win/src/vdesk/mod.rs", None),
        mk(1003, "Browser — Release Notes", 220, 180, 900, 620, 0x3A304A, "Windows 11 Task View", None),
        mk(1004, "Notes — Checklist", 1180, 110, 560, 660, 0x4C4430, "All items checked", None),
        mk(1005, "Music Player", 260, 140, 880, 580, 0x2D463E, "Playing on Desktop 2", None),
        mk(1006, "Terminal — Logs", 860, 220, 860, 540, 0x252B36, "cargo test", None),
        mk(1007, "Photos — Trip", 320, 110, 960, 640, 0x4A3A30, "12 photos", None),
    ];
    let snap = vdesk::Snapshot {
        active: true,
        current: 1,
        desktops: vec![
            Desktop { id: 1, name: "Desktop 1".into() },
            Desktop { id: 2, name: "Work".into() },
            Desktop { id: 3, name: "Media".into() },
        ],
        window_desktops: vec![
            (1001, Some(1)),
            (1002, Some(1)),
            (1003, Some(1)),
            (1004, Some(1)),
            (1005, Some(2)),
            (1006, Some(2)),
            (1007, Some(3)),
        ],
        hidden: vec![1001],
        mru: vec![(1, vec![1001, 1003, 1004, 1002]), (2, vec![1006, 1005]), (3, vec![1007])],
    };
    open_with_entries(entries, snap, dark, true, cx)
}

/// Opens our Task View showing ONLY the supplied entries (used for testing/screenshots).
pub fn open_preview_entries(entries: Vec<CardEntry>, snap: vdesk::Snapshot, cx: &mut App) -> bool {
    open_with_entries(entries, snap, rf_win::accent::system_is_dark(), true, cx)
}

fn rect_of(hwnd: isize) -> Rect {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::UI::WindowsAndMessaging::GetWindowRect;
    let mut r = RECT::default();
    if hwnd != 0 && unsafe { GetWindowRect(HWND(hwnd as *mut _), &mut r) }.is_ok() {
        Rect::new(r.left, r.top, r.right, r.bottom)
    } else {
        Rect::from_xywh(100, 100, 800, 500)
    }
}

fn open_with_entries(entries: Vec<CardEntry>, snap: vdesk::Snapshot, dark: bool, preview_only: bool, cx: &mut App) -> bool {
    let displays = rf_win::dock::monitors::displays();
    if displays.is_empty() {
        log::warn!("task_view: no monitors found");
        return false;
    }
    let displays = if preview_only {
        displays.into_iter().filter(|d| d.primary).collect::<Vec<_>>()
    } else {
        displays
    };
    let previous_fg = if preview_only { 0 } else { rf_win::dock::foreground_root() };
    // Finding 14: real monitor list passed to wallpaper loader, loaded off the UI thread.
    // Use the cached blurred wallpaper on frame 0 so Task View never flashes a solid backdrop first.
    let cached_wall = wallpaper_blur::cached();
    let wall_monitors: Vec<(String, Rect)> = displays.iter().map(|d| (d.name.clone(), d.info.rect)).collect();

    let mut opened: Vec<(WindowHandle<TaskView>, isize)> = Vec::new();
    for d in &displays {
        let mon = d.info;
        let scale = mon.scale();
        let display = DisplayId::new(mon.handle as u64);
        let lw = mon.rect.width() as f32 / scale;
        let lh = mon.rect.height() as f32 / scale;
        let lx = mon.rect.left as f32 / scale;
        let ly = mon.rect.top as f32 / scale;
        let opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(lx), px(ly)), size(px(lw), px(lh))))),
            display_id: Some(display),
            titlebar: None,
            focus: d.primary,
            show: false,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            window_background: WindowBackgroundAppearance::Opaque,
            ..Default::default()
        };
        let mon_entries = if d.primary || preview_only {
            entries.clone()
        } else {
            entries
                .iter()
                .filter(|e| {
                    let cx_p = (e.real_rect.left + e.real_rect.right) / 2;
                    let cy_p = (e.real_rect.top + e.real_rect.bottom) / 2;
                    cx_p >= mon.rect.left && cx_p < mon.rect.right && cy_p >= mon.rect.top && cy_p < mon.rect.bottom
                })
                .cloned()
                .collect()
        };
        let snap_c = snap.clone();
        let wall_c = cached_wall.clone();
        let primary = d.primary;
        match cx.open_window_sync(opts, move |window, cx| {
            cx.new(|cx| TaskView::new(mon.rect, mon.work, scale, primary, dark, previous_fg, mon_entries, snap_c, wall_c, preview_only, window, cx))
        }) {
            Ok(handle) => {
                let hwnd = handle.update(cx, |v, _, _| v.hwnd()).unwrap_or(0);
                opened.push((handle, hwnd));
            }
            Err(e) => log::warn!("task_view: could not open window on {}: {e:#}", d.name),
        }
    }
    if opened.is_empty() {
        return false;
    }
    let show_list: Vec<(WindowHandle<TaskView>, isize, Rect, bool)> = opened
        .iter()
        .zip(displays.iter())
        .map(|((h, hwnd), d)| (*h, *hwnd, d.info.rect, d.primary))
        .collect();
    let handles_for_wall: Vec<WindowHandle<TaskView>> = opened.iter().map(|(h, _)| *h).collect();
    cx.set_global(Active { windows: opened });

    // Refresh blurred wallpaper cache off the UI thread (updates only if the wallpaper file changed).
    let had_cached = cached_wall;
    cx.spawn(async move |cx| {
        let blurred = cx
            .background_executor()
            .spawn(async move { wallpaper_blur::load_blurred_wallpaper(&wall_monitors) })
            .await;
        let same = match (&had_cached, &blurred) {
            (Some(a), Some(b)) => std::sync::Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if !same {
            let _ = cx.update(|cx| {
                for h in handles_for_wall {
                    let _ = h.update(cx, |v, _, cx| v.set_blurred_wallpaper(blurred.clone(), cx));
                }
            });
        }
    })
    .detach();

    // Paint the first frame while hidden, then show on the next display refresh to avoid a blank flash.
    cx.spawn(async move |cx| {
        let _ = cx.update(|cx| {
            for (handle, _, _, _) in &show_list {
                let _ = handle.update(cx, |_, window, _| window.refresh());
            }
        });
        cx.background_executor().spawn(async { rf_win::dock::band_backdrop::wait_vsync() }).await;
        for (_, hwnd, rect, primary) in &show_list {
            if *hwnd != 0 {
                rf_win::window::set_dark_mode(*hwnd, dark);
                rf_win::switcher::mark_shell_window(*hwnd);
                rf_win::dock::panel::show_at(*hwnd, *rect);
                if rf_win::dock::island::rect(*hwnd) != Some(*rect) {
                    rf_win::dock::panel::show_at(*hwnd, *rect);
                }
                if *primary {
                    rf_win::window::bring_to_front_quietly(*hwnd);
                }
            }
        }
        let _ = cx.update(|cx| {
            for (handle, _, _, _) in show_list {
                let _ = handle.update(cx, |v, window, cx| v.on_shown(window, cx));
            }
        });
    })
    .detach();
    true
}

/// Snaps `hwnd` to the left or right half of `work` (device px) without blocking on it.
pub(crate) fn snap_window(hwnd: isize, work: Rect, left: bool) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{SW_RESTORE, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos, ShowWindowAsync};
    if hwnd == 0 {
        return;
    }
    let h = HWND(hwnd as *mut _);
    let half_w = work.width() / 2;
    let x = if left { work.left } else { work.left + half_w };
    let w = if left { half_w } else { work.right - x };
    unsafe {
        let _ = ShowWindowAsync(h, SW_RESTORE);
        let _ = SetWindowPos(h, None, x, work.top, w, work.height(), SWP_ASYNCWINDOWPOS | SWP_NOZORDER | SWP_NOACTIVATE);
    }
}
