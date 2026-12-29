//! `kimpor-shell.exe` — Windows 11 style desktop, taskbar, Start menu, tray host, hotkeys,
//! startup runner, and live taskbar switch between Windows 11 taskbar and Kimpor's Dock.
//!
//! Review-round-1 hardening:
//! - Signals `KIMPOR_SHELL_READY_EVENT` ONLY after desktop AND taskbar (or dock) have actually
//!   rendered/appeared; propagates Direct2D/taskbar creation errors so guard can recover (#3, #6).
//! - Shell/Dock contract: keeps Windows 11 taskbar alive until `KimporsDock` (`KimporsDockMain`)
//!   appears (bounded timeout); if dock is missing, fails to appear, or exits later, restores
//!   Windows 11 taskbar & tray automatically without clobbering `shell.ini` (#6, CONTRACT).
//! - `--preview` uses an isolated non-persisting config mode, never spawns the real dock, never
//!   writes to `%APPDATA%\KimporsDock`, and disables all system-changing actions (#12).
//! - Drains `start_menu::take_pending_taskbar_pins()` (no `Box::into_raw` in `LPARAM`) and never
//!   holds `&mut ShellApp` across modal dialogs (#32).
//!
//! CLI:
//!   kimpor-shell.exe            Run as the Windows shell (falls back to safe side-by-side mode
//!                               if Explorer or another shell already owns `GetShellWindow()`)
//!   kimpor-shell.exe --preview  Show desktop and taskbar in ordinary windows beside Explorer;
//!                               changes nothing on the system

#![windows_subsystem = "windows"]

mod d2d;
mod desktop;
mod folder_redirect;
#[allow(dead_code)]
mod guard_core;
mod hotkeys;
mod session;
mod start_menu;
mod startup;
mod taskbar;
mod theme;
mod tray_host;
mod util;

use d2d::D2d;
use desktop::{DesktopWindow, WM_DESKTOP_PAINTED_OK};
use kimpor_common::{config_dir, read_taskbar, write_taskbar, Taskbar};
use session::{
    is_real_shell, primary_monitor_dpi, primary_monitor_rect, scale_dip, signal_guard_ready,
    SessionRegistration, TASKBAR_HEIGHT_DIP,
};
use start_menu::{
    take_pending_taskbar_pins, StartMenu, WM_START_PIN_TASKBAR, WM_START_RESTORE_EXPLORER,
};
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use taskbar::{
    taskbar_rect_for_primary_monitor, TaskbarWindow, WM_TASKBAR_OPEN_START,
    WM_TASKBAR_PAINTED_OK, WM_TASKBAR_RESTORE_EXPLORER, WM_TASKBAR_SHOW_DESKTOP,
    WM_TASKBAR_USE_DOCK,
};
use theme::Theme;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_FINISH_SWITCH_WIN11: u32 = WM_APP + 70;
const WM_DOCK_READY: u32 = WM_APP + 71;
const WM_DOCK_FAILED_OR_EXITED: u32 = WM_APP + 72;

const DOCK_APPEAR_TIMEOUT_MS: u64 = 5_000;
const DOCK_WINDOW_CLASS: PCWSTR = w!("KimporsDock");
const DOCK_WINDOW_TITLE: PCWSTR = w!("KimporsDockMain");

static DOCK_SWITCH_GEN: AtomicU64 = AtomicU64::new(0);
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

