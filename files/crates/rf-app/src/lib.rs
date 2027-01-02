//! rustyfiles ve DirectLook'un ortak kodu; iki program da bu kütüphaneyi kullanır.

#[cfg(target_os = "linux")]
extern crate rf_linux as rf_win;
// the t! macro for the whole crate (it lives in rf-i18n): bare `t!` and `use crate::t;` both reach it
pub(crate) use rf_i18n::t;
#[cfg(target_os = "linux")]
#[path = "shell/desktop/typeahead.rs"]
pub mod desktop_typeahead;
#[cfg(target_os = "linux")]
mod linux_stubs;
#[cfg(target_os = "linux")]
mod xwayland;
#[cfg(target_os = "linux")]
pub use linux_stubs::{dock, shell, video_thumb};
#[cfg(target_os = "linux")]
pub(crate) use linux_stubs::{
    convert_video_helper, cursor_blur, desktop_page, dock_page, fast_start, glass,
    glass_watch, gpui_platform_windows, installer, picker, seer, shell_view, shellless, snip,
    taskbar_preview, update_splash, video_thumb_helper,
};

mod actions;
mod torrent_choice;
mod state_api;
mod convert_audio;
mod convert_cli;
mod convert_defaults;
mod convert_ring;
mod convert_table;
mod convert_video;
#[cfg(windows)]
mod convert_video_helper;
#[cfg(windows)]
mod cursor_blur;
mod convert_documents;
mod aliases;
mod app_icon;
mod background;
mod cut_marks;
pub mod bench;
mod bench_view;
#[cfg(windows)]
mod fast_start;
mod brand;
mod ui_font;
mod settings_bundle;
mod settings_transfer;
mod donate;
mod ferry;
mod addon_look;
mod addons;
mod addons_page;
mod hyperdownload;
#[cfg(windows)]
mod hyperdrive;
mod hd_history;
mod downloads_view;
mod archive_dialog;
mod new_folders;
mod tc_confirm;
mod archive_view;
mod bookmarks;
mod bulk_rename;
mod calc;
mod command_palette;
mod conflict_dialog;
mod ctx_menu;
mod nav_anim;
mod list_motion;
mod tab_slide;
mod disk_dupes;
mod disk_usage;
#[cfg(windows)]
pub mod dock;
#[cfg(windows)]
mod desktop_page;
#[cfg(windows)]
mod dock_page;
mod fluent_menu;
mod flyout;
#[cfg(windows)]
mod glass;
#[cfg(windows)]
mod clip_panel;
#[cfg(any(windows, test))]
mod emoji_panel;
#[cfg(windows)]
mod glass_watch;
mod liquid;
mod layout_panel;
mod git_ui;
mod prompt;
mod text_menu;
mod hover_tip;
mod prop_chooser;
mod hash_panel;
mod i18n;
// the English table is compiled in rf-i18n; rf-app's tests read it here
#[cfg(test)]
pub(crate) use rf_i18n::i18n_en;
mod folder_history;
mod folder_view;
mod icons;
mod icon_theme;
mod keymap_editor;
mod last_window;
mod launch_prefetch;
mod logfile;
mod layouts;
pub mod look;
mod image_cache;
mod flip_tiles;
mod projects;
#[cfg(windows)]
pub mod video_thumb;
#[cfg(windows)]
mod video_thumb_helper;
#[cfg(windows)]
mod installer;
#[cfg(windows)]
mod self_update;
mod open_rules_page;
mod ops;
mod multi_rename;
mod organizer;
#[cfg(windows)]
mod picker;
mod nav_touch;
mod ui_stall;
mod network_menu;
mod settings_find;
mod places;
mod restart_windows;
mod settings;
#[cfg(all(windows, kimpor_dock_embedded))]
mod kimpor_dock;
mod sidebar_groups;
#[cfg(windows)]
mod shellless;
#[cfg(windows)]
pub mod shell;
#[cfg(windows)]
mod snip;
mod ftp_ask;
mod sftp_ask;
#[cfg(windows)]
mod shell_view;
mod shell_address;
mod select_box;
mod seasonal;
mod settings_nav;
mod settings_cards;
mod settings_changed;
mod settings_overview;
mod settings_related;
mod settings_reset;
mod settings_risky;
mod settings_search;
mod settings_simple;
mod settings_spec;
mod spring_load;
mod suggest;
mod notices;
mod settings_view;
mod share;
#[cfg(windows)]
mod taskbar_pin;
#[cfg(windows)]
mod taskbar_preview;
#[cfg(windows)]
mod update_splash;
mod shelf_view;
mod status_center;
mod transfer_view;
mod tags;
mod undo;
mod preview;
mod preview_trace;
mod program_launch;
mod properties_view;
mod quick_commands;
mod quick_jump;
mod quick_search;
mod quicklook;
mod glass_preset;
#[cfg(windows)]
mod bundled;
#[cfg(windows)]
mod shell_guard;
#[cfg(windows)]
mod seer;
mod run_names;
mod settings_rows;
mod search_kinds;
mod search_pipe;
mod hotkey_field;
mod recycle_groups;
mod recycle_settings_view;
mod recycle_text;
mod recycle_view;
mod rtl;
mod whats_new;
pub(crate) mod toolbar_layout;
mod theme;
mod themes;
mod theme_bundle;
mod themes_market;
mod thumb_cache;
mod workspace;

use crate::settings::SettingsExt as _;
use std::path::PathBuf;

use gpui::*;
use rf_core::Location;

use crate::workspace::Workspace;

/// Restores the window on its original display, even when displays use different scales.
fn restored_bounds(cx: &App) -> Option<(WindowBounds, Option<DisplayId>)> {
    let prefs = cx.global::<settings::Settings>();
    saved_bounds(prefs.window?, prefs.window_display.as_ref(), cx)
}

/// Where a window saved at `values` (x, y, width, height, maximized) on `display` opens.
fn saved_bounds(values: [f32; 5], display: Option<&(String, [f32; 2])>, cx: &App) -> Option<(WindowBounds, Option<DisplayId>)> {
    let [x, y, w, h, max] = values;
    if !values.iter().all(|v| v.is_finite()) || w < 500. || h < 350. {
        return None;
    }
    let mut b = Bounds::new(point(px(x), px(y)), size(px(w), px(h)));
    let display = if let Some((key, [dx, dy])) = display {
        let saved = cx.displays().into_iter().find(|d| d.uuid().is_ok_and(|id| id.to_string() == *key));
        if let Some(d) = saved.as_ref().cloned().or_else(|| cx.primary_display()) {
            let origin = saved.filter(|_| dx.is_finite() && dy.is_finite())
                .map(|d| d.bounds().origin + point(px(*dx), px(*dy)));
            b = fit_window_bounds(b.size, origin, d.visible_bounds());
            Some(d.id())
        } else {
            None
        }
    } else {
        b = on_primary(b.size, cx);
        None
    };
    Some((if max > 0.5 { WindowBounds::Maximized(b) } else { WindowBounds::Windowed(b) }, display))
}

/// A window of `want` size in the middle of the main display's free area, made smaller when the display is smaller.
///
/// WHY (issue 176: "the RustyFiles window can only be resized from the top"): the first window was 1280 x 800 whatever the screen,
/// so on a 1366 x 768 screen (or a larger one at a larger scale) its edges lay beyond the screen and under the taskbar, where they
/// cannot be grabbed.
fn on_primary(want: Size<Pixels>, cx: &App) -> Bounds<Pixels> {
    match cx.primary_display() {
        Some(d) => fit_window_bounds(want, None, d.visible_bounds()),
        None => Bounds::centered(None, want, cx),
    }
}

/// Where a new main window goes while others are open: on the display of the active one (else the last one opened), maximized when
/// it is, else at its size one step down and right, as Explorer does. Issue 2339: it opened at 1280 x 800 on the main display.
fn like_open_window(cx: &mut App) -> Option<(WindowBounds, Option<DisplayId>)> {
    let mains = workspace::main_windows(cx);
    let from = cx.active_window().filter(|w| mains.iter().any(|m| m.window_id() == w.window_id())).or_else(|| mains.last().copied())?;
    let (bounds, display) = from.update(cx, |_, window, cx| (window.window_bounds(), window.display(cx))).ok()?;
    let area = display.as_ref().map(|d| d.visible_bounds());
    Some((next_window_bounds(bounds, area), display.map(|d| d.id())))
}

/// The cascade step of [`like_open_window`].
const CASCADE: f32 = 32.;

fn next_window_bounds(of: WindowBounds, area: Option<Bounds<Pixels>>) -> WindowBounds {
    let step = |b: Bounds<Pixels>| {
        let next = Bounds::new(b.origin + point(px(CASCADE), px(CASCADE)), b.size);
        match area {
            // past the free area's right or bottom edge: back to its top left corner, as a cascade does
            Some(a) if next.origin.x + next.size.width > a.origin.x + a.size.width || next.origin.y + next.size.height > a.origin.y + a.size.height => {
                fit_window_bounds(b.size, Some(a.origin), a)
            }
            _ => next,
        }
    };
    match of {
        // (its restore size steps too, for when it is restored)
        WindowBounds::Maximized(b) => WindowBounds::Maximized(step(b)),
        WindowBounds::Windowed(b) | WindowBounds::Fullscreen(b) => WindowBounds::Windowed(step(b)),
    }
}

fn fit_window_bounds(size: Size<Pixels>, origin: Option<Point<Pixels>>, area: Bounds<Pixels>) -> Bounds<Pixels> {
    let size = gpui::size(size.width.min(area.size.width), size.height.min(area.size.height));
    let center = area.center() - point(size.width / 2., size.height / 2.);
    let origin = origin.filter(|&p| area.contains(&Bounds::new(p, size).center())).unwrap_or(center);
    Bounds::new(origin, size)
}

#[cfg(test)]
mod placement_tests {
    use super::{fit_window_bounds, next_window_bounds};
    use gpui::{Bounds, WindowBounds, point, px, size};

    #[test]
    fn a_new_window_takes_the_open_ones_state_one_step_down() {
        let area = Bounds::new(point(px(1920.), px(0.)), size(px(1920.), px(1040.)));
        let b = Bounds::new(point(px(2000.), px(100.)), size(px(1000.), px(700.)));
        let stepped = Bounds::new(point(px(2032.), px(132.)), b.size);
        // maximized stays maximized, on that display
        assert_eq!(next_window_bounds(WindowBounds::Maximized(b), Some(area)), WindowBounds::Maximized(stepped));
        assert_eq!(next_window_bounds(WindowBounds::Windowed(b), Some(area)), WindowBounds::Windowed(stepped));
        // a step past the bottom right starts again at the top left of the free area
        let low = Bounds::new(point(px(2800.), px(330.)), b.size);
        assert_eq!(next_window_bounds(WindowBounds::Windowed(low), Some(area)), WindowBounds::Windowed(Bounds::new(area.origin, b.size)));
    }

    #[test]
    fn restores_negative_coordinates_and_centers_on_the_fallback_screen() {
        let secondary = Bounds::new(point(px(-1920.), px(0.)), size(px(1920.), px(1040.)));
        let original = Bounds::new(point(px(-1750.), px(40.)), size(px(1000.), px(700.)));
        assert_eq!(fit_window_bounds(original.size, Some(original.origin), secondary), original);
        let primary = Bounds::new(point(px(0.), px(0.)), size(px(1280.), px(720.)));
        let centered = fit_window_bounds(original.size, None, primary);
        assert_eq!(centered.center(), primary.center());
        assert_eq!(centered.size, original.size);
    }
}

/// Panics are written to %APPDATA%\rustyfiles\crash.log (the app has no console in release).
pub(crate) fn install_panic_log() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        rf_win::handover::trace("panic (see crash.log)");
        if let Some(dir) = crate::settings::app_dir() {
            let _ = std::fs::create_dir_all(&dir);
            let bt = std::backtrace::Backtrace::force_capture();
            let line = format!(
                "[{}] {info}\n{bt}\n\n",
                chrono::Local::now().format("%Y-%m-%d %H:%M:%S")
            );
            use std::io::Write;
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("crash.log")) {
                let _ = f.write_all(line.as_bytes());
            }
        }
        // (the shell host's process also says it in the log, where the other exit reasons are)
        shell::exits::on_panic(info);
        // Explorer's desktop icons, if a see-through desktop of this process hid them (issue 2782)
        rf_win::desktop::explorer_icons::show_back_now();
        // Restore any windows our virtual desktop service hid (shell mode).
        rf_win::vdesk::restore_on_panic();
        prev(info);
    }));
}

/// Whether rustyfiles is registered as the default file manager (HKCU).
pub static DEFAULT_FM: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// rustyfiles answers other apps' Open/Save dialogs (registry state, read off the UI thread).
pub static FILE_DIALOGS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// What [`dialog_registration`] does with the Open/Save dialog registration.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DialogReg {
    /// Leave it on or off, but while it is on, point it at this build's copy (start-up, after an update).
    Follow,
    /// Turn it on (a fresh install, the setting).
    Enable,
}

/// Outcome of a dialog registration attempt that distinguishes lock contention from "nothing to do".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DialogRegStatus {
    Unchanged,
    Changed,
    Locked,
}

const DIALOG_LOCK_RETRIES: usize = 5;
const DIALOG_LOCK_RETRY_DELAY: std::time::Duration = std::time::Duration::from_secs(10);
/// Uninstall waits longer (300 * 50 ms = 15 s) before forcing our own HKCU deregistration anyway.
const UNINSTALL_LOCK_TRIES: usize = 300;

#[derive(Debug)]
struct LockBusy(String);

impl std::fmt::Display for LockBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for LockBusy {}

fn retry_while_locked(
    max_retries: usize,
    mut attempt: impl FnMut() -> DialogRegStatus,
    mut wait: impl FnMut(),
) -> DialogRegStatus {
    let mut status = attempt();
    for _ in 0..max_retries {
        if status != DialogRegStatus::Locked {
            break;
        }
        wait();
        status = attempt();
    }
    status
}

/// Shared rule for the Open/Save switch: stays "on" as long as any CLSID is ours
/// (including half or dangling registrations) so Settings can always turn it off.
fn file_dialogs_switch_on(classes_root: &str) -> bool {
    rf_win::dialog_reg::any_ours(classes_root)
}

fn store_file_dialogs_state(classes_root: &str) {
    FILE_DIALOGS.store(file_dialogs_switch_on(classes_root), std::sync::atomic::Ordering::Relaxed);
}

/// Tiny timestamp file written next to `.lock` at the start of uninstall. It lives in
/// `dialog_root()` (which uninstall does not delete) so processes started before the
/// uninstall cannot re-register, while a new install or start afterwards can.
const UNINSTALL_MARK: &str = "uninstalled-at";
/// If the wall clock jumps backward after uninstall, stop honouring a mark far in the
/// future so the user is not locked out indefinitely.
const CLOCK_BACKWARD_GRACE_MS: i64 = 5_000;

fn dialog_now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

fn process_start_ms() -> i64 {
    static START: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *START.get_or_init(|| {
        #[cfg(windows)]
        {
            use windows::Win32::Foundation::FILETIME;
            use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
            const WINDOWS_TO_UNIX_EPOCH_100NS: u64 = 116_444_736_000_000_000;
            let (mut creation, mut exit, mut kernel, mut user) = (
                FILETIME::default(),
                FILETIME::default(),
                FILETIME::default(),
                FILETIME::default(),
            );
            // Kernel process creation time guarantees a pre-uninstall process is seen as older
            // even if it never touched dialog registration until after uninstall started.
            if unsafe { GetProcessTimes(GetCurrentProcess(), &mut creation, &mut exit, &mut kernel, &mut user) }.is_ok() {
                let ticks = ((creation.dwHighDateTime as u64) << 32) | (creation.dwLowDateTime as u64);
                if ticks >= WINDOWS_TO_UNIX_EPOCH_100NS {
                    return ((ticks - WINDOWS_TO_UNIX_EPOCH_100NS) / 10_000).min(i64::MAX as u64) as i64;
                }
            }
        }
        dialog_now_ms()
    })
}

fn blocked_by_uninstall_mark(mark_ms: Option<i64>, start_ms: i64, now_ms: i64) -> bool {
    let Some(mark_ms) = mark_ms else { return false };
    if mark_ms.saturating_sub(now_ms) > CLOCK_BACKWARD_GRACE_MS {
        return false;
    }
    start_ms <= mark_ms
}

fn read_uninstall_mark(root: &std::path::Path) -> Option<i64> {
    std::fs::read_to_string(root.join(UNINSTALL_MARK)).ok()?.trim().parse::<i64>().ok()
}

fn write_uninstall_mark(root: &std::path::Path, ms: i64) -> anyhow::Result<()> {
    std::fs::create_dir_all(root)?;
    let part = root.join(format!("{UNINSTALL_MARK}.{}.part", std::process::id()));
    let mut f = std::fs::File::create(&part)?;
    std::io::Write::write_all(&mut f, ms.to_string().as_bytes())?;
    f.sync_all()?;
    drop(f);
    std::fs::rename(&part, root.join(UNINSTALL_MARK))?;
    Ok(())
}

fn is_blocked_by_uninstall_mark(root: &std::path::Path, start_ms: i64, now_ms: i64) -> bool {
    blocked_by_uninstall_mark(read_uninstall_mark(root), start_ms, now_ms)
}

/// The Open / Save switch as the user sets it (Settings, the quick setup, a settings import): the registration, and beside the
/// settings file a mark of a switch turned OFF by hand. Only that mark keeps a later Setup or auto-enable from turning the dialogs
/// on again (`installer::dialogs_on_by_default`, issue 3007). An uninstall takes the registration away without it, so installing
/// again starts with the dialogs on.
///
/// Registration, staging, and the off mark all run under the same in-process and cross-process locks so a manual turn-off cannot
/// race with auto-enable or Follow.
pub(crate) fn set_file_dialogs(on: bool) -> anyhow::Result<()> {
    let classes = rf_win::dialog_reg::CLASSES;
    let _in_process = DIALOG_REG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = dialog_root()?;
    std::fs::create_dir_all(&root)?;
    let _lock = FileLock::take(&root.join(".lock"))?;
    let r = if on {
        dialog_registration_locked(DialogReg::Enable, &root).map(|_| ())
    } else {
        rf_win::dialog_reg::disable(classes)
    };
    let r = match r {
        Ok(()) => try_mark_file_dialogs_off(!on),
        Err(e) => Err(e),
    };
    store_file_dialogs_state(classes);
    r
}

fn file_dialogs_off_mark() -> Option<std::path::PathBuf> {
    settings::path().and_then(|p| p.parent().map(|dir| dir.join("open-save-off")))
}

fn try_mark_file_dialogs_off(off: bool) -> anyhow::Result<()> {
    let Some(mark) = file_dialogs_off_mark() else { return Ok(()) };
    if off {
        if let Some(dir) = mark.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(&mark, b"")?;
    } else if let Err(e) = std::fs::remove_file(&mark)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        return Err(e.into());
    }
    Ok(())
}

/// Under both registration locks, records the opt-out mark when the Open / Save dialogs are not enabled.
/// Called on update so a pre-mark install that had dialogs off stays off (issue 3007).
#[cfg(windows)]
pub(crate) fn remember_file_dialogs_off_if_disabled() -> anyhow::Result<()> {
    let classes = rf_win::dialog_reg::CLASSES;
    let _in_process = DIALOG_REG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = dialog_root()?;
    std::fs::create_dir_all(&root)?;
    let _lock = FileLock::take(&root.join(".lock"))?;
    if !rf_win::dialog_reg::is_enabled(classes) {
        try_mark_file_dialogs_off(true)?;
    }
    Ok(())
}

/// Removes our Open / Save dialog registration under both locks without writing the opt-out mark,
/// so a later reinstall starts with the dialogs eligible again. Writes [`UNINSTALL_MARK`] before
/// waiting on lock contention (~15 s); if the lock still cannot be taken, removes our own HKCU
/// registration anyway (safe direction) and any pre-uninstall writer sees the mark and takes its
/// own registration back.
#[cfg(windows)]
pub(crate) fn disable_file_dialogs_for_uninstall() -> anyhow::Result<()> {
    let classes = rf_win::dialog_reg::CLASSES;
    match dialog_root() {
        Ok(root) => {
            let res = disable_file_dialogs_for_uninstall_in(classes, &root, UNINSTALL_LOCK_TRIES, dialog_now_ms(), rf_win::dialog_reg::disable);
            store_file_dialogs_state(classes);
            res
        }
        Err(e) => {
            log::warn!("uninstall: no dialog root ({e:#}); removing our HKCU registration anyway");
            let r = rf_win::dialog_reg::disable(classes);
            let still_ours = rf_win::dialog_reg::any_ours(classes);
            store_file_dialogs_state(classes);
            if let Err(err) = r {
                return Err(err);
            }
            anyhow::ensure!(!still_ours, "Open / Save dialog registration is still active in HKCU after uninstall cleanup");
            Ok(())
        }
    }
}

