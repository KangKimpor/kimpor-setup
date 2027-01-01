//! Task View (`shell::task_view`): Windows' own Task View beside Explorer, ours without Explorer.
//!
//! Public API:
//! - [`toggle`] (also called by `Win+Tab` and the Dock's Task View button)
//! - [`open`]
//! - [`close`]
//! - [`is_open`]
//! - [`show_switch_osd`] (brief slide/fade banner on `Win+Ctrl+Left/Right/D/F4`)

pub mod layout;
mod osd;
mod view;
mod wallpaper_blur;

use gpui::*;
use rf_win::dock::layout::Rect;
use rf_win::shellhost::ShellMode;
use rf_win::switcher::{ComRoute, Options};
use rf_win::vdesk::{self, SwitchNotice};

pub use view::{CardEntry, TaskView};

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
        // Explorer owns the shell: send Win+Tab so Windows' own Task View opens.
        return rf_win::dock::triggers::send(&rf_win::dock::triggers::win_chord(Some(0x09)));
    }
    open_ours(cx)
}

/// Opens our Task View overlay directly (used in shell mode).
pub fn open_ours(cx: &mut App) -> bool {
    if is_open(cx) {
        return true;
    }
    let listing = rf_win::switcher::list(ComRoute::OwnThread, Options { include_other_desktops: true, ..Default::default() });
    let mut entries = Vec::with_capacity(listing.items.len());
    for item in listing.items {
        let real_rect = rect_of(item.hwnd);
        let source_size = (real_rect.width() > 0 && real_rect.height() > 0).then_some((real_rect.width(), real_rect.height()));
        entries.push(CardEntry { item, real_rect, source_size });
    }
    let snap = vdesk::snapshot();
    open_with_entries(entries, snap, false, cx)
}

/// Opens our Task View showing ONLY the supplied entries (used for testing/screenshots with our
/// own test windows, never touching other programs' windows).
pub fn open_preview_entries(entries: Vec<CardEntry>, snap: vdesk::Snapshot, cx: &mut App) -> bool {
    open_with_entries(entries, snap, true, cx)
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

fn open_with_entries(entries: Vec<CardEntry>, snap: vdesk::Snapshot, preview_only: bool, cx: &mut App) -> bool {
    let displays = rf_win::dock::monitors::displays();
    if displays.is_empty() {
        log::warn!("task_view: no monitors found");
        return false;
    }
    let previous_fg = rf_win::dock::foreground_root();
    let dark = rf_win::accent::system_is_dark();
    let blurred = wallpaper_blur::load_blurred_wallpaper();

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
        let blurred_c = blurred.clone();
        let primary = d.primary;
        match cx.open_window_sync(opts, move |window, cx| {
            cx.new(|cx| TaskView::new(mon.rect, mon.work, scale, primary, dark, previous_fg, mon_entries, snap_c, blurred_c, preview_only, window, cx))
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
    cx.set_global(Active { windows: opened });
    cx.spawn(async move |cx| {
        for (_, hwnd, rect, primary) in &show_list {
            if *hwnd != 0 {
                rf_win::window::set_dark_mode(*hwnd, dark);
                rf_win::switcher::mark_shell_window(*hwnd);
                rf_win::dock::panel::show_at(*hwnd, *rect);
                rf_win::dock::panel::show_at(*hwnd, *rect);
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