/// Pure state transitions for the Shell <-> Dock taskbar handoff contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActiveTaskbarState {
    /// Our Windows 11 taskbar and tray host are active.
    Windows11,
    /// We are waiting for `kimpors-dock.exe` to create `KimporsDockMain`; our Windows 11 taskbar
    /// stays visible until the dock appears so the user is never left without a taskbar.
    SwitchingToDock { generation: u64 },
    /// `kimpors-dock.exe` is active; our taskbar and tray host are torn down and we watch for dock exit.
    DockActive { generation: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DockTransition {
    NoOp,
    SpawnDockAndWait { generation: u64 },
    CommitDockHandover,
    RevertToWindows11 { quit_dock_first: bool },
}

pub fn transition_on_request(
    state: ActiveTaskbarState,
    wanted: Taskbar,
    next_gen: u64,
) -> (ActiveTaskbarState, DockTransition) {
    match (state, wanted) {
        (ActiveTaskbarState::Windows11, Taskbar::Windows11) => (state, DockTransition::NoOp),
        (ActiveTaskbarState::DockActive { .. }, Taskbar::Kimpor) => (state, DockTransition::NoOp),
        (ActiveTaskbarState::SwitchingToDock { .. }, Taskbar::Kimpor) => {
            (state, DockTransition::NoOp)
        }
        (ActiveTaskbarState::Windows11, Taskbar::Kimpor) => (
            ActiveTaskbarState::SwitchingToDock {
                generation: next_gen,
            },
            DockTransition::SpawnDockAndWait {
                generation: next_gen,
            },
        ),
        (ActiveTaskbarState::SwitchingToDock { .. }, Taskbar::Windows11) => (
            ActiveTaskbarState::Windows11,
            DockTransition::RevertToWindows11 {
                quit_dock_first: true,
            },
        ),
        (ActiveTaskbarState::DockActive { .. }, Taskbar::Windows11) => (
            ActiveTaskbarState::Windows11,
            DockTransition::RevertToWindows11 {
                quit_dock_first: true,
            },
        ),
    }
}

pub fn transition_on_dock_ready(
    state: ActiveTaskbarState,
    generation: u64,
) -> (ActiveTaskbarState, DockTransition) {
    match state {
        ActiveTaskbarState::SwitchingToDock { generation: g } if g == generation => (
            ActiveTaskbarState::DockActive { generation },
            DockTransition::CommitDockHandover,
        ),
        _ => (state, DockTransition::NoOp),
    }
}

pub fn transition_on_dock_lost(
    state: ActiveTaskbarState,
    generation: u64,
) -> (ActiveTaskbarState, DockTransition) {
    match state {
        ActiveTaskbarState::SwitchingToDock { generation: g }
        | ActiveTaskbarState::DockActive { generation: g }
            if g == generation =>
        {
            (
                ActiveTaskbarState::Windows11,
                DockTransition::RevertToWindows11 {
                    quit_dock_first: false,
                },
            )
        }
        _ => (state, DockTransition::NoOp),
    }
}

struct ShellApp {
    d2d: D2d,
    host_hwnd: HWND,
    real_shell: bool,
    config_dir: PathBuf,
    settings_msg: u32,
    theme: Theme,
    bar_state: ActiveTaskbarState,
    session: SessionRegistration,
    desktop: Option<Box<DesktopWindow>>,
    taskbar: Option<Box<TaskbarWindow>>,
    start_menu: Option<Box<StartMenu>>,
    hidden_by_show_desktop: Vec<isize>,
    desktop_painted: bool,
    bar_ready: bool,
    guard_signaled: bool,
    exit_code: Option<i32>,
}

impl ShellApp {
    fn create(d2d: D2d, preview_flag: bool) -> windows::core::Result<Box<Self>> {
        let real_shell = is_real_shell(preview_flag);
        let cfg_dir = if real_shell {
            config_dir()
        } else {
            // Preview uses an isolated path if KIMPOR_CONFIG_DIR is set, else a non-persisting temp dir.
            if let Some(dir) = std::env::var_os("KIMPOR_CONFIG_DIR").filter(|v| !v.is_empty()) {
                PathBuf::from(dir)
            } else {
                std::env::temp_dir().join(format!("kimpor-preview-{}", std::process::id()))
            }
        };
        let theme = Theme::from_system();
        let wanted_initial = if real_shell {
            read_taskbar(&cfg_dir)
        } else {
            Taskbar::Windows11
        };

        let mut app = Box::new(Self {
            d2d,
            host_hwnd: HWND::default(),
            real_shell,
            config_dir: cfg_dir,
            settings_msg: 0,
            theme,
            bar_state: ActiveTaskbarState::Windows11,
            session: SessionRegistration::default(),
            desktop: None,
            taskbar: None,
            start_menu: None,
            hidden_by_show_desktop: Vec::new(),
            desktop_painted: false,
            bar_ready: false,
            guard_signaled: false,
            exit_code: None,
        });

        unsafe {
            let hinst = GetModuleHandleW(None)?;
            let cls = if real_shell {
                kimpor_common::SHELL_WINDOW_CLASS
            } else {
                w!("KimporShellPreviewHost")
            };
            let wc = WNDCLASSW {
                lpfnWndProc: Some(host_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: cls,
                ..Default::default()
            };
            RegisterClassW(&wc);

            app.settings_msg = RegisterWindowMessageW(kimpor_common::SETTINGS_CHANGED);

            let ptr = app.as_mut() as *mut Self as *const c_void;
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                cls,
                w!("KimporShellHost"),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(hinst.into()),
                Some(ptr),
            )?;
            app.host_hwnd = hwnd;
        }

        let dpi = primary_monitor_dpi();
        let preview = !real_shell;

        let (desk_bounds, tb_bounds) = if real_shell {
            (primary_monitor_rect(), taskbar_rect_for_primary_monitor(dpi))
        } else {
            let mon = primary_monitor_rect();
            let dw = scale_dip(1060, dpi).min((mon.right - mon.left - 80).max(400));
            let dh = scale_dip(620, dpi).min((mon.bottom - mon.top - 160).max(300));
            let x = mon.left + ((mon.right - mon.left) - dw) / 2;
            let y = mon.top + 36;
            let desk = RECT {
                left: x,
                top: y,
                right: x + dw,
                bottom: y + dh,
            };
            let tbh = scale_dip(TASKBAR_HEIGHT_DIP + 34, dpi);
            let tb = RECT {
                left: x,
                top: desk.bottom + 12,
                right: x + dw,
                bottom: desk.bottom + 12 + tbh,
            };
            (desk, tb)
        };

        // Always start with our Windows 11 taskbar visible first; if `wanted_initial == Kimpor`,
        // we immediately start the dock and only hand over once `KimporsDockMain` appears (#6).
        let bottom_inset = if real_shell {
            TASKBAR_HEIGHT_DIP as f32
        } else {
            0.0
        };

        app.desktop = Some(DesktopWindow::create(
            &app.d2d,
            app.host_hwnd,
            preview,
            desk_bounds,
            bottom_inset,
            app.config_dir.clone(),
            app.theme,
        )?);

        app.start_menu = Some(StartMenu::create(
            &app.d2d,
            app.host_hwnd,
            preview,
            app.config_dir.clone(),
            app.theme,
        )?);

        app.taskbar = Some(TaskbarWindow::create(
            &app.d2d,
            app.host_hwnd,
            preview,
            tb_bounds,
            app.config_dir.clone(),
            app.theme,
        )?);

        if real_shell {
            let desk_hwnd = app.desktop.as_ref().map_or(HWND::default(), |d| d.hwnd);
            app.session.activate(desk_hwnd, app.host_hwnd);
            let h_px = scale_dip(TASKBAR_HEIGHT_DIP, dpi);
            app.session.reserve_taskbar_area(h_px);
            tray_host::start(app.host_hwnd, scale_dip(16, dpi) as u32);
            hotkeys::start(app.host_hwnd, Taskbar::Windows11);
            startup::run_once_per_signin_async(app.config_dir.clone());

            if wanted_initial == Taskbar::Kimpor {
                app.request_taskbar_mode(Taskbar::Kimpor);
            }
        }

        Ok(app)
    }

    fn maybe_signal_guard_ready(&mut self) {
        if self.real_shell && !self.guard_signaled && self.desktop_painted && self.bar_ready {
            self.guard_signaled = true;
            signal_guard_ready();
        }
    }

    fn request_taskbar_mode(&mut self, wanted: Taskbar) {
        if !self.real_shell {
            return;
        }
        let next_gen = DOCK_SWITCH_GEN.fetch_add(1, Ordering::SeqCst) + 1;
        let (new_state, action) = transition_on_request(self.bar_state, wanted, next_gen);
        self.bar_state = new_state;
        self.execute_dock_transition(action);
    }

    fn on_dock_ready(&mut self, generation: u64) {
        if !self.real_shell {
            return;
        }
        let (new_state, action) = transition_on_dock_ready(self.bar_state, generation);
        self.bar_state = new_state;
        self.execute_dock_transition(action);
    }

    fn on_dock_lost(&mut self, generation: u64) {
        if !self.real_shell || SHUTTING_DOWN.load(Ordering::Relaxed) {
            return;
        }
        // NOTE: Do NOT overwrite `shell.ini` when recovering from a missing/crashed dock (#CONTRACT).
        let (new_state, action) = transition_on_dock_lost(self.bar_state, generation);
        self.bar_state = new_state;
        self.execute_dock_transition(action);
    }

    fn execute_dock_transition(&mut self, action: DockTransition) {
        match action {
            DockTransition::NoOp => {}
            DockTransition::SpawnDockAndWait { generation } => {
                // Keep our Windows 11 taskbar and tray host active until `KimporsDockMain` appears!
                let host_raw = self.host_hwnd.0 as isize;
                let _ = std::thread::Builder::new()
                    .name("dock-watchdog".into())
                    .stack_size(128 << 10)
                    .spawn(move || supervise_dock_lifetime(host_raw, generation));
            }
            DockTransition::CommitDockHandover => {
                if let Some(s) = &mut self.start_menu {
                    s.hide();
                }
                hotkeys::set_mode(Taskbar::Kimpor);
                tray_host::stop();
                if let Some(tb) = self.taskbar.take() {
                    unsafe {
                        let _ = DestroyWindow(tb.hwnd);
                    }
                }
                self.session.reserve_taskbar_area(0);
                if let Some(d) = &mut self.desktop {
                    d.set_work_bottom_inset(0.0);
                }
                self.bar_ready = true;
                self.maybe_signal_guard_ready();
            }
            DockTransition::RevertToWindows11 { quit_dock_first } => {
                // Invalidate any older dock watchdog generation.
                DOCK_SWITCH_GEN.fetch_add(1, Ordering::SeqCst);
                hotkeys::set_mode(Taskbar::Windows11);
                if quit_dock_first {
                    let host_raw = self.host_hwnd.0 as isize;
                    let _ = std::thread::Builder::new()
                        .name("switch-to-win11".into())
                        .stack_size(128 << 10)
                        .spawn(move || {
                            spawn_dock("--quit");
                            for _ in 0..30 {
                                let has_dock = unsafe {
                                    FindWindowW(DOCK_WINDOW_CLASS, DOCK_WINDOW_TITLE).is_ok()
                                };
                                let has_tray = unsafe {
                                    FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()).is_ok()
                                };
                                if !has_dock && !has_tray {
                                    break;
                                }
                                std::thread::sleep(Duration::from_millis(25));
                            }
                            unsafe {
                                let _ = PostMessageW(
                                    Some(HWND(host_raw as *mut c_void)),
                                    WM_FINISH_SWITCH_WIN11,
                                    WPARAM(0),
                                    LPARAM(0),
                                );
                            }
                        });
                } else {
                    self.ensure_win11_taskbar_active();
                }
            }
        }
    }

    fn ensure_win11_taskbar_active(&mut self) {
        if !self.real_shell || self.bar_state != ActiveTaskbarState::Windows11 {
            return;
        }
        if self.taskbar.is_some() {
            return;
        }
        let dpi = primary_monitor_dpi();
        let bounds = taskbar_rect_for_primary_monitor(dpi);
        match TaskbarWindow::create(
            &self.d2d,
            self.host_hwnd,
            false,
            bounds,
            self.config_dir.clone(),
            self.theme,
        ) {
            Ok(tb) => {
                self.taskbar = Some(tb);
                self.session
                    .reserve_taskbar_area(scale_dip(TASKBAR_HEIGHT_DIP, dpi));
                if let Some(d) = &mut self.desktop {
                    d.set_work_bottom_inset(TASKBAR_HEIGHT_DIP as f32);
                }
                tray_host::start(self.host_hwnd, scale_dip(16, dpi) as u32);
            }
            Err(_) => {
                // Never leave the user with zero taskbar (#CONTRACT): exit non-zero so guard recovers!
                self.shutdown(1);
            }
        }
    }

    fn toggle_start(&mut self, focus_search: bool) {
        let anchor = if let Some(tb) = &self.taskbar {
            tb.window_rect()
        } else {
            let mon = primary_monitor_rect();
            RECT {
                left: mon.left,
                top: mon.bottom - 56,
                right: mon.right,
                bottom: mon.bottom,
            }
        };
        if let Some(start) = &mut self.start_menu {
            start.toggle(anchor, focus_search);
        }
    }

    fn toggle_show_desktop(&mut self) {
        if !self.real_shell {
            return;
        }
        if !self.hidden_by_show_desktop.is_empty() {
            let list = std::mem::take(&mut self.hidden_by_show_desktop);
            for raw in list.into_iter().rev() {
                let h = util::hwnd_from_isize(raw);
                unsafe {
                    if IsWindow(Some(h)).as_bool() && IsIconic(h).as_bool() {
                        let _ = ShowWindowAsync(h, SW_RESTORE);
                    }
                }
            }
            return;
        }
        let mut cache = std::collections::HashMap::new();
        let empty = std::collections::HashSet::new();
        let wins = util::enumerate_app_windows(&mut cache, &empty);
        let mut minimized = Vec::new();
        for w in wins {
            if !w.minimized {
                let h = util::hwnd_from_isize(w.hwnd);
                unsafe {
                    let _ = ShowWindowAsync(h, SW_MINIMIZE);
                }
                minimized.push(w.hwnd);
            }
        }
        self.hidden_by_show_desktop = minimized;
    }

    fn handle_hotkey(&mut self, action: usize) {
        match action {
            hotkeys::HK_START => self.toggle_start(false),
            hotkeys::HK_SEARCH => self.toggle_start(true),
            hotkeys::HK_EXPLORER => util::open_folder(None, false),
            hotkeys::HK_SHOW_DESKTOP => self.toggle_show_desktop(),
            hotkeys::HK_RUN => util::open_run_dialog(),
            hotkeys::HK_SETTINGS => util::launch_async("ms-settings:".into(), None, None),
            a if (hotkeys::HK_TASKBAR_BASE..hotkeys::HK_TASKBAR_BASE + 9).contains(&a) => {
                if let Some(tb) = &mut self.taskbar {
                    tb.activate_index(a - hotkeys::HK_TASKBAR_BASE, false);
                }
            }
            a if (hotkeys::HK_TASKBAR_NEW_BASE..hotkeys::HK_TASKBAR_NEW_BASE + 9).contains(&a) => {
                if let Some(tb) = &mut self.taskbar {
                    tb.activate_index(a - hotkeys::HK_TASKBAR_NEW_BASE, true);
                }
            }
            _ => {}
        }
    }

    fn handle_shell_hook(&mut self, event: usize, hwnd_raw: isize) {
        const HSHELL_WINDOWCREATED: usize = 1;
        const HSHELL_WINDOWDESTROYED: usize = 2;
        const HSHELL_WINDOWACTIVATED: usize = 4;
        const HSHELL_REDRAW: usize = 6;
        const HSHELL_FLASH: usize = 0x8006;
        const HSHELL_RUDEAPPACTIVATED: usize = 0x8004;

        match event {
            HSHELL_WINDOWCREATED => {
                if self.real_shell {
                    folder_redirect::maybe_redirect_window(util::hwnd_from_isize(hwnd_raw));
                }
                if let Some(tb) = &mut self.taskbar {
                    tb.refresh_windows();
                }
            }
            HSHELL_WINDOWDESTROYED
            | HSHELL_WINDOWACTIVATED
            | HSHELL_RUDEAPPACTIVATED
            | HSHELL_REDRAW => {
                if let Some(tb) = &mut self.taskbar {
                    tb.refresh_windows();
                }
            }
            HSHELL_FLASH => {
                if let Some(tb) = &mut self.taskbar {
                    tb.mark_flashing(hwnd_raw, true);
                }
            }
            _ => {}
        }
    }

    fn refresh_theme(&mut self) {
        self.theme = Theme::from_system();
        if let Some(d) = &mut self.desktop {
            d.set_theme(self.theme);
        }
        if let Some(t) = &mut self.taskbar {
            t.set_theme(self.theme);
        }
        if let Some(s) = &mut self.start_menu {
            s.set_theme(self.theme);
        }
    }

    fn handle_display_change(&mut self) {
        if !self.real_shell {
            return;
        }
        let mon = primary_monitor_rect();
        let dpi = primary_monitor_dpi();
        if let Some(d) = &self.desktop {
            unsafe {
                let _ = SetWindowPos(
                    d.hwnd,
                    Some(HWND_BOTTOM),
                    mon.left,
                    mon.top,
                    mon.right - mon.left,
                    mon.bottom - mon.top,
                    SWP_NOACTIVATE,
                );
            }
        }
        if let Some(t) = &self.taskbar {
            let r = taskbar_rect_for_primary_monitor(dpi);
            unsafe {
                let _ = SetWindowPos(
                    t.hwnd,
                    Some(HWND_TOPMOST),
                    r.left,
                    r.top,
                    r.right - r.left,
                    r.bottom - r.top,
                    SWP_NOACTIVATE,
                );
            }
            self.session
                .reserve_taskbar_area(scale_dip(TASKBAR_HEIGHT_DIP, dpi));
        }
    }

    fn shutdown(&mut self, exit_code: i32) {
        SHUTTING_DOWN.store(true, Ordering::SeqCst);
        DOCK_SWITCH_GEN.fetch_add(1, Ordering::SeqCst);
        if self.real_shell
            && matches!(
                self.bar_state,
                ActiveTaskbarState::DockActive { .. } | ActiveTaskbarState::SwitchingToDock { .. }
            )
        {
            spawn_dock("--quit");
        }
        hotkeys::stop();
        tray_host::stop();
        self.session.deactivate();
        if let Some(s) = self.start_menu.take() {
            unsafe {
                let _ = DestroyWindow(s.hwnd);
            }
        }
        if let Some(t) = self.taskbar.take() {
            unsafe {
                let _ = DestroyWindow(t.hwnd);
            }
        }
        if let Some(d) = self.desktop.take() {
            unsafe {
                let _ = DestroyWindow(d.hwnd);
            }
        }
        self.exit_code = Some(exit_code);
        unsafe {
            PostQuitMessage(exit_code);
        }
    }
}

