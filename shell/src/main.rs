//! `kimpor-shell.exe` — Windows 11 style desktop, taskbar, Start menu, tray host, hotkeys,
//! startup runner, and live taskbar switch between Windows 11 taskbar and Kimpor's Dock.
//!
//! CLI:
//!   kimpor-shell.exe            Run as the Windows shell (falls back to safe side-by-side mode
//!                               if another shell window is already active)
//!   kimpor-shell.exe --preview  Show desktop and taskbar in ordinary windows beside Explorer;
//!                               changes nothing on the system

#![windows_subsystem = "windows"]

mod d2d;
mod desktop;
#[allow(dead_code)]
mod guard_core;
mod folder_redirect;
mod hotkeys;
mod session;
mod start_menu;
mod startup;
mod taskbar;
mod theme;
mod tray_host;
mod util;

use d2d::D2d;
use desktop::DesktopWindow;
use kimpor_common::{config_dir, read_taskbar, write_taskbar, Taskbar};
use session::{is_real_shell, primary_monitor_dpi, primary_monitor_rect, scale_dip, SessionRegistration, TASKBAR_HEIGHT_DIP};
use start_menu::{StartMenu, WM_START_PIN_TASKBAR, WM_START_RESTORE_EXPLORER};
use std::ffi::c_void;
use std::path::PathBuf;
use taskbar::{
    taskbar_rect_for_primary_monitor, TaskbarWindow, WM_TASKBAR_OPEN_START,
    WM_TASKBAR_RESTORE_EXPLORER, WM_TASKBAR_SHOW_DESKTOP, WM_TASKBAR_USE_DOCK,
};
use theme::Theme;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::*;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::{SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2};
use windows::Win32::UI::WindowsAndMessaging::*;

const WM_FINISH_SWITCH_WIN11: u32 = WM_APP + 70;

struct ShellApp {
    d2d: D2d,
    host_hwnd: HWND,
    real_shell: bool,
    config_dir: PathBuf,
    settings_msg: u32,
    theme: Theme,
    taskbar_mode: Taskbar,
    session: SessionRegistration,
    desktop: Option<Box<DesktopWindow>>,
    taskbar: Option<Box<TaskbarWindow>>,
    start_menu: Option<Box<StartMenu>>,
    hidden_by_show_desktop: Vec<isize>,
    exit_code: Option<i32>,
}