#[cfg(windows)]
fn disable_file_dialogs_for_uninstall_in(
    classes: &str,
    root: &std::path::Path,
    lock_tries: usize,
    mark_ms: i64,
    disable_fn: impl FnOnce(&str) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let _in_process = DIALOG_REG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // Leave the mark before waiting for `.lock` so any writer already holding the lock sees it before or right after writing.
    if let Err(e) = write_uninstall_mark(root, mark_ms) {
        log::warn!("uninstall: could not write uninstall mark ({e:#}); continuing deregistration");
    }
    let mut lock_note: Option<String> = None;
    let _lock = if root.exists() {
        match FileLock::take_with_tries(&root.join(".lock"), lock_tries) {
            Ok(lock) => Some(lock),
            Err(e) => {
                log::warn!("uninstall: could not acquire dialog lock ({e:#}); removing our HKCU registration anyway");
                lock_note = Some(format!("{e:#}"));
                None
            }
        }
    } else {
        None
    };
    let disable_res = disable_fn(classes);
    let still_ours = rf_win::dialog_reg::any_ours(classes);
    if classes == rf_win::dialog_reg::CLASSES {
        store_file_dialogs_state(classes);
    }
    if let Err(e) = disable_res {
        return match lock_note {
            Some(note) => Err(e.context(format!("dialog lock was unavailable ({note})"))),
            None => Err(e),
        };
    }
    if still_ours {
        match lock_note {
            Some(note) => anyhow::bail!("Open / Save dialog registration is still active after uninstall cleanup (lock: {note})"),
            None => anyhow::bail!("Open / Save dialog registration is still active after uninstall cleanup"),
        }
    }
    Ok(())
}

/// Whether the user turned the Open / Save dialogs off by hand (see [`set_file_dialogs`]).
#[cfg(windows)]
pub(crate) fn file_dialogs_turned_off_by_hand() -> bool {
    file_dialogs_off_mark().is_some_and(|mark| mark.exists())
}

#[cfg(all(windows, kimpor_dialog_embedded))]
const EMBEDDED_DIALOG_DLL: &[u8] = include_bytes!(env!("KIMPOR_DIALOG_BINARY"));

fn embedded_dialog_dll() -> Option<&'static [u8]> {
    #[cfg(all(windows, kimpor_dialog_embedded))]
    {
        return Some(EMBEDDED_DIALOG_DLL);
    }
    #[cfg(not(all(windows, kimpor_dialog_embedded)))]
    {
        None
    }
}

/// Whether the Open / Save dialog DLL is available beside this executable or embedded in it.
pub(crate) fn dialog_dll_available() -> bool {
    embedded_dialog_dll().is_some()
        || std::env::current_exe().is_ok_and(|e| e.with_file_name(rf_win::dialog_reg::DLL_NAME).exists())
}

/// Pure decision for turning Open / Save dialogs on automatically when Files is already the default file manager.
#[allow(clippy::too_many_arguments)]
fn should_auto_enable_file_dialogs(
    registers: bool,
    default_fm_enabled: bool,
    dll_available: bool,
    dialogs_enabled: bool,
    other_dialog_registered: bool,
    turned_off_by_hand: bool,
    smart_app_control_on: bool,
) -> bool {
    registers
        && default_fm_enabled
        && dll_available
        && !dialogs_enabled
        && !other_dialog_registered
        && !turned_off_by_hand
        && !smart_app_control_on
}

/// In-process lock serializing dialog staging and registration across the start-check thread and main services.
static DIALOG_REG_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Whether the given config-dir environment values describe a test or isolated profile rather than the user's real one.
/// `main.rs` always sets `RUSTYFILES_CONFIG_DIR` to `%LOCALAPPDATA%\KimporsDock\Files` for the real user and overrides it
/// from `KIMPORS_FILES_CONFIG_DIR` for tests.
fn is_test_profile_for(
    kimpors_config_dir: Option<&std::ffi::OsStr>,
    rustyfiles_config_dir: Option<&std::ffi::OsStr>,
    local_app_data: Option<&std::ffi::OsStr>,
) -> bool {
    if kimpors_config_dir.is_some_and(|v| !v.is_empty()) {
        return true;
    }
    let Some(rf_dir) = rustyfiles_config_dir.filter(|v| !v.is_empty()) else {
        return false;
    };
    let Some(base) = local_app_data.filter(|v| !v.is_empty()) else {
        return true;
    };
    let default_dir = std::path::Path::new(base).join("KimporsDock").join("Files");
    let norm = |p: &std::path::Path| p.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_ascii_lowercase();
    norm(std::path::Path::new(rf_dir)) != norm(&default_dir)
}

pub(crate) fn is_test_profile() -> bool {
    let local = std::env::var_os("LOCALAPPDATA").or_else(|| dirs::data_local_dir().map(|d| d.into_os_string()));
    is_test_profile_for(
        std::env::var_os("KIMPORS_FILES_CONFIG_DIR").as_deref(),
        std::env::var_os("RUSTYFILES_CONFIG_DIR").as_deref(),
        local.as_deref(),
    )
}

fn dialog_root() -> anyhow::Result<PathBuf> {
    Ok(crate::settings::local_data_dir()
        .ok_or_else(|| anyhow::anyhow!("no local data dir"))?
        .join("dialog"))
}

fn refresh_file_dialogs_state() {
    let _in_process = DIALOG_REG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    store_file_dialogs_state(rf_win::dialog_reg::CLASSES);
}

/// Attempts auto-enable once, returning `Locked` if another process currently holds the dialog lock.
/// Re-reads the profile mark and registry state while holding both locks so it cannot undo a manual turn-off
/// or overwrite another program's COM registration.
#[cfg(windows)]
pub(crate) fn auto_enable_file_dialogs_once() -> DialogRegStatus {
    if !can_auto_enable_file_dialogs() {
        return DialogRegStatus::Unchanged;
    }
    let classes = rf_win::dialog_reg::CLASSES;
    let _in_process = DIALOG_REG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let eligible = || {
        should_auto_enable_file_dialogs(
            true,
            rf_win::default_fm::is_enabled(rf_win::default_fm::CLASSES),
            dialog_dll_available(),
            rf_win::dialog_reg::is_enabled(classes),
            rf_win::dialog_reg::any_other(classes),
            file_dialogs_turned_off_by_hand(),
            rf_win::smart_app_control::is_on(),
        )
    };
    if !eligible() {
        store_file_dialogs_state(classes);
        return DialogRegStatus::Unchanged;
    }
    let root = match dialog_root() {
        Ok(r) => r,
        Err(e) => {
            log::warn!("file dialogs: auto-enable skipped: {e:#}");
            return DialogRegStatus::Unchanged;
        }
    };
    if let Err(e) = std::fs::create_dir_all(&root) {
        log::warn!("file dialogs: auto-enable skipped: {e:#}");
        return DialogRegStatus::Unchanged;
    }
    let _lock = match FileLock::take(&root.join(".lock")) {
        Ok(lock) => lock,
        Err(e) if e.is::<LockBusy>() => {
            log::warn!("file dialogs: auto-enable deferred: {e:#}");
            return DialogRegStatus::Locked;
        }
        Err(e) => {
            log::warn!("file dialogs: auto-enable skipped: {e:#}");
            return DialogRegStatus::Unchanged;
        }
    };
    // Re-read every guard while holding both locks: another process may have changed the registry, off mark, or uninstall mark while we waited.
    let status = if is_blocked_by_uninstall_mark(&root, process_start_ms(), dialog_now_ms()) {
        log::info!("file dialogs: auto-enable skipped because uninstall ran");
        DialogRegStatus::Unchanged
    } else if eligible() {
        match dialog_registration_locked(DialogReg::Enable, &root) {
            Ok(true) => {
                log::info!("file dialogs: enabled automatically for default file manager");
                DialogRegStatus::Changed
            }
            Ok(false) => DialogRegStatus::Unchanged,
            Err(e) => {
                log::warn!("file dialogs: auto-enable failed: {e:#}");
                DialogRegStatus::Unchanged
            }
        }
    } else {
        DialogRegStatus::Unchanged
    };
    store_file_dialogs_state(classes);
    status
}

/// Runs [`auto_enable_file_dialogs_once`] with bounded retries when another process holds the dialog lock.
#[cfg(windows)]
pub(crate) fn auto_enable_file_dialogs_if_needed() {
    let status = retry_while_locked(
        DIALOG_LOCK_RETRIES,
        auto_enable_file_dialogs_once,
        || {
            log::warn!("file dialogs: auto-enable waiting for another instance's lock");
            std::thread::sleep(DIALOG_LOCK_RETRY_DELAY);
        },
    );
    if status == DialogRegStatus::Locked {
        log::warn!("file dialogs: auto-enable gave up after {DIALOG_LOCK_RETRIES} retries (lock still held)");
    }
}

/// Whether this process may register the Open / Save dialogs automatically (never side processes, pickers, one-shot windows, or test copies).
#[cfg(windows)]
fn can_auto_enable_file_dialogs() -> bool {
    let first = std::env::args().nth(1);
    let pick = first.as_deref() == Some("--pick");
    let preview = first.as_deref() == Some("--bar-preview")
        || first.as_deref() == Some(shell::desktop::args::ARG)
        || first.as_deref() == Some(shell::switcher::ARG)
        || snip::is_arg(first.as_deref());
    let portable_beside_installed = rf_win::portable::data_dir().is_some()
        && std::env::var_os("LOCALAPPDATA").is_some_and(|d| std::path::Path::new(&d).join(r"rustyfiles\current\rustyfiles.exe").is_file());
    !background::side_process()
        && !background::one_shot()
        && !pick
        && !preview
        && !portable_beside_installed
        && !is_test_profile()
        && std::env::var_os("RUSTYFILES_MULTI_INSTANCE").is_none()
}

/// Brings the Open/Save dialog registration in line with this build. Each build's DLL copy (from beside this exe, or embedded
/// in the single-file build) is staged into its own immutable content-hashed directory under `%LocalAppData%\KimporsDock\Files\dialog`,
/// verified, with `rustyfiles-exe.txt` written atomically beside it before any registry switch. A registered file is never moved or
/// overwritten, so a kill between any two steps leaves every registered CLSID pointing at a complete DLL. Old copies that no class
/// points at (and that no host still has loaded) are pruned only after the new registration is verified.
///
/// The registration must never point at a missing DLL: every app's Open/Save dialog then fails and some apps crash (issue 82). All
/// of it runs under both an in-process and cross-process lock, and a registration of ours whose DLL is gone with no copy to point it
/// at instead is removed. Returns whether the registration changed.
pub(crate) fn dialog_registration(mode: DialogReg) -> anyhow::Result<bool> {
    match dialog_registration_status(mode)? {
        DialogRegStatus::Changed => Ok(true),
        DialogRegStatus::Unchanged => Ok(false),
        DialogRegStatus::Locked if mode == DialogReg::Follow => {
            log::warn!("file dialogs: follow skipped because another instance holds the lock");
            Ok(false)
        }
        DialogRegStatus::Locked => anyhow::bail!("file dialogs: busy (another instance holds the lock)"),
    }
}

pub(crate) fn dialog_registration_status(mode: DialogReg) -> anyhow::Result<DialogRegStatus> {
    use rf_win::dialog_reg as reg;
    let _in_process = DIALOG_REG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let root = dialog_root()?;
    // nothing of ours registered and no copies kept: nothing to follow, and no folder is made (issue 657: the portable copy made
    // %LocalAppData%\rustyfiles at every start)
    if mode == DialogReg::Follow && !root.exists() && !reg::any_ours(reg::CLASSES) {
        store_file_dialogs_state(reg::CLASSES);
        return Ok(DialogRegStatus::Unchanged);
    }
    std::fs::create_dir_all(&root)?;
    let _lock = match FileLock::take(&root.join(".lock")) {
        Ok(lock) => lock,
        Err(e) if e.is::<LockBusy>() => return Ok(DialogRegStatus::Locked),
        Err(e) => return Err(e),
    };
    let res = dialog_registration_locked(mode, &root);
    store_file_dialogs_state(reg::CLASSES);
    Ok(if res? {
        DialogRegStatus::Changed
    } else {
        DialogRegStatus::Unchanged
    })
}

/// Runs staging, registration, recovery (always, even on error), and old-copy pruning.
/// Caller must hold `DIALOG_REG_LOCK` and `FileLock`.
fn dialog_registration_locked(mode: DialogReg, root: &std::path::Path) -> anyhow::Result<bool> {
    dialog_registration_in_classes_at(
        mode,
        root,
        rf_win::dialog_reg::CLASSES,
        process_start_ms(),
        dialog_now_ms,
        dialog_copy,
        rf_win::dialog_reg::enable,
        rf_win::dialog_reg::point_to,
    )
}

#[cfg(test)]
fn dialog_registration_in_classes(
    mode: DialogReg,
    root: &std::path::Path,
    classes_root: &str,
    copy_fn: impl FnOnce(&std::path::Path) -> Option<String>,
    enable_fn: impl Fn(&str, &str) -> anyhow::Result<()>,
) -> anyhow::Result<bool> {
    dialog_registration_in_classes_at(
        mode,
        root,
        classes_root,
        process_start_ms(),
        dialog_now_ms,
        copy_fn,
        enable_fn,
        rf_win::dialog_reg::point_to,
    )
}

fn blocked_reg_result(mode: DialogReg) -> anyhow::Result<bool> {
    match mode {
        DialogReg::Enable => Err(anyhow::anyhow!("Open / Save dialogs cannot be registered because uninstall has run")),
        DialogReg::Follow => Ok(false),
    }
}

#[allow(clippy::too_many_arguments)]
fn dialog_registration_in_classes_at(
    mode: DialogReg,
    root: &std::path::Path,
    classes_root: &str,
    start_ms: i64,
    now_fn: impl Fn() -> i64,
    copy_fn: impl FnOnce(&std::path::Path) -> Option<String>,
    enable_fn: impl Fn(&str, &str) -> anyhow::Result<()>,
    point_to_fn: impl Fn(&str, &str) -> bool,
) -> anyhow::Result<bool> {
    use rf_win::dialog_reg as reg;
    if is_blocked_by_uninstall_mark(root, start_ms, now_fn()) {
        return blocked_reg_result(mode);
    }
    let (mut result, staged, blocked) =
        dialog_registration_inner(mode, root, classes_root, start_ms, &now_fn, copy_fn, &enable_fn, &point_to_fn);
    if blocked {
        return result;
    }
    // Recovery runs on every exit, including staging or registry write failures, so no CLSID is left pointing at a missing DLL.
    // Never overwrite another program's COM registration or undo an uninstall mark.
    if reg::any_dangling(classes_root) {
        if reg::any_other(classes_root) {
            if reg::drop_dangling(classes_root) {
                log::warn!("file dialogs: removed our dangling half while another program owns the other class");
                if let Ok(changed) = result.as_mut() {
                    *changed = true;
                }
            } else {
                log::error!("file dialogs: could not remove our dangling registration; some apps may fail to open file dialogs");
            }
        } else {
            let mut repaired = false;
            if let Some(dll) = staged.as_deref().filter(|p| std::path::Path::new(p).exists())
                && !is_blocked_by_uninstall_mark(root, start_ms, now_fn())
            {
                repaired = match mode {
                    DialogReg::Enable => enable_fn(dll, classes_root).is_ok() && !reg::any_dangling(classes_root),
                    DialogReg::Follow => point_to_fn(dll, classes_root) && !reg::any_dangling(classes_root),
                };
                if repaired && is_blocked_by_uninstall_mark(root, start_ms, now_fn()) {
                    let _ = reg::disable(classes_root);
                    return blocked_reg_result(mode);
                }
                if repaired {
                    log::warn!("file dialogs: registration repaired to {dll}");
                    if let Ok(changed) = result.as_mut() {
                        *changed = true;
                    }
                }
            }
            if !repaired {
                if reg::drop_dangling(classes_root) {
                    log::warn!("file dialogs: the registered DLL is gone; Windows' own dialog is back");
                    if let Ok(changed) = result.as_mut() {
                        *changed = true;
                    }
                } else {
                    log::error!("file dialogs: the registered DLL is gone and could not be removed; some apps may fail to open file dialogs");
                }
            }
        }
    }
    let keep: Vec<PathBuf> = reg::registered_paths(classes_root)
        .iter()
        .filter_map(|p| std::path::Path::new(p).parent().map(PathBuf::from))
        .collect();
    delete_old_copies(root, &keep);
    result
}

#[allow(clippy::too_many_arguments)]
fn dialog_registration_inner(
    mode: DialogReg,
    root: &std::path::Path,
    classes_root: &str,
    start_ms: i64,
    now_fn: &impl Fn() -> i64,
    copy_fn: impl FnOnce(&std::path::Path) -> Option<String>,
    enable_fn: &impl Fn(&str, &str) -> anyhow::Result<()>,
    point_to_fn: &impl Fn(&str, &str) -> bool,
) -> (anyhow::Result<bool>, Option<String>, bool) {
    use rf_win::dialog_reg as reg;
    if reg::any_other(classes_root) {
        return match mode {
            DialogReg::Enable => (Err(anyhow::anyhow!("another program owns the Open / Save dialog registration")), None, false),
            DialogReg::Follow => {
                if reg::any_ours(classes_root) {
                    match reg::disable(classes_root) {
                        Ok(()) => {
                            log::warn!("file dialogs: removed our half of a mixed registration; another program's half stayed");
                            (Ok(true), None, false)
                        }
                        Err(e) => (Err(e), None, false),
                    }
                } else {
                    (Ok(false), None, false)
                }
            }
        };
    }
    if mode == DialogReg::Follow && !reg::any_ours(classes_root) {
        return (Ok(false), None, false);
    }
    let staged = copy_fn(root);
    // Check again right before writing: uninstall may have started while we were staging.
    if is_blocked_by_uninstall_mark(root, start_ms, now_fn()) {
        return (blocked_reg_result(mode), staged, true);
    }
    let result = match (mode, staged.as_deref()) {
        (DialogReg::Enable, Some(dll)) => enable_fn(dll, classes_root).map(|()| true),
        (DialogReg::Enable, None) => Err(anyhow::anyhow!("{} is not available (neither embedded nor next to kimporfiles.exe)", reg::DLL_NAME)),
        (DialogReg::Follow, Some(dll)) => Ok(point_to_fn(dll, classes_root)),
        (DialogReg::Follow, None) => Ok(false),
    };
    // Check again right after writing: if uninstall started during our write, take our registration back.
    if is_blocked_by_uninstall_mark(root, start_ms, now_fn()) {
        if let Err(e) = reg::disable(classes_root) {
            log::error!("file dialogs: could not roll back registration after uninstall mark: {e:#}");
        }
        return (blocked_reg_result(mode), staged, true);
    }
    (result, staged, false)
}

/// Deletes the copies under `root` except those in `keep` (every folder currently registered by a CLSID). A copy whose DLL an app
/// has loaded stays whole so the loaded DLL still finds `rustyfiles-exe.txt`. Also prunes the legacy fixed-path DLL directly under
/// `root` once no class points at it and no host still holds it open.
fn delete_old_copies(root: &std::path::Path, keep: &[PathBuf]) {
    let same = |a: &std::path::Path, b: &std::path::Path| {
        let norm = |p: &std::path::Path| p.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_ascii_lowercase();
        norm(a) == norm(b)
    };
    let Ok(rd) = std::fs::read_dir(root) else { return };
    for e in rd.flatten() {
        let p = e.path();
        if !p.is_dir() || keep.iter().any(|k| same(k, &p)) {
            continue;
        }
        let lib = p.join(rf_win::dialog_reg::DLL_NAME);
        if std::fs::remove_file(&lib).is_ok() || !lib.exists() {
            let _ = std::fs::remove_dir_all(&p);
        }
    }
    // Legacy fixed-path copy directly inside `root`: remove only when no class is registered to `root`.
    if !keep.iter().any(|k| same(k, root)) {
        let legacy = root.join(rf_win::dialog_reg::DLL_NAME);
        if !legacy.exists() || std::fs::remove_file(&legacy).is_ok() {
            let _ = std::fs::remove_file(root.join("rustyfiles-exe.txt"));
            let _ = std::fs::remove_file(root.join("rustyfiles_dialog.dll.part"));
        }
    }
}