fn spawn_dock(arg: &str) -> Option<std::process::Child> {
    let dock = kimpor_common::sibling(kimpor_common::DOCK_EXE)?;
    std::process::Command::new(dock).arg(arg).spawn().ok()
}

/// Spawns `kimpors-dock.exe --autostart` (if not already up), waits up to 5s for `KimporsDockMain`,
/// posts `WM_DOCK_READY`, and then monitors the dock process so if it exits for any reason we post
/// `WM_DOCK_FAILED_OR_EXITED` and immediately restore the Windows 11 taskbar!
fn supervise_dock_lifetime(host_raw: isize, generation: u64) {
    let host = HWND(host_raw as *mut c_void);
    let post_lost = || unsafe {
        let _ = PostMessageW(
            Some(host),
            WM_DOCK_FAILED_OR_EXITED,
            WPARAM(generation as usize),
            LPARAM(0),
        );
    };

    let existing_hwnd = unsafe { FindWindowW(DOCK_WINDOW_CLASS, DOCK_WINDOW_TITLE).ok() };
    let mut spawned_child = if existing_hwnd.is_none() {
        let Some(child) = spawn_dock("--autostart") else {
            post_lost();
            return;
        };
        Some(child)
    } else {
        None
    };

    // Wait up to DOCK_APPEAR_TIMEOUT_MS for `KimporsDockMain` to appear.
    let deadline = Instant::now() + Duration::from_millis(DOCK_APPEAR_TIMEOUT_MS);
    let mut dock_hwnd = existing_hwnd;
    while dock_hwnd.is_none() && Instant::now() < deadline {
        if SHUTTING_DOWN.load(Ordering::Relaxed)
            || DOCK_SWITCH_GEN.load(Ordering::SeqCst) != generation
        {
            return;
        }
        if let Some(ch) = spawned_child.as_mut() {
            if let Ok(Some(_)) = ch.try_wait() {
                // Dock exited immediately (crashed or refused to start)!
                dock_hwnd = unsafe { FindWindowW(DOCK_WINDOW_CLASS, DOCK_WINDOW_TITLE).ok() };
                if dock_hwnd.is_none() {
                    post_lost();
                    return;
                }
                break;
            }
        }
        dock_hwnd = unsafe { FindWindowW(DOCK_WINDOW_CLASS, DOCK_WINDOW_TITLE).ok() };
        if dock_hwnd.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    let Some(dock_hwnd) = dock_hwnd else {
        post_lost();
        return;
    };

    // Hand over taskbar & tray ownership to the dock now that its window exists.
    unsafe {
        let _ = PostMessageW(
            Some(host),
            WM_DOCK_READY,
            WPARAM(generation as usize),
            LPARAM(0),
        );
    }

    // Monitor the dock process until it exits or generation is superseded.
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(dock_hwnd, Some(&mut pid));
    }
    if pid != 0 {
        if let Ok(h) = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) } {
            loop {
                if SHUTTING_DOWN.load(Ordering::Relaxed)
                    || DOCK_SWITCH_GEN.load(Ordering::SeqCst) != generation
                {
                    unsafe {
                        let _ = CloseHandle(h);
                    }
                    return;
                }
                let w = unsafe { WaitForSingleObject(h, 500) };
                if w == WAIT_OBJECT_0 || w == WAIT_FAILED {
                    unsafe {
                        let _ = CloseHandle(h);
                    }
                    break;
                }
            }
        }
    } else {
        loop {
            if SHUTTING_DOWN.load(Ordering::Relaxed)
                || DOCK_SWITCH_GEN.load(Ordering::SeqCst) != generation
            {
                return;
            }
            if unsafe { !IsWindow(Some(dock_hwnd)).as_bool() } {
                break;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }

    if !SHUTTING_DOWN.load(Ordering::Relaxed)
        && DOCK_SWITCH_GEN.load(Ordering::SeqCst) == generation
    {
        post_lost();
    }
}

unsafe extern "system" fn host_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    if msg == WM_NCCREATE {
        let cs = &*(lp.0 as *const CREATESTRUCTW);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, cs.lpCreateParams as isize);
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ShellApp;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }

    // Handle confirmation dialog BEFORE borrowing `&mut ShellApp` to prevent re-entrancy UB (#32).
    if msg == WM_TASKBAR_RESTORE_EXPLORER {
        let is_real = (&*ptr).real_shell;
        if is_real {
            let res = MessageBoxW(
                None,
                w!("Restore Windows Explorer as your desktop shell now?"),
                w!("Kimpor Shell"),
                MB_YESNO | MB_ICONQUESTION,
            );
            if res == IDYES && IsWindow(Some(hwnd)).as_bool() {
                let fresh = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut ShellApp;
                if !fresh.is_null() {
                    (&mut *fresh).shutdown(guard_core::EXIT_RESTORE_EXPLORER as i32);
                }
            }
        }
        return LRESULT(0);
    }

    let app = &mut *ptr;

    if msg != 0 && msg == app.settings_msg {
        if app.real_shell {
            let wanted = read_taskbar(&app.config_dir);
            app.request_taskbar_mode(wanted);
        }
        return LRESULT(0);
    }
    if app.session.shell_hook_msg != 0 && msg == app.session.shell_hook_msg {
        app.handle_shell_hook(wp.0, lp.0);
        return LRESULT(0);
    }

    match msg {
        WM_DESKTOP_PAINTED_OK => {
            app.desktop_painted = true;
            app.maybe_signal_guard_ready();
            LRESULT(0)
        }
        WM_TASKBAR_PAINTED_OK => {
            app.bar_ready = true;
            app.maybe_signal_guard_ready();
            LRESULT(0)
        }
        WM_DOCK_READY => {
            app.on_dock_ready(wp.0 as u64);
            LRESULT(0)
        }
        WM_DOCK_FAILED_OR_EXITED => {
            app.on_dock_lost(wp.0 as u64);
            LRESULT(0)
        }
        WM_FINISH_SWITCH_WIN11 => {
            app.ensure_win11_taskbar_active();
            LRESULT(0)
        }
        tray_host::WM_TRAY_UPDATED => {
            if let Some(tb) = &mut app.taskbar {
                tb.refresh_tray();
            }
            LRESULT(0)
        }
        hotkeys::WM_SHELL_HOTKEY => {
            app.handle_hotkey(wp.0);
            LRESULT(0)
        }
        WM_TASKBAR_OPEN_START => {
            app.toggle_start(wp.0 != 0);
            LRESULT(0)
        }
        WM_TASKBAR_SHOW_DESKTOP => {
            app.toggle_show_desktop();
            LRESULT(0)
        }
        WM_TASKBAR_USE_DOCK => {
            if app.real_shell {
                let _ = write_taskbar(&app.config_dir, Taskbar::Kimpor);
                app.request_taskbar_mode(Taskbar::Kimpor);
            }
            LRESULT(0)
        }
        WM_START_PIN_TASKBAR => {
            for (name, target) in take_pending_taskbar_pins() {
                if let Some(tb) = &mut app.taskbar {
                    tb.pin_app(name, target);
                }
            }
            LRESULT(0)
        }
        WM_START_RESTORE_EXPLORER => {
            if app.real_shell {
                app.shutdown(guard_core::EXIT_RESTORE_EXPLORER as i32);
            }
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            app.refresh_theme();
            if wp.0 == SPI_SETDESKWALLPAPER.0 as usize {
                if let Some(d) = &app.desktop {
                    d.reload_wallpaper();
                }
            }
            LRESULT(0)
        }
        WM_DWMCOLORIZATIONCOLORCHANGED => {
            app.refresh_theme();
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            app.handle_display_change();
            LRESULT(0)
        }
        WM_QUERYENDSESSION => LRESULT(1),
        WM_ENDSESSION => {
            if wp.0 != 0 {
                app.shutdown(guard_core::EXIT_SESSION_END as i32);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            app.shutdown(0);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn main() {
    let preview = std::env::args().any(|a| a == "--preview");
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        // OleInitialize is required for desktop OLE Drag & Drop (RegisterDragDrop / DoDragDrop).
        let _ = OleInitialize(None);
    }

    let exit_code = match D2d::new().and_then(|d2d| ShellApp::create(d2d, preview)) {
        Ok(mut app) => {
            let mut msg = MSG::default();
            unsafe {
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            let code = app.exit_code.unwrap_or(msg.wParam.0 as i32);
            hotkeys::stop();
            tray_host::stop();
            app.session.deactivate();
            code
        }
        Err(_) => 1,
    };

    unsafe { OleUninitialize() };
    if exit_code != 0 {
        std::process::exit(exit_code);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dock_handover_keeps_taskbar_until_dock_appears_and_reverts_if_dock_crashes() {
        let s0 = ActiveTaskbarState::Windows11;
        // Request switch to Kimpor -> enters SwitchingToDock (Windows 11 taskbar still alive!)
        let (s1, tr1) = transition_on_request(s0, Taskbar::Kimpor, 1);
        assert_eq!(s1, ActiveTaskbarState::SwitchingToDock { generation: 1 });
        assert_eq!(tr1, DockTransition::SpawnDockAndWait { generation: 1 });

        // Dock fails to appear -> immediately reverts to Windows11 without calling --quit.
        let (s_fail, tr_fail) = transition_on_dock_lost(s1, 1);
        assert_eq!(s_fail, ActiveTaskbarState::Windows11);
        assert_eq!(
            tr_fail,
            DockTransition::RevertToWindows11 {
                quit_dock_first: false
            }
        );

        // Request switch again (gen 2), dock appears -> commits handover!
        let (s2, _) = transition_on_request(ActiveTaskbarState::Windows11, Taskbar::Kimpor, 2);
        let (s3, tr3) = transition_on_dock_ready(s2, 2);
        assert_eq!(s3, ActiveTaskbarState::DockActive { generation: 2 });
        assert_eq!(tr3, DockTransition::CommitDockHandover);

        // Stale gen 1 notification is ignored while gen 2 is active.
        let (s_stale, tr_stale) = transition_on_dock_lost(s3, 1);
        assert_eq!(s_stale, s3);
        assert_eq!(tr_stale, DockTransition::NoOp);

        // Dock crashes later (gen 2) -> reverts to Windows11 automatically!
        let (s4, tr4) = transition_on_dock_lost(s3, 2);
        assert_eq!(s4, ActiveTaskbarState::Windows11);
        assert_eq!(
            tr4,
            DockTransition::RevertToWindows11 {
                quit_dock_first: false
            }
        );

        // User requests Windows11 while dock is active -> quits dock first then restores Windows11.
        let (s5, tr5) = transition_on_request(s3, Taskbar::Windows11, 3);
        assert_eq!(s5, ActiveTaskbarState::Windows11);
        assert_eq!(
            tr5,
            DockTransition::RevertToWindows11 {
                quit_dock_first: true
            }
        );
    }
}