impl ShellApp {
    fn create(d2d: D2d, preview_flag: bool) -> windows::core::Result<Box<Self>> {
        let real_shell = is_real_shell(preview_flag);
        let cfg_dir = config_dir();
        let theme = Theme::from_system();
        let initial_mode = if real_shell {
            read_taskbar(&cfg_dir)
        } else {
            // In preview / side-by-side mode always display the Windows 11 preview taskbar
            // without ever launching the real dock.
            Taskbar::Windows11
        };

        let mut app = Box::new(Self {
            d2d,
            host_hwnd: HWND::default(),
            real_shell,
            config_dir: cfg_dir,
            settings_msg: 0,
            theme,
            taskbar_mode: initial_mode,
            session: SessionRegistration::default(),
            desktop: None,
            taskbar: None,
            start_menu: None,
            hidden_by_show_desktop: Vec::new(),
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

        // Desktop bounds: full primary monitor in real shell mode, ordinary window in preview.
        let (desk_bounds, tb_bounds) = if real_shell {
            (primary_monitor_rect(), taskbar_rect_for_primary_monitor(dpi))
        } else {
            let mon = primary_monitor_rect();
            let dw = scale_dip(1060, dpi).min(mon.right - mon.left - 80);
            let dh = scale_dip(620, dpi).min(mon.bottom - mon.top - 160);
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

        let bottom_inset = if real_shell && initial_mode == Taskbar::Windows11 {
            TASKBAR_HEIGHT_DIP as f32
        } else {
            0.0
        };

        app.desktop = Some(DesktopWindow::create(
            &app.d2d,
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

        if initial_mode == Taskbar::Windows11 {
            app.taskbar = Some(TaskbarWindow::create(
                &app.d2d,
                app.host_hwnd,
                preview,
                tb_bounds,
                app.config_dir.clone(),
                app.theme,
            )?);
        }

        // Only activate real Windows shell hooks, work area, tray host, hotkeys, and startup apps
        // when we actually are the session's shell (NEVER in --preview or beside Explorer).
        if real_shell {
            let desk_hwnd = app.desktop.as_ref().map_or(HWND::default(), |d| d.hwnd);
            let tb_hwnd = app.taskbar.as_ref().map_or(HWND::default(), |t| t.hwnd);
            app.session.activate(desk_hwnd, tb_hwnd, app.host_hwnd);

            match initial_mode {
                Taskbar::Windows11 => {
                    let h_px = scale_dip(TASKBAR_HEIGHT_DIP, dpi);
                    app.session.reserve_taskbar_area(h_px);
                    tray_host::start(app.host_hwnd, scale_dip(16, dpi) as u32);
                }
                Taskbar::Kimpor => {
                    app.session.reserve_taskbar_area(0);
                    spawn_dock("--autostart");
                }
            }

            hotkeys::start(app.host_hwnd);
            startup::run_once_per_signin_async(app.config_dir.clone());
        }

        Ok(app)
    }

    fn apply_taskbar_mode(&mut self, wanted: Taskbar) {
        if wanted == self.taskbar_mode {
            return;
        }
        if !self.real_shell {
            // In preview mode, never spawn the real dock (which hides Explorer's taskbar).
            self.taskbar_mode = wanted;
            if let Some(tb) = &self.taskbar {
                unsafe {
                    let _ = ShowWindow(
                        tb.hwnd,
                        if wanted == Taskbar::Windows11 {
                            SW_SHOW
                        } else {
                            SW_HIDE
                        },
                    );
                }
            }
            return;
        }

        self.taskbar_mode = wanted;
        match wanted {
            Taskbar::Kimpor => {
                if let Some(s) = &mut self.start_menu {
                    s.hide();
                }
                // Release Shell_TrayWnd and our taskbar before starting the dock.
                tray_host::stop();
                if let Some(tb) = self.taskbar.take() {
                    unsafe {
                        let _ = DestroyWindow(tb.hwnd);
                    }
                }
                self.session.update_taskman_window(HWND::default());
                self.session.reserve_taskbar_area(0);
                if let Some(d) = &mut self.desktop {
                    d.set_work_bottom_inset(0.0);
                }
                spawn_dock("--autostart");
            }
            Taskbar::Windows11 => {
                // Ask the dock to quit off the UI thread, then finish bringing up our taskbar.
                let host_raw = self.host_hwnd.0 as isize;
                let _ = std::thread::Builder::new()
                    .name("switch-to-win11".into())
                    .stack_size(128 << 10)
                    .spawn(move || {
                        spawn_dock("--quit");
                        for _ in 0..25 {
                            let has_tray = unsafe {
                                FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()).is_ok()
                            };
                            if !has_tray {
                                break;
                            }
                            std::thread::sleep(std::time::Duration::from_millis(25));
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
            }
        }
    }

    fn finish_switch_to_win11(&mut self) {
        if !self.real_shell || self.taskbar_mode != Taskbar::Windows11 || self.taskbar.is_some() {
            return;
        }
        let dpi = primary_monitor_dpi();
        let bounds = taskbar_rect_for_primary_monitor(dpi);
        if let Ok(tb) = TaskbarWindow::create(
            &self.d2d,
            self.host_hwnd,
            false,
            bounds,
            self.config_dir.clone(),
            self.theme,
        ) {
            let hwnd = tb.hwnd;
            self.taskbar = Some(tb);
            self.session.update_taskman_window(hwnd);
            self.session
                .reserve_taskbar_area(scale_dip(TASKBAR_HEIGHT_DIP, dpi));
            if let Some(d) = &mut self.desktop {
                d.set_work_bottom_inset(TASKBAR_HEIGHT_DIP as f32);
            }
            tray_host::start(self.host_hwnd, scale_dip(16, dpi) as u32);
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
            hotkeys::HK_TASKMGR => util::launch_task_manager(),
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
        if self.real_shell && self.taskbar_mode == Taskbar::Kimpor {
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

fn spawn_dock(arg: &str) {
    if let Some(dock) = kimpor_common::sibling(kimpor_common::DOCK_EXE) {
        let _ = std::process::Command::new(dock).arg(arg).spawn();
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
    let app = &mut *ptr;

    if msg != 0 && msg == app.settings_msg {
        let wanted = read_taskbar(&app.config_dir);
        app.apply_taskbar_mode(wanted);
        return LRESULT(0);
    }
    if app.session.shell_hook_msg != 0 && msg == app.session.shell_hook_msg {
        app.handle_shell_hook(wp.0, lp.0);
        return LRESULT(0);
    }

    match msg {
        WM_FINISH_SWITCH_WIN11 => {
            app.finish_switch_to_win11();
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
            let _ = write_taskbar(&app.config_dir, Taskbar::Kimpor);
            app.apply_taskbar_mode(Taskbar::Kimpor);
            LRESULT(0)
        }
        WM_START_PIN_TASKBAR if lp.0 != 0 => {
            let pair = Box::from_raw(lp.0 as *mut (String, String));
            if let Some(tb) = &mut app.taskbar {
                tb.pin_app(pair.0, pair.1);
            }
            LRESULT(0)
        }
        WM_TASKBAR_RESTORE_EXPLORER | WM_START_RESTORE_EXPLORER => {
            app.shutdown(guard_core::EXIT_RESTORE_EXPLORER as i32);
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
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE);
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

    unsafe { CoUninitialize() };
    if exit_code != 0 {
        std::process::exit(exit_code);
    }
}
