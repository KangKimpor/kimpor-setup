//! `kimpor-shell.exe` — Windows 11 style desktop, taskbar, Start menu, tray host, hotkeys,
//! startup runner, and live taskbar switch between Windows 11 taskbar and Kimpor's Dock.
//!
//! Contracts & safety:
//! - `--self-test`: initializes COM + Direct2D + DirectWrite offscreen with zero windows, zero
//!   registry/disk side effects, and exits 0 (used by `install.ps1` before switching shells).
//! - `SETTINGS_CHANGED`: answers `LRESULT(1)` ONLY when the chosen taskbar is genuinely up
//!   (Windows 11: taskbar created + painted AND tray host running; Kimpor: dock window exists and
//!   handover accepted), else `LRESULT(0)`. Never blocks on the dock while handling it.
//! - Watchdog generation (S3): advances ONLY when a real transition starts or is cancelled (never
//!   on a duplicate `NoOp`), and monitors both dock process exit AND dock responsiveness
//!   (`IsHungAppWindow` + `SendMessageTimeoutW(WM_NULL)`).
//! - Re-entrancy safety (S10): stores `RefCell<ShellApp>` in `GWLP_USERDATA` and executes
//!   synchronous Win32 window calls (`DestroyWindow`, `SetWindowPos`, `MessageBoxW`) outside
//!   any active borrow.
//!
//! CLI:
//!   kimpor-shell.exe              Run as the Windows shell (falls back to side-by-side preview
//!                                 if Explorer or another shell already owns `GetShellWindow()`)
//!   kimpor-shell.exe --preview    Show desktop and taskbar in ordinary windows beside Explorer;
//!                                 changes nothing on the system
//!   kimpor-shell.exe --self-test  Side-effect-free startup self-test (exits 0 on success)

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
use desktop::{DesktopWindow, WM_DESKTOP_PAINTED_OK, WM_DESKTOP_RENDER_FAILED};
use kimpor_common::{config_dir, read_taskbar, write_taskbar, Taskbar};
use session::{
    is_real_shell, primary_monitor_dpi, primary_monitor_rect, scale_dip, signal_guard_ready,
    SessionRegistration, TASKBAR_HEIGHT_DIP,
};
use start_menu::{
    take_pending_taskbar_pins, StartMenu, WM_START_PIN_TASKBAR, WM_START_RESTORE_EXPLORER,
};
use std::cell::RefCell;
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use taskbar::{
    taskbar_rect_for_primary_monitor, TaskbarWindow, WM_TASKBAR_OPEN_START,
    WM_TASKBAR_PAINTED_OK, WM_TASKBAR_RENDER_FAILED, WM_TASKBAR_RESTORE_EXPLORER,
    WM_TASKBAR_SHOW_DESKTOP, WM_TASKBAR_USE_DOCK,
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
const DOCK_HUNG_STRIKES_LIMIT: u32 = 3;
const DOCK_WINDOW_CLASS: PCWSTR = w!("KimporsDock");
const DOCK_WINDOW_TITLE: PCWSTR = w!("KimporsDockMain");

static ACTIVE_DOCK_GEN: AtomicU64 = AtomicU64::new(0);
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

/// Pure state transitions for the Shell <-> Dock taskbar handoff contract (S3 + CHANGED CONTRACT).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActiveTaskbarState {
    Windows11,
    SwitchingToDock { generation: u64 },
    DockActive { generation: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DockTransition {
    NoOp,
    SpawnDockAndWait { generation: u64 },
    /// Dock window already exists right now (e.g. dock called `notify_shell()`): accept immediately
    /// and attach a watchdog on the existing dock window without spawning a duplicate process!
    AcceptExistingDock { generation: u64 },
    CommitDockHandover,
    RevertToWindows11 { quit_dock_first: bool },
}

/// Owns the generation counter so a `NoOp` NEVER bumps/invalidates an active dock watchdog (S3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TaskbarSupervisor {
    pub state: ActiveTaskbarState,
    pub active_generation: u64,
}

impl Default for TaskbarSupervisor {
    fn default() -> Self {
        Self {
            state: ActiveTaskbarState::Windows11,
            active_generation: 0,
        }
    }
}

impl TaskbarSupervisor {
    /// Handles a request to switch to `wanted`. When `wanted == Taskbar::Kimpor` and
    /// `dock_already_exists == true`, accepts handover synchronously and attaches a watchdog.
    pub fn request(&mut self, wanted: Taskbar, dock_already_exists: bool) -> DockTransition {
        match (self.state, wanted) {
            (ActiveTaskbarState::Windows11, Taskbar::Windows11) => DockTransition::NoOp,
            (ActiveTaskbarState::DockActive { .. }, Taskbar::Kimpor) => DockTransition::NoOp,
            (ActiveTaskbarState::SwitchingToDock { .. }, Taskbar::Kimpor) => {
                // Critical S3 fix: NEVER bump `active_generation` on duplicate Kimpor request!
                DockTransition::NoOp
            }
            (ActiveTaskbarState::Windows11, Taskbar::Kimpor) => {
                self.active_generation += 1;
                let g = self.active_generation;
                if dock_already_exists {
                    self.state = ActiveTaskbarState::DockActive { generation: g };
                    DockTransition::AcceptExistingDock { generation: g }
                } else {
                    self.state = ActiveTaskbarState::SwitchingToDock { generation: g };
                    DockTransition::SpawnDockAndWait { generation: g }
                }
            }
            (ActiveTaskbarState::SwitchingToDock { .. }, Taskbar::Windows11)
            | (ActiveTaskbarState::DockActive { .. }, Taskbar::Windows11) => {
                self.active_generation += 1;
                self.state = ActiveTaskbarState::Windows11;
                DockTransition::RevertToWindows11 {
                    quit_dock_first: true,
                }
            }
        }
    }

    pub fn on_dock_ready(&mut self, generation: u64) -> DockTransition {
        match self.state {
            ActiveTaskbarState::SwitchingToDock { generation: g } if g == generation => {
                self.state = ActiveTaskbarState::DockActive { generation };
                DockTransition::CommitDockHandover
            }
            _ => DockTransition::NoOp,
        }
    }

    pub fn on_dock_lost(&mut self, generation: u64) -> DockTransition {
        match self.state {
            ActiveTaskbarState::SwitchingToDock { generation: g }
            | ActiveTaskbarState::DockActive { generation: g }
                if g == generation =>
            {
                self.active_generation += 1;
                self.state = ActiveTaskbarState::Windows11;
                DockTransition::RevertToWindows11 {
                    quit_dock_first: false,
                }
            }
            _ => DockTransition::NoOp,
        }
    }
}

struct ShellApp {
    d2d: D2d,
    host_hwnd: HWND,
    real_shell: bool,
    config_dir: PathBuf,
    settings_msg: u32,
    theme: Theme,
    supervisor: TaskbarSupervisor,
    session: SessionRegistration,
    desktop: Option<Box<DesktopWindow>>,
    taskbar: Option<Box<TaskbarWindow>>,
    start_menu: Option<StartMenu>,
    hidden_by_show_desktop: Vec<isize>,
    desktop_painted: bool,
    bar_ready: bool,
    guard_signaled: bool,
    exit_code: Option<i32>,
}

/// Win32 operations executed AFTER dropping the `RefCell<ShellApp>` borrow (S10).
struct DeferredShellOps {
    destroy_hwnds: Vec<HWND>,
    reposition_windows: Vec<(HWND, HWND, RECT)>,
    toggle_start: Option<(RECT, bool)>,
    post_quit: Option<i32>,
    ask_restore_explorer_confirm: bool,
}

impl Default for DeferredShellOps {
    fn default() -> Self {
        Self {
            destroy_hwnds: Vec::new(),
            reposition_windows: Vec::new(),
            toggle_start: None,
            post_quit: None,
            ask_restore_explorer_confirm: false,
        }
    }
}

impl ShellApp {
    fn create(d2d: D2d, preview_flag: bool) -> windows::core::Result<Box<RefCell<Self>>> {
        let real_shell = is_real_shell(preview_flag);
        let cfg_dir = if real_shell {
            config_dir()
        } else if let Some(dir) = std::env::var_os("KIMPOR_CONFIG_DIR").filter(|v| !v.is_empty()) {
            PathBuf::from(dir)
        } else {
            std::env::temp_dir().join(format!("kimpor-preview-{}", std::process::id()))
        };
        let theme = Theme::from_system();
        let wanted_initial = if real_shell {
            read_taskbar(&cfg_dir)
        } else {
            Taskbar::Windows11
        };

        let cell = Box::new(RefCell::new(Self {
            d2d,
            host_hwnd: HWND::default(),
            real_shell,
            config_dir: cfg_dir,
            settings_msg: 0,
            theme,
            supervisor: TaskbarSupervisor::default(),
            session: SessionRegistration::default(),
            desktop: None,
            taskbar: None,
            start_menu: None,
            hidden_by_show_desktop: Vec::new(),
            desktop_painted: false,
            bar_ready: false,
            guard_signaled: false,
            exit_code: None,
        }));

        let (host_hwnd, settings_msg) = unsafe {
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

            let settings_msg = RegisterWindowMessageW(kimpor_common::SETTINGS_CHANGED);
            let ptr: *const RefCell<Self> = &*cell;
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
                Some(ptr.cast::<c_void>()),
            )?;
            (hwnd, settings_msg)
        };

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

        let bottom_inset = if real_shell {
            TASKBAR_HEIGHT_DIP as f32
        } else {
            0.0
        };

        {
            let mut app = cell.borrow_mut();
            app.host_hwnd = host_hwnd;
            app.settings_msg = settings_msg;

            app.desktop = Some(DesktopWindow::create(
                &app.d2d,
                host_hwnd,
                preview,
                desk_bounds,
                bottom_inset,
                app.config_dir.clone(),
                app.theme,
            )?);

            app.start_menu = Some(StartMenu::create(
                &app.d2d,
                host_hwnd,
                preview,
                app.config_dir.clone(),
                app.theme,
            )?);

            app.taskbar = Some(TaskbarWindow::create(
                &app.d2d,
                host_hwnd,
                preview,
                tb_bounds,
                app.config_dir.clone(),
                app.theme,
            )?);
            app.bar_ready = app.taskbar.as_ref().is_some_and(|t| t.has_painted());

            if real_shell {
                let desk_hwnd = app.desktop.as_ref().map_or(HWND::default(), |d| d.hwnd);
                app.session.activate(desk_hwnd, host_hwnd);
                let h_px = scale_dip(TASKBAR_HEIGHT_DIP, dpi);
                app.session.reserve_taskbar_area(h_px);
                if !tray_host::start(host_hwnd, scale_dip(16, dpi) as u32) {
                    return Err(E_FAIL.into());
                }
                hotkeys::start(host_hwnd, Taskbar::Windows11);
                startup::run_once_per_signin_async(app.config_dir.clone());

                if wanted_initial == Taskbar::Kimpor {
                    let mut ops = DeferredShellOps::default();
                    let _ = app.request_taskbar_mode(Taskbar::Kimpor, false, &mut ops);
                }
            }
        }

        Ok(cell)
    }

    fn maybe_signal_guard_ready(&mut self) {
        if self.real_shell && !self.guard_signaled && self.desktop_painted && self.bar_ready {
            self.guard_signaled = true;
            signal_guard_ready();
        }
    }

    /// Handles `SETTINGS_CHANGED` synchronously per the updated `kimpor_common::notify_shell()`
    /// contract. NEVER blocks on the dock. Returns `true` (`LRESULT(1)`) ONLY when the chosen
    /// taskbar is genuinely up!
    fn handle_settings_changed(&mut self, ops: &mut DeferredShellOps) -> bool {
        if !self.real_shell {
            return false;
        }
        let wanted = read_taskbar(&self.config_dir);
        match wanted {
            Taskbar::Windows11 => {
                // Cancel any active dock watchdog without blocking on dock exit!
                let action = self.supervisor.request(Taskbar::Windows11, false);
                ACTIVE_DOCK_GEN.store(self.supervisor.active_generation, Ordering::SeqCst);
                hotkeys::set_mode(Taskbar::Windows11);

                let ok = self.ensure_win11_taskbar_and_tray_sync();
                if ok && matches!(action, DockTransition::RevertToWindows11 { .. }) {
                    // Schedule an async `TaskbarCreated` re-broadcast after the dock finishes quitting
                    // so all tray icons re-register with our `Shell_TrayWnd`, without blocking here.
                    let _ = std::thread::Builder::new()
                        .name("tray-reask".into())
                        .stack_size(64 << 10)
                        .spawn(|| {
                            for _ in 0..20 {
                                let has_dock = unsafe {
                                    FindWindowW(DOCK_WINDOW_CLASS, DOCK_WINDOW_TITLE).is_ok()
                                };
                                if !has_dock {
                                    break;
                                }
                                std::thread::sleep(Duration::from_millis(50));
                            }
                            if tray_host::is_running() {
                                tray_host::broadcast_taskbar_created();
                            }
                        });
                }
                ok
            }
            Taskbar::Kimpor => {
                let dock_hwnd = unsafe {
                    FindWindowW(DOCK_WINDOW_CLASS, DOCK_WINDOW_TITLE)
                        .ok()
                        .filter(|h| !h.is_invalid())
                };
                if let Some(dh) = dock_hwnd {
                    let action = self.supervisor.request(Taskbar::Kimpor, true);
                    match action {
                        DockTransition::NoOp => {
                            matches!(self.supervisor.state, ActiveTaskbarState::DockActive { .. })
                        }
                        DockTransition::AcceptExistingDock { generation } => {
                            ACTIVE_DOCK_GEN.store(generation, Ordering::SeqCst);
                            self.commit_dock_handover(ops);
                            let host_raw = self.host_hwnd.0 as isize;
                            let dock_raw = dh.0 as isize;
                            let _ = std::thread::Builder::new()
                                .name("dock-watchdog".into())
                                .stack_size(128 << 10)
                                .spawn(move || {
                                    watch_dock_window(host_raw, dock_raw, generation);
                                });
                            true
                        }
                        _ => false,
                    }
                } else {
                    // Dock window does not exist yet: start async launch without blocking,
                    // and return 0 because Kimpor's Dock is NOT up yet!
                    let _ = self.request_taskbar_mode(Taskbar::Kimpor, false, ops);
                    false
                }
            }
        }
    }

    fn request_taskbar_mode(
        &mut self,
        wanted: Taskbar,
        quit_dock_if_win11: bool,
        ops: &mut DeferredShellOps,
    ) -> bool {
        if !self.real_shell {
            return false;
        }
        let dock_exists = unsafe {
            FindWindowW(DOCK_WINDOW_CLASS, DOCK_WINDOW_TITLE)
                .ok()
                .filter(|h| !h.is_invalid())
        };
        let action = self.supervisor.request(wanted, dock_exists.is_some());
        match action {
            DockTransition::NoOp => {
                // CRITICAL (S3): Do NOT touch ACTIVE_DOCK_GEN on NoOp!
                match wanted {
                    Taskbar::Windows11 => {
                        self.taskbar.as_ref().is_some_and(|t| t.has_painted())
                            && tray_host::is_running()
                    }
                    Taskbar::Kimpor => {
                        matches!(self.supervisor.state, ActiveTaskbarState::DockActive { .. })
                    }
                }
            }
            DockTransition::SpawnDockAndWait { generation } => {
                ACTIVE_DOCK_GEN.store(generation, Ordering::SeqCst);
                let host_raw = self.host_hwnd.0 as isize;
                let _ = std::thread::Builder::new()
                    .name("dock-watchdog".into())
                    .stack_size(128 << 10)
                    .spawn(move || supervise_dock_lifetime(host_raw, generation));
                false
            }
            DockTransition::AcceptExistingDock { generation } => {
                ACTIVE_DOCK_GEN.store(generation, Ordering::SeqCst);
                self.commit_dock_handover(ops);
                if let Some(dh) = dock_exists {
                    let host_raw = self.host_hwnd.0 as isize;
                    let dock_raw = dh.0 as isize;
                    let _ = std::thread::Builder::new()
                        .name("dock-watchdog".into())
                        .stack_size(128 << 10)
                        .spawn(move || watch_dock_window(host_raw, dock_raw, generation));
                }
                true
            }
            DockTransition::CommitDockHandover => {
                self.commit_dock_handover(ops);
                true
            }
            DockTransition::RevertToWindows11 { quit_dock_first } => {
                ACTIVE_DOCK_GEN.store(self.supervisor.active_generation, Ordering::SeqCst);
                hotkeys::set_mode(Taskbar::Windows11);
                if quit_dock_first && quit_dock_if_win11 {
                    let host_raw = self.host_hwnd.0 as isize;
                    let _ = std::thread::Builder::new()
                        .name("switch-to-win11".into())
                        .stack_size(128 << 10)
                        .spawn(move || {
                            let _ = spawn_dock("--quit");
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
                    false
                } else {
                    self.ensure_win11_taskbar_and_tray_sync()
                }
            }
        }
    }

    fn on_dock_ready(&mut self, generation: u64, ops: &mut DeferredShellOps) {
        if !self.real_shell {
            return;
        }
        if self.supervisor.on_dock_ready(generation) == DockTransition::CommitDockHandover {
            self.commit_dock_handover(ops);
        }
    }

    fn on_dock_lost(&mut self, generation: u64, ops: &mut DeferredShellOps) {
        if !self.real_shell || SHUTTING_DOWN.load(Ordering::Relaxed) {
            return;
        }
        if matches!(
            self.supervisor.on_dock_lost(generation),
            DockTransition::RevertToWindows11 { .. }
        ) {
            ACTIVE_DOCK_GEN.store(self.supervisor.active_generation, Ordering::SeqCst);
            hotkeys::set_mode(Taskbar::Windows11);
            if !self.ensure_win11_taskbar_and_tray_sync() {
                self.begin_shutdown(1, ops);
            }
        }
    }

    fn commit_dock_handover(&mut self, ops: &mut DeferredShellOps) {
        if let Some(s) = &self.start_menu {
            s.hide();
        }
        hotkeys::set_mode(Taskbar::Kimpor);
        tray_host::stop();
        if let Some(tb) = self.taskbar.take() {
            ops.destroy_hwnds.push(tb.hwnd);
        }
        self.session.reserve_taskbar_area(0);
        if let Some(d) = &mut self.desktop {
            d.set_work_bottom_inset(0.0);
        }
        self.bar_ready = true;
        self.maybe_signal_guard_ready();
    }

    /// Synchronously ensures our Windows 11 taskbar is created+painted AND tray host is running.
    fn ensure_win11_taskbar_and_tray_sync(&mut self) -> bool {
        if !self.real_shell || self.supervisor.state != ActiveTaskbarState::Windows11 {
            return false;
        }
        let dpi = primary_monitor_dpi();
        if self.taskbar.is_none() {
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
                }
                Err(_) => return false,
            }
        } else if let Some(tb) = &mut self.taskbar {
            if !tb.has_painted() && !tb.paint_now() {
                return false;
            }
        }

        let tray_ok = tray_host::start(self.host_hwnd, scale_dip(16, dpi) as u32);
        if !tray_ok {
            return false;
        }

        self.session
            .reserve_taskbar_area(scale_dip(TASKBAR_HEIGHT_DIP, dpi));
        if let Some(d) = &mut self.desktop {
            d.set_work_bottom_inset(TASKBAR_HEIGHT_DIP as f32);
        }
        self.bar_ready = true;
        self.maybe_signal_guard_ready();
        self.taskbar.as_ref().is_some_and(|t| t.has_painted()) && tray_host::is_running()
    }

    fn prepare_toggle_start(&self, focus_search: bool, ops: &mut DeferredShellOps) {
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
        ops.toggle_start = Some((anchor, focus_search));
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

    fn handle_hotkey(&mut self, action: usize, ops: &mut DeferredShellOps) {
        match action {
            hotkeys::HK_START => self.prepare_toggle_start(false, ops),
            hotkeys::HK_SEARCH => self.prepare_toggle_start(true, ops),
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
        if let Some(s) = &self.start_menu {
            s.set_theme(self.theme);
        }
    }

    fn handle_display_change(&mut self, ops: &mut DeferredShellOps) {
        if !self.real_shell {
            return;
        }
        let mon = primary_monitor_rect();
        let dpi = primary_monitor_dpi();
        if let Some(d) = &self.desktop {
            ops.reposition_windows.push((d.hwnd, HWND_BOTTOM, mon));
        }
        if let Some(t) = &self.taskbar {
            let r = taskbar_rect_for_primary_monitor(dpi);
            ops.reposition_windows.push((t.hwnd, HWND_TOPMOST, r));
            self.session
                .reserve_taskbar_area(scale_dip(TASKBAR_HEIGHT_DIP, dpi));
        }
    }

    fn begin_shutdown(&mut self, exit_code: i32, ops: &mut DeferredShellOps) {
        SHUTTING_DOWN.store(true, Ordering::SeqCst);
        ACTIVE_DOCK_GEN.fetch_add(1, Ordering::SeqCst);
        if self.real_shell
            && matches!(
                self.supervisor.state,
                ActiveTaskbarState::DockActive { .. } | ActiveTaskbarState::SwitchingToDock { .. }
            )
        {
            let _ = spawn_dock("--quit");
        }
        hotkeys::stop();
        tray_host::stop();
        self.session.deactivate();
        let _ = self.start_menu.take();
        if let Some(t) = self.taskbar.take() {
            ops.destroy_hwnds.push(t.hwnd);
        }
        if let Some(d) = self.desktop.take() {
            ops.destroy_hwnds.push(d.hwnd);
        }
        self.exit_code = Some(exit_code);
        ops.post_quit = Some(exit_code);
    }
}

fn spawn_dock(arg: &str) -> Option<std::process::Child> {
    let dock = kimpor_common::sibling(kimpor_common::DOCK_EXE)?;
    std::process::Command::new(dock).arg(arg).spawn().ok()
}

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

    let deadline = Instant::now() + Duration::from_millis(DOCK_APPEAR_TIMEOUT_MS);
    let mut dock_hwnd = existing_hwnd;
    while dock_hwnd.is_none() && Instant::now() < deadline {
        if SHUTTING_DOWN.load(Ordering::Relaxed)
            || ACTIVE_DOCK_GEN.load(Ordering::SeqCst) != generation
        {
            return;
        }
        if let Some(ch) = spawned_child.as_mut() {
            if let Ok(Some(_)) = ch.try_wait() {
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

    unsafe {
        let _ = PostMessageW(
            Some(host),
            WM_DOCK_READY,
            WPARAM(generation as usize),
            LPARAM(0),
        );
    }

    watch_dock_window(host_raw, dock_hwnd.0 as isize, generation);
}

/// Watches an active `KimporsDockMain` window for process exit OR unresponsiveness (S3).
fn watch_dock_window(host_raw: isize, dock_raw: isize, generation: u64) {
    let host = HWND(host_raw as *mut c_void);
    let dock_hwnd = HWND(dock_raw as *mut c_void);
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(dock_hwnd, Some(&mut pid));
    }
    let proc_handle = if pid != 0 {
        unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid).ok() }
    } else {
        None
    };

    let mut hung_strikes = 0u32;
    loop {
        if SHUTTING_DOWN.load(Ordering::Relaxed)
            || ACTIVE_DOCK_GEN.load(Ordering::SeqCst) != generation
        {
            if let Some(h) = proc_handle {
                unsafe {
                    let _ = CloseHandle(h);
                }
            }
            return;
        }

        if let Some(h) = proc_handle {
            let w = unsafe { WaitForSingleObject(h, 1_500) };
            if w == WAIT_OBJECT_0 || w == WAIT_FAILED {
                unsafe {
                    let _ = CloseHandle(h);
                }
                break;
            }
        } else {
            std::thread::sleep(Duration::from_millis(1_500));
        }

        if !unsafe { IsWindow(Some(dock_hwnd)).as_bool() } {
            if let Some(h) = proc_handle {
                unsafe {
                    let _ = CloseHandle(h);
                }
            }
            break;
        }

        if !is_window_responsive(dock_hwnd) {
            hung_strikes += 1;
            if hung_strikes >= DOCK_HUNG_STRIKES_LIMIT {
                if let Some(h) = proc_handle {
                    unsafe {
                        let _ = CloseHandle(h);
                    }
                }
                break;
            }
        } else {
            hung_strikes = 0;
        }
    }

    if !SHUTTING_DOWN.load(Ordering::Relaxed)
        && ACTIVE_DOCK_GEN.load(Ordering::SeqCst) == generation
    {
        unsafe {
            let _ = PostMessageW(
                Some(host),
                WM_DOCK_FAILED_OR_EXITED,
                WPARAM(generation as usize),
                LPARAM(0),
            );
        }
    }
}

fn is_window_responsive(hwnd: HWND) -> bool {
    unsafe {
        if !IsWindow(Some(hwnd)).as_bool() || IsHungAppWindow(hwnd).as_bool() {
            return false;
        }
        let mut res = 0usize;
        SendMessageTimeoutW(
            hwnd,
            WM_NULL,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            1_500,
            Some(&mut res),
        )
        .0 != 0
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
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<ShellApp>;
    if ptr.is_null() {
        return DefWindowProcW(hwnd, msg, wp, lp);
    }
    let cell = &*ptr;

    let mut ops = DeferredShellOps::default();
    let result = {
        let Ok(mut app) = cell.try_borrow_mut() else {
            return DefWindowProcW(hwnd, msg, wp, lp);
        };

        if msg != 0 && msg == app.settings_msg {
            let ok = app.handle_settings_changed(&mut ops);
            Some(LRESULT(if ok { 1 } else { 0 }))
        } else if app.session.shell_hook_msg != 0 && msg == app.session.shell_hook_msg {
            app.handle_shell_hook(wp.0, lp.0);
            Some(LRESULT(0))
        } else {
            match msg {
                WM_DESKTOP_PAINTED_OK => {
                    app.desktop_painted = true;
                    app.maybe_signal_guard_ready();
                    Some(LRESULT(0))
                }
                WM_TASKBAR_PAINTED_OK => {
                    app.bar_ready = true;
                    app.maybe_signal_guard_ready();
                    Some(LRESULT(0))
                }
                WM_TASKBAR_RENDER_FAILED | WM_DESKTOP_RENDER_FAILED => {
                    // Ongoing render failure (S6): exit non-zero so guard restarts/recovers.
                    if app.real_shell {
                        app.begin_shutdown(2, &mut ops);
                    }
                    Some(LRESULT(0))
                }
                WM_DOCK_READY => {
                    app.on_dock_ready(wp.0 as u64, &mut ops);
                    Some(LRESULT(0))
                }
                WM_DOCK_FAILED_OR_EXITED => {
                    app.on_dock_lost(wp.0 as u64, &mut ops);
                    Some(LRESULT(0))
                }
                WM_FINISH_SWITCH_WIN11 => {
                    if !app.ensure_win11_taskbar_and_tray_sync() {
                        app.begin_shutdown(1, &mut ops);
                    }
                    Some(LRESULT(0))
                }
                tray_host::WM_TRAY_UPDATED => {
                    if let Some(tb) = &mut app.taskbar {
                        tb.refresh_tray();
                    }
                    Some(LRESULT(0))
                }
                hotkeys::WM_SHELL_HOTKEY => {
                    app.handle_hotkey(wp.0, &mut ops);
                    Some(LRESULT(0))
                }
                WM_TASKBAR_OPEN_START => {
                    app.prepare_toggle_start(wp.0 != 0, &mut ops);
                    Some(LRESULT(0))
                }
                WM_TASKBAR_SHOW_DESKTOP => {
                    app.toggle_show_desktop();
                    Some(LRESULT(0))
                }
                WM_TASKBAR_USE_DOCK => {
                    if app.real_shell {
                        let _ = write_taskbar(&app.config_dir, Taskbar::Kimpor);
                        let _ = app.request_taskbar_mode(Taskbar::Kimpor, false, &mut ops);
                    }
                    Some(LRESULT(0))
                }
                WM_TASKBAR_RESTORE_EXPLORER => {
                    if app.real_shell {
                        ops.ask_restore_explorer_confirm = true;
                    }
                    Some(LRESULT(0))
                }
                WM_START_PIN_TASKBAR => {
                    for (name, target) in take_pending_taskbar_pins() {
                        if let Some(tb) = &mut app.taskbar {
                            tb.pin_app(name, target);
                        }
                    }
                    Some(LRESULT(0))
                }
                WM_START_RESTORE_EXPLORER => {
                    if app.real_shell {
                        app.begin_shutdown(guard_core::EXIT_RESTORE_EXPLORER as i32, &mut ops);
                    }
                    Some(LRESULT(0))
                }
                WM_SETTINGCHANGE => {
                    app.refresh_theme();
                    if wp.0 == SPI_SETDESKWALLPAPER.0 as usize {
                        if let Some(d) = &app.desktop {
                            d.reload_wallpaper();
                        }
                    }
                    Some(LRESULT(0))
                }
                WM_DWMCOLORIZATIONCOLORCHANGED => {
                    app.refresh_theme();
                    Some(LRESULT(0))
                }
                WM_DISPLAYCHANGE => {
                    app.handle_display_change(&mut ops);
                    Some(LRESULT(0))
                }
                WM_QUERYENDSESSION => Some(LRESULT(1)),
                WM_ENDSESSION => {
                    if wp.0 != 0 {
                        app.begin_shutdown(guard_core::EXIT_SESSION_END as i32, &mut ops);
                    }
                    Some(LRESULT(0))
                }
                WM_CLOSE => {
                    app.begin_shutdown(0, &mut ops);
                    Some(LRESULT(0))
                }
                _ => None,
            }
        }
    }; // RefCell<ShellApp> borrow DROPPED before any synchronous Win32 window calls (S10)!

    // Execute deferred Win32 calls safely outside any `&mut ShellApp` borrow.
    for h in ops.destroy_hwnds {
        if !h.is_invalid() {
            let _ = DestroyWindow(h);
        }
    }
    for (h, z, r) in ops.reposition_windows {
        if !h.is_invalid() {
            let _ = SetWindowPos(
                h,
                Some(z),
                r.left,
                r.top,
                r.right - r.left,
                r.bottom - r.top,
                SWP_NOACTIVATE,
            );
        }
    }
    if let Some((anchor, focus_search)) = ops.toggle_start {
        if let Ok(app) = cell.try_borrow() {
            if let Some(s) = &app.start_menu {
                s.toggle(anchor, focus_search);
            }
        }
    }
    if ops.ask_restore_explorer_confirm {
        let res = MessageBoxW(
            None,
            w!("Restore Windows Explorer as your desktop shell now?"),
            w!("Kimpor Shell"),
            MB_YESNO | MB_ICONQUESTION,
        );
        if res == IDYES && IsWindow(Some(hwnd)).as_bool() {
            let mut shut_ops = DeferredShellOps::default();
            if let Ok(mut app) = cell.try_borrow_mut() {
                app.begin_shutdown(guard_core::EXIT_RESTORE_EXPLORER as i32, &mut shut_ops);
            }
            for h in shut_ops.destroy_hwnds {
                if !h.is_invalid() {
                    let _ = DestroyWindow(h);
                }
            }
            if let Some(code) = shut_ops.post_quit {
                PostQuitMessage(code);
            }
        }
    }
    if let Some(code) = ops.post_quit {
        PostQuitMessage(code);
    }

    result.unwrap_or_else(|| DefWindowProcW(hwnd, msg, wp, lp))
}

/// Side-effect-free startup self-test for `install.ps1` (S1): verifies COM + Direct2D + DirectWrite
/// initialize cleanly without creating any window, touching the registry, or writing any file.
fn run_self_test() -> i32 {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let hr = OleInitialize(None);
        if hr.is_err() {
            return 2;
        }
        let ok = D2d::new().is_ok();
        OleUninitialize();
        if ok { 0 } else { 3 }
    }
}

fn main() {
    if std::env::args().any(|a| a == "--self-test") {
        std::process::exit(run_self_test());
    }

    let preview = std::env::args().any(|a| a == "--preview");
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _ = OleInitialize(None);
    }

    let exit_code = match D2d::new().and_then(|d2d| ShellApp::create(d2d, preview)) {
        Ok(app_cell) => {
            let mut msg = MSG::default();
            unsafe {
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            let code = app_cell
                .borrow()
                .exit_code
                .unwrap_or(msg.wParam.0 as i32);
            hotkeys::stop();
            tray_host::stop();
            let host_hwnd = app_cell.borrow().host_hwnd;
            if !host_hwnd.is_invalid() {
                unsafe {
                    SetWindowLongPtrW(host_hwnd, GWLP_USERDATA, 0);
                }
            }
            app_cell.borrow_mut().session.deactivate();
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
        let mut sup = TaskbarSupervisor::default();

        // Request switch to Kimpor (dock not up yet) -> enters SwitchingToDock (gen 1)
        let tr1 = sup.request(Taskbar::Kimpor, false);
        assert_eq!(sup.state, ActiveTaskbarState::SwitchingToDock { generation: 1 });
        assert_eq!(tr1, DockTransition::SpawnDockAndWait { generation: 1 });
        assert_eq!(sup.active_generation, 1);

        // CRITICAL S3 regression test: a second switch-to-Kimpor request while switching MUST NOT
        // bump active_generation (otherwise it would kill the running watchdog!).
        let tr_dup = sup.request(Taskbar::Kimpor, false);
        assert_eq!(tr_dup, DockTransition::NoOp);
        assert_eq!(sup.active_generation, 1);
        assert_eq!(sup.state, ActiveTaskbarState::SwitchingToDock { generation: 1 });

        // Dock fails to appear -> immediately reverts to Windows11 without calling --quit.
        let tr_fail = sup.on_dock_lost(1);
        assert_eq!(sup.state, ActiveTaskbarState::Windows11);
        assert_eq!(
            tr_fail,
            DockTransition::RevertToWindows11 {
                quit_dock_first: false
            }
        );

        // Request switch again (gen 3), dock appears -> commits handover!
        let tr2 = sup.request(Taskbar::Kimpor, false);
        let gen2 = sup.active_generation;
        assert_eq!(tr2, DockTransition::SpawnDockAndWait { generation: gen2 });
        let tr3 = sup.on_dock_ready(gen2);
        assert_eq!(sup.state, ActiveTaskbarState::DockActive { generation: gen2 });
        assert_eq!(tr3, DockTransition::CommitDockHandover);

        // Duplicate Kimpor request while DockActive ALSO leaves active_generation untouched!
        assert_eq!(sup.request(Taskbar::Kimpor, true), DockTransition::NoOp);
        assert_eq!(sup.active_generation, gen2);

        // Stale gen 1 notification is ignored while gen2 is active.
        assert_eq!(sup.on_dock_lost(1), DockTransition::NoOp);
        assert_eq!(sup.state, ActiveTaskbarState::DockActive { generation: gen2 });

        // Dock crashes or hangs later (gen2) -> reverts to Windows11 automatically!
        let tr4 = sup.on_dock_lost(gen2);
        assert_eq!(sup.state, ActiveTaskbarState::Windows11);
        assert_eq!(
            tr4,
            DockTransition::RevertToWindows11 {
                quit_dock_first: false
            }
        );

        // Existing dock already present (e.g. dock called notify_shell()) -> AcceptExistingDock immediately!
        let tr_existing = sup.request(Taskbar::Kimpor, true);
        let gen3 = sup.active_generation;
        assert_eq!(tr_existing, DockTransition::AcceptExistingDock { generation: gen3 });
        assert_eq!(sup.state, ActiveTaskbarState::DockActive { generation: gen3 });

        // User requests Windows11 while dock is active -> quits dock first then restores Windows11.
        let tr5 = sup.request(Taskbar::Windows11, true);
        assert_eq!(sup.state, ActiveTaskbarState::Windows11);
        assert_eq!(
            tr5,
            DockTransition::RevertToWindows11 {
                quit_dock_first: true
            }
        );
    }
}