#[cfg(all(test, windows))]
mod dialog_copy_tests {
    use std::os::windows::fs::OpenOptionsExt as _;

    #[test]
    fn the_registered_copy_and_loaded_copies_survive_the_clean_up() {
        let root = std::env::temp_dir().join(format!("rf-dlgcopies-{}", std::process::id()));
        let make = |name: &str| {
            let d = root.join(name);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join(rf_win::dialog_reg::DLL_NAME), b"x").unwrap();
            std::fs::write(d.join("rustyfiles-exe.txt"), b"x").unwrap();
            d
        };
        let (registered, old, loaded) = (make("0.8.6-a"), make("0.8.5-b"), make("0.8.4-c"));
        std::fs::write(root.join(".lock"), b"").unwrap();
        // (an app holding the DLL: no delete sharing)
        let held = std::fs::OpenOptions::new().read(true).share_mode(1).open(loaded.join(rf_win::dialog_reg::DLL_NAME)).unwrap();
        let upper = std::path::PathBuf::from(registered.to_string_lossy().to_uppercase());
        super::delete_old_copies(&root, &[upper]);
        assert!(registered.join(rf_win::dialog_reg::DLL_NAME).exists(), "the registered copy was deleted");
        assert!(!old.exists());
        assert!(loaded.join(rf_win::dialog_reg::DLL_NAME).exists() && loaded.join("rustyfiles-exe.txt").exists());
        assert!(root.join(".lock").exists());
        drop(held);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn updating_stages_a_new_immutable_copy_and_leaves_loaded_copies_alone() {
        let pid = std::process::id();
        let root = std::env::temp_dir().join(format!("rf-dlg-immut-{pid}"));
        let exe_dir = std::env::temp_dir().join(format!("rf-dlg-immut-exe-{pid}"));
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&exe_dir);
        std::fs::create_dir_all(&exe_dir).unwrap();
        let exe1 = exe_dir.join("kimporfiles-1.exe");
        let exe2 = exe_dir.join("kimporfiles-2.exe");
        std::fs::write(&exe1, b"exe1").unwrap();
        std::fs::write(&exe2, b"exe2").unwrap();
        let src = exe_dir.join(rf_win::dialog_reg::DLL_NAME);

        // First install lands in its own content-hashed directory.
        std::fs::write(&src, b"old-dll").unwrap();
        let first = std::path::PathBuf::from(super::stage_dialog_dll(&root, &src, &exe1.display().to_string()).unwrap());
        assert_ne!(first.parent().unwrap(), root, "must not place new DLL directly in root");
        assert_eq!(std::fs::read(&first).unwrap(), b"old-dll");
        assert_eq!(std::fs::read_to_string(first.with_file_name("rustyfiles-exe.txt")).unwrap(), exe1.display().to_string());

        // Hold the first DLL without delete sharing (matching the other prune tests; a mapped DLL cannot be deleted).
        let held = std::fs::OpenOptions::new().read(true).share_mode(1).open(&first).unwrap();

        // Update stages into a DIFFERENT content-hashed directory without touching the first DLL or its sidecar.
        std::fs::write(&src, b"new-dll-v2").unwrap();
        let second = std::path::PathBuf::from(super::stage_dialog_dll(&root, &src, &exe2.display().to_string()).unwrap());
        assert_ne!(second, first);
        assert_eq!(std::fs::read(&first).unwrap(), b"old-dll");
        assert_eq!(std::fs::read_to_string(first.with_file_name("rustyfiles-exe.txt")).unwrap(), exe1.display().to_string());
        assert_eq!(std::fs::read(&second).unwrap(), b"new-dll-v2");
        assert_eq!(std::fs::read_to_string(second.with_file_name("rustyfiles-exe.txt")).unwrap(), exe2.display().to_string());

        // Identical update reuses the same directory and updates the sidecar atomically when the exe moved.
        let third = std::path::PathBuf::from(super::stage_dialog_dll(&root, &src, &exe1.display().to_string()).unwrap());
        assert_eq!(third, second);
        assert_eq!(std::fs::read_to_string(second.with_file_name("rustyfiles-exe.txt")).unwrap(), exe1.display().to_string());

        // Old loaded copy survives prune; once released, prune removes it cleanly.
        let keep = vec![second.parent().unwrap().to_path_buf()];
        super::delete_old_copies(&root, &keep);
        assert!(first.exists() && first.with_file_name("rustyfiles-exe.txt").exists());
        drop(held);
        super::delete_old_copies(&root, &keep);
        assert!(!first.parent().unwrap().exists());
        assert_eq!(std::fs::read(&second).unwrap(), b"new-dll-v2");

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&exe_dir);
    }

    #[test]
    fn mismatched_existing_hashed_copy_is_never_reused_or_overwritten() {
        let pid = std::process::id();
        let root = std::env::temp_dir().join(format!("rf-dlg-hash-{pid}"));
        let exe_dir = std::env::temp_dir().join(format!("rf-dlg-hash-exe-{pid}"));
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&exe_dir);
        std::fs::create_dir_all(&exe_dir).unwrap();
        let exe = exe_dir.join("kimporfiles.exe");
        std::fs::write(&exe, b"exe").unwrap();
        let exe_s = exe.display().to_string();

        // Plant a corrupt/tampered file at the expected content-hashed directory.
        let good_bytes = b"authentic-dialog-dll";
        let hash = super::bytes_sha256_hex(good_bytes);
        let corrupt_dir = root.join(format!("{}-{}", env!("CARGO_PKG_VERSION"), &hash[..32]));
        std::fs::create_dir_all(&corrupt_dir).unwrap();
        let corrupt_dll = corrupt_dir.join(rf_win::dialog_reg::DLL_NAME);
        std::fs::write(&corrupt_dll, b"corrupt-or-stale").unwrap();
        let corrupt_sidecar = corrupt_dir.join("rustyfiles-exe.txt");
        std::fs::write(&corrupt_sidecar, &exe_s).unwrap();

        let staged = std::path::PathBuf::from(
            super::stage_immutable_dialog_dll(&root, good_bytes, &exe_s, &|a, b| std::fs::rename(a, b), &mut |_| true).unwrap(),
        );
        assert_ne!(staged, corrupt_dll, "corrupt copy must never be reused");
        assert_eq!(std::fs::read(&corrupt_dll).unwrap(), b"corrupt-or-stale", "corrupt/possibly-loaded copy must never be overwritten");
        assert_eq!(std::fs::read(&staged).unwrap(), good_bytes);
        assert_eq!(std::fs::read_to_string(staged.with_file_name("rustyfiles-exe.txt")).unwrap(), exe_s);

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&exe_dir);
    }

    #[test]
    fn staging_uses_embedded_bytes_and_embedded_wins_over_side_by_side() {
        let pid = std::process::id();
        let root = std::env::temp_dir().join(format!("rf-dlgembed-{pid}"));
        let src_dir = std::env::temp_dir().join(format!("rf-dlgembed-src-{pid}"));
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&src_dir);
        std::fs::create_dir_all(&src_dir).unwrap();
        let exe = src_dir.join("kimporfiles.exe");
        std::fs::write(&exe, b"exe").unwrap();
        let exe_s = exe.display().to_string();
        let missing = src_dir.join(rf_win::dialog_reg::DLL_NAME);

        // No file beside exe and no embedded bytes: nothing staged.
        assert!(super::stage_dialog_dll_from(&root, &missing, None, &exe_s).is_none());

        // Nonexistent exe path: refuse to stage a sidecar pointing at nothing.
        let bad_exe = src_dir.join("does-not-exist.exe").display().to_string();
        assert!(super::stage_dialog_dll_from(&root, &missing, Some(b"embedded-v1"), &bad_exe).is_none());

        // Embedded bytes present without side-by-side DLL.
        let first = std::path::PathBuf::from(super::stage_dialog_dll_from(&root, &missing, Some(b"embedded-v1"), &exe_s).unwrap());
        assert_eq!(std::fs::read(&first).unwrap(), b"embedded-v1");
        assert_eq!(std::fs::read_to_string(first.with_file_name("rustyfiles-exe.txt")).unwrap(), exe_s);

        // Embedded bytes always win over a side-by-side DLL so a planted file beside the exe cannot be registered.
        std::fs::write(&missing, b"side-by-side").unwrap();
        let second = std::path::PathBuf::from(super::stage_dialog_dll_from(&root, &missing, Some(b"embedded-v1"), &exe_s).unwrap());
        assert_eq!(second, first);
        assert_eq!(std::fs::read(&second).unwrap(), b"embedded-v1");

        // Builds without embedded bytes still use the side-by-side DLL.
        let third = std::path::PathBuf::from(super::stage_dialog_dll_from(&root, &missing, None, &exe_s).unwrap());
        assert_ne!(third, first);
        assert_eq!(std::fs::read(&third).unwrap(), b"side-by-side");

        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&src_dir);
    }

    #[test]
    fn auto_enable_file_dialogs_requires_every_condition() {
        use super::should_auto_enable_file_dialogs;
        assert!(should_auto_enable_file_dialogs(true, true, true, false, false, false, false));
        assert!(!should_auto_enable_file_dialogs(false, true, true, false, false, false, false));
        assert!(!should_auto_enable_file_dialogs(true, false, true, false, false, false, false));
        assert!(!should_auto_enable_file_dialogs(true, true, false, false, false, false, false));
        assert!(!should_auto_enable_file_dialogs(true, true, true, true, false, false, false));
        assert!(!should_auto_enable_file_dialogs(true, true, true, false, true, false, false));
        assert!(!should_auto_enable_file_dialogs(true, true, true, false, false, true, false));
        assert!(!should_auto_enable_file_dialogs(true, true, true, false, false, false, true), "never auto-enable while Smart App Control is on (issue 4165)");
    }

    #[test]
    fn test_profile_detection_treats_default_config_dir_as_real_profile() {
        use super::is_test_profile_for;
        use std::ffi::OsStr;
        let local = Some(OsStr::new(r"C:\Users\me\AppData\Local"));
        let default = Some(OsStr::new(r"C:\Users\me\AppData\Local\KimporsDock\Files"));
        let default_trailing = Some(OsStr::new(r"c:/users/me/appdata/local/kimporsdock/files\"));
        let other = Some(OsStr::new(r"C:\Temp\test-profile"));

        assert!(!is_test_profile_for(None, default, local), "default profile set by main.rs is not a test profile");
        assert!(!is_test_profile_for(None, default_trailing, local), "case and trailing separator do not make it a test profile");
        assert!(!is_test_profile_for(Some(OsStr::new("")), default, local), "empty override is ignored");
        assert!(!is_test_profile_for(None, None, local), "no config dir set is not a test profile");
        assert!(is_test_profile_for(other, default, local), "KIMPORS_FILES_CONFIG_DIR marks a test profile");
        assert!(is_test_profile_for(Some(default.unwrap()), default, local), "explicit non-empty KIMPORS_FILES_CONFIG_DIR marks a test profile");
        assert!(is_test_profile_for(None, other, local), "non-default RUSTYFILES_CONFIG_DIR marks a test profile");
        assert!(is_test_profile_for(None, default, None), "cannot verify default without LOCALAPPDATA");
    }

    #[test]
    fn file_lock_returns_error_when_lock_is_already_held() {
        let dir = std::env::temp_dir().join(format!("rf-dlglock-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let lock_path = dir.join(".lock");
        let held = super::FileLock::take_with_tries(&lock_path, 1).unwrap();
        let err = super::FileLock::take_with_tries(&lock_path, 2).err().unwrap();
        assert!(err.is::<super::LockBusy>(), "sharing violation must report LockBusy: {err:#}");
        drop(held);
        assert!(super::FileLock::take_with_tries(&lock_path, 1).is_ok());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn simulated_stop_after_every_step_preserves_complete_registered_dll_invariant() {
        use rf_win::dialog_reg as reg;
        use super::StageStep;
        struct Guard(std::path::PathBuf, std::path::PathBuf, String);
        impl Drop for Guard {
            fn drop(&mut self) {
                let _ = windows_registry::CURRENT_USER.remove_tree(&self.2);
                let _ = std::fs::remove_dir_all(&self.0);
                let _ = std::fs::remove_dir_all(&self.1);
            }
        }
        let pid = std::process::id();
        let root = std::env::temp_dir().join(format!("rf-dlg-steps-{pid}"));
        let exe_dir = std::env::temp_dir().join(format!("rf-dlg-steps-exe-{pid}"));
        let reg_base = format!(r"Software\rustyfiles-dlg-steps-test-{pid}");
        let classes = format!(r"{reg_base}\Classes");
        let _guard = Guard(root.clone(), exe_dir.clone(), reg_base);
        let _ = std::fs::remove_dir_all(&root);
        let _ = std::fs::remove_dir_all(&exe_dir);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&exe_dir).unwrap();
        let exe1 = exe_dir.join("kimporfiles-1.exe");
        let exe2 = exe_dir.join("kimporfiles-2.exe");
        std::fs::write(&exe1, b"exe1").unwrap();
        std::fs::write(&exe2, b"exe2").unwrap();
        let exe1_s = exe1.display().to_string();
        let exe2_s = exe2.display().to_string();

        // Start from a legacy fixed-path install directly under `root`.
        let legacy_dll = root.join(reg::DLL_NAME);
        let legacy_sidecar = root.join("rustyfiles-exe.txt");
        std::fs::write(&legacy_dll, b"legacy-v1").unwrap();
        std::fs::write(&legacy_sidecar, &exe1_s).unwrap();
        reg::enable(&legacy_dll.display().to_string(), &classes).unwrap();

        let assert_invariant = |label: &str| {
            let paths = reg::registered_paths(&classes);
            assert_eq!(paths.len(), 2, "{label}: both CLSIDs must stay registered");
            for p in paths {
                let path = std::path::Path::new(&p);
                let data = std::fs::read(path).unwrap_or_else(|e| panic!("{label}: registered {p} unreadable: {e}"));
                assert!(data == b"legacy-v1" || data == b"new-v2", "{label}: incomplete DLL bytes in {p}: {data:?}");
                let sc = std::fs::read_to_string(path.with_file_name("rustyfiles-exe.txt"))
                    .unwrap_or_else(|e| panic!("{label}: sidecar beside {p} unreadable: {e}"));
                assert!(std::path::Path::new(sc.trim()).exists(), "{label}: sidecar points at missing exe {sc}");
            }
        };

        // Simulate a kill after every staging step.
        for stop_at in [StageStep::DirCreated, StageStep::SidecarWritten, StageStep::PartWritten, StageStep::DllRenamed] {
            let res = super::dialog_registration_in_classes(
                super::DialogReg::Follow,
                &root,
                &classes,
                |r| {
                    super::stage_immutable_dialog_dll(
                        r,
                        b"new-v2",
                        &exe2_s,
                        &|a, b| std::fs::rename(a, b),
                        &mut |step| step != stop_at,
                    )
                },
                reg::enable,
            );
            assert!(res.is_ok());
            assert_invariant(&format!("stop at {stop_at:?}"));
            // Because Follow never switched registrations yet, legacy copy must still be registered and intact.
            assert!(legacy_dll.exists(), "stop at {stop_at:?}: legacy DLL must survive until switched");
        }

        // Complete migration from legacy fixed path to content-hashed directory.
        let migrated = super::dialog_registration_in_classes(
            super::DialogReg::Follow,
            &root,
            &classes,
            |r| super::stage_immutable_dialog_dll(r, b"new-v2", &exe2_s, &|a, b| std::fs::rename(a, b), &mut |_| true),
            reg::enable,
        )
        .unwrap();
        assert!(migrated);
        assert_invariant("after migration");
        assert!(!legacy_dll.exists(), "legacy fixed-path copy should be pruned once unreferenced");
        assert!(!legacy_sidecar.exists(), "legacy sidecar should be pruned with legacy DLL");

        // When a host holds the legacy DLL, pruning must leave it and its sidecar intact.
        std::fs::write(&legacy_dll, b"legacy-v1").unwrap();
        std::fs::write(&legacy_sidecar, &exe1_s).unwrap();
        let held = std::fs::OpenOptions::new().read(true).share_mode(1).open(&legacy_dll).unwrap();
        let paths = reg::registered_paths(&classes);
        let keep: Vec<_> = paths.iter().filter_map(|p| std::path::Path::new(p).parent().map(std::path::PathBuf::from)).collect();
        super::delete_old_copies(&root, &keep);
        assert!(legacy_dll.exists() && legacy_sidecar.exists(), "loaded legacy DLL and sidecar must survive");
        drop(held);
        super::delete_old_copies(&root, &keep);
        assert!(!legacy_dll.exists() && !legacy_sidecar.exists());

        // When the registered file vanishes externally and no replacement exists, drop_dangling clears the CLSIDs.
        for p in reg::registered_paths(&classes) {
            let _ = std::fs::remove_file(p);
        }
        let res2 = super::dialog_registration_in_classes(super::DialogReg::Enable, &root, &classes, |_| None, |_, _| {
            Err(anyhow::anyhow!("registry write failed"))
        });
        assert!(res2.is_err());
        assert!(!reg::any_dangling(&classes) && !reg::any_ours(&classes), "dangling registration must be dropped on every exit");
    }

    #[test]
    fn uninstall_forces_deregistration_when_lock_is_busy_and_reports_remaining_registration() {
        use rf_win::dialog_reg as reg;
        struct Guard(std::path::PathBuf, String);
        impl Drop for Guard {
            fn drop(&mut self) {
                let _ = windows_registry::CURRENT_USER.remove_tree(&self.1);
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let pid = std::process::id();
        let root = std::env::temp_dir().join(format!("rf-dlg-uninst-{pid}"));
        let reg_base = format!(r"Software\rustyfiles-dlg-uninst-test-{pid}");
        let classes = format!(r"{reg_base}\Classes");
        let _guard = Guard(root.clone(), reg_base);
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let dll = root.join(reg::DLL_NAME);
        std::fs::write(&dll, b"x").unwrap();
        reg::enable(&dll.display().to_string(), &classes).unwrap();

        // Hold `.lock` to simulate lock contention during uninstall: deregistration must STILL succeed.
        let held = super::FileLock::take_with_tries(&root.join(".lock"), 1).unwrap();
        super::disable_file_dialogs_for_uninstall_in(&classes, &root, 2, 2_000, reg::disable).unwrap();
        assert!(!reg::any_ours(&classes), "uninstall must remove our HKCU registration even when lock stays busy");
        assert_eq!(super::read_uninstall_mark(&root), Some(2_000));

        // If disable itself fails, uninstall must surface the error with the lock note when lock was busy.
        reg::enable(&dll.display().to_string(), &classes).unwrap();
        let err = super::disable_file_dialogs_for_uninstall_in(&classes, &root, 2, 2_000, |_| Err(anyhow::anyhow!("access denied"))).unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("access denied") && msg.contains("lock"), "{msg}");
        drop(held);
        reg::disable(&classes).unwrap();
    }

    #[test]
    fn file_dialogs_switch_on_treats_half_registration_as_on() {
        use rf_win::dialog_reg as reg;
        struct Guard(std::path::PathBuf, String);
        impl Drop for Guard {
            fn drop(&mut self) {
                let _ = windows_registry::CURRENT_USER.remove_tree(&self.1);
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let pid = std::process::id();
        let dir = std::env::temp_dir().join(format!("rf-dlg-half-{pid}"));
        let reg_base = format!(r"Software\rustyfiles-dlg-half-test-{pid}");
        let classes = format!(r"{reg_base}\Classes");
        let _guard = Guard(dir.clone(), reg_base);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dll = dir.join(reg::DLL_NAME);
        std::fs::write(&dll, b"x").unwrap();
        let dll_s = dll.to_string_lossy().into_owned();

        assert!(!super::file_dialogs_switch_on(&classes));
        let k = windows_registry::CURRENT_USER
            .create(format!(r"{classes}\CLSID\{{DC1C5A9C-E88A-4dde-A5A1-60F82A20AEF7}}\InprocServer32"))
            .unwrap();
        k.set_string("", &dll_s).unwrap();
        assert!(reg::any_ours(&classes) && !reg::is_enabled(&classes));
        assert!(super::file_dialogs_switch_on(&classes), "half registration must stay on so Settings can turn it off");
        reg::disable(&classes).unwrap();
        assert!(!super::file_dialogs_switch_on(&classes));
    }

    #[test]
    fn uninstall_mark_blocks_only_older_processes_and_handles_backward_clock() {
        use super::blocked_by_uninstall_mark;
        assert!(!blocked_by_uninstall_mark(None, 1_000, 2_000));
        assert!(blocked_by_uninstall_mark(Some(2_000), 1_000, 2_000));
        assert!(blocked_by_uninstall_mark(Some(2_000), 2_000, 2_000));
        assert!(!blocked_by_uninstall_mark(Some(2_000), 2_001, 2_500));
        // Forward clock jump: older process stays blocked.
        assert!(blocked_by_uninstall_mark(Some(2_000), 1_000, 999_000));
        // Small backward drift within grace still blocks.
        assert!(blocked_by_uninstall_mark(Some(2_000), 1_000, 500));
        // Large backward jump past grace must not lock the user out forever.
        assert!(!blocked_by_uninstall_mark(Some(100_000), 1_000, 50_000));
    }

    #[test]
    fn uninstall_interleaved_with_staging_writer_cannot_be_undone_and_new_install_works() {
        use rf_win::dialog_reg as reg;
        use std::sync::mpsc;
        struct Guard(std::path::PathBuf, String);
        impl Drop for Guard {
            fn drop(&mut self) {
                let _ = windows_registry::CURRENT_USER.remove_tree(&self.1);
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let pid = std::process::id();
        let root = std::env::temp_dir().join(format!("rf-dlg-race-{pid}"));
        let reg_base = format!(r"Software\rustyfiles-dlg-race-test-{pid}");
        let classes = format!(r"{reg_base}\Classes");
        let _guard = Guard(root.clone(), reg_base);
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let dll = root.join(reg::DLL_NAME);
        std::fs::write(&dll, b"x").unwrap();
        let dll_s = dll.to_string_lossy().into_owned();

        // Interleaving A: writer (start=1000) holds `.lock` and pauses during staging; uninstall (t=2000) writes mark,
        // times out on lock, and removes any registration; writer resumes and must NOT register.
        let (staged_tx, staged_rx) = mpsc::channel();
        let (go_tx, go_rx) = mpsc::channel();
        let root_w = root.clone();
        let classes_w = classes.clone();
        let dll_w = dll_s.clone();
        let writer = std::thread::spawn(move || {
            let _lock = super::FileLock::take_with_tries(&root_w.join(".lock"), 1).unwrap();
            super::dialog_registration_in_classes_at(
                super::DialogReg::Enable,
                &root_w,
                &classes_w,
                1_000,
                || 2_100,
                |_| {
                    staged_tx.send(()).unwrap();
                    go_rx.recv().unwrap();
                    Some(dll_w)
                },
                reg::enable,
                reg::point_to,
            )
        });
        staged_rx.recv().unwrap();
        super::disable_file_dialogs_for_uninstall_in(&classes, &root, 2, 2_000, reg::disable).unwrap();
        go_tx.send(()).unwrap();
        assert!(writer.join().unwrap().is_err(), "pre-uninstall writer must fail after seeing uninstall mark");
        assert!(!reg::any_ours(&classes), "uninstall must not be undone by pre-uninstall writer");

        // Interleaving B: writer passes pre-write check, uninstall lands mid-write, post-write check takes registration back.
        let root_b = root.clone();
        let res_b = super::dialog_registration_in_classes_at(
            super::DialogReg::Enable,
            &root_b,
            &classes,
            1_000,
            || 2_200,
            |_| {
                let _ = std::fs::remove_file(root_b.join(super::UNINSTALL_MARK));
                Some(dll_s.clone())
            },
            |d, c| {
                reg::enable(d, c)?;
                super::write_uninstall_mark(&root_b, 2_000)?;
                Ok(())
            },
            reg::point_to,
        );
        assert!(res_b.is_err(), "post-write check must reject and roll back");
        assert!(!reg::any_ours(&classes), "post-write rollback must leave nothing registered");

        // Follow (point_to) pre-write skip honours the mark without writing.
        reg::enable(&dll_s, &classes).unwrap();
        let dll2 = root.join("v2").join(reg::DLL_NAME);
        std::fs::create_dir_all(dll2.parent().unwrap()).unwrap();
        std::fs::write(&dll2, b"v2").unwrap();
        let dll2_s = dll2.to_string_lossy().into_owned();
        let _ = std::fs::remove_file(root.join(super::UNINSTALL_MARK));
        let root_f = root.clone();
        let res_f = super::dialog_registration_in_classes_at(
            super::DialogReg::Follow,
            &root_f,
            &classes,
            1_000,
            || 2_300,
            |_| {
                super::write_uninstall_mark(&root_f, 2_000).unwrap();
                Some(dll2_s.clone())
            },
            reg::enable,
            reg::point_to,
        );
        assert!(!res_f.unwrap());
        assert_eq!(reg::registered_paths(&classes), vec![dll_s.clone(), dll_s.clone()], "pre-write Follow skip must not switch DLL");

        // Follow (point_to) post-write rollback removes our registration when uninstall lands during point_to.
        let _ = std::fs::remove_file(root.join(super::UNINSTALL_MARK));
        let root_fp = root.clone();
        let res_fp = super::dialog_registration_in_classes_at(
            super::DialogReg::Follow,
            &root_fp,
            &classes,
            1_000,
            || 2_400,
            |_| Some(dll2_s.clone()),
            reg::enable,
            |d, c| {
                let changed = reg::point_to(d, c);
                super::write_uninstall_mark(&root_fp, 2_000).unwrap();
                changed
            },
        );
        assert!(!res_fp.unwrap());
        assert!(!reg::any_ours(&classes), "post-write Follow rollback must remove our registration");

        // A process started after uninstall (start=2500 > mark=2000) may Follow and Install cleanly.
        reg::enable(&dll_s, &classes).unwrap();
        let res_f_post = super::dialog_registration_in_classes_at(
            super::DialogReg::Follow,
            &root,
            &classes,
            2_500,
            || 2_600,
            |_| Some(dll2_s.clone()),
            reg::enable,
            reg::point_to,
        );
        assert!(res_f_post.unwrap(), "a process started after uninstall may Follow");
        assert_eq!(reg::registered_paths(&classes), vec![dll2_s.clone(), dll2_s.clone()]);

        // Normal new install after uninstall (start=2500 > mark=2000) registers cleanly.
        reg::disable(&classes).unwrap();
        let res_new = super::dialog_registration_in_classes_at(
            super::DialogReg::Enable,
            &root,
            &classes,
            2_500,
            || 2_600,
            |_| Some(dll2_s.clone()),
            reg::enable,
            reg::point_to,
        );
        assert!(res_new.unwrap());
        assert!(reg::is_enabled(&classes), "post-uninstall install must register cleanly");
    }

    #[test]
    fn retry_while_locked_is_bounded_and_stops_when_resolved() {
        let mut calls = 0;
        let mut waits = 0;
        let out = super::retry_while_locked(
            5,
            || {
                calls += 1;
                if calls < 3 { super::DialogRegStatus::Locked } else { super::DialogRegStatus::Changed }
            },
            || waits += 1,
        );
        assert_eq!(out, super::DialogRegStatus::Changed);
        assert_eq!(calls, 3);
        assert_eq!(waits, 2);

        let mut always_calls = 0;
        let mut always_waits = 0;
        let out2 = super::retry_while_locked(
            5,
            || {
                always_calls += 1;
                super::DialogRegStatus::Locked
            },
            || always_waits += 1,
        );
        assert_eq!(out2, super::DialogRegStatus::Locked);
        assert_eq!(always_calls, 6);
        assert_eq!(always_waits, 5);

        let mut unchanged_waits = 0;
        let out3 = super::retry_while_locked(5, || super::DialogRegStatus::Unchanged, || unchanged_waits += 1);
        assert_eq!(out3, super::DialogRegStatus::Unchanged);
        assert_eq!(unchanged_waits, 0);
    }
}

/// Whether the Store edition has changed something in Windows that its uninstall would leave behind: the default file manager, the
/// Open/Save dialogs, Start with Windows, Explorer's auto-hide turned on by the Dock, or add-ons. What the launcher outside the package undoes (crates/rf-launcher/src/open.rs).
fn store_leaves_something() -> bool {
    let autohide = crate::settings::path().and_then(|p| p.parent().map(|d| d.join(rf_win::taskbar_autohide::NOTE_FILE))).is_some_and(|n| n.exists());
    rf_win::default_fm::is_enabled(rf_win::default_fm::CLASSES)
        || rf_win::dialog_reg::any_ours(rf_win::dialog_reg::CLASSES)
        || rf_win::dialogs::starts_with_windows()
        || autohide
        || crate::addons::root().is_some_and(|r| r.exists())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StageStep {
    DirCreated,
    SidecarWritten,
    PartWritten,
    DllRenamed,
}

/// This build's copy of the dialog DLL in its own immutable content-hashed folder under `root`, with `rustyfiles-exe.txt` beside it.
fn dialog_copy(root: &std::path::Path) -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    let src = exe.with_file_name(rf_win::dialog_reg::DLL_NAME);
    let exe_text = rf_win::package::launch_path(&exe).display().to_string();
    stage_dialog_dll_from(root, &src, embedded_dialog_dll(), &exe_text)
}

fn stage_dialog_dll_from(root: &std::path::Path, src: &std::path::Path, embedded: Option<&[u8]>, exe_text: &str) -> Option<String> {
    // Embedded bytes win whenever this build has them so an exe launched from Downloads cannot pick up a stale or planted DLL beside it.
    if let Some(bytes) = embedded {
        return stage_immutable_dialog_dll(root, bytes, exe_text, &|from, to| std::fs::rename(from, to), &mut |_| true);
    }
    if src.exists() {
        return stage_dialog_dll(root, src, exe_text);
    }
    None
}

fn stage_dialog_dll(root: &std::path::Path, src: &std::path::Path, exe_text: &str) -> Option<String> {
    let bytes = std::fs::read(src).ok()?;
    stage_immutable_dialog_dll(root, &bytes, exe_text, &|from, to| std::fs::rename(from, to), &mut |_| true)
}

fn bytes_sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    out
}

fn file_matches_bytes(path: &std::path::Path, bytes: &[u8]) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    meta.len() == bytes.len() as u64 && matches!(std::fs::read(path), Ok(existing) if existing == bytes)
}

fn write_file_synced(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut f = std::fs::File::create(path)?;
    f.write_all(bytes)?;
    f.sync_all()
}

fn write_exe_sidecar_atomic(
    dir: &std::path::Path,
    exe_text: &str,
    rename_fn: &dyn Fn(&std::path::Path, &std::path::Path) -> std::io::Result<()>,
) -> std::io::Result<()> {
    if !std::path::Path::new(exe_text).exists() {
        return Err(std::io::Error::new(std::io::ErrorKind::NotFound, format!("sidecar exe does not exist: {exe_text}")));
    }
    let sidecar = dir.join("rustyfiles-exe.txt");
    if std::fs::read_to_string(&sidecar).ok().as_deref() == Some(exe_text) {
        return Ok(());
    }
    let part = dir.join(format!("rustyfiles-exe.txt.{}.part", std::process::id()));
    write_file_synced(&part, exe_text.as_bytes())?;
    if !file_matches_bytes(&part, exe_text.as_bytes()) {
        let _ = std::fs::remove_file(&part);
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "sidecar verification failed"));
    }
    if let Err(e) = rename_fn(&part, &sidecar) {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    if std::fs::read_to_string(&sidecar).ok().as_deref() != Some(exe_text) {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "sidecar read-back mismatch"));
    }
    Ok(())
}

/// Stages `bytes` into an immutable content-hashed directory under `root`.
/// Never overwrites or moves an existing DLL (it may be registered or loaded).
/// `on_step` lets tests simulate a stop after each step and verify the registration invariant.
fn stage_immutable_dialog_dll(
    root: &std::path::Path,
    bytes: &[u8],
    exe_text: &str,
    rename_fn: &dyn Fn(&std::path::Path, &std::path::Path) -> std::io::Result<()>,
    on_step: &mut dyn FnMut(StageStep) -> bool,
) -> Option<String> {
    if !std::path::Path::new(exe_text).exists() {
        log::warn!("file dialogs: refusing to stage sidecar for missing exe {exe_text}");
        return None;
    }
    let hash = bytes_sha256_hex(bytes);
    let base = format!("{}-{}", env!("CARGO_PKG_VERSION"), &hash[..32]);
    for n in 0u32.. {
        let dir = if n == 0 { root.join(&base) } else { root.join(format!("{base}-{n}")) };
        let dst = dir.join(rf_win::dialog_reg::DLL_NAME);
        if dst.exists() {
            if file_matches_bytes(&dst, bytes) {
                if let Err(e) = write_exe_sidecar_atomic(&dir, exe_text, rename_fn) {
                    log::warn!("file dialogs: could not update sidecar in {}: {e}", dir.display());
                    return None;
                }
                return Some(dst.display().to_string());
            }
            // Content mismatch (corruption or collision): never overwrite a file that may be loaded; stage a fresh directory.
            log::warn!("file dialogs: existing copy at {} did not match expected bytes; staging a fresh copy", dst.display());
            continue;
        }
        std::fs::create_dir_all(&dir).ok()?;
        grant_app_packages(&dir);
        if !on_step(StageStep::DirCreated) {
            return None;
        }
        // Write the sidecar before the DLL becomes visible so a complete DLL always has a valid sidecar beside it.
        if let Err(e) = write_exe_sidecar_atomic(&dir, exe_text, rename_fn) {
            log::warn!("file dialogs: could not write sidecar in {}: {e}", dir.display());
            return None;
        }
        if !on_step(StageStep::SidecarWritten) {
            return None;
        }
        let part = dir.join(format!("{}.part", rf_win::dialog_reg::DLL_NAME));
        if write_file_synced(&part, bytes).is_err() || !file_matches_bytes(&part, bytes) {
            let _ = std::fs::remove_file(&part);
            return None;
        }
        if !on_step(StageStep::PartWritten) {
            return None;
        }
        if rename_fn(&part, &dst).is_err() || !file_matches_bytes(&dst, bytes) {
            let _ = std::fs::remove_file(&part);
            return None;
        }
        if !on_step(StageStep::DllRenamed) {
            return None;
        }
        return Some(dst.display().to_string());
    }
    None
}

/// A lock across processes: a file held open with no sharing. Waits up to three seconds for it, then returns an error so two
/// writers never race on the staging folder or COM registrations.
struct FileLock(#[allow(dead_code)] std::fs::File);

impl FileLock {
    fn take(path: &std::path::Path) -> anyhow::Result<FileLock> {
        Self::take_with_tries(path, 60)
    }

    #[cfg(windows)]
    fn take_with_tries(path: &std::path::Path, tries: usize) -> anyhow::Result<FileLock> {
        use std::os::windows::fs::OpenOptionsExt as _;
        let mut last_err = None;
        for attempt in 0..tries.max(1) {
            match std::fs::OpenOptions::new().create(true).truncate(false).write(true).share_mode(0).open(path) {
                Ok(f) => return Ok(FileLock(f)),
                Err(e) => last_err = Some(e),
            }
            if attempt + 1 < tries {
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
        match last_err {
            Some(e) if matches!(e.raw_os_error(), Some(32 | 33)) => {
                Err(anyhow::Error::new(LockBusy(format!("could not lock {}: {e}", path.display()))))
            }
            Some(e) => Err(anyhow::anyhow!("could not lock {}: {e}", path.display())),
            None => Err(anyhow::Error::new(LockBusy(format!("could not lock {}: timed out", path.display())))),
        }
    }

    #[cfg(not(windows))]
    fn take_with_tries(path: &std::path::Path, _tries: usize) -> anyhow::Result<FileLock> {
        let f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)
            .map_err(|e| anyhow::anyhow!("could not lock {}: {e}", path.display()))?;
        Ok(FileLock(f))
    }
}

/// Packaged apps' file pickers run in PickerHost.exe, which can only load the registered DLL if
/// app packages may read it; LocalAppData gives them no access, and the failed load makes the
/// picker fail (Snipping Tool crashed on Save as). Read and execute for ALL APPLICATION PACKAGES
/// and ALL RESTRICTED APPLICATION PACKAGES, inherited by the files copied in after.
#[cfg(windows)]
fn grant_app_packages(dir: &std::path::Path) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let _ = std::process::Command::new("icacls")
        .arg(dir)
        .args(["/grant", "*S-1-15-2-1:(OI)(CI)(RX)", "*S-1-15-2-2:(OI)(CI)(RX)"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status();
}

#[cfg(not(windows))]
fn grant_app_packages(_dir: &std::path::Path) {}

#[cfg(all(test, windows))]
mod grant_tests {
    #[test]
    fn app_packages_can_read_the_dialog_folder() {
        let dir = std::env::temp_dir().join(format!("rf-grant-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        super::grant_app_packages(&dir);
        let file = dir.join("rustyfiles_dialog.dll");
        std::fs::write(&file, b"x").unwrap();
        // the file copied in after inherits the grant; SDDL (SIDs, not localized names):
        // AC is ALL APPLICATION PACKAGES, S-1-15-2-2 ALL RESTRICTED APPLICATION PACKAGES
        let saved = std::env::temp_dir().join(format!("rf-grant-{}.acl", std::process::id()));
        std::process::Command::new("icacls").arg(&file).arg("/save").arg(&saved).output().unwrap();
        let raw = std::fs::read(&saved).unwrap();
        let words: Vec<u16> = raw.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        let sddl = String::from_utf16_lossy(&words);
        let _ = std::fs::remove_file(&saved);
        let _ = std::fs::remove_dir_all(&dir);
        assert!(sddl.contains("(A;ID;0x1200a9;;;AC)"), "{sddl}");
        assert!(sddl.contains("(A;ID;0x1200a9;;;S-1-15-2-2)"), "{sddl}");
    }
}

/// Opens a rustyfiles window. `start = None` restores the session (first window) or opens Home.
pub fn open_main_window(
    start: Option<Location>,
    ipc: Option<futures::channel::mpsc::UnboundedReceiver<String>>,
    bounds: Option<WindowBounds>,
    cx: &mut App,
) {
    open_main_window_made(start, ipc, bounds, cx);
}

/// [`open_main_window`], saying whether the window was made (a second launch waits for that answer: see `rf_win::handover`).
pub fn open_main_window_made(
    start: Option<Location>,
    ipc: Option<futures::channel::mpsc::UnboundedReceiver<String>>,
    bounds: Option<WindowBounds>,
    cx: &mut App,
) -> bool {
    let made = open_main_window_handle(start.into(), ipc, bounds.map(|b| (b, None)), cx).is_some();
    // (on Linux a window Wayland could not draw may be on its way through Xwayland: see `xwayland`)
    #[cfg(target_os = "linux")]
    let made = made || xwayland::switching();
    made
}

/// Opens a window that was open before a restart. False when it could not be made.
pub(crate) fn open_saved_window(saved: restart_windows::SavedWindow, cx: &mut App) -> bool {
    open_main_window_handle(workspace::WindowStart::Saved(saved), None, None, cx).is_some()
}

/// A new main window for a key the running program caught itself (Win+E while rustyfiles is the default file manager), brought to
/// the front.
///
/// A window opened like that is opened by a program that is NOT in front (it may be minimized, or behind another program), and
/// Windows then shows the window without giving it the keyboard: it opened behind what was in front, and Win+E seemed to do
/// nothing (issue 367: "when an instance is already open, pressing Win + E spawns an additional window without giving it focus").
/// A second process started by Explorer does not have this trouble: it hands its right to come forward to the first
/// (`rf_win::handover`). Here the window is taken to the front with the sequence the Dock's window switcher uses
/// (`rf_win::switcher::activate`): the plain call, then the thread-input route, and a flash of its taskbar button when Windows
/// still refuses. No key is sent.
pub fn open_main_window_in_front(start: Option<Location>, cx: &mut App) -> Option<rf_win::switcher::activate::Outcome> {
    open_main_window_in_front_at(start, None, cx)
}

/// [`open_main_window_in_front`] at explicit `bounds` (issue 658: "Open in New Window" from Save/Open
/// modals and workspace actions must transfer both Win32 foreground and GPUI focus to the new window).
pub fn open_main_window_in_front_at(
    start: Option<Location>,
    bounds: Option<WindowBounds>,
    cx: &mut App,
) -> Option<rf_win::switcher::activate::Outcome> {
    open_main_window_in_front_with_start(start.into(), bounds.map(|b| (b, None)), cx)
}

fn open_main_window_in_front_with_start(
    start: workspace::WindowStart,
    placement: Option<(WindowBounds, Option<DisplayId>)>,
    cx: &mut App,
) -> Option<rf_win::switcher::activate::Outcome> {
    let (handle, ws) = open_main_window_handle(start, None, placement, cx)?;
    let hwnd = handle.update(cx, |_, window, _| look::window::hwnd_of(window)).ok().filter(|h| *h != 0)?;
    let outcome = rf_win::switcher::activate::activate(&mut rf_win::switcher::activate::Win32Ops, hwnd);
    let _ = handle.update(cx, |_, window, _| {
        let ws = ws.clone();
        // Once the first frame draws (and any closing context-menu popup finishes destroying on the
        // next loop turn), ensure the new window keeps foreground if our app still owns it and focus
        // its active folder view so keyboard input works right away.
        window.on_next_frame(move |window, cx| {
            let hwnd = look::window::hwnd_of(window);
            if hwnd != 0 && !rf_win::window::is_foreground(hwnd) && rf_win::window::app_in_front() {
                rf_win::switcher::activate::activate(&mut rf_win::switcher::activate::Win32Ops, hwnd);
            }
            ws.update(cx, |ws, cx| ws.focus_active(window, cx));
        });
    });
    Some(outcome)
}

/// Starts main-process background services (Explorer window catch, Win+E keylayer, state pipe, Dock, organizer, Ferry)
/// once for the primary single-instance process. Idempotent: safe to call both at startup and when a `--pick` /
/// `--quick-search` primary process later opens a main window or stays in the notification area.
pub(crate) fn activate_main_services(cx: &mut App) {
    if !background::try_activate_main_services() {
        return;
    }
    let s = cx.global::<settings::Settings>().clone();
    log::info!("main services activated");
    if std::env::var_os("RUSTYFILES_CONFIG_DIR").is_none() || std::env::var_os("RUSTYFILES_STATE_API").is_some() {
        state_api::apply(s.state_api, cx);
    }
    #[cfg(all(windows, kimpor_dock_embedded))]
    kimpor_dock::start_if_wanted(cx);
    #[cfg(windows)]
    shell_guard::at_start(cx);
    // Enable Open / Save dialogs by default once the user has made Files the default file manager,
    // without touching another program's COM registration or overriding a manual opt-out.
    #[cfg(windows)]
    if can_auto_enable_file_dialogs() {
        cx.spawn(async move |cx| {
            cx.background_executor()
                .spawn(async {
                    auto_enable_file_dialogs_if_needed();
                })
                .await;
            let _ = cx.update(|cx| cx.refresh_windows());
        })
        .detach();
    }
    // Kimpor's Files leaves Win+E and Explorer to Windows (Kimpor's Dock handles the desktop shell).
    // the folder organizer's watchers (only if a rule runs by itself); not in helper processes
    organizer::init(cx);
    // Ferry (off until the user turns it on): only the main process listens
    ferry::init(cx);
}

fn open_main_window_handle(
    start: workspace::WindowStart,
    ipc: Option<futures::channel::mpsc::UnboundedReceiver<String>>,
    placement: Option<(WindowBounds, Option<DisplayId>)>,
    cx: &mut App,
) -> Option<(AnyWindowHandle, Entity<Workspace>)> {
    // (a window asked for meanwhile would open on no display server at all and draw nothing)
    #[cfg(target_os = "linux")]
    if xwayland::switching() {
        return None;
    }
    #[cfg(target_os = "linux")]
    let again = ipc.is_none().then(|| (start.clone(), placement.map(|(bounds, _)| bounds)));
    activate_main_services(cx);
    #[cfg(windows)]
    if !background::side_process() && !background::one_shot() {
        hyperdrive::apply(cx.global::<settings::Settings>().hyperdrive_enabled, cx);
    }
    // (a window coming up while none is open is a start for the star and coffee strips' count, also when no process started for it)
    if !workspace::any_main_window(cx) {
        installer::count_window_from_none(cx);
    }
    let (bounds, display_id) = match placement {
        Some(placement) => placement,
        None => {
            // (a window from before a restart goes back to its own place, also beside the ones that are back already)
            let own = match &start {
                workspace::WindowStart::Saved(w) => w.bounds.and_then(|b| saved_bounds(b, w.display.as_ref(), cx)),
                _ => None,
            };
            let placed = own.or_else(|| if workspace::any_main_window(cx) { like_open_window(cx) } else { restored_bounds(cx) });
            placed.unwrap_or_else(|| (WindowBounds::Windowed(on_primary(size(px(1280.), px(800.)), cx)), None))
        }
    };
    // The window is drawn while it is hidden and shown with its first picture: shown before it, it was a plain grey box for a moment. (Not
    // with the glass, whose engine needs a window that is shown: that one stays cloaked until its glass is there, see `Workspace`.)
    let drawn_first = cfg!(windows) && !crate::glass::forced() && crate::settings::backdrop_kind() != crate::settings::BackdropPref::Glass;
    let options = gpui::WindowOptions {
        window_bounds: Some(bounds),
        display_id,
        window_min_size: Some(size(px(MAIN_WINDOW_MIN_SIZE.0), px(MAIN_WINDOW_MIN_SIZE.1))),
        window_background: crate::theme::initial_window_material(false),
        show: !drawn_first,
        #[cfg(target_os = "linux")]
        app_id: Some(installer::window_app_id().into()),
        ..rf_ui::title_bar::window_options()
    };
    match rf_ui::root::open(options, cx, move |window, cx| cx.new(|cx| Workspace::new(start, ipc, window, cx))) {
        Ok((handle, ws)) => {
            if drawn_first {
                let _ = handle.update(cx, |_, window, _| window.activate_window());
            }
            // (the first main window after an update opens the "What's new" tab; a window of a picker or a side process never comes here)
            whats_new::offer(cx);
            app_icon::on_window_opened(cx);
            Some((handle, ws))
        }
        Err(e) => {
            log::error!("open window: {e:#}");
            rf_win::handover::trace("open window: failed");
            // Wayland without a Vulkan driver: the same window through Xwayland
            #[cfg(target_os = "linux")]
            if let Some((start, bounds)) = again {
                xwayland::open_on_x11(start, bounds, cx);
            }
            None
        }
    }
}

#[cfg(target_os = "windows")]
const MAIN_WINDOW_MIN_SIZE: (f32, f32) = (320., 240.);

#[cfg(not(target_os = "windows"))]
const MAIN_WINDOW_MIN_SIZE: (f32, f32) = (720., 420.);

#[cfg(all(test, target_os = "windows"))]
mod main_window_min_size_tests {
    use super::MAIN_WINDOW_MIN_SIZE;

    #[test]
    fn narrow_columns_and_half_height_zones_fit_at_both_monitor_scales() {
        let (minimum_width, minimum_height) = MAIN_WINDOW_MIN_SIZE;
        assert!(minimum_width <= 330.);
        for (width_px, height_px, dpi_scale) in [(3200., 1840., 2.), (1920., 980., 1.25)] {
            assert!(minimum_width * dpi_scale <= width_px / 4.);
            assert!(minimum_height * dpi_scale <= height_px / 2.);
        }
    }
}

/// What an end of the app has to wait for: running operations, and Open/Save pickers whose window is not up yet. The user's own
/// "Exit" does not wait for those: such a window would come up after it and keep the app. Pure.
fn work_before_quit(operations: usize, pickers_loading: usize, user_quits: bool) -> usize {
    operations + if user_quits { 0 } else { pickers_loading }
}

/// Quits now, or once running copy/move/delete operations finish (closing the window must not
/// cut a copy in half). A window opened meanwhile (second launch) cancels the quit.
pub(crate) fn quit_when_idle(cx: &mut App) {
    // (an app or file the quick search is still starting counts as running work)
    let running = |cx: &App| {
        let operations = cx.try_global::<status_center::OpsGlobal>().map_or(0, |g| g.0.read(cx).running()) + quick_search::launching();
        work_before_quit(operations, picker::loading(), background::quitting())
    };
    if running(cx) == 0 {
        save_and_quit(cx);
        return;
    }
    cx.spawn(async move |cx| loop {
        cx.background_executor().timer(std::time::Duration::from_millis(500)).await;
        let done = cx.update(|cx| {
            if workspace::any_main_window(cx) {
                return Some(false);
            }
            (running(cx) == 0).then_some(true)
        });
        match done {
            Some(true) => {
                cx.update(save_and_quit);
                break;
            }
            Some(false) => break,
            None => {}
        }
    })
    .detach();
}

/// The session/placement save on window close runs on a helper thread; write once more here,
/// synchronously, so quitting cannot cut it off (a small file, only at exit).
fn save_and_quit(cx: &mut App) {
    #[cfg(windows)]
    if hyperdrive::mount::defer(hyperdrive::mount::End::Idle, cx) { return; }
    // The quit and a second launch's request meet here (GitHub issue 15): a request that was taken and is not acted on yet stops the
    // quit (it opens a window, and that keeps the process); once the quit goes ahead, requests are refused with `leaving` and the
    // second launch shows its folder itself. Without this a folder opened while the app was quitting was forwarded to a process
    // that closed the window it opened, or that never looked at it.
    if !rf_win::handover::GATE.try_leave() {
        rf_win::handover::trace("quit: held back, a request is in flight");
        return;
    }
    rf_win::handover::trace("quit: leaving, requests are refused from now on");
    // Windows that never went through `on_window_should_close` (restart, `quit_all`, a quit deferred by
    // `quit_when_idle`) are still on screen for the settings save and the indexer's shutdown below
    // (up to 2 s on this thread). Hide them now, after the gate: a held-back quit must not hide a
    // window it is keeping (issue 3699).
    workspace::hide_all_windows(cx);
    cx.global::<settings::Settings>().clone().save();
    // the search index keeps its place in the change journal (or its changes): the next start
    // then catches up instead of walking the drives; bounded, quitting must not hang on it
    let (tx, rx) = std::sync::mpsc::channel();
    // DirectLook leaves with rustyfiles unless it has work of its own (issue 440: it stayed, idle, holding 200 MB)
    let look_leaves = !background::one_shot() && !look::config::LookSettings::load().stays_alone();
    std::thread::spawn(move || {
        if look_leaves {
            rf_win::single_instance::send_to(&look::ipc::app_name(), &look::ipc::Msg::Quit.encode());
        }
        rf_win::indexer::stop();
        let _ = tx.send(());
    });
    // (kept on the UI thread and before the process ends on purpose: the index must be at rest when the next process opens it, and
    // a launch meanwhile is told `leaving` and waits for the mutex; the trace gives the real time of this wait)
    let stopped = rx.recv_timeout(std::time::Duration::from_secs(2)).is_ok();
    rf_win::handover::trace(&format!("quit: index stopped {}, ending", if stopped { "in time" } else { "late (2 s limit)" }));
    cx.quit();
}

/// After an eject that failed: what rustyfiles' own processes hold open on the drive, into the log (`rf_win::holders`, issue 622:
/// "the drive is in use" through three versions, with nothing saying by what). On a thread of its own, so that neither the
/// interface nor the eject waits for it.
pub(crate) fn log_drive_holders(letter: char) {
    let _ = std::thread::Builder::new().name("drive-holders".into()).spawn(move || {
        let held = rf_win::holders::own_handles_on(letter);
        if held.is_empty() {
            log::warn!("{letter}: none of rustyfiles' own processes holds a file open on it: another program does");
        }
        for line in held {
            log::warn!("{letter}: held open by {line}");
        }
    });
}

/// The variable a restarted rustyfiles is started with: the process id of the one that is ending (see [`restart`]).
const AFTER_EXIT_ENV: &str = "RUSTYFILES_AFTER_EXIT";

/// Restarts rustyfiles: DirectLook and the dock are asked to stop, a new rustyfiles is started that waits for this one to end, and
/// this one quits the usual way (settings and session written). The new one opens the windows that were open and brings the dock and
/// DirectLook back as the settings say. WHY (after a morning where the dock came up empty): there was no way to start everything afresh short of ending the processes by
/// hand. Ctrl+Alt+Shift+R and the command palette.
pub(crate) fn restart(cx: &mut App) {
    #[cfg(windows)]
    if hyperdrive::mount::defer(hyperdrive::mount::End::Restart, cx) { return; }
    let Ok(me) = std::env::current_exe() else { return };
    let pid = std::process::id().to_string();
    std::thread::spawn(move || {
        rf_win::single_instance::send_to(&look::ipc::app_name(), &look::ipc::Msg::Quit.encode());
        dock::control::stop_for_update();
        // (no folder: the new process opens the last session; its working directory is never the installation folder)
        let dir = std::env::temp_dir();
        if let Err(e) = std::process::Command::new(&me).env(AFTER_EXIT_ENV, &pid).current_dir(dir).spawn() {
            log::warn!("restart: the new rustyfiles did not start: {e}");
        }
    });
    // (give the stops their moment, then quit; the new process waits for this one to be gone)
    cx.spawn(async move |cx| {
        cx.background_executor().timer(std::time::Duration::from_millis(600)).await;
        cx.update(|cx| {
            rf_win::handover::GATE.leave_now();
            workspace::save_all_sessions(cx);
            restart_windows::remember(cx);
            save_and_quit(cx)
        });
    })
    .detach();
}

/// A restarted rustyfiles: waits (up to ten seconds) for the one that started it to end, so that it does not hand its start to
/// that one as a second launch does.
fn wait_for_the_old_one() {
    let Some(pid) = std::env::var(AFTER_EXIT_ENV).ok().and_then(|p| p.trim().parse::<u32>().ok()) else { return };
    // (not inherited by what this process starts)
    unsafe { std::env::remove_var(AFTER_EXIT_ENV) };
    #[cfg(windows)]
    {
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject};
        // SAFETY: a handle to wait on, closed right after
        unsafe {
            if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
                let _ = WaitForSingleObject(h, 10_000);
                let _ = windows::Win32::Foundation::CloseHandle(h);
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = pid;
        std::thread::sleep(std::time::Duration::from_millis(400));
    }
}

/// What an argument list asks for when it is nothing but one folder written in full (`D:\Photos`, `\\nas\share`): the text a running
/// instance is sent for it. Anything else (options, Explorer's `/select,`, shell names, several folders, a relative path) is
/// `None`, and the whole start-up decides. Pure.
fn plain_folder_launch(args: &[String]) -> Option<String> {
    let [arg] = args else { return None };
    let path = arg.trim().trim_matches('"');
    let b = path.as_bytes();
    let in_full = (b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')) || path.starts_with(r"\\");
    // (`\\?\` and `\\.\` name devices and namespaces, not folders to open from here)
    let device = path.starts_with(r"\\?\") || path.starts_with(r"\\.\");
    (in_full && !device).then(|| path.to_string())
}

/// Whether a plain folder launch is handed to the running instance before the rest of the start-up: the settings, logging, the
/// registry upkeep and the other things this process would do only to end a moment later. Not when a copy is started for a test
/// (`RUSTYFILES_MULTI_INSTANCE`), when rustyfiles is the default file manager (the shell then names a file to select a moment after
/// the folder, and this process waits for that: see `shell_select` in `main`), or when the path is a file (it goes to Explorer or
/// opens as an archive: the full start-up decides). A path that did not answer in time counts as a folder, as it does there. Pure.
fn hands_over_early(multi_instance: bool, default_file_manager: bool, is_dir: Option<bool>) -> bool {
    !multi_instance && !default_file_manager && is_dir != Some(false)
}

/// The early hand-over of a launch that is one plain folder: true when the running instance has it and this process is done. False
/// leaves everything to the rest of `main`, which asks again in the same way (nobody ran: this process becomes the first instance
/// there, with its guard).
fn early_handover() -> bool {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(message) = plain_folder_launch(&args) else { return false };
    let multi = std::env::var_os("RUSTYFILES_MULTI_INSTANCE").is_some();
    let default_file_manager = !multi && rf_win::default_fm::is_enabled(rf_win::default_fm::CLASSES);
    let is_dir = if multi || default_file_manager { None } else { is_dir_bounded(PathBuf::from(&message), std::time::Duration::from_secs(2)) };
    if !hands_over_early(multi, default_file_manager, is_dir) {
        return false;
    }
    // (a running copy that cannot be reached from here is dealt with where it always was)
    if rf_win::single_instance::runs_elevated_elsewhere(&rf_win::single_instance::instance_name()) {
        return false;
    }
    matches!(rf_win::handover::acquire(&message), rf_win::single_instance::Role::Forwarded)
}

#[cfg(test)]
mod early_handover_tests {
    use super::{hands_over_early, plain_folder_launch};

    fn one(a: &str) -> Vec<String> {
        vec![a.to_string()]
    }

    #[test]
    fn only_one_folder_in_full_is_a_plain_launch() {
        assert_eq!(plain_folder_launch(&one(r"D:\Photos")).as_deref(), Some(r"D:\Photos"));
        assert_eq!(plain_folder_launch(&one(r#""D:\My Photos\""#)).as_deref(), Some(r"D:\My Photos\"));
        assert_eq!(plain_folder_launch(&one("E:/")).as_deref(), Some("E:/"));
        assert_eq!(plain_folder_launch(&one(r"\\nas\share")).as_deref(), Some(r"\\nas\share"));
    }

    #[test]
    fn everything_else_goes_the_long_way() {
        for a in [
            "",
            "Photos",
            r"..\Photos",
            "--new-window",
            "--background",
            "--pick",
            r"/select,D:\a.txt",
            r"-select,D:\a.txt",
            "shell:Downloads",
            "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}",
            "ftp://host/dir",
            r"search-ms:query=a&crumb=location:D:\x",
            r"\\?\D:\x",
            r"\\.\pipe\x",
            "D:",
            "D:x",
        ] {
            assert_eq!(plain_folder_launch(&one(a)), None, "{a:?}");
        }
        assert_eq!(plain_folder_launch(&[]), None);
        assert_eq!(plain_folder_launch(&[r"D:\a".to_string(), r"D:\b".to_string()]), None, "two folders are two tabs: the full start-up opens the rest");
        assert_eq!(plain_folder_launch(&[r"D:\a".to_string(), "--new-window".to_string()]), None);
    }

    #[test]
    fn the_early_hand_over_leaves_the_special_launches_alone() {
        assert!(hands_over_early(false, false, Some(true)));
        // a share that did not answer in time is a folder, as in the full start-up
        assert!(hands_over_early(false, false, None));
        // a file: Explorer or the archive view decides
        assert!(!hands_over_early(false, false, Some(false)));
        // a copy started for a test never hands over
        assert!(!hands_over_early(true, false, Some(true)));
        // the shell names the file to select a moment after the folder: this process has to stay for it
        assert!(!hands_over_early(false, true, Some(true)));
    }
}

/// Whether a non-elevated launch beside an already running elevated instance should open a
/// one-shot window instead of showing the "already running as administrator" dialog (issue 2591).
///
/// True only for interactive launches that carry an explicit target (a folder, `--select`, shell
/// location, etc.) — e.g. Steam's "Browse local files" or `Folder\shell\open`. Empty launches
/// (opening the app shortcut without a path) and windowless starts (`--background`, `--no-window`)
/// keep the #1732 behavior.
fn elevated_handoff_opens_one_shot(message: &str, background_start: bool, no_window: bool) -> bool {
    !background_start && !no_window && !message.trim().is_empty()
}

#[cfg(test)]
mod elevated_handoff_tests {
    use super::elevated_handoff_opens_one_shot;

    #[test]
    fn opens_one_shot_for_explicit_targets_only() {
        assert!(!elevated_handoff_opens_one_shot("", false, false), "empty shortcut launch keeps #1732 dialog");
        assert!(!elevated_handoff_opens_one_shot("   ", false, false), "whitespace-only message is empty");
        assert!(elevated_handoff_opens_one_shot(r"C:\Program Files (x86)\Steam\steamapps\common\Game", false, false), "folder launch opens one-shot window");
        assert!(elevated_handoff_opens_one_shot(&format!("{}{}", crate::workspace::SELECT_PREFIX, r"C:\work\a.txt"), false, false), "--select opens one-shot window");
        assert!(!elevated_handoff_opens_one_shot(crate::search_pipe::START_MSG, true, false), "background start never opens a window");
        assert!(!elevated_handoff_opens_one_shot(crate::search_pipe::START_MSG, false, true), "--no-window never opens a window");
    }
}

/// The file a command line asks to be shown selected: Explorer's `/select,<file>` (or `-select,`, and `/select, <file>` with the path as
/// the next argument), or `--select <file>` / `--select=<file>` (issue 848). Quotes and spaces around the path are dropped.
/// Decodes a `file://` URI (as passed by desktop `%U` launchers, `xdg-open`, and browsers on Linux)
/// into a local filesystem path; non-`file://` arguments are returned unchanged.
fn decode_file_uri_arg(s: &str) -> String {
    let Some(rest) = s.get(..7).filter(|p| p.eq_ignore_ascii_case("file://")).map(|_| &s[7..]) else {
        return s.to_string();
    };
    let path_part = if rest.starts_with('/') {
        rest
    } else if rest.get(..10).is_some_and(|p| p.eq_ignore_ascii_case("localhost/")) {
        &rest[9..]
    } else {
        return s.to_string();
    };
    let bytes = path_part.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = ((bytes[i + 1] as char).to_digit(16), (bytes[i + 2] as char).to_digit(16)) {
                out.push(((hi << 4) | lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Strips Explorer's `/e` / `/e,` switch so `/e,<folder>`, `/e, <folder>`, and `/e,/select,<file>` open in Files.
fn explorer_e_arg(args: &[String]) -> Option<Vec<String>> {
    let first = args.first()?;
    let lower = first.to_ascii_lowercase();
    if lower == "/e" || lower == "/e," || lower == "-e" || lower == "-e," {
        return Some(args[1..].to_vec());
    }
    if lower.starts_with("/e,") || lower.starts_with("-e,") {
        let rest = first[3..].trim().trim_matches('"').to_string();
        let mut out = Vec::with_capacity(args.len());
        if !rest.is_empty() {
            out.push(rest);
        }
        out.extend(args[1..].iter().cloned());
        return Some(out);
    }
    None
}

fn select_arg(args: &[String]) -> Option<String> {
    let clean = |s: &str| Some(decode_file_uri_arg(s.trim().trim_matches('"'))).filter(|s| !s.is_empty());
    let first = args.first()?;
    let lower = first.to_ascii_lowercase();
    if lower == "--select" {
        return args.get(1).and_then(|p| clean(p));
    }
    if lower.starts_with("--select=") {
        return clean(&first["--select=".len()..]);
    }
    let all = args.join(" ");
    let lower = all.to_ascii_lowercase();
    (lower.starts_with("/select,") || lower.starts_with("-select,")).then(|| clean(&all[8..])).flatten()
}

/// The window layer the program is built with is rf-gpui, our fork of the official GPUI, and only it.
///
/// WHY. Every gpui crate is taken from the fork through `[patch.crates-io]`, and a patch only applies while its version is the one
/// the dependency graph asks for. An update that pulls in a newer gpui can leave the patch unused:
/// cargo only warns, builds the registry's layer, and everything the fork adds (drawing on demand, the drag and drop effects, the
/// hybrid renderer and the fast start) is gone without an error. That happened in a sibling project (rustyeq, 2026-12-04: a
/// minimized window repainted for every screen refresh). The patch is in the root Cargo.toml; this test is the lock on it.
#[cfg(test)]
mod fork_tests {
    #[test]
    fn the_lock_file_has_one_window_layer_and_it_is_our_fork() {
        let lock = include_str!("../../../Cargo.lock");
        for name in ["gpui", "gpui_platform", "gpui_platform_windows", "gpui_renderer_d3d11"] {
            let mut sources = Vec::new();
            let mut lines = lock.lines();
            while let Some(line) = lines.next() {
                if line.trim() == format!("name = \"{name}\"") {
                    // (name, version, then the source; a path patch has no source line)
                    let source = lines.by_ref().take(2).find(|l| l.starts_with("source = ")).unwrap_or("source = (a local path)");
                    sources.push(source.to_string());
                }
            }
            assert_eq!(sources.len(), 1, "exactly one {name} in Cargo.lock: {sources:?}");
            assert!(!sources[0].contains("registry+"), "{name} comes from the registry, the fork's patch is not applied: {}", sources[0]);
        }
    }
}

#[cfg(test)]
mod select_arg_tests {
    fn sel(args: &[&str]) -> Option<String> {
        let raw: Vec<String> = args.iter().map(|a| a.to_string()).collect();
        let norm = super::explorer_e_arg(&raw).unwrap_or(raw);
        super::select_arg(&norm)
    }

    #[test]
    fn explorers_select_and_the_dashed_form_name_the_same_file() {
        let want = Some(r"C:\work\a b.txt".to_string());
        assert_eq!(sel(&[r"/select,C:\work\a b.txt"]), want);
        assert_eq!(sel(&[r#"/select,"C:\work\a b.txt""#]), want, "quoted");
        assert_eq!(sel(&["/select,", r"C:\work\a b.txt"]), want, "the path as the next argument");
        assert_eq!(sel(&[r"-SELECT,C:\work\a b.txt"]), want);
        assert_eq!(sel(&["--select", r"C:\work\a b.txt"]), want, "issue 848");
        assert_eq!(sel(&["--SELECT", r#""C:\work\a b.txt""#]), want);
        assert_eq!(sel(&[r"--select=C:\work\a b.txt"]), want);
        assert_eq!(sel(&["--select"]), None, "no path");
        assert_eq!(sel(&[r"C:\work"]), None, "a folder alone is not a selection");
        assert_eq!(sel(&[]), None);
        // Normalized once via explorer_e_arg before calling select_arg.
        assert_eq!(sel(&[r"/e,/select,C:\work\a b.txt"]), want);
        assert_eq!(sel(&["/e,", r"/select,C:\work\a b.txt"]), want);
        // select_arg itself does not strip /e a second time.
        assert_eq!(super::select_arg(&["/e,".to_string(), r"/select,C:\work\a b.txt".to_string()]), None);
        assert_eq!(
            super::explorer_e_arg(&[r"/e,C:\work".to_string()]),
            Some(vec![r"C:\work".to_string()])
        );
        assert_eq!(
            super::explorer_e_arg(&["/e,".to_string(), r"C:\work".to_string()]),
            Some(vec![r"C:\work".to_string()])
        );
    }
}

/// `Path::is_dir` with a time limit (it can block for the SMB timeout on an offline share).
pub(crate) fn is_dir_bounded(p: PathBuf, limit: std::time::Duration) -> Option<bool> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(p.is_dir());
    });
    rx.recv_timeout(limit).ok()
}

/// Paths checked for being folders side by side, against one deadline: shares that do not answer cost the limit once, not each.
struct FolderChecks {
    deadline: std::time::Instant,
    checks: Vec<(String, std::sync::mpsc::Receiver<bool>)>,
}

impl FolderChecks {
    fn start(paths: Vec<String>, limit: std::time::Duration) -> Self {
        Self::start_with(paths, limit, std::path::Path::is_dir)
    }

    fn start_with(paths: Vec<String>, limit: std::time::Duration, is_dir: fn(&std::path::Path) -> bool) -> Self {
        let deadline = std::time::Instant::now() + limit;
        let checks = paths
            .into_iter()
            .map(|p| {
                let (tx, rx) = std::sync::mpsc::channel();
                let path = PathBuf::from(&p);
                std::thread::spawn(move || {
                    let _ = tx.send(is_dir(&path));
                });
                (p, rx)
            })
            .collect();
        Self { deadline, checks }
    }

    /// The folders in the order given, each once the paths before it are known; no answer by the deadline counts as no folder.
    fn each_folder(self, mut found: impl FnMut(String)) {
        for (path, rx) in self.checks {
            if rx.recv_timeout(self.deadline.saturating_duration_since(std::time::Instant::now())) == Ok(true) {
                found(path);
            }
        }
    }
}

#[cfg(test)]
mod folder_checks_tests {
    use super::FolderChecks;
    use std::time::{Duration, Instant};

    /// "slow…" paths answer after 10 s, as a share whose server is gone does; "…dir" ones are folders.
    fn fake_is_dir(p: &std::path::Path) -> bool {
        let name = p.to_string_lossy();
        if name.starts_with("slow") {
            std::thread::sleep(Duration::from_secs(10));
        }
        name.ends_with("dir")
    }

    #[test]
    fn folders_come_in_order_and_shares_that_do_not_answer_cost_the_limit_once() {
        let begun = Instant::now();
        let mut found = Vec::new();
        let paths = ["a-dir", "slow1-dir", "b-file", "slow2-dir", "slow3-dir", "c-dir"].map(String::from).to_vec();
        FolderChecks::start_with(paths, Duration::from_secs(1), fake_is_dir).each_folder(|p| found.push(p));
        assert_eq!(found, ["a-dir", "c-dir"]);
        // one after the other, the three that do not answer would take three times the limit
        assert!(begun.elapsed() < Duration::from_secs(2), "{:?}", begun.elapsed());
    }
}

/// A shell namespace argument resolved to a folder we list ourselves that is not on the file
/// system (see `rf_win::shellfolder::browsable`), within `limit`.
fn shell_place_bounded(arg: &str, limit: std::time::Duration) -> Option<rf_win::shellfolder::Place> {
    let (tx, rx) = std::sync::mpsc::channel();
    let arg = arg.to_string();
    std::thread::spawn(move || {
        let _ = tx.send(rf_win::shellfolder::browsable(&arg));
    });
    rx.recv_timeout(limit).ok().flatten().filter(|p| p.fs_path.is_none())
}

/// The last thing a process of rustyfiles does, after [`main`] has returned and what it held is dropped, and before the `exit` of an
/// update: one that has drawn a PDF page (DirectLook, the converter) ends here, see `rf_win::look::pdf::end_process_after_use`. Any
/// other goes on to its usual end.
pub fn end_after_pdf(code: i32) {
    rf_win::look::pdf::end_process_after_use(code);
}

/// rustyfiles'ın girişi.
/// Start-up timing (`RUSTYFILES_TRACE_START=1`, logged at info): milliseconds since the process
/// was created, at the steps before the first window.
pub(crate) fn start_mark(step: &str) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *ON.get_or_init(|| std::env::var_os("RUSTYFILES_TRACE_START").is_some()) {
        eprintln!("start: {step} at {} ms", rf_win::process_age_ms());
    }
}

fn run_ui(interface: rf_ui::Interface, launch: impl FnOnce(&mut App) + 'static) {
    gpui_platform::application().with_assets(rf_ui::IconAssets).run(move |cx| {
        // (the shell's launches go off this thread: see rf_win::shell::off_ui)
        rf_win::shell::mark_ui_thread();
        start_mark("app running");
        settings::follow_system_motion(cx);
        rf_ui::init(cx, interface);
        launch(cx);
    });
}

pub fn main() {
    // (a Dock started in a process group of its own passed "Ctrl+C off" on to every cmd it opened, issue 3318)
    #[cfg(windows)]
    rf_win::shell_switch::allow_ctrl_c();
    // Only the Dock's fixed switch takes this value. Remove it before starting any other process.
    #[cfg(windows)]
    let island_select = if std::env::args().nth(1).as_deref() == Some(dock::hyperisland::open::SELECT_ARG) {
        let Ok(file) = std::env::var(dock::hyperisland::open::SELECT_ENV) else { return };
        unsafe { std::env::remove_var(dock::hyperisland::open::SELECT_ENV) };
        let path = std::path::Path::new(&file);
        if !path.is_absolute() || file.chars().any(char::is_control) { return }
        let Some((parent, name)) = workspace::selection_for(path) else { return };
        Some((file, parent, name))
    } else {
        None
    };
    // `--directlook ...`: DirectLook, the preview, which runs in this program since it stopped being a copy of it of its own (63 MB
    // of the Setup). Before everything else: it is a program of its own with its own start-up (look::app::main).
    if std::env::args().nth(1).as_deref() == Some(look::app::DISPATCH_ARG) {
        look::app::main();
        return;
    }
    // `--delete-shared-desktop <path>...`: the elevated copy that deletes items of the Public Desktop after Windows' administrator
    // prompt, and nothing else: before the wait for an older copy and every other start-up step (see rf_win::desktop::shared_delete)
    if std::env::args().nth(1).as_deref() == Some(rf_win::desktop::shared_delete::ARG) {
        let rest: Vec<String> = std::env::args().skip(2).collect();
        std::process::exit(rf_win::desktop::shared_delete::helper_main(&rest));
    }
    start_mark("main");
    shell::timing::mark("main");
    wait_for_the_old_one();
    // Not in the installation folder: the updater renames it, and Windows refuses while it is a working directory of this process
    // or of anything this process starts (`rf_win::ownfolder`). Before everything else, so that every child inherits the way out.
    rf_win::ownfolder::leave();
    // `--open-with-folder <file> <property> <1|0>`: a file opened in a packaged app with its folder, from a process that ends at once
    // (see rf_win::neighbours::launch)
    if std::env::args().nth(1).as_deref() == Some(rf_win::neighbours::ARG) {
        std::process::exit(rf_win::neighbours::helper_main());
    }
    // `--ime-settings <text service> <language> <profile>`: an IME's own settings, asked of the IME in a process that ends with them,
    // from the dock's menu on the input language (see rf_win::inputlang::settings_helper_main)
    if std::env::args().nth(1).as_deref() == Some(rf_win::inputlang::SETTINGS_ARG) {
        let rest: Vec<String> = std::env::args().skip(2).collect();
        std::process::exit(rf_win::inputlang::settings_helper_main(&rest));
    }
    // `--thumb-helper`: the process that decodes video thumbnails for the file manager, nothing else (see video_thumb): no window, no
    // settings, no logging; it talks on stdin and stdout and ends with them
    if video_thumb_helper::is_arg(std::env::args().nth(1).as_deref()) {
        std::process::exit(video_thumb_helper::run());
    }
    // `--audio-helper <file> ...`: one audio file converted in a process of its own, nothing else (see convert_audio)
    if convert_audio::is_arg(std::env::args().nth(1).as_deref()) {
        let rest: Vec<String> = std::env::args().skip(2).collect();
        std::process::exit(convert_audio::run(&rest));
    }
    // `--convert-video-helper <source> <new file> ...`: the process that converts one video with Windows' Media Foundation, nothing
    // else (see convert_video): no window, no settings, no logging; it answers on stdout and ends with the file
    if convert_video_helper::is_arg(std::env::args().nth(1).as_deref()) {
        let rest: Vec<String> = std::env::args().skip(2).collect();
        std::process::exit(convert_video_helper::run(&rest));
    }
    // `--cursor-blur`: the pointer motion blur's helper, nothing else (see cursor_blur): no settings, no logging, a window of its own
    // that clicks fall through; it reads its settings on stdin and ends with it
    if cursor_blur::is_arg(std::env::args().nth(1).as_deref()) {
        std::process::exit(cursor_blur::run());
    }
    // `--state`: the running rustyfiles' open folders and selection as JSON, when the user has allowed it (issue 690; see state_api)
    if std::env::args().nth(1).as_deref() == Some("--state") {
        std::process::exit(state_api::cli_main());
    }
    // `convert <files...> --to <format>`: the converter from a terminal or a script, no window (see convert_cli)
    if std::env::args().nth(1).as_deref() == Some(convert_cli::ARG) {
        let rest: Vec<String> = std::env::args().skip(2).collect();
        std::process::exit(convert_cli::run(&rest));
    }
    if std::env::args().nth(1).as_deref() == Some(convert_cli::HEIF_WORKER_ARG) {
        let rest: Vec<_> = std::env::args_os().skip(2).collect();
        std::process::exit(convert_cli::run_heif_worker(&rest));
    }
    // `--table-helper <file> <format>`: one table file converted in a process of its own, nothing else (see convert_table)
    if convert_table::is_arg(std::env::args().nth(1).as_deref()) {
        let rest: Vec<String> = std::env::args().skip(2).collect();
        std::process::exit(convert_table::run(&rest));
    }
    // `--shell-probe`: what the shell host finds, windowless and read-only, before anything else is done (see shell::probe)
    if std::env::args().nth(1).as_deref() == Some(shell::probe::ARG) {
        std::process::exit(shell::probe::run());
    }
    // Velopack (installer / updater): first, it may run an install hook and exit
    installer::startup();
    // A folder opened while rustyfiles already runs: handed over before anything else of the start is done (see `early_handover`)
    if early_handover() {
        return;
    }
    // the id Velopack gives the Start menu / taskbar shortcuts: a pin survives updates
    rf_win::window::set_app_id(installer::window_app_id());
    install_panic_log();
    // (before any shell code is loaded: see the module)
    rf_win::fp_guard::install();
    rf_win::shell::suppress_critical_error_dialogs();
    // before any shell icon/thumbnail work: see keep_gdiplus_alive (loader-lock deadlock)
    rf_win::thumbs::keep_gdiplus_alive();
    // Logs go to stderr and to rustyfiles.log in the settings folder; override the level with
    // RUST_LOG, or with log-filter.txt in the settings folder (`logfile::filter_override`: the shell host the guard starts gets no
    // RUST_LOG of ours). The hybrid renderer (gpui_platform_windows and gpui_renderer_d3d11 in the new fork, gpui_windows before) logs its GPU/CPU switches at info level.
    let filter = std::env::var("RUST_LOG").ok().filter(|f| !f.trim().is_empty()).or_else(logfile::filter_override).unwrap_or_else(|| "warn,gpui_windows=info,gpui_platform_windows=info,gpui_renderer_d3d11=info,rustyfiles::start=info".to_string());
    env_logger::Builder::new()
        .parse_filters(&filter)
        .target(env_logger::Target::Pipe(Box::new(logfile::Tee::new())))
        .format_timestamp_millis()
        .init();
    start_mark("logging");
    // programs started from here get the variables as the user last set them (issue 3818)
    #[cfg(windows)]
    rf_win::userenv::follow();
    // before any desktop of ours runs: Explorer's icons left hidden by a dock that was killed are shown again (issue 2782)
    shell::cover::recover_explorer_icons();
    // `rustyfiles --shell-restart [--log=<filter>|--log=off]`: the running shell host (or dock) ends and starts again, the guard does not
    // count it as a crash; with `--log` the new one logs with that filter (kept in log-filter.txt until `--log=off`)
    if std::env::args().nth(1).as_deref() == Some("--shell-restart") {
        std::process::exit(shell_restart_cli(std::env::args().skip(2).collect()));
    }
    // a copy of this exe showing the update window while the installed one is replaced
    if std::env::args().nth(1).as_deref() == Some(update_splash::ARG) {
        update_splash::run();
        return;
    }
    // started by the shell guard on fallback to finish a half-done start-up list: no window, no Dock, no tray
    #[cfg(windows)]
    if std::env::args().nth(1).as_deref() == Some(shell::startup::FINISH_ARG) {
        shell::startup::finish_startup_only();
        return;
    }
    // The start at sign-in: the dock first, before anything of the app's own is prepared (see `dock::control::start_early`). One
    // line in the log says how long after Explorer this process came, so that a slow sign-in can be read from the log afterwards.
    // Not for a test copy that runs beside the real app.
    if std::env::args().nth(1).as_deref() == Some(background::START_ARG) && std::env::var_os("RUSTYFILES_MULTI_INSTANCE").is_none() {
        let age = rf_win::process_age_ms();
        // (the Windows 11 look only: Kimpor's Dock has a start of its own at sign-in)
        let mut s = settings::Settings::load();
        s.follow_dock_look();
        let started = dock::control::start_early(&s);
        let after_explorer = rf_win::explorer_age_ms().map(|e| e.saturating_sub(rf_win::process_age_ms()));
        log::info!(
            target: "rustyfiles::start",
            "sign-in start: this process was created {} after Explorer's and reached this line {age} ms later; the dock was {} at {} ms",
            after_explorer.map_or("an unknown time".to_string(), |ms| format!("{ms} ms")),
            if started { "started" } else { "not started here (off, running already, or a side process)" },
            rf_win::process_age_ms()
        );
    }

    // rustyfiles is this session's shell but its guard is gone (an update ends it): started again first (see `shell::lost_guard`).
    // Only a start the user means (Velopack starts the app with no argument): never the background start, which a guard (or
    // Explorer) makes, and never a test copy.
    if !is_test_profile() && std::env::var_os("RUSTYFILES_MULTI_INSTANCE").is_none() && shell::lost_guard::looks_at_start(std::env::args().nth(1).as_deref()) {
        std::thread::spawn(shell::lost_guard::restart_if_lost);
    }

    // As default file manager we also receive shell namespaces (Control Panel = "::{…}") and
    // non-folders: hand those back to Explorer so nothing becomes unreachable.
    // The folder check is bounded: an offline network path must not keep the window from
    // appearing for the whole SMB timeout. Undecided after 2 s = treat as a (slow) folder.
    // `--settings=<category>/<page>#<id>` (design 4.13, `settings_nav::place_from_arg`): `preview/directlook` from DirectLook's
    // tray menu, `dock/dock` from the Dock, `system/diagnostics#action:speed_test` for the speed test; the old names
    // (`directlook`, `dock`, `speed`, `shell/dockright`...) still open what they opened
    let settings_arg = std::env::args().nth(1).and_then(|a| a.strip_prefix("--settings=").map(str::to_string));
    let open_look_settings = settings_arg.is_some();
    // `--pick <pipe>`: an app's Open/Save dialog (rustyfiles_dialog.dll) asks for a file
    let pick = (std::env::args().nth(1).as_deref() == Some("--pick")).then(|| std::env::args().nth(2)).flatten();
    // `--bar-preview`: our taskbar, as an ordinary window (see taskbar_preview)
    // `--desktop-preview`: our desktop, as an ordinary window (see shell::desktop); treated like the bar preview everywhere below
    let desktop_preview = std::env::args().nth(1).as_deref() == Some(shell::desktop::args::ARG);
    // `--switcher-preview`: our window switcher, shown once (see shell::switcher); also treated like the bar preview below
    let switcher_preview = std::env::args().nth(1).as_deref() == Some(shell::switcher::ARG);
    let task_view_preview = std::env::args().nth(1).as_deref() == Some(shell::task_view::ARG);
    // M11: refuse `--task-view-preview` without its own settings folder BEFORE starting anything else.
    if task_view_preview && std::env::var_os("KIMPORS_FILES_CONFIG_DIR").is_none_or(|s| s.is_empty()) {
        eprintln!("--task-view-preview requires KIMPORS_FILES_CONFIG_DIR");
        return;
    }
    let bar_preview = desktop_preview || switcher_preview || task_view_preview || std::env::args().nth(1).as_deref() == Some("--bar-preview");
    // `--quick-search`: the quick search window, as its hotkey opens it (a shortcut of the
    // user's own can run this)
    let quick_search = std::env::args().nth(1).as_deref() == Some(quick_search::LAUNCH_ARG);
    // `--hd-follow=<gid>`: started by HyperDownload's browser host: show that download (in the running window, or in a new one)
    let hd_follow = std::env::args().nth(1).and_then(|a| a.strip_prefix("--hd-follow=").map(str::to_string));
    // `--dock`: the dock (see dock/), a process of its own that lives beside the main rustyfiles. `--shell` is the same process under
    // its new name, the shell host (see shell/): the one with the desktop cover, the shell mode and the probe.
    let dock = shell::is_host_arg(std::env::args().nth(1).as_deref());
    // `--snip`: our own screen snip and nothing else (see snip/): no window of the app, no forwarding to a running copy
    let snip_only = snip::is_arg(std::env::args().nth(1).as_deref());
    // `--no-window`: the main app with no window, started by the dock so that its search has the file index (see search_pipe)
    let no_window = std::env::args().nth(1).as_deref() == Some(search_pipe::START_ARG);
    // the start at sign-in: no window (see background::START_ARG)
    let background_start = std::env::args().nth(1).as_deref() == Some(background::START_ARG);
    if bar_preview || dock {
        quick_search::disable_hotkey();
    }
    if dock {
        // before the settings are loaded: the dock owns no tray icon, no name index and no hotkey
        background::DOCK_PROCESS.store(true, std::sync::atomic::Ordering::Relaxed);
        // which mode it runs in: found by looking at the shell window (read-only); only logged for now
        shell::note_host_start(&std::env::args().skip(1).collect::<Vec<_>>());
    }
    // Normalize Explorer's `/e` / `/e,` switch ONCE up front so every consumer (arg, first_taken, select_arg, more_folders)
    // sees the same argument list and `/e, C:\Work` never opens twice with tab reuse off.
    let raw_args = std::env::args().skip(1).collect::<Vec<_>>();
    let effective_args = explorer_e_arg(&raw_args).unwrap_or(raw_args);
    let arg = effective_args
        .first()
        .map(|a| decode_file_uri_arg(a.trim().trim_matches('"')))
        .filter(|a| !a.is_empty());
    let arg = arg.filter(|_| !open_look_settings && pick.is_none() && !bar_preview && !quick_search && !dock && !no_window && !background_start && !snip_only);
    // jump list task "New window"
    let new_window = arg.as_deref() == Some(rf_win::jumplist::NEW_WINDOW_ARG);
    // `--downloads`: HyperDownload's window (a running rustyfiles opens it; a first start opens it beside its own window)
    let downloads_window = arg.as_deref() == Some(downloads_view::LAUNCH_ARG);
    // (`--hd-follow=` is not a folder either: it was handed to Explorer, which opened Documents, and the download was never shown)
    let arg = arg.filter(|_| !new_window && !downloads_window && hd_follow.is_none());
    let win_e = arg.as_deref() == Some(workspace::WIN_E_ARG);
    let explicit_this_pc = win_e || arg.as_deref().is_some_and(|a| a.eq_ignore_ascii_case(workspace::WIN_E_PLACE));
    // Win+E starting a fresh process opens where File Explorer is set to open (This PC or Home).
    let arg = if win_e { Some(workspace::win_e_place().to_string()) } else { arg };
    // several folders on the command line (issue 125): a first one that is gone (moved, renamed) is passed over, not handed to Explorer
    // with its error, and the first one that is there opens instead; `first_taken` is how many arguments that used up (0-based into effective_args)
    let mut first_taken = 0usize;
    let arg = match arg {
        Some(a) if effective_args.len() > 1 && !a.starts_with("::") && !a.to_ascii_lowercase().starts_with("shell:") && !a.starts_with("/") && !a.starts_with('-') && !std::path::Path::new(&a).exists() => {
            let later = effective_args
                .iter()
                .enumerate()
                .skip(1)
                .map(|(i, x)| (i, decode_file_uri_arg(x.trim().trim_matches('"'))))
                .find(|(_, x)| !x.is_empty() && !x.starts_with("--") && is_dir_bounded(PathBuf::from(x), std::time::Duration::from_secs(2)) == Some(true));
            match later {
                Some((i, x)) => {
                    first_taken = i;
                    Some(x)
                }
                None => Some(a),
            }
        }
        other => other,
    };
    let mut start: Option<Location> = None;
    // Explorer's `/select,<file>`: its folder, with the file selected
    // (callers also write `/select, <file>`: the path then comes as the next argument)
    // (and `--select <file>`, issue 848: the same for scripts and agents that do not know Explorer's form)
    let dashed_select = effective_args.first().is_some_and(|a| a.eq_ignore_ascii_case("--select") || a.to_ascii_lowercase().starts_with("--select="));
    let mut select = {
        select_arg(&effective_args)
            // bounded like the folder check below: an offline share must not hold the window
            .filter(|file| {
                PathBuf::from(file)
                    .parent()
                    .is_some_and(|d| is_dir_bounded(d.to_path_buf(), std::time::Duration::from_secs(2)) != Some(false))
            })
    };
    if dashed_select && select.is_none() {
        // (not handed to Explorer, which knows no `--select`: the caller is told by the exit code)
        log::warn!("--select: no such folder: {:?}", effective_args.get(1..));
        std::process::exit(2);
    }
    if let Some(file) = &select {
        let p = PathBuf::from(file);
        start = p.parent().map(|d| Location::Path(d.to_path_buf()));
        *workspace::START_SELECT.lock().unwrap() = p.file_name().map(|n| n.to_string_lossy().into_owned());
    }
    #[cfg(windows)]
    if let Some((file, parent, name)) = island_select {
        select = Some(file);
        start = Some(parent);
        *workspace::START_SELECT.lock().unwrap() = Some(name);
    }
    let arg = if select.is_some() { None } else { arg };
    // desktop icons (This PC, Recycle Bin) arrive as shell namespaces: those we show ourselves
    if let Some(loc) = arg.as_deref().and_then(Location::from_shell_name) {
        start = Some(loc);
    } else if let Some(arg) = arg {
        let shell_namespace = arg.starts_with("::") || arg.to_ascii_lowercase().starts_with("shell:");
        // a namespace folder we can list ourselves (a phone, Network, a library…) opens here;
        // Control Panel and other applets (and anything that does not enumerate) stay with Explorer.
        // Bounded like the folder check: a device that hangs must not keep the window away.
        let shell_place = if shell_namespace { shell_place_bounded(&arg, std::time::Duration::from_secs(3)) } else { None };
        if let Some(place) = shell_place {
            start = Some(Location::Shell { parsing: place.parsing, name: place.name });
        } else {
            // a network server root (\\nas) isn't a "directory" to Rust, but we browse its shares
            // (an FTP address is browsed here too: it went to Explorer)
            // an empty optical or removable drive root (e.g. D:\) also answers is_dir() == false: keep
            // it here so we show the no-media view instead of handing it to Explorer's "Insert disk" box
            let present_drive_root = {
                let s = arg.strip_prefix(r"\\?\").unwrap_or(&arg);
                let b = s.trim_end_matches(['\\', '/']).as_bytes();
                b.len() == 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && rf_win::drives::letter_present(b[0] as char)
            };
            let cloud = rf_core::hyperdrive::is_cloud(std::path::Path::new(&arg));
            let server = cloud || rf_win::network::server_root(std::path::Path::new(&arg)).is_some()
                || rf_win::ftp::is_remote(std::path::Path::new(&arg))
                || present_drive_root;
            let is_dir = if shell_namespace {
                Some(false)
            } else if server {
                Some(true)
            } else {
                is_dir_bounded(PathBuf::from(&arg), std::time::Duration::from_secs(2))
            };
            // a browsable archive (DirectLook's "rustyfiles'ta aç") opens like a folder, here
            let archive = !cloud && !shell_namespace && archive_view::is_browsable(std::path::Path::new(&arg));
            if is_dir == Some(false) && !archive {
                #[cfg(windows)]
                if rf_win::shell_switch::explorer_is_shell() {
                    // Explorer opens folders through the verb we took over: what we just handed it may
                    // come straight back. Never ping-pong; a path is then shown here (with its error).
                    rf_win::handover::trace("main: not a folder for us (or a namespace we do not list): to Explorer unless it just came from there");
                    // A place of the shell (Control Panel, Fonts) goes through Explorer's own verb, which never comes back here
                    // (issue 2273: handed over as `explorer.exe ::{CLSID}`, it came back through our verb and the guard dropped it)
                    if rf_win::default_fm::is_shell_place(&arg) {
                        if rf_win::default_fm::open_place_in_explorer(&arg) {
                            rf_win::handover::trace("main: a place of the shell, opened by Explorer's own verb; this process ends");
                            return;
                        }
                    }
                    if !rf_win::default_fm::forwarded_recently(&arg) {
                        rf_win::default_fm::note_forward(&arg);
                        rf_win::handover::trace("main: handed to Explorer, this process ends");
                        let _ = std::process::Command::new("explorer.exe").arg(&arg).spawn();
                        return;
                    }
                } else {
                    log::info!("main: Explorer is not the shell; keeping {arg} in Kimpor's Files");
                }
                if shell_namespace {
                    return;
                }
                // a file path (or an archive type Windows browses but we don't, e.g. .cpio):
                // open its folder, with the file selected
                let p = PathBuf::from(&arg);
                if let (Some(dir), Some(name)) = (p.parent().filter(|_| p.is_file()), p.file_name()) {
                    start = Some(Location::Path(dir.to_path_buf()));
                    *workspace::START_SELECT.lock().unwrap() = Some(name.to_string_lossy().into_owned());
                    select = Some(arg.clone());
                }
            }
            if start.is_none() {
                start = Some(Location::Path(PathBuf::from(arg)));
            }
        }
    }
    // Cache the registry state for the settings page (read once, off the hot path).
    // A picker started for another app's Open/Save (--pick) only reads: whichever rustyfiles.exe
    // the dialog DLL started (a test build too) must not re-point the user's registrations.
    // The dock is a side process that only reads: it neither re-points the registrations nor cleans the main app's temp copies.
    // (nor from the switcher preview, a try-out of one window: it re-points nothing in the registry, config directory or not)
    // (nor from a portable copy while the installed one is there: those registrations are the installed copy's, discussion 1208)
    let portable_beside_installed = rf_win::portable::data_dir().is_some()
        && std::env::var_os("LOCALAPPDATA").is_some_and(|d| std::path::Path::new(&d).join(r"rustyfiles\current\rustyfiles.exe").is_file());
    let registers = pick.is_none() && !dock && !bar_preview && std::env::var_os("RUSTYFILES_CONFIG_DIR").is_none() && !portable_beside_installed;
    let dialog_follow = pick.is_none()
        && !dock
        && !bar_preview
        && !is_test_profile()
        && std::env::var_os("RUSTYFILES_MULTI_INSTANCE").is_none()
        && !portable_beside_installed;
    let _ = std::thread::Builder::new().name("rf-start-checks".into()).spawn(move || {
        // copies opened/copied out of archives days ago, and drops from archivers a transfer never finished with
        if !dock {
            crate::archive_view::clean_temp();
            #[cfg(windows)]
            hyperdrive::transfer::temp::clean();
            crate::workspace::sweep_old_drops(&std::env::temp_dir());
        }
        // default file manager whose registered exe vanished (moved / rebuilt elsewhere):
        // re-point it here, or Windows can't open any folder. Not from test instances.
        if registers {
            // The archives' type name below is written, and compared, in the interface's language. This thread runs before the
            // language is set, and a launch that only hands its folder over never sets it: that one wrote the name in Turkish
            // (Explorer's Type column), the next start wrote it back, and so on at every start.
            crate::i18n::set(settings::Settings::load_readonly().map_or(crate::i18n::Lang::System, |s| s.language));
            if let Ok(me) = std::env::current_exe().map(|e| rf_win::package::launch_path(&e)) {
                if rf_win::default_fm::heal(&me.display().to_string(), rf_win::default_fm::CLASSES) {
                    log::warn!("default file manager re-registered to {}", me.display());
                }
                if rf_win::default_fm::add_archives(&me.display().to_string(), rf_win::default_fm::CLASSES) {
                    log::warn!("default file manager: archive registration updated");
                }
            }
        }
        // Open/Save dialogs: a registration of another build is pointed at this one's copy, one whose DLL is gone is removed
        // (not from tests; Windows only: on Linux it warned "no LOCALAPPDATA" at every start, issue 5838's log)
        if dialog_follow && cfg!(windows) {
            let status = retry_while_locked(
                DIALOG_LOCK_RETRIES,
                || match dialog_registration_status(DialogReg::Follow) {
                    Ok(DialogRegStatus::Changed) => {
                        log::warn!("file dialogs: registration updated");
                        DialogRegStatus::Changed
                    }
                    Ok(s) => s,
                    Err(e) => {
                        log::warn!("file dialogs: {e:#}");
                        DialogRegStatus::Unchanged
                    }
                },
                || {
                    log::warn!("file dialogs: follow waiting for another instance's lock");
                    std::thread::sleep(DIALOG_LOCK_RETRY_DELAY);
                },
            );
            if status == DialogRegStatus::Locked {
                log::warn!("file dialogs: follow gave up after {DIALOG_LOCK_RETRIES} retries (lock still held)");
            }
        }
        refresh_file_dialogs_state();
        DEFAULT_FM.store(
            rf_win::default_fm::is_enabled(rf_win::default_fm::CLASSES),
            std::sync::atomic::Ordering::Relaxed,
        );
        // Store edition: while something here would outlive an uninstall (which runs none of our code), the launcher outside the
        // package looks at each sign-in whether the package is still there, and puts it all back when it is not
        // (rf_win::package::sync_uninstall_check, notes/design/2026-12-16-store-uninstall-safety.md)
        if registers && rf_win::package::is_packaged() {
            rf_win::package::sync_uninstall_check(store_leaves_something());
        }
    });

    // more folders on the command line (`rustyfiles.exe "C:\My Pictures" "D:\My Videos"`): each one a tab of the same window, after the
    // first (issue 125). Only plain folders that are there (one that is gone is passed over without a word), after a first argument that
    // was one too.
    let more_folders: Vec<String> = if matches!(start, Some(Location::Path(_))) && select.is_none() {
        effective_args
            .iter()
            .skip(first_taken + 1)
            .map(|a| a.trim().trim_matches('"').to_string())
            .filter(|a| !a.is_empty() && !a.starts_with("--"))
            .collect()
    } else {
        Vec::new()
    };
    // (checked side by side while the window opens: a share that does not answer holds back only the tabs from it on, for 2 s)
    let more_folders = FolderChecks::start(more_folders, std::time::Duration::from_secs(2));
    // "Show in folder" from other apps (SHOpenFolderAndSelectItems: Telegram, browsers) while we
    // are the default file manager: Windows opens the folder through our verb and names the
    // file afterwards, to a window it finds in its window list (see rf_win::shell_window). The
    // folder opens at once; the file, if one comes, is selected in it.
    const SHELL_SELECT_WAIT: std::time::Duration = std::time::Duration::from_secs(4);
    let shell_select = match &start {
        Some(Location::Path(dir)) if !rf_core::hyperdrive::is_cloud(dir) && select.is_none() && std::env::var_os("RUSTYFILES_MULTI_INSTANCE").is_none() && std::env::var_os("RUSTYFILES_INSTANCE").is_none() && rf_win::default_fm::is_enabled(rf_win::default_fm::CLASSES) => {
            let (tx, rx) = std::sync::mpsc::channel();
            let dir = dir.clone();
            std::thread::spawn(move || {
                let _ = tx.send(rf_win::shell_window::wait_for_select(&dir, SHELL_SELECT_WAIT));
            });
            Some(rx)
        }
        _ => None,
    };
    let shell_selected = move |rx: std::sync::mpsc::Receiver<Option<PathBuf>>| {
        rx.recv_timeout(SHELL_SELECT_WAIT + std::time::Duration::from_secs(1)).ok().flatten().map(|f| format!("{}{}", workspace::SELECT_HERE_PREFIX, f.display()))
    };

    // Single instance: a second launch opens its folder as a tab in the running window.
    let message = match &start {
        // (the page goes along: forwarded as DirectLook's own "open my settings", the Dock's "Dock settings" opened DirectLook's page)
        _ if open_look_settings => format!("{}{}", settings_view::OPEN_PAGE_PREFIX, settings_arg.as_deref().unwrap_or_default()),
        _ if pick.is_some() => format!("{}{}", picker::PICK_PREFIX, pick.as_deref().unwrap_or_default()),
        _ if new_window => rf_win::jumplist::NEW_WINDOW_ARG.to_string(),
        _ if downloads_window => downloads_view::LAUNCH_ARG.to_string(),
        _ if quick_search => quick_search::LAUNCH_ARG.to_string(),
        _ if hd_follow.is_some() => format!("{}{}", hyperdownload::FOLLOW_PREFIX, hd_follow.as_deref().unwrap_or_default()),
        _ if no_window || background_start => search_pipe::START_MSG.to_string(),
        _ if select.is_some() => format!("{}{}", workspace::SELECT_PREFIX, select.as_deref().unwrap_or_default()),
        _ if win_e => workspace::WIN_E_ARG.to_string(),
        Some(Location::Path(p)) => p.to_string_lossy().into_owned(),
        Some(Location::Home) => rf_core::history::HOME_SHELL_PARSING.to_owned(),
        Some(Location::RecycleBin) => "shell:RecycleBinFolder".to_string(),
        Some(Location::Shell { parsing, .. }) => format!("{}{parsing}", workspace::SHELL_PREFIX),
        // a search link goes on to the running window as a search link
        Some(Location::Search { root, query }) => {
            let enc = |s: &str| s.replace('%', "%25").replace('&', "%26").replace('+', "%2B").replace('"', "%22");
            format!("search-ms:query={}&crumb=location:{}", enc(query), enc(&root.to_string_lossy()))
        }
        _ => String::new(),
    };
    // RUSTYFILES_MULTI_INSTANCE=1 skips forwarding (automated tests run several copies).
    let multi = std::env::var_os("RUSTYFILES_MULTI_INSTANCE").is_some() || bar_preview || dock || snip_only;
    // the dock is a single instance of its own group: a second `--dock` greets the first and ends; the guard lives to the end
    let dock_instance = if dock {
        match dock::acquire() {
            Some(held) => Some(held),
            None => {
                // (this used to end the process without a word)
                shell::exits::log_exit(shell::exits::Exit::AnotherHost, "");
                if std::env::var_os(rf_win::shellhost::ready::VAR).is_some() {
                    std::process::exit(EXIT_ANOTHER_HOST);
                }
                return;
            }
        }
    } else {
        None
    };
    let (_dock_guard, mut dock_messages) = match dock_instance {
        Some((guard, rx)) => (Some(guard), Some(rx)),
        None => (None, None),
    };
    rf_win::handover::trace(&format!("main: launch, request of {} bytes, multi {multi}", message.len()));
    let mut elevated_one_shot = false;
    let _instance = if multi {
        None
    } else {
        // rustyfiles runs as administrator and this launch does not: the two cannot talk, and this one ran on as a second instance
        // with its own DirectLook, left behind on every such launch (issue 1732). For an explicit folder/file launch (e.g. Steam's
        // "Browse local files", issue 2591), open a one-shot window that leaves no background services behind; otherwise show the
        // existing notice and end.
        let leave_to_elevated = || {
            log::warn!("main: rustyfiles already runs as administrator and cannot be reached from this process; this one ends");
            if !background_start && !no_window {
                crate::i18n::set(settings::Settings::load().language);
                rf_win::single_instance::notice(
                    "Kimpor's Files",
                    t!("rustyfiles zaten yönetici olarak çalışıyor ve normal açılan bir rustyfiles ona ulaşamıyor. O pencereyi kullanın ya da onu kapatıp rustyfiles'ı yeniden açın."),
                );
            }
        };
        let open_one_shot = elevated_handoff_opens_one_shot(&message, background_start, no_window);
        if rf_win::single_instance::runs_elevated_elsewhere(&rf_win::single_instance::instance_name()) {
            if open_one_shot {
                log::info!("main: rustyfiles already runs as administrator; opening a one-shot window beside it for this launch");
                elevated_one_shot = true;
                None
            } else {
                leave_to_elevated();
                return;
            }
        } else {
            // (the hand-over waits for the running instance's answer, and shows the folder here when that one is leaving: see rf_win::handover)
            match rf_win::handover::acquire(&message) {
                rf_win::single_instance::Role::Forwarded => {
                    // the folder is on its way to the running window; the file to select follows
                    if let Some(msg) = shell_select.and_then(shell_selected) {
                        rf_win::handover::send_followup(&msg);
                    }
                    more_folders.each_folder(|folder| {
                        rf_win::handover::send_followup(&folder);
                    });
                    return;
                }
                // the hand-over found nobody to talk to: an elevated copy that the mutex did not give away is looked for among the
                // processes (only here, so a launch that hands over pays nothing for it; issue 1732)
                rf_win::single_instance::Role::Primary(_) if rf_win::single_instance::elevated_copy_runs() => {
                    if open_one_shot {
                        log::info!("main: rustyfiles already runs as administrator; opening a one-shot window beside it for this launch");
                        elevated_one_shot = true;
                        None
                    } else {
                        leave_to_elevated();
                        return;
                    }
                }
                rf_win::single_instance::Role::Primary(guard) => Some(guard),
            }
        }
    };
    if elevated_one_shot {
        background::ONE_SHOT_PROCESS.store(true, std::sync::atomic::Ordering::Relaxed);
        quick_search::disable_hotkey();
    }
    let promotable_primary = _instance.is_some() && !multi && !bar_preview && !dock && !snip_only;
    let primary_instance = _instance.is_some() && pick.is_none() && !quick_search && !bar_preview && !dock;
    // the pointer motion blur's helper belongs to this process while the Dock is off (see cursor_blur); before the settings load,
    // which starts it. (A test copy beside the real app counts too, so the effect can be tried there.)
    cursor_blur::MAIN_OWNER.store((primary_instance || multi) && pick.is_none() && !quick_search && !bar_preview && !dock && !snip_only, std::sync::atomic::Ordering::Relaxed);
    let (ipc_tx, ipc_rx) = futures::channel::mpsc::unbounded::<String>();
    // second launches: each comes with the acknowledgement it waits for (the other senders of ipc_tx need none)
    let (launch_tx, launch_rx) = futures::channel::mpsc::unbounded::<(String, rf_win::handover::Ack)>();
    // (this process is the first: its own extra folders open as tabs once the window is there, like second launches do)
    // (this process is the first one and was started for a browser download: it is shown once the window is there)
    if let Some(gid) = &hd_follow {
        let _ = ipc_tx.unbounded_send(format!("{}{gid}", hyperdownload::FOLLOW_PREFIX));
    }
    {
        let tx = ipc_tx.clone();
        let _ = std::thread::Builder::new().name("rf-more-folders".into()).spawn(move || {
            more_folders.each_folder(|folder| {
                let _ = tx.unbounded_send(folder);
            })
        });
    }
    if downloads_window {
        let _ = ipc_tx.unbounded_send(downloads_view::LAUNCH_ARG.to_string());
    }
    if let Some(rx) = shell_select {
        let tx = ipc_tx.clone();
        std::thread::spawn(move || {
            if let Some(msg) = shell_selected(rx) {
                let _ = tx.unbounded_send(msg);
            }
        });
    }
    if !multi && !elevated_one_shot {
        // the dock's file search has a pipe of its own (an older main app never sees its requests as launch arguments)
        search_pipe::serve(ipc_tx.clone());
        rf_win::handover::serve(move |m, ack| {
            let _ = launch_tx.unbounded_send((m, ack));
        });
    }

    // a drag of files that live inside the source (a mail's attachment, a browser's image) is dropped as files (see rf_win::vfiles)
    gpui_platform_windows::dnd_hint::set_virtual_reader(rf_win::vfiles::drag_paths);
    // (issue 590: files another program makes in %TEMP% for a drag and takes away after it are kept at the drop)
    gpui_platform_windows::dnd_hint::set_drop_keeper(rf_win::vfiles::keep_dropped);
    // (what draws the first window, the card or the CPU: asked before the window layer makes its devices)
    gpui_platform_windows::hybrid::set_mode(settings::start_renderer_mode(dock));
    // (the first window on the CPU renderer or on the card: what this machine was like the last time, see `fast_start`)
    fast_start::before_app(!dock && !bar_preview && pick.is_none() && !quick_search && !snip_only && !no_window && !open_look_settings);
    start_mark("before the app");
    run_ui(rf_ui::Interface::Workspace, move |cx| {
        ui_stall::start(cx);
        // (always on and cheap: a line in the log when the window stops answering for a second or more, issue 748)
        rf_win::ui_watch::start(if dock { "dock" } else { "file manager" });
        cx.set_global({
            let mut s = settings::Settings::load();
            // (the shell's own dock runs with the Dock's switch on: issue 1085)
            if dock {
                dock::parts::hold_on_as_shell(&mut s);
            }
            s
        });
        start_mark("settings loaded");
        // (an update may have written the shortcuts again: the chosen icon goes back on them)
        if !dock {
            app_icon::reapply(cx.global::<settings::Settings>().app_icon.clone());
            // (a Focus session whose time ran out while no Dock ran restores notifications on Files startup too)
            dock::restore_focus_if_expired(cx);
        }
        rf_core::sort::set_turkish_collation(rf_win::encoding::user_locale_is_turkish());
        // (names the way Explorer orders them: pinyin on a Chinese Windows, accents beside their
        // base letter, issue 1071)
        rf_core::sort::set_char_collator(rf_win::collate::compare_chars);
        // eski kod sayfalı metinlerin tahmini: Türkçe olmayan sistemde Türkçe ipucu verilmez
        if !rf_win::encoding::user_locale_is_turkish() {
            rf_core::textload::set_locale_hint(None);
        }
        settings::apply_window_theme(cx);
        settings::prewarm_icon_pack(cx);
        cx.set_global(tags::load());
        // (the file manager alone tidies the tags: the dock process has its own copy of them, and one writer is enough)
        if !background::DOCK_PROCESS.load(std::sync::atomic::Ordering::Relaxed) {
            tags::prune_gone(cx);
        }
        let ops = cx.new(status_center::Ops::new);
        // the Status Center flyout is its own Acrylic window, opened/closed with `open`
        cx.observe(&ops, |ops, cx| {
            status_center::sync_popup(&ops, cx);
            status_center::sync_taskbar(&ops, cx);
        })
        .detach();
        cx.set_global(status_center::OpsGlobal(ops));
        actions::rebind(cx);
        // (the layout forms of Ctrl+Shift+digit follow the keyboard layout in use)
        cx.on_keyboard_layout_change(actions::rebind).detach();
        keymap_editor::init(cx);
        theme::follow_system_accent(cx);
        if let Some(page) = &settings_arg {
            settings_view::open_link(page, cx);
        }
        // copies and moves keep a crash-safe journal there (see rf_win::fastcopy)
        if let Some(d) = settings::app_dir() {
            rf_win::fastcopy::set_journal_dir(d.join("jobs"));
        }
        // folder sizes survive a restart (shown at once, measured again when asked for)
        if let Some(d) = settings::local_data_dir() {
            rf_win::foldersize::shared_cache().persist(d.join("foldersizes.bin"));
        }
        match pick.clone() {
            // started only to answer a dialog: no main window
            Some(pipe) => {
                picker::begin(pipe, cx);
                // On Linux the picker is a stub that only logs the request (issue 5411), so this
                // process has nothing to show and ends here instead of lingering with no window.
                // A forwarded `--pick` never reaches this site, so the running instance stays.
                #[cfg(target_os = "linux")]
                cx.quit();
            }
            None if desktop_preview => {
                let args: Vec<String> = std::env::args().skip(1).collect();
                shell::desktop::open_preview(shell::desktop::args::parse(&args, std::env::var(shell::desktop::args::ENV_DIR).ok().as_deref()), cx)
            }
            // (when no window could be made the process would stay with nothing on the screen and no tray icon: it ends here)
            None if switcher_preview => {
                if !shell::switcher::open_preview(cx) {
                    cx.quit();
                }
            }
            None if task_view_preview => {
                let args: Vec<String> = std::env::args().skip(2).collect();
                if !shell::task_view::open_cli_preview(&args, cx) {
                    cx.quit();
                }
            }
            None if bar_preview => taskbar_preview::open(cx),
            // the dock: three islands, no main window
            None if dock => dock::run(dock_messages.take(), cx),
            // the screen snip alone: it ends by itself when it is over
            None if snip_only => snip::run_standalone(cx),
            // started for the quick search only: no main window (it quits when that closes,
            // unless running in the background)
            None if quick_search => quick_search::toggle(cx),
            // started by the dock for its file search: no window, no tray icon; it ends by itself when nobody searches for a while
            None if no_window => search_pipe::watch_idle(cx),
            // the start at sign-in: everything but the window
            None if background_start => {
                start_mark("started in the background");
                fast_start::remember(cx);
            }
            None => {
                installer::count_start(cx);
                donate::refresh();
                start_mark("opening the window");
                let start = if win_e {
                    workspace::win_e_folder(workspace::WIN_E_ARG, cx.global::<settings::Settings>()).or(start)
                } else if explicit_this_pc {
                    start
                } else {
                    start.filter(|l| !(*l == Location::Home && workspace::startup_folder(cx.global::<settings::Settings>()).is_some()))
                };
                // (the window is made from a task, as the window layer wants: made inside this start-up callback its first frame stayed
                // on the screen while the app went on, the sidebar and the list never drawn, until something else made the window paint)
                let first = if open_look_settings { Some(Location::Settings) } else { start };
                cx.spawn(async move |cx| {
                    let _ = cx.update(|cx| {
                        // after a restart rustyfiles made itself: the windows that were open (issue 5132), and the folder this start
                        // was asked for, if any, in one more
                        if restart_windows::reopen(cx) == 0 || first.is_some() {
                            open_main_window(first, None, None, cx);
                        }
                        start_mark("window opened");
                        // a new install: one question in this window, nothing taken over without it
                        installer::ask_first_start(cx);
                fast_start::remember(cx);
                    });
                })
                .detach();
                // a copy or move cut off last time: ask to carry it on
                status_center::offer_resume(cx);
            }
        }
        if snip_only {
            // nothing else of the app runs in this process; the snip quits it when it is over
            cx.set_quit_mode(QuitMode::Explicit);
            return;
        }
        if dock {
            // a side process: no updates, no DirectLook, no tray, no drive-eject handler, and no "last window closed" saving of
            // the settings (it only ever reads them); it ends when the dock module quits it
            cx.set_quit_mode(QuitMode::Explicit);
            return;
        }
        background::allow_main_services_promotion(promotable_primary);
        // Leave picker startup alone until a main window opens or the last picker closes (#1955).
        if background::should_activate_main_services_at_start(pick.is_some(), quick_search) {
            activate_main_services(cx);
        }
        // Test copies (`multi == true`) explicitly asking for the state pipe still get it when not a picker / quick search.
        if !promotable_primary && pick.is_none() && !quick_search && std::env::var_os("RUSTYFILES_STATE_API").is_some() {
            let on = cx.global::<settings::Settings>().state_api;
            state_api::apply(on, cx);
        }
        // updates from GitHub Releases (installed copies only)
        installer::set_update_channel(cx.global::<settings::Settings>().beta_updates);
        installer::spawn_checks(cx, |cx| cx.refresh_windows());
        // add-on updates: looked for in the background, offered in the status bar (or installed, when the user wants that)
        if !bar_preview {
            addons_page::start_checks(cx);
        }
        // The add-ons move out of rustyfiles' own folder, where an update ended them (see `addons::root`); HyperDownload's browser
        // registration then names its new place. Otherwise that registration is written again only when an older rustyfiles
        // wrote it without an extension id this one knows.
        if std::env::var_os("RUSTYFILES_MULTI_INSTANCE").is_none() && !bar_preview {
            let _ = std::thread::Builder::new().name("hd-host".into()).spawn(|| {
                if addons::move_out_of_the_app_folder().iter().any(|id| id == hyperdownload::ID) {
                    hyperdownload::register_host();
                } else {
                    hyperdownload::refresh_host_if_stale();
                }
                // (the windowed add-ons in Start, where a search finds them; installs from before had none)
                addons::sync_start_entries();
            });
        }
        // DirectLook ayrı süreç: önceden başlatılır ki ilk Boşluk beklemesin (testlerde değil)
        if cx.global::<settings::Settings>().directlook_enabled && std::env::var_os("RUSTYFILES_MULTI_INSTANCE").is_none() && !bar_preview && !elevated_one_shot {
            look::ipc::send(look::ipc::Msg::Wake, true);
        }
        // "Safely remove" / eject: let go of a drive when Windows asks (see rf_win::removal)
        {
            let (tx, mut rx) = futures::channel::mpsc::unbounded::<(char, std::sync::mpsc::Sender<()>)>();
            // a drive that stayed after all gets its panes back (issue 5738)
            let (stayed_tx, mut stayed_rx) = futures::channel::mpsc::unbounded::<char>();
            rf_win::removal::on_stayed(move |letter| {
                let _ = stayed_tx.unbounded_send(letter);
            });
            rf_win::removal::start(move |letter, ack| {
                let _ = tx.unbounded_send((letter, ack));
            });
            cx.spawn(async move |cx| {
                use futures::StreamExt;
                while let Some(letter) = stayed_rx.next().await {
                    cx.update(|cx| workspace::restore_drive(letter, cx));
                }
            })
            .detach();
            cx.spawn(async move |cx| {
                use futures::StreamExt;
                while let Some((letter, ack)) = rx.next().await {
                    cx.update(|cx| workspace::release_drive(letter, cx));
                    let _ = ack.send(());
                }
            })
            .detach();
        }
        // Second launches arrive here and go to whichever window is still open.
        let mut ipc_rx = ipc_rx;
        cx.spawn(async move |cx| {
            use futures::StreamExt;
            while let Some(msg) = ipc_rx.next().await {
                cx.update(|cx| workspace::route_ipc(msg, cx));
            }
        })
        .detach();
        // The launches of second processes, which wait for this answer: told once the tab or window is there. A quit that was held
        // back for the sake of a request (see save_and_quit) is looked at again when the last one is acted on, and goes ahead if the
        // request left nothing open.
        let mut launch_rx = launch_rx;
        cx.spawn(async move |cx| {
            use futures::StreamExt;
            while let Some((msg, ack)) = launch_rx.next().await {
                rf_win::handover::trace("first: acting on a request");
                let shown = cx.update(|cx| workspace::route_ipc_shown(msg, cx));
                // (no window could be made: the second launch is told, and shows the folder itself)
                let quit_held_back = if shown { ack.done() } else { ack.refuse() };
                if quit_held_back {
                    cx.update(|cx| last_window::settle(cx, switcher_preview));
                }
            }
        })
        .detach();
        // The last window closing ends the app (GPUI does not on its own: the process would
        // linger invisibly and swallow every later launch through the single-instance pipe).
        // With "run in the background" on, the app stays in the notification area instead.
        if !elevated_one_shot {
            background::init(cx);
            #[cfg(windows)]
            hyperdrive::mount::guard_sign_out(cx);
        }
        last_window::start_gpu_log();
        quick_search::init(cx);
        // GPUI would quit by itself when the last window closes (QuitMode::Default on Windows):
        // that cut running copies in half and makes background mode impossible. We decide.
        cx.set_quit_mode(QuitMode::Explicit);
        #[cfg(windows)]
        cx.on_app_quit(|cx| cx.background_spawn(async { hyperdrive::shutdown() })).detach();
        cx.on_window_closed(move |cx, id| {
            workspace::save_closed_placement(id, cx);
            last_window::settle(cx, switcher_preview || task_view_preview);
        })
        .detach();
        cx.activate(true);
    });
    rf_win::handover::trace("main: event loop ended");
    // (the host's process says why it ended when no earlier line did)
    shell::exits::after_run();
    if dock::restart_requested() {
        restart_host_after_run();
    }
}

/// The host's exit code that asks the guard to start it again without counting a crash (`rf_shellguard::machine::EXIT_RESTART`).
const EXIT_RESTART: i32 = 77;
/// The host's exit code when another host of the same group already runs (`rf_shellguard::machine::EXIT_ANOTHER_HOST`).
const EXIT_ANOTHER_HOST: i32 = 79;

/// A host that ended for a `restart` message starts again. Started by the guard (the Windows shell): exit code [`EXIT_RESTART`], and
/// the guard starts the installed host again. WHY NOT a new process of our own there: the guard starts one too, and two hosts of one
/// group meet, the second leaves at once, and the guard counts that as a crash (2026-12-11, the shell went back to Explorer). Beside
/// Explorer nobody else starts it: a new `--shell` that waits for this process to end.
fn restart_host_after_run() {
    if std::env::var_os(rf_win::shellhost::ready::VAR).is_some() {
        log::warn!("shell host: ending with code {EXIT_RESTART} so that the guard starts it again");
        std::process::exit(EXIT_RESTART);
    }
    let Ok(me) = std::env::current_exe() else { return };
    let pid = std::process::id().to_string();
    match std::process::Command::new(&me).arg("--shell").env(AFTER_EXIT_ENV, &pid).current_dir(std::env::temp_dir()).spawn() {
        Ok(_) => log::warn!("shell host: a new host was started to follow this one"),
        Err(e) => log::warn!("shell host: the new host did not start: {e}"),
    }
}

/// `--shell-restart [--log=<filter>|--log=off]`: writes or removes log-filter.txt, then tells the running host to restart. 0 when a
/// host took the message, 1 when none answered, 2 when the filter could not be written.
fn shell_restart_cli(rest: Vec<String>) -> i32 {
    for a in &rest {
        if let Some(filter) = a.strip_prefix("--log=") {
            if let Err(e) = logfile::set_filter_override(filter) {
                eprintln!("log-filter.txt: {e}");
                return 2;
            }
        }
    }
    if rf_win::single_instance::send_to(dock::control::APP, "restart") { 0 } else { 1 }
}
