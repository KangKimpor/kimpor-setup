//! Ties the surfaces together: events in, decisions here, pixels out.

use crate::apps::{self, AppInfo, Tracker};
use crate::bar::{Bar, Spot};
use crate::capture::{Capture, Job};
use crate::config::Config;
use crate::ctx::{primary_monitor, Ctx};
use crate::dock::{Click, Dock, Item, Kind};
use crate::gfx::{Gpu, Quads, Source, Surface};
use crate::menu::{self, At, Do, Menu, Row};
use crate::pad::{self, Pad};
use crate::switch::{self, Switch};
use crate::panel::{Action, Hud, Panel, State, Tile};
use crate::preview::{self, Preview};
use crate::sys::{Cmd, Poster, Reply, Worker};
use crate::text::Text;
use crate::tip::Tip;
use crate::wnd::{self, Event, HookKey, Id};
use kimpor_common::file_manager;
use crate::{bar, catalog, hooks, login, taskbar, tiles, tray};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};
use windows::core::Result;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::DwmFlush;
use std::os::windows::process::CommandExt;
use std::sync::atomic::Ordering::Relaxed;
use windows::Win32::System::Power::SetSuspendState;
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::System::Shutdown::LockWorkStation;
use windows::Win32::System::Memory::{HeapOptimizeResources, HeapSetInformation};
use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITORINFO, MonitorFromPoint, MonitorFromWindow, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTOPRIMARY};
use windows::Win32::UI::Shell::{ABE_BOTTOM, ABE_TOP, ABN_FULLSCREENAPP, ABN_POSCHANGED};
use windows::Win32::UI::WindowsAndMessaging::*;

const TRASH: &str = "shell:RecycleBinFolder";
/// How long nothing may change before the graphics device goes, ms.
const REST: u64 = 4000;
/// How long the pointer has to stay on an edge to bring the dock or bar in, ms. Long enough not to
/// answer to one that is only passing, short enough not to be noticed.
const DWELL: u64 = 70;
/// At the top there are things to click right on the edge, such as tabs, ...
const DWELL_TOP: u64 = 160;
/// ... and in the corner sits the close button of whatever fills the screen.
const DWELL_CORNER: u64 = 420;
/// How long both stay after the pointer has left, ms.
const LINGER: u64 = 260;
/// How often to look at the window in front, ms. That takes a few microseconds.
const FRONT: u64 = 250;
/// How long the pointer rests on a notification icon before its name appears, ms.
const NAME: u64 = 280;

/// Things that happen a little later. Each kind has at most one pending deadline.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Timer {
    /// Re-read the window list.
    Sync,
    /// Clock, battery, fullscreen, overlap and taskbar checks.
    House,
    OpenPreview,
    ClosePreview,
    /// Take a fresh still of what is behind the dock and bar.
    Still,
    Still2,
    /// The dock may go, unless something still holds it.
    AutoHide,
    /// The same for the bar.
    HideBar,
    /// See whether the pointer rests on the bottom or top edge for long enough to mean it.
    ShowDock,
    ShowBar,
    /// Poll media and volume while the panel is open.
    Poll,
    /// Let go of the graphics device.
    Sleep,
    /// The graphics device could not be created; try again.
    Retry,
    /// Write settings that a slider is still changing.
    Save,
    /// Shortcut to press once the panel is out of the way.
    Shortcut,
    Rebuild,
    /// Look whether the window in front has changed shape. Nothing announces that.
    Front,
    /// See which apps are installed.
    Apps,
    /// Notification icons changed. Some do several times a second.
    Tray,
    /// The pointer has stayed on a notification icon.
    Tip,
    /// The launcher was made ready for nothing.
    Unready,
    /// Alt is still down after Alt+Tab: show what there is to choose from.
    ShowSwitch,
    /// See whether Alt is still down.
    HeldAlt,
    /// The Recycle Bin changed; see which icon it needs.
    Trash,
}

/// The pointer has touched an edge. What listened there has already stepped aside, so clicks go to
/// the app that reaches up to it, and time will tell whether the dock or the bar was meant.
#[derive(Clone, Copy)]
struct Wait {
    since: Instant,
    dwell: u64,
    /// It clicked something there, so that is what it came for.
    busy: bool,
}

pub struct App {
    ctx: Ctx,
    dock: Dock,
    bar: Bar,
    panel: Panel,
    hud: Hud,
    menu: Menu,
    preview: Preview,
    pad: Pad,
    switch: Switch,
    tip: Tip,
    /// Windows in the order they were used, the latest first.
    recent: Vec<HWND>,
    /// When the list of installed apps was last made.
    listed: Option<Instant>,
    /// Listens at the top of the screen while the bar is away.
    edge: HWND,
    edge_shown: bool,
    /// Since when the pointer has been on the bottom and the top edge while they were listening.
    waits: (Option<Wait>, Option<Wait>),
    /// The window in front and where it was when last looked at.
    shape: (HWND, RECT),
    st: State,
    tracker: Tracker,
    capture: Capture,
    rx: Receiver<Reply>,
    out: Poster,
    shell: taskbar::Shell,
    timers: Vec<(Timer, Instant)>,
    /// The last foreground window that was not ours.
    front: HWND,
    shortcut: Vec<VIRTUAL_KEY>,
    excluded: bool,
    /// Apps reach under where the bar and the dock belong.
    over: (bool, bool),
    /// That goes for the dock while it is in view, so its glass must be live.
    covered: bool,
    /// Windows that had their chance to fill the screen. What the user does with them after that stays.
    grown: Vec<HWND>,
    /// The display is off, the session is locked: either way there is nobody to draw for.
    dark: bool,
    locked: bool,
    quiet_polls: u32,
    /// How often in a row `look` came back with nothing.
    misses: u32,
    last_poll: Instant,
    last_draw: Instant,
    last_input: Instant,
    trash_full: bool,
    peeking: Option<Instant>,
    /// The dock item in front, as last drawn.
    active: Option<usize>,
    /// Work area currently reserved for the dock, px.
    space: i32,
    ending_session: bool,
    switched_taskbar: bool,
    pub running: bool,
}

/// HEAP_OPTIMIZE_RESOURCES_INFORMATION: version 1, no flags.
const HEAP_OPTIMIZE_RESOURCES: [u32; 2] = [1, 0];

fn after(ms: u64) -> Instant {
    Instant::now() + Duration::from_millis(ms)
}

impl App {
    pub fn new(autostart: bool) -> Result<Self> {
        let mut cfg = Config::load();
        let kimpor_shell = kimpor_common::shell_running();
        login::init(kimpor_shell);
        if taskbar::should_manage_explorer_taskbar(cfg.replace, kimpor_shell, !taskbar::tray().is_invalid()) {
            // Hide Explorer's taskbar at once before GPU/window setup finishes.
            taskbar::hide_now();
        }
        let (tx, rx) = channel();
        let out = Poster { tx, wake: wnd::wake };
        let (monitor, scale) = primary_monitor();
        let (dock, bar) = (Dock::new()?, Bar::new()?);
        if cfg.first_run {
            cfg.pins = apps::default_pins();
        }
        let mut g = Gpu::new()?;
        g.wake()?; // no point in starting without one
        let mut app = Self {
            shell: taskbar::Shell::new(),
            dock,
            bar,
            panel: Panel::new()?,
            hud: Hud::new()?,
            menu: Menu::new()?,
            preview: Preview::new()?,
            pad: Pad::new()?,
            switch: Switch::new()?,
            tip: Tip::new()?,
            recent: vec![],
            listed: None,
            edge: wnd::create(Id::Edge)?,
            edge_shown: false,
            waits: (None, None),
            shape: Default::default(),
            st: State::default(),
            tracker: Tracker::default(),
            capture: Capture::default(),
            rx,
            timers: vec![],
            front: HWND::default(),
            shortcut: vec![],
            excluded: false,
            over: (false, false),
            covered: false,
            grown: vec![],
            dark: false,
            locked: false,
            quiet_polls: 0,
            misses: 0,
            last_poll: Instant::now(),
            last_draw: Instant::now(),
            last_input: Instant::now(),
            trash_full: false,
            peeking: None,
            active: None,
            space: 0,
            ending_session: false,
            switched_taskbar: false,
            running: true,
            ctx: Ctx { text: Text::new(), g, cfg, worker: Worker::new(out.clone()), scale, monitor, quads: Quads::default(), shapes: vec![] },
            out,
        };
        app.start(autostart)?;
        Ok(app)
    }

    fn start(&mut self, autostart: bool) -> Result<()> {
        self.dock.items.push(Item::new(Kind::Launcher, true));
        let clear = self.ctx.cfg.clear_icons;
        let pins: Vec<AppInfo> = self.ctx.cfg.pins.iter().filter_map(|p| apps::pinned(p, clear)).collect();
        for info in pins {
            self.dock.items.push(Item::new(Kind::App(info), true));
        }
        self.dock.items.push(Item::new(Kind::Trash, true));
        for i in 0..self.dock.items.len() {
            self.dock.revive(i);
        }
        self.bar.update();
        self.st.dark = crate::sys::theme::is_dark();
        // Prepare GPU-backed surfaces before creating KimporsDockMain so Kimpor Shell never
        // drops its Windows 11 taskbar unless we can genuinely serve as the taskbar.
        self.ctx.measure_monitor();
        self.dock.resize(&mut self.ctx)?;
        self.bar.resize(&self.ctx);
        wnd::show(self.edge, false);
        self.edge_shown = false;

        wnd::create(Id::Main)?;
        let kimpor_shell = kimpor_common::shell_running();
        if !cfg!(feature = "snapshot") {
            let dir = kimpor_common::config_dir();
            let claim = manual_start_claim(
                autostart,
                kimpor_shell,
                kimpor_common::read_taskbar(&dir),
                taskbar::kimpor_shell_tray_present(),
            );
            if let ClaimOutcome::Abort(msg) =
                run_manual_start_claim(claim, |tb| kimpor_common::write_taskbar(&dir, tb), kimpor_common::notify_shell)
            {
                wnd::destroy_main();
                return Err(windows::core::Error::new(E_FAIL, msg));
            }
        }
        if !cfg!(feature = "snapshot") {
            hooks::listen();
        }
        if self.replace_active() {
            self.take_over();
        }
        let list = self.sync_windows();
        self.load_icons(false);
        self.check_trash();
        if self.ctx.cfg.first_run {
            self.ctx.cfg.first_run = false;
            if should_save_on_start(true, autostart, kimpor_shell) {
                self.ctx.cfg.save();
            }
        }
        self.ctx.worker.send(Cmd::Glance);
        tray::resize(bar::tray_icon(self.ctx.scale) as u32);
        self.reserve();
        let over = self.overlaps(&list);
        self.over_is(over);
        if self.dock_tucks() {
            self.dock.tuck(&self.ctx);
        }
        // Whatever starts out of the way was never in it.
        self.dock.hide.set(self.dock.hide.to);
        self.bar.slide.set(self.bar.slide.to);
        self.still();
        self.set_visible(!self.fullscreen(&list));
        self.place_icons();
        self.arm(Timer::House, 2000);
        self.arm(Timer::Front, FRONT);
        self.arm(Timer::Sleep, REST);
        self.arm(Timer::Apps, 5000); // when starting up is out of the way
        self.arm(Timer::Still, 700); // the taskbar has finished sliding away by then
        Ok(())
    }

    /// (Re)builds everything that depends on the monitor.
    fn layout(&mut self) -> Result<()> {
        self.ctx.measure_monitor();
        self.dock.resize(&mut self.ctx)?;
        self.bar.resize(&self.ctx);
        wnd::show(self.edge, false); // it gets placed anew
        self.edge_shown = false;
        tray::resize(bar::tray_icon(self.ctx.scale) as u32);
        self.reserve();
        Ok(())
    }

    fn reserve(&mut self) {
        let m = self.ctx.monitor;
        let bar = if self.ctx.cfg.fullscreen { 0 } else { self.bar.win.bottom - self.bar.win.top };
        let px = self.dock_space();
        self.shell.reserve(self.bar.hwnd, bar, self.dock.input, px, m);
        self.space = px;
    }

    fn replace_active(&self) -> bool {
        taskbar::effective_replace(self.ctx.cfg.replace, kimpor_common::shell_running())
    }

    fn manage_explorer_taskbar(&self) -> bool {
        taskbar::should_manage_explorer_taskbar(self.ctx.cfg.replace, kimpor_common::shell_running(), !taskbar::tray().is_invalid())
    }

    /// The desktop's icons stay clear of the bar even where windows do not.
    fn place_icons(&self) {
        if self.dock.visible {
            taskbar::lower_icons(if self.ctx.cfg.fullscreen { self.bar.win.bottom - self.bar.win.top } else { 0 });
        }
    }

    /// Screen space that windows have to leave to the dock.
    fn dock_space(&self) -> i32 {
        if self.ctx.cfg.autohide || self.ctx.cfg.fullscreen { 0 } else { self.dock.reserved(&self.ctx) }
    }

    fn take_over(&mut self) {
        if self.manage_explorer_taskbar() {
            if self.ctx.cfg.taskbar.is_none() {
                // Remember the user's own setting before touching it, even if we later crash.
                self.shell.flush(); // it may still be giving the taskbar back from last time
                self.ctx.cfg.taskbar = Some(taskbar::state());
                if !self.ctx.cfg.first_run {
                    self.ctx.cfg.save();
                }
            }
            taskbar::watch(true);
            self.shell.hide();
        }
        hooks::start();
        tray::start(bar::tray_icon(self.ctx.scale) as u32);
    }

    fn give_back(&mut self) {
        taskbar::watch(false);
        hooks::stop();
        tray::stop();
        self.peeking = None;
        if let Some(s) = self.ctx.cfg.taskbar.take() {
            if !taskbar::tray().is_invalid() {
                self.shell.restore(s);
            }
            self.ctx.cfg.save();
        }
    }

    pub fn shutdown(&mut self) {
        if self.timers.iter().any(|t| t.0 == Timer::Save) {
            self.ctx.cfg.save();
        }
        if !self.switched_taskbar {
            self.release_space();
        }
        if self.ending_session && login::enabled() {
            taskbar::watch(false);
            hooks::stop();
            tray::stop();
        } else {
            self.give_back();
        }
        self.shell.finish();
    }

    fn release_space(&self) {
        taskbar::lower_icons(0);
        let m = self.ctx.monitor;
        self.shell.reserve(self.bar.hwnd, 0, self.dock.input, 0, m);
    }

    // ------------------------------------------------------------------ timers

    fn arm(&mut self, t: Timer, ms: u64) {
        self.cancel(t);
        self.timers.push((t, after(ms)));
    }

    fn arm_once(&mut self, t: Timer, ms: u64) {
        if !self.timers.iter().any(|x| x.0 == t) {
            self.timers.push((t, after(ms)));
        }
    }

    fn cancel(&mut self, t: Timer) {
        self.timers.retain(|x| x.0 != t);
    }

    /// How long the main loop may sleep.
    pub fn timeout(&self) -> u32 {
        let now = Instant::now();
        let mut t = self.timers.iter().map(|x| x.1.saturating_duration_since(now)).min().unwrap_or(Duration::from_secs(5));
        if self.capture.active() {
            // Live glass: follow motion closely, but back off when nothing behind us moves.
            t = t.min(Duration::from_millis(if self.quiet_polls < 20 { 15 } else { 50 }));
        }
        if let Some(s) = self.hud.waiting() {
            t = t.min(s);
        }
        t.as_millis() as u32 + 1
    }

    fn run_timers(&mut self) {
        let now = Instant::now();
        while let Some(i) = self.timers.iter().position(|x| x.1 <= now) {
            let (t, _) = self.timers.swap_remove(i);
            match t {
                Timer::Sync => _ = self.sync_windows(),
                Timer::House => self.housekeeping(),
                Timer::OpenPreview => self.open_preview(),
                Timer::ClosePreview => {
                    if !self.preview.inside {
                        self.preview.close();
                    }
                }
                Timer::Still | Timer::Still2 => {
                    self.still();
                    self.place_icons();
                }
                Timer::AutoHide => {
                    if self.dock_tucks() && self.dock.hide.to < 0.5 {
                        self.hide_dock();
                    }
                }
                Timer::HideBar => {
                    if self.bar_tucks() && self.bar.slide.to < 0.5 {
                        self.hide_bar();
                    }
                }
                Timer::ShowDock => {
                    if self.waited(ABE_BOTTOM) {
                        self.show_dock();
                        let (x, y) = cursor();
                        self.handle(Event::Move(Id::DockInput, x, y));
                    }
                }
                Timer::ShowBar => {
                    if self.waited(ABE_TOP) {
                        self.show_bar();
                    }
                }
                Timer::Poll => {
                    if self.panel.open {
                        self.ctx.worker.send(Cmd::Poll);
                        self.arm(Timer::Poll, 1000);
                    }
                }
                Timer::Sleep => self.sleep(),
                Timer::Trash => self.check_trash(),
                Timer::Tray => self.bar.dirty = true,
                Timer::Tip => self.tip.open = self.tip.aim.is_some(),
                Timer::Apps => self.list_apps(),
                Timer::ShowSwitch => {
                    if self.switch.surface.is_some() && self.switch.open {
                        self.switch.show();
                    }
                }
                Timer::HeldAlt => {
                    if self.switch.open && !alt_held() {
                        hooks::done_switching();
                        self.switch_to();
                    } else if self.switch.open {
                        self.arm(Timer::HeldAlt, 150);
                    }
                }
                Timer::Unready => {
                    if self.pad.ready() {
                        self.pad.vanish();
                        self.settle();
                    }
                }
                Timer::Front => {
                    // Windows do not move by themselves: less often once nobody touches anything.
                    let mut last = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
                    let idle = unsafe { GetLastInputInfo(&mut last).as_bool() && GetTickCount().wrapping_sub(last.dwTime) > 5000 };
                    self.arm(Timer::Front, if idle { 500 } else { FRONT });
                    let mut now = (unsafe { GetForegroundWindow() }, RECT::default());
                    let _ = unsafe { GetWindowRect(now.0, &mut now.1) };
                    if now != self.shape {
                        self.shape = now;
                        self.arm_once(Timer::Sync, 0);
                    }
                }
                Timer::Retry => {} // waking up for it is enough
                Timer::Save => self.ctx.cfg.save(),
                Timer::Shortcut => hooks::tap(&std::mem::take(&mut self.shortcut)),
                Timer::Rebuild => {
                    let _ = self.layout();
                    if self.manage_explorer_taskbar() && self.peeking.is_none() {
                        taskbar::hide_now();
                        self.shell.hide();
                    }
                    self.still();
                }
            }
        }
    }

    fn housekeeping(&mut self) {
        self.arm(Timer::House, 2000);
        self.bar.update();
        // Whatever kept them up may be over.
        if self.dock_tucks() && self.dock.hide.to < 0.5 && self.dock.hover.is_none() {
            self.arm_once(Timer::AutoHide, LINGER);
        }
        if self.bar_tucks() && self.bar.slide.to < 0.5 {
            self.arm_once(Timer::HideBar, LINGER);
        }
        let list = self.tracker.windows();
        self.set_visible(!self.fullscreen(&list));
        if self.manage_explorer_taskbar() {
            if let Some(t) = self.peeking {
                if t.elapsed().as_secs() >= 2 && !taskbar::in_use() {
                    self.peeking = None;
                    self.shell.hide();
                    self.curtains();
                }
            } else if taskbar::is_showing() {
                taskbar::hide_now();
                self.shell.hide();
            }
        }
        self.check_over(&list);
        self.place_icons();
        if self.replace_active() {
            tray::start(bar::tray_icon(self.ctx.scale) as u32); // unless it runs already
        }
        tray::stay_first();
    }

    // ------------------------------------------------------------------- glass

    fn set_excluded(&mut self, on: bool) {
        if self.excluded != on {
            self.excluded = on;
            for h in [self.dock.hwnd, self.bar.hwnd, self.panel.hwnd, self.hud.hwnd, self.menu.hwnd, self.preview.hwnd, self.pad.hwnd, self.switch.hwnd, self.tip.hwnd] {
                wnd::exclude_from_capture(h, on);
            }
            if on {
                // The compositor needs a frame or two before captures stop containing us.
                unsafe {
                    let _ = DwmFlush();
                    let _ = DwmFlush();
                }
            }
        }
    }

    fn unseen(&self) -> bool {
        self.dark || self.locked
    }

    fn wants_live(&self) -> bool {
        !self.unseen() && self.dock.visible && !self.ctx.cfg.in_captures && (self.covered || self.waits.0.as_ref().is_some_and(|w| !w.busy) || self.panel.visible() || self.pad.surface.is_some() || self.switch.surface.is_some() || self.menu.surface.is_some() || self.hud.surface.is_some())
    }

    /// Captures every glass surface once, then either stays live or goes back to costing nothing.
    fn still(&mut self) {
        // Out of sight behind an app there is nothing to look at. Coming back takes a new picture.
        let popup = self.panel.surface.is_some() || self.pad.surface.is_some() || self.switch.surface.is_some() || self.hud.surface.is_some() || self.menu.surface.is_some();
        if self.dock.gone() && (self.bar.solid || self.bar.slide.to > 0.5) && !popup {
            return self.settle();
        }
        if !self.wake() {
            return;
        }
        self.look();
        self.settle();
    }

    /// Fills a popup's backdrop before it is first shown. False if there is nothing to draw it with.
    fn prime(&mut self) -> bool {
        if !self.wake() {
            return false;
        }
        self.look();
        if self.ctx.cfg.in_captures {
            self.settle(); // this one picture has to do
        }
        self.back_up();
        true
    }

    /// Glass that has nothing behind it, because capturing failed or the device is new, is drawn
    /// dark rather than not at all.
    fn back_up(&mut self) {
        for s in [&mut self.dock.surface, &mut self.panel.surface, &mut self.hud.surface, &mut self.menu.surface, &mut self.pad.surface, &mut self.switch.surface].into_iter().flatten() {
            if let Some(b) = &mut s.back {
                let _ = b.panes(&self.ctx.g);
            }
        }
    }

    /// Stops capturing when no surface needs live glass.
    fn settle(&mut self) {
        if !self.wants_live() {
            if self.capture.active() || self.excluded {
                self.capture.stop();
                self.set_excluded(false);
            }
        } else if self.ctx.g.awake() && !self.capture.active() && self.last_poll.elapsed().as_millis() > (500u128 << self.misses.min(3)) {
            // Lost to a mode switch, UAC prompt or fullscreen game: try again now and then.
            self.last_poll = Instant::now();
            self.look();
        }
    }

    /// Starts capturing and takes the first picture. The glass keeps the one it had if none comes,
    /// and there are a few more tries.
    fn look(&mut self) {
        self.set_excluded(true);
        let got = self.capture.restart(&self.ctx.g).is_ok() && self.poll_glass(100, true).is_ok() && !self.capture.waiting();
        self.quiet_polls = 0;
        self.misses = if got { 0 } else { self.misses + 1 };
        if (1..5).contains(&self.misses) {
            self.arm_once(Timer::Still, 400);
        }
    }

    fn poll_glass(&mut self, wait: u32, all: bool) -> Result<()> {
        self.last_poll = Instant::now();
        let mut jobs: Vec<Job> = vec![];
        let mut dirty: Vec<&mut bool> = vec![];
        if let Some(b) = self.dock.surface.as_mut().and_then(|s| s.back.as_mut()) {
            jobs.push(Job { at: self.dock.win, into: b, blur: 1, measure: all });
            dirty.push(&mut self.dock.dirty);
        }
        // Text over an app does not depend on it, and the wallpaper has not changed meanwhile.
        if all && !self.bar.solid && self.bar.slide.to < 0.5 {
            jobs.push(Job { at: self.bar.win, into: &mut self.bar.back, blur: 0, measure: true });
            dirty.push(&mut self.bar.dirty);
        }
        if let Some(b) = self.panel.surface.as_mut().and_then(|s| s.back.as_mut()) {
            jobs.push(Job { at: self.panel.win, into: b, blur: 2, measure: all });
            dirty.push(&mut self.panel.dirty);
        }
        if let Some(b) = self.pad.surface.as_mut().and_then(|s| s.back.as_mut()) {
            jobs.push(Job { at: self.pad.win, into: b, blur: 3, measure: all });
            dirty.push(&mut self.pad.dirty);
        }
        if let Some(b) = self.switch.surface.as_mut().and_then(|s| s.back.as_mut()) {
            jobs.push(Job { at: self.switch.win, into: b, blur: 3, measure: all });
            dirty.push(&mut self.switch.dirty);
        }
        if let Some(b) = self.menu.surface.as_mut().and_then(|s| s.back.as_mut()) {
            jobs.push(Job { at: self.menu.win, into: b, blur: 3, measure: all });
            dirty.push(&mut self.menu.dirty);
        }
        if let Some(b) = self.hud.surface.as_mut().and_then(|s| s.back.as_mut()) {
            jobs.push(Job { at: self.hud.win, into: b, blur: 2, measure: all });
            dirty.push(&mut self.hud.dirty);
        }
        let changed = self.capture.poll(&self.ctx.g, wait, all, &mut jobs);
        self.bar.back.panes = None; // it only wanted to know how bright it is there
        let changed = changed?;
        let mut any = false;
        for (d, c) in dirty.into_iter().zip(changed) {
            *d |= c;
            any |= c;
        }
        self.quiet_polls = if any { 0 } else { self.quiet_polls.saturating_add(1) };
        Ok(())
    }

    // ---------------------------------------------------------------- stepping aside

    /// Whether the dock and the bar belong out of sight until somebody asks for them.
    fn dock_tucks(&self) -> bool {
        self.ctx.cfg.autohide || self.ctx.cfg.fullscreen && self.over.1
    }

    fn bar_tucks(&self) -> bool {
        self.ctx.cfg.fullscreen && self.over.0
    }

    /// Whether any app reaches under the bar and under the dock.
    #[cfg(not(feature = "snapshot"))]
    fn overlaps(&self, list: &[apps::AppWindow]) -> (bool, bool) {
        let (bar, dock) = (self.bar.win, self.dock.plate());
        let mut over = (false, false);
        for r in list.iter().filter_map(|w| apps::bounds(w.hwnd)) {
            // A pixel or two is a neighbour, not a visitor.
            let meets = |b: RECT| r.left < b.right && r.right > b.left && r.top < b.bottom - 2 && r.bottom > b.top + 2;
            over = (over.0 | meets(bar), over.1 | meets(dock));
        }
        over
    }

    /// The test bench has no other windows.
    #[cfg(feature = "snapshot")]
    fn overlaps(&self, _: &[apps::AppWindow]) -> (bool, bool) {
        self.over
    }

    /// Looks where the apps are now, and makes room for them or comes back.
    fn check_over(&mut self, list: &[apps::AppWindow]) {
        // Nothing of ours is out while a game or video has the screen.
        if self.dock.visible {
            let over = self.overlaps(list);
            self.over_is(over);
        }
    }

    fn over_is(&mut self, over: (bool, bool)) {
        let was = (self.bar_tucks(), self.dock_tucks());
        self.over = over;
        let now = (self.bar_tucks(), self.dock_tucks());
        if now.1 != was.1 {
            if now.1 { self.hide_dock() } else { self.show_dock() }
        }
        if now.0 != was.0 {
            if now.0 { self.hide_bar() } else { self.show_bar() }
        }
        if was.0 && !now.0 {
            // The wallpaper is back, once the window that hid it has finished leaving.
            self.arm(Timer::Still, 300);
            self.arm(Timer::Still2, 900);
        }
        self.check_covered();
    }

    fn check_covered(&mut self) {
        let covered = self.over.1 && self.dock.visible && self.dock.hide.to < 0.5;
        if covered != self.covered {
            self.covered = covered;
            // On its way out the dock keeps the picture it has.
            if self.dock.hide.to < 0.5 { self.still() } else { self.settle() }
        }
    }

    /// Whether the pointer is on the first or last row of the screen.
    fn at_edge(&self, edge: u32) -> bool {
        let ((x, y), m) = (cursor(), self.ctx.monitor);
        let (x, y) = (x as i32, y as i32);
        x >= m.left && x < m.right && if edge == ABE_TOP { (m.top..m.top + 1).contains(&y) } else { (m.bottom - 2..m.bottom).contains(&y) }
    }

    /// Where maximised windows have their buttons.
    fn in_corner(&self, x: f32) -> bool {
        x > self.ctx.monitor.right as f32 - self.ctx.px(140.0)
    }

    /// The pointer has arrived at an edge that listens.
    fn touch(&mut self, edge: u32, dwell: u64) {
        let (wait, timer) = if edge == ABE_TOP { (&mut self.waits.1, Timer::ShowBar) } else { (&mut self.waits.0, Timer::ShowDock) };
        if wait.is_none() {
            pressing(); // forgets clicks from before
            *wait = Some(Wait { since: Instant::now(), dwell, busy: false });
            self.curtains();
            self.arm(timer, 25);
            if edge == ABE_BOTTOM && self.wake() {
                // The glass needs a picture. Taken now, it is there by the time the dock comes.
                self.look();
            }
        }
    }

    /// Follows up on `touch`. True once the pointer has stayed long enough.
    fn waited(&mut self, edge: u32) -> bool {
        // Sliding along the edge towards the close button counts as well.
        let corner = edge == ABE_TOP && self.in_corner(cursor().0);
        let here = self.at_edge(edge) && !self.unseen() && self.dock.visible;
        let (slot, timer) = if edge == ABE_TOP { (&mut self.waits.1, Timer::ShowBar) } else { (&mut self.waits.0, Timer::ShowDock) };
        let Some(w) = slot else { return false };
        w.busy |= pressing();
        if corner {
            w.dwell = w.dwell.max(DWELL_CORNER);
        }
        let done = here && !w.busy && w.since.elapsed().as_millis() as u64 >= w.dwell;
        if here && !done {
            let next = if w.busy { 100 } else { w.dwell.saturating_sub(w.since.elapsed().as_millis() as u64).clamp(1, 25) };
            self.arm(timer, next);
            return false;
        }
        *slot = None;
        if !done {
            self.settle();
        }
        done
    }

    fn show_dock(&mut self) {
        self.cancel(Timer::ShowDock);
        self.waits.0 = None;
        self.dock.hide.to = 0.0;
        let _ = self.dock.resize(&mut self.ctx);
        self.covered = self.over.1 && self.dock.visible;
        if !self.capture.active() {
            self.still();
        }
        if self.dock_tucks() {
            self.arm(Timer::AutoHide, 900); // in case the pointer is gone already
        }
    }

    /// Slides the dock away, or tries again shortly if it is in use.
    fn hide_dock(&mut self) {
        let used = self.preview.open || self.menu.open || self.dock.dragging() || self.dock.hover.is_some();
        if used || self.dock.shown && self.at_edge(ABE_BOTTOM) {
            return self.arm(Timer::AutoHide, 300);
        }
        self.cancel(Timer::AutoHide);
        self.dock.tuck(&self.ctx);
        self.check_covered();
    }

    fn show_bar(&mut self) {
        self.cancel(Timer::ShowBar);
        self.waits.1 = None;
        self.bar.slide.to = 0.0;
        self.bar.solid = self.bar_tucks();
        self.bar.update();
        self.bar.dirty = true;
        if self.bar_tucks() {
            self.arm(Timer::HideBar, 900);
        }
    }

    fn hide_bar(&mut self) {
        let (x, y) = cursor();
        let r = self.bar.win;
        let inside = x >= r.left as f32 && x < r.right as f32 && y >= r.top as f32 && y < r.bottom as f32;
        if self.bar.shown && (inside || self.panel.open || self.menu.open || self.peeking.is_some()) {
            self.bar.dirty |= !self.bar.solid;
            self.bar.solid = true;
            return self.arm(Timer::HideBar, 300);
        }
        self.cancel(Timer::HideBar);
        self.bar.slide.to = 1.0;
        self.bar.on_leave();
    }

    /// Shows and hides the windows themselves. What has slid out of sight is not left for the
    /// compositor to deal with, which matters most for whatever fills the screen underneath.
    fn curtains(&mut self) {
        let (dock, bar) = (self.dock.seen(), self.bar.seen());
        if dock != self.dock.shown {
            self.dock.shown = dock;
            if dock {
                wnd::raise_topmost(self.dock.hwnd);
                wnd::raise_topmost(self.dock.input);
            }
            wnd::show(self.dock.hwnd, dock);
        }
        if bar != self.bar.shown {
            self.bar.shown = bar;
            if bar {
                wnd::raise_topmost(self.bar.hwnd);
            }
            wnd::show(self.bar.hwnd, bar);
        }
        let edge = self.bar.visible && self.bar.slide.to > 0.5 && !bar && self.waits.1.is_none();
        if edge != self.edge_shown {
            self.edge_shown = edge;
            if edge {
                let m = self.ctx.monitor;
                wnd::place(self.edge, RECT { bottom: m.top + 1, ..m });
            }
            wnd::show(self.edge, edge);
        }
        // While the tray is out, the bottom edge is the taskbar's.
        let input = self.dock.visible && self.waits.0.is_none() && !(self.dock.hide.to > 0.5 && self.peeking.is_some());
        if input != self.dock.listens {
            self.dock.listens = input;
            wnd::show(self.dock.input, input);
        }
    }

    /// Gives a window the whole screen the first time it comes to the front.
    fn grow(&mut self, front: HWND) {
        self.grown.retain(|h| unsafe { IsWindow(Some(*h)).as_bool() });
        if self.grown.contains(&front) || unsafe { IsIconic(front).as_bool() } {
            return;
        }
        // On another display it may still come over to this one.
        if unsafe { MonitorFromWindow(front, MONITOR_DEFAULTTONEAREST) != MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY) } {
            return;
        }
        self.grown.push(front);
        if apps::can_fill(front) {
            apps::maximize(front);
            self.arm(Timer::Sync, 120);
        }
    }

    // ---------------------------------------------------------------- windows

    /// Something on our display wants all of it: what is in front, or what covers it while the user is
    /// busy on another display.
    fn fullscreen(&self, list: &[apps::AppWindow]) -> bool {
        if cfg!(feature = "snapshot") {
            return false; // the test bench has no other windows
        }
        let m = self.ctx.monitor;
        let top = list.iter().map(|w| w.hwnd).find(|h| apps::bounds(*h).is_some_and(|r| r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom));
        self.takes_all(unsafe { GetForegroundWindow() }, m) || top.is_some_and(|h| self.takes_all(h, m))
    }

    fn takes_all(&self, h: HWND, m: RECT) -> bool {
        unsafe {
            let mut r = RECT::default();
            if h.is_invalid() || GetWindowRect(h, &mut r).is_err() || self.is_ours(h) {
                return false;
            }
            let covers = r.left <= m.left && r.top <= m.top && r.right >= m.right && r.bottom >= m.bottom;
            // A maximised window is as large, but most overhang the edges and all keep their frame. A
            // fullscreen one matches the monitor exactly and has none.
            let framed = GetWindowLongPtrW(h, GWL_STYLE) as u32 & WS_THICKFRAME.0 != 0;
            let maximised = IsZoomed(h).as_bool() && (framed || r.left < m.left && r.top < m.top);
            covers && !maximised && !apps::is_shell_window(h)
        }
    }

    fn is_ours(&self, h: HWND) -> bool {
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        pid == std::process::id()
    }

    /// The keys of what we replace belong to us for as long as we do.
    fn claim_keys(&self) {
        // A game on another display wants them just as much.
        let mut i = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let front = unsafe {
            let h = GetForegroundWindow();
            let _ = GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut i);
            h
        };
        let ours = self.dock.visible && self.replace_active() && !self.takes_all(front, i.rcMonitor);
        hooks::OURS.store(ours, Relaxed);
    }

    fn set_visible(&mut self, on: bool) {
        if on == self.dock.visible {
            return;
        }
        self.dock.visible = on;
        self.bar.visible = on;
        self.claim_keys();
        if on {
            let list = self.tracker.windows();
            self.check_over(&list);
            self.dock.dirty = true;
            self.bar.dirty = true;
            self.draw();
        } else {
            self.close_panel();
            self.menu.close();
            self.preview.close();
            self.pad.close();
            self.switch.close();
            hooks::done_switching();
            for t in [Timer::OpenPreview, Timer::ShowDock, Timer::ShowBar, Timer::ShowSwitch, Timer::HeldAlt, Timer::Unready] {
                self.cancel(t);
            }
            self.waits = (None, None);
        }
        self.curtains();
        self.settle();
        if on {
            self.arm(Timer::Still, 250);
        }
    }

    fn sync_windows(&mut self) -> Vec<apps::AppWindow> {
        let list = self.tracker.windows();
        let fg = unsafe { GetForegroundWindow() };
        if !fg.is_invalid() && !self.is_ours(fg) {
            self.front = fg;
            let main = apps::main_window(fg, &list);
            if self.recent.first() != Some(&main) {
                self.recent.retain(|h| *h != main && unsafe { IsWindow(Some(*h)).as_bool() });
                self.recent.insert(0, main);
            }
        }
        let before: Vec<bool> = self.dock.items.iter().map(|i| i.windows.is_empty()).collect();
        self.dock.items.iter_mut().for_each(|i| i.windows.clear());
        let mut fresh = false;
        for w in &list {
            // An exact app id beats a shared executable.
            let same_id = |i: &Item| i.app().is_some_and(|a| !w.id.aumid.is_empty() && a.id.aumid.eq_ignore_ascii_case(&w.id.aumid));
            let found = self.dock.items.iter().position(same_id).or_else(|| self.dock.items.iter().position(|i| i.app().is_some_and(|a| a.id.matches(&w.id))));
            match found {
                Some(i) => {
                    self.dock.items[i].windows.push(w.hwnd);
                    if self.dock.is_leaving(i) {
                        self.dock.revive(i);
                    }
                }
                None => {
                    let mut item = Item::new(Kind::App(apps::describe(&w.id, self.ctx.cfg.clear_icons)), false);
                    item.windows.push(w.hwnd);
                    let at = self.dock.items.len().saturating_sub(1);
                    self.dock.cancel_press();
                    self.dock.items.insert(at, item);
                    self.dock.revive(at);
                    self.dock.hover = None;
                    fresh = true;
                }
            }
        }
        for i in 0..self.dock.items.len() {
            let it = &self.dock.items[i];
            if it.app().is_some() && !it.pinned && it.windows.is_empty() && !self.dock.is_leaving(i) {
                self.dock.remove(i);
            } else if !fresh && before.get(i) == Some(&true) && !it.windows.is_empty() {
                self.dock.settle_bounce(i);
            }
        }
        if fresh {
            let _ = self.dock.resize(&mut self.ctx);
            self.load_icons(false);
            self.arm(Timer::Still, 400);
        }
        if self.preview.open {
            let alive = self.preview.windows().all(|h| list.iter().any(|w| w.hwnd == h));
            if !alive {
                self.reopen_preview();
            }
        }
        // Most news about windows changes nothing that is drawn.
        let same = before.iter().copied().eq(self.dock.items.iter().map(|i| i.windows.is_empty()));
        self.dock.dirty |= fresh || !same || self.active != self.active_item();
        self.name_front();
        let taken = self.fullscreen(&list);
        if self.ctx.cfg.fullscreen && !cfg!(feature = "snapshot") && list.iter().any(|w| w.hwnd == fg) && !taken {
            self.grow(fg);
        }
        self.set_visible(!taken);
        self.claim_keys();
        if self.dock.surface.is_some() {
            self.check_over(&list);
        }
        list
    }

    fn active_item(&self) -> Option<usize> {
        self.dock.items.iter().position(|i| i.windows.contains(&self.front))
    }

    fn name_front(&mut self) {
        let name = self.active_item().map_or("Desktop", |i| self.dock.items[i].name());
        if self.bar.app != name {
            self.bar.app = name.to_string();
            self.bar.dirty = true;
        }
    }

    /// Which tile an item shows.
    fn tile_path(&self, i: usize) -> &str {
        match &self.dock.items[i].kind {
            Kind::Launcher => tiles::LAUNCHER,
            Kind::App(a) => &a.path,
            Kind::Trash if self.trash_full => tiles::TRASH_FULL,
            Kind::Trash => tiles::TRASH_EMPTY,
        }
    }

    /// Gives items their icons (new items, or all of them). Known ones are there at once; the
    /// others are made off the UI thread and fade in as they arrive.
    fn load_icons(&mut self, all: bool) {
        let clear = self.ctx.cfg.clear_icons;
        let mut want: Vec<(String, Option<isize>)> = vec![];
        for i in 0..self.dock.items.len() {
            if std::mem::replace(&mut self.dock.items[i].asked, true) && !all {
                continue;
            }
            let path = self.tile_path(i).to_string();
            let seen = tiles::find(&path, clear);
            if seen.as_ref().is_some_and(|s| s.icon) {
                self.put_icon(i, &path);
            }
            if seen.is_none_or(|s| s.stale) {
                want.push((path, self.dock.items[i].windows.first().map(|h| h.0 as isize)));
            }
        }
        if !want.is_empty() {
            tiles::fetch(self.out.clone(), clear, want);
        }
    }

    fn put_icon(&mut self, i: usize, path: &str) {
        let icon = self.ctx.g.icon(Source::Tile(path.into(), self.ctx.cfg.clear_icons));
        self.dock.items[i].set_icon(icon);
        self.dock.dirty = true;
    }

    /// A tile was made, or could not be.
    fn tile_ready(&mut self, path: &str) {
        let clear = self.ctx.cfg.clear_icons;
        let seen = tiles::find(path, clear);
        let mut again = false;
        for i in (0..self.dock.items.len()).filter(|i| self.tile_path(*i) == path).collect::<Vec<_>>() {
            if seen.as_ref().is_some_and(|s| s.icon) {
                self.put_icon(i, path);
            }
            let it = &mut self.dock.items[i];
            let Kind::App(a) = &mut it.kind else { continue };
            // Without a tile the helper never got to it, which says nothing about the app.
            let Some(seen) = &seen else { continue };
            match &seen.info {
                Some(info) => a.name = info.name.clone(),
                None if !path.starts_with(apps::APPS) => {}
                // Not something the shell can start by its id, so go by the executable instead.
                None if !a.id.exe.is_empty() => {
                    *a = apps::by_exe(&a.id, clear);
                    it.asked = false;
                    again = true;
                }
                None if it.windows.is_empty() => self.dock.remove(i), // uninstalled
                None => {}
            }
        }
        if again {
            self.load_icons(false);
        }
        self.name_front();
    }

    /// Finds out off the UI thread whether the Recycle Bin is full.
    fn check_trash(&self) {
        let out = self.out.clone();
        let _ = std::thread::Builder::new().name("trash".into()).stack_size(256 << 10).spawn(move || out.send(Reply::Trash(apps::trash_full())));
    }

    fn save_pins(&mut self) {
        self.ctx.cfg.pins = self.dock.items.iter().filter(|i| i.pinned).filter_map(|i| i.app().map(|a| a.path.clone())).collect();
        self.ctx.cfg.save();
    }

    // ----------------------------------------------------------------- popups

    fn toggle_panel(&mut self) {
        if self.panel.open {
            self.panel.close();
            self.bar.control_open = false;
            self.bar.dirty = true;
            return;
        }
        if !self.dock.visible {
            return;
        }
        self.menu.close();
        self.preview.close();
        self.pad.close();
        self.hud.dismiss();
        if self.bar.slide.to > 0.5 {
            // It hangs from the bar, so the bar comes along.
            self.show_bar();
            let _ = self.bar.draw(&mut self.ctx, &self.st);
        }
        let anchor = self.bar.control_anchor();
        if self.panel.prepare(&self.ctx, &self.st, anchor).is_err() || !self.prime() {
            return self.panel.vanish();
        }
        self.panel.reveal();
        let _ = self.panel.draw(&mut self.ctx, &self.st);
        wnd::show(self.panel.hwnd, true);
        wnd::focus(self.panel.hwnd);
        self.bar.control_open = true;
        self.bar.dirty = true;
        self.ctx.worker.send(Cmd::Refresh);
        self.arm(Timer::Poll, 1000);
    }

    fn toggle_pad(&mut self) {
        if self.pad.open {
            return self.pad.close();
        }
        if !self.dock.visible || self.unseen() {
            return hooks::tap(&[VK_LWIN]); // a game has the screen: that is for Windows to handle
        }
        self.close_panel();
        self.menu.close();
        self.preview.close();
        self.hud.dismiss();
        if !self.ready_pad() {
            return;
        }
        self.cancel(Timer::Unready);
        pressing(); // forgets the click that asked for it
        self.pad.reveal(unsafe { GetForegroundWindow() });
        wnd::show(self.pad.hwnd, true);
        wnd::focus(self.pad.hwnd);
        // Something may have been installed since.
        if self.listed.is_none_or(|t| t.elapsed().as_secs() > 60) {
            self.list_apps();
        }
    }

    /// Does all the work for the launcher as soon as the key or button for it goes down. By the time
    /// that is released there is nothing left to wait for.
    fn ready_pad(&mut self) -> bool {
        if self.pad.open || self.pad.ready() {
            return true;
        }
        if !self.dock.visible || !self.wake() || !self.pad.again() && (self.pad.prepare(&self.ctx).is_err() || !self.prime()) {
            self.pad.vanish();
            return false;
        }
        self.pad.set_out();
        self.fill_pad();
        self.arm(Timer::Unready, 1000);
        self.pad.draw(&mut self.ctx).is_ok()
    }

    // ------------------------------------------------------------------ switcher

    fn switch_step(&mut self, back: bool) {
        if self.switch.open {
            return self.switch.step(back);
        }
        let since = Instant::now();
        self.close_panel();
        self.menu.close();
        self.preview.close();
        self.pad.close();
        let all = self.sync_windows();
        let mut list: Vec<HWND> = all.iter().map(|w| w.hwnd).collect();
        // Windows that nobody has been to since we started keep the order they lie in.
        list.sort_by_key(|h| self.recent.iter().position(|r| r == h).unwrap_or(usize::MAX));
        if list.is_empty() {
            return hooks::done_switching();
        }
        let here = list[0] == apps::main_window(unsafe { GetForegroundWindow() }, &all);
        let first = if back { list.len() - 1 } else { here as usize };
        let card = |h: HWND| {
            let app = self.dock.items.iter().find(|i| i.windows.contains(&h));
            switch::Card { window: h, title: apps::title(h), icon: app.and_then(|i| i.icon.clone()) }
        };
        let cards = list.into_iter().map(card).collect();
        self.switch.start(cards, first);
        self.arm(Timer::HeldAlt, 150);
        // Whoever has let go already goes there without seeing any of this.
        if alt_held() && self.wake() && self.switch.prepare(&self.ctx).is_ok() && self.prime() {
            let _ = self.switch.draw(&mut self.ctx);
            // Whoever has let go by then knows where they are going.
            self.arm(Timer::ShowSwitch, 45u64.saturating_sub(since.elapsed().as_millis() as u64));
        }
    }

    fn switch_to(&mut self) {
        self.cancel(Timer::ShowSwitch);
        self.cancel(Timer::HeldAlt);
        if let Some(h) = self.switch.finish() {
            if unsafe { IsIconic(h).as_bool() } {
                apps::activate(h);
            }
            wnd::focus(apps::entrance(h));
        }
    }

    fn list_apps(&mut self) {
        self.listed = Some(Instant::now());
        catalog::refresh(self.out.clone(), self.ctx.cfg.clear_icons);
    }

    fn fill_pad(&mut self) {
        let want = self.pad.load(&self.ctx);
        if !want.is_empty() {
            tiles::fetch(self.out.clone(), self.ctx.cfg.clear_icons, want);
        }
    }

    fn pad_out(&mut self, out: Option<pad::Out>) {
        let Some(out) = out else { return };
        match out {
            pad::Out::Launch(p) => {
                apps::open_app(&p, None);
                catalog::count(&p);
            }
            pad::Out::Files(t) => apps::launch(&format!("search-ms:query={}", apps::escape(&t))),
            pad::Out::Web(t) => apps::launch(&format!("https://www.google.com/search?q={}", apps::escape(&t))),
            pad::Out::Close => {}
            pad::Out::Menu(p, x, y) => {
                let pinned = self.item_of(&p).is_some_and(|i| self.dock.items[i].pinned);
                let keep = if pinned { Row::Action("Remove from Dock".into(), Do::Unpin(p.clone())) } else { Row::Action("Keep in Dock".into(), Do::Pin(p.clone())) };
                return self.open_menu(vec![Row::Action("Open".into(), Do::Open(p)), keep], x, y, At::Left);
            }
        }
        self.pad.close();
    }

    /// What the Apple menu is on a Mac.
    fn system_rows(&self) -> Vec<Row> {
        let act = |t: &str, d| Row::Action(t.into(), d);
        vec![
            act("System Settings", Do::Open("ms-settings:".into())),
            act("Task Manager", Do::Open("taskmgr.exe".into())),
            Row::Line,
            act("Lock Screen", Do::Lock),
            act("Sleep", Do::Sleep),
            act("Restart...", Do::Ask("Restart Now", "/r /t 0")),
            act("Shut Down...", Do::Ask("Shut Down Now", "/s /hybrid /t 0")),
            act("Sign Out...", Do::Ask("Sign Out Now", "/l")),
        ]
    }

    /// Names the notification icon under the pointer: the first after a moment, the next ones at once.
    fn name_icon(&mut self) {
        let at = self.bar.pointed();
        if at.map(|a| a.0) != self.tip.quiet {
            self.tip.quiet = None;
        }
        let away = self.tip.quiet.is_some() || self.menu.open || self.panel.open || self.pad.open || self.switch.open || self.unseen() || !self.bar.visible || self.bar.slide.to > 0.5;
        let Some((key, below)) = at.filter(|_| !away) else {
            if self.tip.aim.take().is_some() || self.tip.open {
                self.cancel(Timer::Tip);
                self.tip.close();
                tray::NAMED.store(0, Relaxed);
            }
            return;
        };
        if self.tip.aim != Some(key) {
            self.tip.aim = Some(key);
            if !self.tip.open && !self.tip.warm() {
                return self.arm(Timer::Tip, NAME);
            }
            self.tip.open = true;
        }
        if self.tip.open {
            tray::NAMED.store(key, Relaxed);
            match tray::name(key) {
                Some(name) => self.tip.show(name, below),
                None => self.tip.close(),
            }
        }
    }

    fn system_menu(&mut self, rows: Vec<Row>) {
        self.bar_menu(rows, Spot::Start);
    }

    /// Drops down from one of the bar's buttons.
    fn bar_menu(&mut self, rows: Vec<Row>, from: Spot) {
        self.open_menu(rows, self.bar.left_of(from), self.bar.win.bottom as f32 + self.ctx.px(6.0), At::Right);
    }

    fn open_menu(&mut self, rows: Vec<Row>, x: f32, y: f32, at: At) {
        self.preview.close();
        self.hud.dismiss();
        self.cancel(Timer::OpenPreview);
        if self.menu.prepare(&mut self.ctx, rows, x, y, at).is_err() || !self.prime() {
            return self.menu.vanish();
        }
        self.menu.reveal();
        let _ = self.menu.draw(&mut self.ctx);
        wnd::show(self.menu.hwnd, true);
        wnd::focus(self.menu.hwnd);
    }

    fn settings_rows(&self) -> Vec<Row> {
        let c = &self.ctx.cfg;
        let opts = settings_menu_options(kimpor_common::shell_running(), taskbar::has_explorer());
        let mut rows = vec![
            Row::Slider("Size", (c.icon - 32.0) / 40.0, Do::Size),
            Row::Slider("Magnification", c.magnify - 1.0, Do::Magnify),
            Row::Line,
            Row::Check("Full Screen Apps".into(), c.fullscreen, Do::FullScreen),
            Row::Check("Automatically Hide Dock".into(), c.autohide, Do::AutoHide),
            Row::Check("Clear Glass Icons".into(), c.clear_icons, Do::ClearIcons),
        ];
        rows.push(Row::Check("Use Kimpor Explorer".into(), file_manager::is_on(), Do::KimporExplorer));
        if opts.replace_taskbar {
            rows.push(Row::Check("Replace Windows Taskbar".into(), c.replace, Do::Replace));
        }
        rows.push(Row::Check("Show in Screenshots".into(), c.in_captures, Do::InCaptures));
        if opts.open_at_login {
            rows.push(Row::Check("Open at Login".into(), login::enabled(), Do::AtLogin));
        }
        rows.push(Row::Line);
        if opts.windows11_taskbar {
            rows.push(Row::Action("Windows 11 Taskbar".into(), Do::Windows11Taskbar));
        }
        rows.push(Row::Action("Quit Kimpor's Dock".into(), Do::Quit));
        rows
    }

    fn settings_menu(&mut self, x: f32) {
        let top = self.dock.plate().top as f32 - self.ctx.px(8.0);
        let rows = self.settings_rows();
        self.open_menu(rows, x, top, At::Above);
    }

    fn dock_menu(&mut self, x: f32, y: f32) {
        let Some(i) = self.dock.item_at(x, y) else {
            return self.settings_menu(x);
        };
        let it = &self.dock.items[i];
        let rows = match &it.kind {
            Kind::Launcher => self.settings_rows(),
            Kind::Trash => vec![Row::Action("Open".into(), Do::OpenTrash), Row::Line, Row::Action("Empty Recycle Bin...".into(), Do::EmptyTrash)],
            Kind::App(a) => {
                let app = || a.path.clone();
                let mut rows: Vec<Row> = it.windows.iter().take(8).map(|h| Row::Check(apps::title(*h), *h == self.front, Do::Raise(h.0 as isize))).collect();
                if !rows.is_empty() {
                    rows.push(Row::Line);
                }
                rows.push(Row::Action(if it.windows.is_empty() { "Open" } else { "New Window" }.into(), Do::NewWindow(app())));
                rows.push(if it.pinned { Row::Action("Remove from Dock".into(), Do::Unpin(app())) } else { Row::Action("Keep in Dock".into(), Do::Pin(app())) });
                match it.windows.len() {
                    0 => {}
                    1 => rows.extend([Row::Line, Row::Action("Close Window".into(), Do::CloseAll(app()))]),
                    n => rows.extend([Row::Line, Row::Action(format!("Close All {n} Windows"), Do::CloseAll(app()))]),
                }
                rows
            }
        };
        let (ax, ay) = self.dock.anchor(&self.ctx, i);
        self.open_menu(rows, ax, ay - self.ctx.px(8.0), At::Above);
    }

    fn open_preview(&mut self) {
        let Some(i) = self.dock.hover else { return };
        if self.menu.open || self.dock.dragging() || self.dock.items[i].windows.is_empty() {
            return;
        }
        let it = &self.dock.items[i];
        let Some(owner) = it.app().map(|a| a.path.clone()) else { return };
        if self.preview.open && self.preview.owner.as_deref() == Some(&owner) {
            return;
        }
        let anchor = self.dock.anchor(&self.ctx, i);
        let (windows, icon) = (it.windows.clone(), it.icon.clone());
        if self.wake() && self.preview.show(&mut self.ctx, &owner, &windows, icon, anchor).is_ok() {
            let _ = self.preview.draw(&mut self.ctx);
            wnd::show(self.preview.hwnd, true);
        } else {
            self.preview.vanish();
        }
    }

    /// Rebuilds the open preview after its app gained or lost windows.
    fn reopen_preview(&mut self) {
        let owner = self.preview.owner.take();
        let item = self.dock.items.iter().position(|i| i.app().is_some_and(|a| Some(&a.path) == owner.as_ref()) && !i.windows.is_empty());
        let Some(i) = item else { return self.preview.close() };
        let (windows, icon) = (self.dock.items[i].windows.clone(), self.dock.items[i].icon.clone());
        let anchor = self.dock.anchor(&self.ctx, i);
        if !self.wake() || self.preview.show(&mut self.ctx, &owner.unwrap_or_default(), &windows, icon, anchor).is_err() {
            self.preview.vanish();
        }
    }

    /// The hovered dock item changed: move, open or schedule closing the preview.
    fn hover_changed(&mut self) {
        let runs = self.dock.hover.is_some_and(|i| !self.dock.items[i].windows.is_empty());
        if runs && !self.menu.open {
            self.cancel(Timer::ClosePreview);
            // Once one is up, sliding along the dock switches immediately.
            self.arm(Timer::OpenPreview, if self.preview.open { 30 } else { 380 });
        } else {
            self.cancel(Timer::OpenPreview);
            if self.preview.open {
                self.arm(Timer::ClosePreview, 220);
            }
        }
        if self.dock_tucks() {
            match self.dock.hover {
                Some(_) => self.cancel(Timer::AutoHide),
                None => self.arm(Timer::AutoHide, LINGER),
            }
        }
    }

    // ---------------------------------------------------------------- actions

    fn click_item(&mut self, i: usize) {
        self.cancel(Timer::OpenPreview);
        let it = &self.dock.items[i];
        match &it.kind {
            Kind::Launcher => self.toggle_pad(),
            Kind::Trash => apps::open_folder(TRASH),
            Kind::App(a) if it.windows.is_empty() => {
                apps::open_app(&a.path, Some(a.id.clone()));
                self.dock.items[i].start_bounce(5);
            }
            Kind::App(a) => {
                let picked = (self.preview.open && self.preview.touched && self.preview.owner.as_deref() == Some(&a.path)).then(|| self.preview.current()).flatten();
                let front = it.windows.contains(&self.front);
                match picked {
                    Some(h) => apps::activate(h),
                    None if front && it.windows.len() == 1 => {
                        if unsafe { IsIconic(self.front).as_bool() } { apps::activate(self.front) } else { apps::minimize(self.front) }
                    }
                    // Already in front: cycle to this app's rearmost window.
                    None if front => apps::activate(*it.windows.last().unwrap()),
                    None => apps::activate(it.windows[0]),
                }
                self.preview.close();
            }
        }
    }

    fn run(&mut self, d: Do) {
        match d {
            Do::Raise(h) => apps::activate(HWND(h as *mut _)),
            Do::NewWindow(p) => {
                let id = self.item_of(&p).and_then(|i| self.dock.items[i].app().map(|a| a.id.clone()));
                apps::new_window(&p, id);
                if let Some(i) = self.item_of(&p) {
                    self.dock.items[i].start_bounce(3);
                }
            }
            Do::Pin(p) => {
                if let Some(i) = self.item_of(&p) {
                    self.dock.items[i].pinned = true;
                } else if let Some(info) = apps::pinned(&p, self.ctx.cfg.clear_icons) {
                    self.add_pin(info);
                }
                self.save_pins();
            }
            Do::Open(p) => {
                let id = self.item_of(&p).and_then(|i| self.dock.items[i].app().map(|a| a.id.clone()));
                apps::open_app(&p, id);
                if self.pad.open {
                    catalog::count(&p);
                    self.pad.close();
                }
            }
            Do::Tray => {
                self.ctx.cfg.tray ^= true;
                self.ctx.cfg.save();
                self.bar.dirty = true;
            }
            Do::Peek => {
                self.peeking = Some(Instant::now());
                self.curtains();
                self.shell.peek();
            }
            Do::Lock => _ = unsafe { LockWorkStation() },
            Do::Sleep => {
                std::thread::spawn(|| unsafe {
                    apps::may_shut_down();
                    SetSuspendState(false, false, false)
                });
            }
            Do::Ask(what, how) => self.system_menu(vec![Row::Action(what.into(), Do::Leave(how)), Row::Action("Cancel".into(), Do::Nothing)]),
            Do::Leave(how) => {
                const NO_WINDOW: u32 = 0x0800_0000;
                let _ = std::process::Command::new(apps::system("shutdown.exe")).args(how.split(' ').filter(|a| *a != "/hybrid" || apps::fast_start())).creation_flags(NO_WINDOW).spawn();
            }
            Do::Nothing => {}
            Do::Unpin(p) => {
                if let Some(i) = self.item_of(&p) {
                    self.unpin(i);
                }
            }
            Do::CloseAll(p) => self.item_of(&p).into_iter().flat_map(|i| &self.dock.items[i].windows).for_each(|h| apps::close(*h)),
            Do::OpenTrash => apps::open_folder(TRASH),
            Do::EmptyTrash => apps::empty_trash(),
            Do::AutoHide => {
                self.ctx.cfg.autohide ^= true;
                self.ctx.cfg.save();
                self.reserve();
                self.show_dock();
                self.arm(Timer::Still, 500);
            }
            Do::FullScreen => {
                self.ctx.cfg.fullscreen ^= true;
                self.ctx.cfg.save();
                self.reserve();
                self.show_dock();
                self.show_bar();
                self.place_icons();
                self.arm(Timer::Still, 500);
                self.arm(Timer::Sync, 600); // once windows have adapted
            }
            Do::ClearIcons => {
                self.ctx.cfg.clear_icons ^= true;
                self.ctx.cfg.save();
                self.load_icons(true);
            }
            Do::Replace => {
                self.ctx.cfg.replace ^= true;
                if self.ctx.cfg.replace { self.take_over() } else { self.give_back() }
                self.claim_keys();
                self.ctx.cfg.save();
                self.arm(Timer::Rebuild, 600);
            }
            Do::InCaptures => {
                self.ctx.cfg.in_captures ^= true;
                self.ctx.cfg.save();
            }
            Do::AtLogin => {
                if let Ok(p) = std::env::current_exe() {
                    login::set(!login::enabled(), &p);
                }
            }
            Do::SetOutput(id) => self.ctx.worker.send(Cmd::Output(id)),
            Do::Windows11Taskbar => self.handover_and_quit(),
            Do::KimporExplorer => {
                if let Err(e) = crate::set_file_manager(!file_manager::is_on()) {
                    notify_error(format!("Could not switch the file manager.\n\n{e}"));
                }
            }
            Do::Quit => {
                if menu_quit_hands_over(kimpor_common::shell_running()) {
                    self.handover_and_quit();
                } else {
                    self.running = false;
                }
            }
            Do::Size | Do::Magnify => {}
        }
    }

    fn handover_and_quit(&mut self) {
        let dir = kimpor_common::config_dir();
        let outcome = run_handover_to_windows11(
            self,
            |tb| kimpor_common::write_taskbar(&dir, tb),
            |app| {
                taskbar::watch(false);
                hooks::OURS.store(false, Relaxed);
                hooks::stop();
                tray::stop();
                app.release_space();
                app.shell.flush();
                app.switched_taskbar = true;
            },
            kimpor_common::notify_shell,
            |app| {
                app.switched_taskbar = false;
                wnd::drop_queued_quit();
                if app.replace_active() {
                    app.take_over();
                }
                app.claim_keys();
                app.reserve();
                app.place_icons();
                app.bar.dirty = true;
            },
        );
        match outcome {
            HandoverOutcome::Quit => self.running = false,
            HandoverOutcome::KeepRunning(msg) => notify_error(msg),
        }
    }

    fn slide(&mut self, d: Do, v: f32) {
        match d {
            Do::Size => self.ctx.cfg.icon = (32.0 + 40.0 * v).round(),
            Do::Magnify => self.ctx.cfg.magnify = 1.0 + v,
            _ => return,
        }
        self.arm(Timer::Save, 400); // however the menu gets closed
        let _ = self.dock.resize(&mut self.ctx);
        // New surfaces start empty; the menu keeps glass live, so ask for a full frame.
        self.prime();
    }

    /// Keeps an app in the dock, whether or not it is in there already.
    fn add_pin(&mut self, info: AppInfo) {
        if let Some(i) = self.dock.items.iter().position(|i| i.app().is_some_and(|a| a.id.matches(&info.id))) {
            self.dock.items[i].pinned = true;
            return;
        }
        let at = self.dock.items.len() - 1;
        self.dock.cancel_press();
        self.dock.items.insert(at, Item::new(Kind::App(info), true));
        self.dock.revive(at);
        let _ = self.dock.resize(&mut self.ctx);
        self.load_icons(false);
        self.arm(Timer::Still, 300);
    }

    fn item_of(&self, path: &str) -> Option<usize> {
        self.dock.items.iter().position(|i| i.app().is_some_and(|a| a.path == path))
    }

    fn unpin(&mut self, i: usize) {
        let Some(it) = self.dock.items.get_mut(i) else { return };
        it.pinned = false;
        if it.windows.is_empty() {
            self.dock.remove(i);
        }
        self.save_pins();
    }

    fn act(&mut self, a: Action) {
        match a {
            Action::Volume(v) => {
                (self.st.volume, self.st.muted) = (v, false);
                self.bar.dirty = true;
                self.ctx.worker.send(Cmd::Volume(v));
                self.panel.sync(&self.st);
            }
            Action::Brightness(v) => {
                self.st.brightness = Some(v);
                self.ctx.worker.send(Cmd::Brightness(v));
                self.panel.sync(&self.st);
            }
            Action::Mute => self.ctx.worker.send(Cmd::ToggleMute),
            Action::Media(k) => self.ctx.worker.send(Cmd::Media(k)),
            Action::LayoutChanged => self.ctx.cfg.save(),
            Action::Close => self.close_panel(),
            Action::Outputs(x, y) => {
                let rows: Vec<Row> = self.st.outputs.iter().map(|o| Row::Check(o.name.clone(), o.current, Do::SetOutput(o.id.clone()))).collect();
                if !rows.is_empty() {
                    let x = x + self.ctx.px(292.0);
                    self.open_menu(rows, x, y + self.ctx.px(6.0), At::Left);
                }
            }
            Action::Toggle(t) => self.toggle(t),
        }
    }

    fn close_panel(&mut self) {
        self.panel.close();
        self.bar.control_open = false;
        self.bar.dirty = true;
    }

    fn toggle(&mut self, t: Tile) {
        // Flip the tile right away and let the worker's answer correct it if the switch failed.
        let mut keys = |k: &[VIRTUAL_KEY]| {
            self.shortcut = k.to_vec();
            true
        };
        let close = match t {
            Tile::Wifi => match self.st.wifi {
                Some(on) => {
                    self.st.wifi = Some(!on);
                    self.ctx.worker.send(Cmd::Wifi(!on));
                    false
                }
                None => settings_page(t),
            },
            Tile::Bluetooth => match self.st.bluetooth {
                Some(on) => {
                    self.st.bluetooth = Some(!on);
                    self.ctx.worker.send(Cmd::Bluetooth(!on));
                    false
                }
                None => settings_page(t),
            },
            Tile::Dark => {
                self.st.dark ^= true;
                self.ctx.worker.send(Cmd::Dark);
                false
            }
            Tile::Night => match &mut self.st.night {
                Some(on) => {
                    *on ^= true;
                    self.ctx.worker.send(Cmd::Night);
                    false
                }
                None => settings_page(t),
            },
            Tile::Focus => match &mut self.st.focus {
                Some(on) => {
                    *on ^= true;
                    self.ctx.worker.send(Cmd::Focus);
                    false
                }
                None => settings_page(t),
            },
            Tile::Windows => keys(&[VK_LWIN, VK_TAB]),
            Tile::Project => keys(&[VK_LWIN, VK_P]),
            Tile::Cast => keys(&[VK_LWIN, VK_K]),
            Tile::Screenshot => keys(&[VK_LWIN, VK_SHIFT, VK_S]),
            Tile::Record => keys(&[VK_LWIN, VK_SHIFT, VK_R]),
            Tile::Settings => settings_page(t),
            Tile::Lock => unsafe { LockWorkStation().is_ok() },
            Tile::Media | Tile::Display | Tile::Sound => false,
        };
        if close {
            self.close_panel();
            if !self.shortcut.is_empty() {
                self.arm(Timer::Shortcut, 220);
            }
        } else {
            self.panel.sync(&self.st);
            self.bar.dirty = true;
        }
    }

    fn click_bar(&mut self, spot: Spot) {
        if spot != Spot::Control && self.panel.open {
            self.close_panel();
        }
        match spot {
            Spot::Start => {
                let rows = self.system_rows();
                self.system_menu(rows);
            }
            Spot::App => {
                let rows = self.settings_rows();
                self.bar_menu(rows, Spot::App);
            }
            Spot::Icon(key) => {
                let (x, y) = cursor();
                tray::click(key, false, x as i32, y as i32);
            }
            Spot::Tray => {
                if tray::running() {
                    self.run(Do::Tray);
                } else if self.manage_explorer_taskbar() {
                    self.run(Do::Peek);
                } else if taskbar::has_explorer() {
                    hooks::tap(&[VK_LWIN, VK_B]);
                }
            }
            Spot::Volume | Spot::Control => self.toggle_panel(),
            Spot::Wifi => apps::launch(bar_wifi_target(taskbar::has_explorer())),
            Spot::Battery => apps::launch("ms-settings:powersleep"),
            Spot::Clock => {
                if bar_clock_opens_notifications(taskbar::has_explorer()) {
                    hooks::tap(&[VK_LWIN, VK_N]);
                }
            }
        }
    }

    // ----------------------------------------------------------------- events

    fn seen_changed(&mut self) {
        if self.unseen() {
            // At once: nobody sees them fade, and the device is about to go.
            self.waits = (None, None);
            self.close_panel();
            self.panel.vanish();
            self.menu.vanish();
            self.preview.vanish();
            self.pad.vanish();
            self.switch.vanish();
            hooks::done_switching();
            self.hud.vanish();
            self.settle();
            for t in [Timer::House, Timer::Front, Timer::AutoHide, Timer::HideBar, Timer::ShowDock, Timer::ShowBar] {
                self.cancel(t);
            }
            self.arm(Timer::Sleep, 0);
        } else {
            if self.manage_explorer_taskbar() && self.peeking.is_none() {
                taskbar::hide_now();
                self.shell.hide();
            }
            if self.dock.visible {
                for h in [self.dock.hwnd, self.dock.input, self.bar.hwnd, self.edge] {
                    wnd::raise_topmost(h);
                }
            }
            self.all_dirty();
            self.arm(Timer::House, 0);
            self.arm(Timer::Front, FRONT);
            self.arm(Timer::Still, 300);
        }
    }

    pub fn handle(&mut self, e: Event) {
        #[cfg(feature = "snapshot")]
        if let Event::Move(_, x, y) = e {
            *POINTER.lock().unwrap() = (x, y);
        }
        if self.unseen() && matches!(e, Event::Down(..) | Event::RightUp(..) | Event::Wheel(..) | Event::Key(..) | Event::Hook(HookKey::ControlCenter | HookKey::Launcher | HookKey::Switch(_))) {
            // Somebody is there after all; do not depend on hearing about every unlock.
            (self.dark, self.locked) = (false, false);
            self.seen_changed();
        }
        if matches!(e, Event::Move(..) | Event::Down(..) | Event::Up(..) | Event::Wheel(..) | Event::Key(..) | Event::Hook(_)) {
            self.last_input = Instant::now();
        }
        match e {
            Event::Move(Id::DockInput, ..) if self.dock.hide.to > 0.5 => {
                self.touch(ABE_BOTTOM, DWELL);
            }
            Event::Move(Id::DockInput, x, y) => {
                self.cancel(Timer::AutoHide);
                let before = self.dock.hover;
                self.dock.on_move(&self.ctx, x, y);
                if before != self.dock.hover {
                    self.hover_changed();
                }
                if self.dock.dragging() && self.preview.open {
                    self.preview.close();
                }
            }
            Event::Leave(Id::DockInput) => {
                let before = self.dock.hover;
                self.dock.on_leave();
                if before.is_some() || self.dock_tucks() {
                    self.hover_changed();
                }
            }
            Event::Down(Id::DockInput, ..) if self.dock.hide.to > 0.5 => self.show_dock(),
            Event::Down(Id::DockInput, x, y) => {
                self.menu.close();
                if self.panel.open {
                    self.close_panel();
                }
                self.dock.on_down(x, y);
                if self.dock.hover.is_some_and(|i| self.dock.items.get(i).is_some_and(|i| matches!(i.kind, Kind::Launcher))) {
                    self.ready_pad();
                }
            }
            Event::Up(Id::DockInput, x, y) => {
                match self.dock.on_up(x, y) {
                    Click::Item(i) => self.click_item(i),
                    Click::Rearranged => self.save_pins(),
                    Click::Removed(i) => self.unpin(i),
                    Click::None => {}
                }
                if self.dock_tucks() {
                    self.arm(Timer::AutoHide, LINGER); // it may have been let go of elsewhere
                }
            }
            Event::CaptureLost(Id::DockInput) => self.dock.cancel_press(),
            Event::RightUp(Id::DockInput, ..) if self.dock.hide.to > 0.5 => self.show_dock(),
            Event::RightUp(Id::DockInput, x, y) => {
                self.close_panel();
                self.dock_menu(x, y);
            }
            Event::Wheel(Id::DockInput | Id::Preview, n) => {
                if self.preview.open {
                    self.preview.on_wheel(n);
                } else if self.dock.hover.is_some() {
                    self.cancel(Timer::OpenPreview);
                    self.open_preview();
                }
            }
            Event::Drop(files) => {
                for f in files {
                    let ext = f.rsplit('.').next().unwrap_or_default().to_lowercase();
                    let Some(info) = matches!(ext.as_str(), "lnk" | "exe").then(|| apps::resolve(&f)).flatten() else { continue };
                    self.add_pin(info);
                }
                self.save_pins();
                self.arm(Timer::Still, 300);
            }

            Event::Move(Id::Preview, x, y) => {
                self.cancel(Timer::ClosePreview);
                self.preview.on_move(x, y);
            }
            Event::Leave(Id::Preview) => {
                self.preview.on_leave();
                self.arm(Timer::ClosePreview, 220);
            }
            Event::Up(Id::Preview, x, y) => match self.preview.on_up(self.ctx.scale, x, y) {
                Some(preview::Out::Raise(h)) => {
                    apps::activate(h);
                    self.preview.close();
                }
                Some(preview::Out::Close(h)) => apps::close(h),
                Some(preview::Out::Minimize(h)) => apps::minimize(h),
                None => self.preview.close(),
            },

            Event::Move(Id::Edge, x, _) => {
                self.touch(ABE_TOP, if self.in_corner(x) { DWELL_CORNER } else { DWELL_TOP });
            }
            Event::Move(Id::Bar, x, _) => {
                self.cancel(Timer::HideBar);
                if self.bar.slide.to > 0.5 {
                    self.show_bar(); // caught on its way out
                }
                self.bar.on_move(x);
            }
            Event::Leave(Id::Bar) => {
                self.bar.on_leave();
                if self.bar_tucks() {
                    self.arm(Timer::HideBar, LINGER);
                }
            }
            Event::Down(Id::Bar, x, _) => {
                self.menu.close();
                self.bar.down = self.bar.spot_at(x);
                self.tip.quiet = self.bar.pointed().map(|p| p.0);
            }
            Event::Up(Id::Bar, x, _) => {
                if let Some(s) = self.bar.down.take().filter(|s| Some(*s) == self.bar.spot_at(x)) {
                    self.click_bar(s);
                }
            }
            Event::RightUp(Id::Bar, x, y) => {
                self.tip.quiet = self.bar.pointed().map(|p| p.0);
                self.close_panel();
                let rows = match self.bar.spot_at(x) {
                    Some(Spot::Icon(key)) => return tray::click(key, true, x as i32, y as i32),
                    Some(Spot::Tray) if tray::running() => {
                        let mut rows = vec![Row::Check("Notification Icons".into(), self.ctx.cfg.tray, Do::Tray)];
                        if tray::has_host() {
                            rows.push(Row::Action("Show Windows Tray".into(), Do::Peek));
                        }
                        rows
                    }
                    _ => self.settings_rows(),
                };
                let x = x + self.ctx.px(120.0);
                self.open_menu(rows, x, self.bar.win.bottom as f32 + self.ctx.px(6.0), At::Left);
            }
            Event::Wheel(Id::Bar, n) => {
                if self.bar.spot_at(cursor().0) == Some(Spot::Volume) {
                    self.ctx.worker.send(Cmd::VolumeStep(0.02 * n));
                }
            }

            Event::Move(Id::Panel, x, y) => {
                if let Some(a) = self.panel.on_move(&self.ctx, x, y) {
                    self.act(a);
                }
            }
            Event::Leave(Id::Panel) => self.panel.on_leave(),
            Event::Down(Id::Panel, x, y) => {
                self.menu.close();
                if let Some(a) = self.panel.on_down(&self.ctx, x, y) {
                    self.act(a);
                }
            }
            Event::Up(Id::Panel, x, y) => {
                if let Some(a) = self.panel.on_up(&mut self.ctx, &self.st, x, y) {
                    self.act(a);
                }
            }
            Event::CaptureLost(Id::Panel) => self.panel.cancel_press(),
            Event::Wheel(Id::Panel, n) => {
                if let Some(a) = self.panel.on_wheel(&self.st, n) {
                    self.act(a);
                }
            }
            Event::Key(Id::Panel, k) if k == VK_ESCAPE.0 => self.close_panel(),
            Event::Deactivated(Id::Panel) => {
                // Our own output-device menu taking focus is not "clicking elsewhere", and neither is
                // the back and forth while the panel is getting it.
                let fg = unsafe { GetForegroundWindow() };
                if self.panel.open && fg != self.menu.hwnd && fg != self.panel.hwnd {
                    self.close_panel();
                }
            }

            Event::Move(Id::Pad, x, y) => self.pad.on_move(self.ctx.scale, x, y),
            Event::Down(Id::Pad, x, y) => {
                self.menu.close();
                let out = self.pad.on_down(self.ctx.scale, x, y);
                self.pad_out(out);
            }
            Event::Up(Id::Pad, x, y) => {
                let out = self.pad.on_up(self.ctx.scale, x, y);
                self.pad_out(out);
            }
            Event::RightUp(Id::Pad, x, y) => {
                let out = self.pad.on_right(self.ctx.scale, x, y);
                self.pad_out(out);
            }
            Event::CaptureLost(Id::Pad) => self.pad.cancel_press(),
            Event::Wheel(Id::Pad, n) => self.pad.on_wheel(n),
            Event::Char(Id::Pad, c) => self.pad.on_char(c),
            Event::Key(Id::Pad, k) => {
                let out = self.pad.on_key(VIRTUAL_KEY(k));
                self.pad_out(out);
            }
            Event::Deactivated(Id::Pad) => {
                let fg = unsafe { GetForegroundWindow() };
                if self.pad.open && fg != self.pad.hwnd && fg != self.menu.hwnd {
                    if !pressing() && self.pad.insists(fg) { wnd::focus(self.pad.hwnd) } else { self.pad.close() }
                }
            }

            Event::Move(Id::Switch, x, y) => self.switch.on_move(self.ctx.scale, x, y),
            Event::Up(Id::Switch, x, y) => {
                if self.switch.on_up(self.ctx.scale, x, y) {
                    hooks::done_switching();
                    self.switch_to();
                }
            }

            Event::Move(Id::Menu, x, y) => {
                let out = self.menu.on_move(self.ctx.scale, x, y);
                self.menu_out(out);
            }
            Event::Leave(Id::Menu) => self.menu.on_leave(),
            Event::Down(Id::Menu, x, y) => {
                let out = self.menu.on_down(self.ctx.scale, x, y);
                self.menu_out(out);
            }
            Event::Up(Id::Menu, x, y) => {
                let out = self.menu.on_up(self.ctx.scale, x, y);
                self.menu_out(out);
                self.ctx.cfg.save();
                if self.space != self.dock_space() {
                    self.reserve(); // the size slider was let go
                }
                self.focus_panel();
            }
            Event::Key(Id::Menu, k) => {
                let out = self.menu.on_key(VIRTUAL_KEY(k));
                self.menu_out(out);
                self.focus_panel();
            }
            Event::CaptureLost(Id::Menu) => self.menu.cancel_drag(),
            Event::Deactivated(Id::Menu) => {
                let fg = unsafe { GetForegroundWindow() };
                if self.menu.open && fg != self.menu.hwnd {
                    self.menu.close();
                }
                if self.panel.open && fg != self.panel.hwnd && fg != self.menu.hwnd {
                    self.close_panel();
                }
                if self.pad.open && fg != self.pad.hwnd && fg != self.menu.hwnd {
                    self.pad.close();
                }
            }

            Event::Shell(code, hwnd) => {
                // 0x8006: a window is flashing for attention.
                if code == 0x8006 {
                    let h = HWND(hwnd as *mut _);
                    if let Some(i) = self.dock.items.iter().position(|i| i.windows.contains(&h)).filter(|_| h != self.front) {
                        self.dock.items[i].start_bounce(2);
                        self.dock.dirty = true;
                    }
                } else {
                    self.arm_once(Timer::Sync, if code == 6 { 400 } else { 40 });
                }
            }
            Event::AppBar(_, code, _) => {
                if code == ABN_FULLSCREENAPP || code == ABN_POSCHANGED {
                    self.arm_once(Timer::Sync, 60);
                }
            }
            Event::ShowSettings => {
                let plate = self.dock.plate();
                self.settings_menu((plate.left + plate.right) as f32 * 0.5);
            }
            Event::Hook(k) => {
                let key = |s: f32| Cmd::VolumeStep(s);
                match k {
                    HookKey::ControlCenter => self.toggle_panel(),
                    HookKey::Launcher => self.toggle_pad(),
                    HookKey::Switch(back) => self.switch_step(back),
                    HookKey::SwitchTo => self.switch_to(),
                    HookKey::SwitchOff => self.switch.close(),
                    HookKey::GetReady => _ = self.ready_pad(),
                    HookKey::NeverMind if self.pad.ready() => {
                        self.cancel(Timer::Unready);
                        self.pad.vanish();
                        self.settle();
                    }
                    HookKey::NeverMind => {}
                    HookKey::VolumeUp => self.ctx.worker.send(key(0.02)),
                    HookKey::VolumeDown => self.ctx.worker.send(key(-0.02)),
                    HookKey::Mute => self.ctx.worker.send(key(0.0)),
                    HookKey::Files => {
                        // A new window each time, as the key has always given.
                        if let Ok(program) = std::env::current_exe() {
                            apps::new_window(&program.to_string_lossy(), None);
                        }
                    }
                }
            }
            Event::DisplayChanged => {
                if self.manage_explorer_taskbar() && self.peeking.is_none() {
                    taskbar::hide_now();
                }
                self.capture.stop();
                self.ctx.text.clear();
                self.close_panel();
                self.menu.close();
                self.preview.close();
                self.pad.vanish();
                self.switch.vanish();
                hooks::done_switching();
                // A different primary monitor may hang off a different GPU.
                self.reset_gpu();
                self.arm(Timer::Rebuild, 300);
            }
            Event::WorkAreaChanged => {
                if !taskbar::has_explorer() && !self.switched_taskbar {
                    self.reserve();
                }
            }
            Event::WallpaperChanged | Event::SettingsChanged => {
                self.st.dark = crate::sys::theme::is_dark();
                self.bar.dirty |= self.bar.solid;
                self.panel.sync(&self.st);
                // Wallpapers cross-fade for about a second.
                self.arm(Timer::Still, 350);
                self.arm(Timer::Still2, 1500);
            }
            Event::PowerChanged => {
                self.bar.update();
                if self.manage_explorer_taskbar() && self.peeking.is_none() {
                    taskbar::hide_now();
                    if !self.unseen() {
                        self.arm_once(Timer::House, 300);
                    }
                }
            }
            Event::Screen(_) | Event::Locked(_) => {
                let before = self.unseen();
                match e {
                    Event::Screen(on) => self.dark = !on,
                    _ => self.locked = matches!(e, Event::Locked(true)),
                }
                if self.unseen() != before {
                    self.seen_changed();
                }
            }
            Event::Tray => self.arm_once(Timer::Tray, 60),
            Event::ExplorerRestarted => {
                if self.manage_explorer_taskbar() {
                    taskbar::hide_now();
                    self.shell.hide();
                }
                self.arm(Timer::Rebuild, 800);
            }
            Event::TrashChanged => self.arm(Timer::Trash, 600),
            Event::EndSession => {
                self.ending_session = true;
                self.running = false;
            }
            Event::Quit => self.running = false,
            _ => {}
        }
    }

    /// Hands the keyboard back to Control Center when a menu opened from it is done.
    fn focus_panel(&self) {
        if !self.menu.open {
            if self.panel.open {
                wnd::focus(self.panel.hwnd);
            } else if self.pad.open {
                wnd::focus(self.pad.hwnd);
            }
        }
    }

    fn menu_out(&mut self, out: Option<menu::Out>) {
        match out {
            Some(menu::Out::Run(d)) => self.run(d),
            Some(menu::Out::Slide(d, v)) => self.slide(d, v),
            None => {}
        }
    }

    fn replies(&mut self) {
        while let Ok(r) = self.rx.try_recv() {
            match r {
                Reply::Tile(path, clear) => {
                    // A look that has been switched off since is too late to matter.
                    if clear == self.ctx.cfg.clear_icons {
                        self.tile_ready(&path);
                        self.pad.tile_ready(&path);
                    }
                    continue;
                }
                Reply::Apps => {
                    self.pad.renew();
                    continue;
                }
                Reply::Trash(full) => {
                    if std::mem::replace(&mut self.trash_full, full) != full {
                        if let Some(i) = self.dock.items.iter().position(|i| matches!(i.kind, Kind::Trash)) {
                            self.dock.items[i].asked = false;
                            self.load_icons(false);
                        }
                    }
                    continue;
                }
                Reply::Volume { level, muted, from_keys } => {
                    let same = self.st.volume == level && self.st.muted == muted;
                    (self.st.volume, self.st.muted) = (level, muted);
                    self.bar.dirty |= !same;
                    if from_keys && !self.panel.open && self.dock.visible {
                        self.show_hud();
                    }
                }
                Reply::Outputs(o) => self.st.outputs = o,
                Reply::Brightness(b) => {
                    // Without a screen that can be dimmed there is no tile for it.
                    let other = self.st.brightness.is_some() != b.is_some();
                    self.st.brightness = b;
                    if other && self.panel.open {
                        self.panel.relayout(&self.ctx, &self.st);
                    }
                }
                Reply::Bluetooth(b) => self.st.bluetooth = b,
                Reply::Wifi(w, name) => {
                    (self.st.wifi, self.st.network) = (w, name);
                    self.bar.dirty = true;
                }
                Reply::WifiOn(w) => {
                    self.bar.dirty |= self.st.wifi != w;
                    self.st.wifi = w;
                }
                Reply::Night(n) => self.st.night = n,
                Reply::Focus(f) => self.st.focus = f,
                Reply::Dark(d) => {
                    self.bar.dirty |= self.bar.solid && self.st.dark != d;
                    self.st.dark = d;
                }
                Reply::Media(mut m) => {
                    match &mut m {
                        Some(m) if m.art.is_some() => self.st.art = m.art.take().map(|a| self.ctx.g.icon(Source::Pixels(a))),
                        Some(m) if m.has_art => {}
                        _ => self.st.art = None,
                    }
                    self.st.media = m;
                }
            }
            self.panel.sync(&self.st);
        }
    }

    fn show_hud(&mut self) {
        let new = self.hud.surface.is_none();
        if new {
            let level = if self.st.muted { 0.0 } else { self.st.volume };
            if self.hud.prepare(&self.ctx, self.bar.win.bottom, level).is_err() || !self.prime() {
                return self.hud.vanish();
            }
        }
        self.hud.show(self.st.volume, self.st.muted);
        if new {
            let _ = self.hud.draw(&mut self.ctx);
            wnd::show(self.hud.hwnd, true);
        }
    }

    // ------------------------------------------------------------------ sleep

    /// Makes sure there is a graphics device. If not, tries again in a moment.
    ///
    /// Never while the display is off or the PC is locked, because nobody would see it.
    fn wake(&mut self) -> bool {
        if self.unseen() || self.timers.iter().any(|t| t.0 == Timer::Retry) {
            return false;
        }
        match self.ctx.g.wake() {
            Ok(false) => true,
            Ok(true) => {
                if let Some(s) = &mut self.dock.surface {
                    s.wake(&self.ctx.g);
                }
                self.last_draw = Instant::now();
                self.arm_once(Timer::Sleep, self.rest());
                true
            }
            Err(_) => {
                self.reset_gpu();
                self.arm(Timer::Retry, 500);
                false
            }
        }
    }

    /// How long to keep the graphics device after drawing: a while when somebody is using the dock,
    /// not when it was only the clock.
    fn rest(&self) -> u64 {
        if self.last_input.elapsed().as_millis() < REST as u128 { REST } else { 300 }
    }

    /// Lets go of the graphics device once nothing has moved for a while. The compositor keeps
    /// showing what was drawn last.
    fn sleep(&mut self) {
        if self.ctx.g.awake() {
            let popup = [&self.panel.surface, &self.hud.surface, &self.menu.surface, &self.preview.surface, &self.pad.surface, &self.switch.surface].iter().any(|s| s.is_some());
            if !self.unseen() {
                if popup || self.capture.active() {
                    return self.arm(Timer::Sleep, REST);
                }
                // Something may be about to be drawn: do not stop only to start again.
                let still = self.last_draw.elapsed().as_millis() as u64;
                if still < self.rest() || (self.dock.dirty && self.dock.seen()) {
                    return self.arm(Timer::Sleep, self.rest().saturating_sub(still).max(200));
                }
            }
            let top = self.dock.glass_top(self.ctx.scale);
            if let Some(s) = &mut self.dock.surface {
                s.sleep(&self.ctx.g, top, 1);
            }
            self.ctx.g.sleep();
        }
        self.ctx.text.sleep();
        unsafe {
            // Free memory inside the heaps goes back to Windows, then everything not in use.
            let now = HEAP_OPTIMIZE_RESOURCES;
            let _ = HeapSetInformation(None, HeapOptimizeResources, Some(now.as_ptr().cast()), size_of_val(&now));
            let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
        }
    }

    /// Forgets a device that is gone or on the wrong GPU. The next frame starts a new one.
    fn reset_gpu(&mut self) {
        self.capture.stop();
        for s in self.surfaces() {
            s.forget();
        }
        self.ctx.g.sleep();
        self.all_dirty();
    }

    fn surfaces(&mut self) -> impl Iterator<Item = &mut Surface> {
        [&mut self.dock.surface, &mut self.panel.surface, &mut self.hud.surface, &mut self.menu.surface, &mut self.preview.surface, &mut self.pad.surface, &mut self.switch.surface].into_iter().flatten()
    }

    fn all_dirty(&mut self) {
        for d in [&mut self.dock.dirty, &mut self.bar.dirty, &mut self.panel.dirty, &mut self.hud.dirty, &mut self.menu.dirty, &mut self.preview.dirty, &mut self.pad.dirty, &mut self.switch.dirty] {
            *d = true;
        }
    }

    // ------------------------------------------------------------------ frame

    /// One step of the main loop. Returns true if the next one should follow with the next refresh
    /// of the screen: something is moving, or was just drawn and may be about to move again.
    pub fn frame(&mut self, dt: f32) -> bool {
        self.replies();
        self.run_timers();
        self.name_icon();
        if self.capture.active() && self.wants_live() {
            // The compositor wakes us far more often than anything behind the glass changes.
            if self.last_poll.elapsed().as_millis() >= 12 {
                let _ = self.poll_glass(0, false);
            }
        }
        self.settle();

        self.dock.suppress_label = self.preview.open || self.menu.open;
        let dock = self.dock.tick(&mut self.ctx, dt);
        let bar = self.bar.tick(dt);
        let panel = self.panel.tick(dt);
        let hud = self.hud.tick(dt);
        let menu = self.menu.tick(dt);
        let preview = self.preview.tick(dt);
        let pad = self.pad.tick(dt);
        let switch = self.switch.tick(dt);
        let tip = self.tip.tick(dt);
        if self.tip.draw(&mut self.ctx) {
            self.arm_once(Timer::Sleep, self.rest()); // to let go of the fonts
        }
        self.dock.dirty |= dock;
        self.panel.dirty |= panel;
        self.hud.dirty |= hud;
        self.menu.dirty |= menu;
        self.preview.dirty |= preview;
        self.pad.dirty |= pad;
        self.switch.dirty |= switch;
        if self.pad.dirty && self.pad.surface.is_some() {
            self.fill_pad();
        }
        let drew = self.draw();
        self.curtains(); // after drawing, so that nothing old comes into view
        dock | bar | panel | hud | menu | preview | pad | switch | tip | drew
    }

    /// Repaints whatever changed, waking the graphics device if there is anything to paint.
    fn draw(&mut self) -> bool {
        // What is not on screen cannot be out of date.
        self.panel.dirty &= self.panel.surface.is_some();
        self.hud.dirty &= self.hud.surface.is_some();
        self.menu.dirty &= self.menu.surface.is_some();
        self.preview.dirty &= self.preview.surface.is_some();
        self.pad.dirty &= self.pad.surface.is_some();
        self.switch.dirty &= self.switch.surface.is_some();
        let bar = self.bar.dirty && self.bar.seen() && !self.unseen();
        if bar {
            let _ = self.bar.draw(&mut self.ctx, &self.st);
            self.arm_once(Timer::Sleep, self.rest()); // to let go of the fonts
        }
        let dock = self.dock.dirty && self.dock.seen();
        if !(dock || self.panel.dirty || self.hud.dirty || self.menu.dirty || self.preview.dirty || self.pad.dirty || self.switch.dirty) || !self.wake() {
            return bar;
        }
        if dock && self.dock.surface.as_ref().and_then(|s| s.back.as_ref()).is_some_and(|b| b.panes.is_none()) {
            // A new surface has nothing behind its glass yet.
            self.still();
        }
        self.back_up();
        let mut ok = true;
        for round in 0..4 {
            if self.ctx.g.crowded() {
                // The shared texture for text is full: start over, with more room if it was in vain.
                self.ctx.g.fresh_shelf(round > 1);
                self.all_dirty();
            }
            self.active = self.active_item();
            let (active, c) = (self.active, &mut self.ctx);
            if self.dock.dirty && self.dock.seen() {
                ok &= self.dock.draw(c, active).is_ok();
            }
            if self.panel.dirty {
                ok &= self.panel.draw(c, &self.st).is_ok();
            }
            if self.hud.dirty {
                ok &= self.hud.draw(c).is_ok();
            }
            if self.menu.dirty {
                ok &= self.menu.draw(c).is_ok();
            }
            if self.preview.dirty {
                ok &= self.preview.draw(c).is_ok();
            }
            if self.pad.dirty {
                ok &= self.pad.draw(c).is_ok();
            }
            if self.switch.dirty {
                ok &= self.switch.draw(c).is_ok();
            }
            if !c.g.crowded() {
                break;
            }
        }
        self.last_draw = Instant::now();
        self.arm_once(Timer::Sleep, self.rest());
        if !ok && self.ctx.g.lost() {
            self.reset_gpu();
        }
        true
    }
}

fn alt_held() -> bool {
    cfg!(feature = "snapshot") || unsafe { GetAsyncKeyState(VK_MENU.0 as i32) < 0 }
}

/// Whether a mouse button is down, or was since the last time.
#[cfg(not(feature = "snapshot"))]
fn pressing() -> bool {
    [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON].map(|k| unsafe { GetAsyncKeyState(k.0 as i32) }).into_iter().any(|s| s != 0)
}

#[cfg(feature = "snapshot")]
fn pressing() -> bool {
    false
}

/// The test bench moves a pointer of its own.
#[cfg(feature = "snapshot")]
static POINTER: std::sync::Mutex<(f32, f32)> = std::sync::Mutex::new((0.0, 500.0));

#[cfg(feature = "snapshot")]
fn cursor() -> (f32, f32) {
    *POINTER.lock().unwrap()
}

#[cfg(not(feature = "snapshot"))]
fn cursor() -> (f32, f32) {
    // Nowhere, if it is on the secure desktop: 0, 0 would be a corner of ours.
    let mut p = POINT { x: i32::MIN, y: i32::MIN };
    let _ = unsafe { GetCursorPos(&mut p) };
    (p.x as f32, p.y as f32)
}

/// Opens the Settings page behind a tile; always true so the panel closes.
fn settings_page(t: Tile) -> bool {
    apps::launch(match t {
        Tile::Wifi => "ms-settings:network-wifi",
        Tile::Bluetooth => "ms-settings:bluetooth",
        Tile::Night => "ms-settings:nightlight",
        Tile::Focus => "ms-settings:notifications",
        _ => "ms-settings:",
    });
    true
}

fn bar_wifi_target(has_explorer: bool) -> &'static str {
    if has_explorer { "ms-availablenetworks:" } else { "ms-settings:network-wifi" }
}

fn bar_clock_opens_notifications(has_explorer: bool) -> bool {
    has_explorer
}

/// Whether first-run startup should write `config.ini`.
/// Under Kimpor shell with `--autostart`, sign-in writes nothing new.
fn should_save_on_start(first_run: bool, autostart: bool, kimpor_shell: bool) -> bool {
    first_run && !(autostart && kimpor_shell)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SettingsMenuOptions {
    replace_taskbar: bool,
    open_at_login: bool,
    windows11_taskbar: bool,
}

fn settings_menu_options(kimpor_shell: bool, has_explorer: bool) -> SettingsMenuOptions {
    SettingsMenuOptions {
        replace_taskbar: has_explorer && !kimpor_shell,
        open_at_login: !kimpor_shell,
        windows11_taskbar: kimpor_shell,
    }
}

/// What a manual launch (`!autostart`) under Kimpor Shell must do before taking over as taskbar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ManualStartClaim {
    /// No shell switch needed (Explorer shell, `--autostart`, or shell already handed off).
    None,
    /// Write `Taskbar::Kimpor` to `shell.ini` and wait for `notify_shell()` confirmation.
    WriteAndNotify,
    /// `shell.ini` already says `Kimpor`, but the shell's taskbar/tray is still up: notify it.
    NotifyOnly,
}

fn manual_start_claim(
    autostart: bool,
    kimpor_shell: bool,
    stored: kimpor_common::Taskbar,
    shell_tray_present: bool,
) -> ManualStartClaim {
    if autostart || !kimpor_shell {
        return ManualStartClaim::None;
    }
    if stored != kimpor_common::Taskbar::Kimpor {
        ManualStartClaim::WriteAndNotify
    } else if shell_tray_present {
        ManualStartClaim::NotifyOnly
    } else {
        ManualStartClaim::None
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ClaimOutcome {
    Continue,
    Abort(String),
}

fn run_manual_start_claim(
    claim: ManualStartClaim,
    mut write: impl FnMut(kimpor_common::Taskbar) -> std::io::Result<()>,
    notify: impl FnOnce() -> bool,
) -> ClaimOutcome {
    match claim {
        ManualStartClaim::None => ClaimOutcome::Continue,
        ManualStartClaim::WriteAndNotify => {
            if let Err(e) = write(kimpor_common::Taskbar::Kimpor) {
                return ClaimOutcome::Abort(format!("Could not save shell.ini to switch to Kimpor's Dock: {e}"));
            }
            if !notify() {
                let _ = write(kimpor_common::Taskbar::Windows11);
                return ClaimOutcome::Abort("Kimpor Shell did not confirm switching to Kimpor's Dock.".into());
            }
            ClaimOutcome::Continue
        }
        ManualStartClaim::NotifyOnly => {
            if !notify() {
                return ClaimOutcome::Abort("Kimpor Shell did not confirm switching to Kimpor's Dock.".into());
            }
            ClaimOutcome::Continue
        }
    }
}

/// Under the Kimpor shell, menu Quit must hand over to the Windows 11 taskbar so the user is
/// never left with no taskbar. External `WM_CLOSE` / `--quit` bypasses this and only quits.
fn menu_quit_hands_over(kimpor_shell: bool) -> bool {
    kimpor_shell
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum HandoverOutcome {
    Quit,
    KeepRunning(String),
}

fn run_handover_to_windows11<C>(
    ctx: &mut C,
    mut write: impl FnMut(kimpor_common::Taskbar) -> std::io::Result<()>,
    release: impl FnOnce(&mut C),
    notify: impl FnOnce() -> bool,
    restore: impl FnOnce(&mut C),
) -> HandoverOutcome {
    if let Err(e) = write(kimpor_common::Taskbar::Windows11) {
        return HandoverOutcome::KeepRunning(format!(
            "Could not switch to the Windows 11 taskbar (failed to save shell.ini: {e}).\n\nKimpor's Dock will stay running so you keep a taskbar."
        ));
    }
    release(ctx);
    if !notify() {
        let _ = write(kimpor_common::Taskbar::Kimpor);
        restore(ctx);
        return HandoverOutcome::KeepRunning(
            "Could not switch to the Windows 11 taskbar because Kimpor Shell did not confirm the switch.\n\nKimpor's Dock will stay running so you keep a taskbar.".into(),
        );
    }
    HandoverOutcome::Quit
}

fn notify_error(msg: String) {
    if cfg!(feature = "snapshot") {
        return;
    }
    let _ = std::thread::Builder::new().name("alert".into()).stack_size(128 << 10).spawn(move || {
        let text = windows::core::HSTRING::from(msg);
        unsafe { MessageBoxW(None, &text, windows::core::w!("Kimpor's Dock"), MB_ICONERROR) };
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autostart_under_kimpor_shell_writes_nothing_on_start() {
        assert!(!should_save_on_start(true, true, true));
        assert!(!should_save_on_start(false, true, true));
        assert!(should_save_on_start(true, false, true));
        assert!(should_save_on_start(true, true, false));
        assert!(should_save_on_start(true, false, false));
        assert!(!should_save_on_start(false, false, false));
    }

    #[test]
    fn manual_start_under_kimpor_shell_claims_taskbar_and_reverts_on_failure() {
        use kimpor_common::Taskbar::*;
        assert_eq!(manual_start_claim(false, true, Windows11, true), ManualStartClaim::WriteAndNotify);
        assert_eq!(manual_start_claim(false, true, Windows11, false), ManualStartClaim::WriteAndNotify);
        assert_eq!(manual_start_claim(false, true, Kimpor, true), ManualStartClaim::NotifyOnly);
        assert_eq!(manual_start_claim(false, true, Kimpor, false), ManualStartClaim::None);
        assert_eq!(manual_start_claim(true, true, Windows11, true), ManualStartClaim::None);
        assert_eq!(manual_start_claim(false, false, Windows11, false), ManualStartClaim::None);

        let dir = std::env::temp_dir().join(format!("kimpors-dock-claim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        kimpor_common::write_taskbar(&dir, Windows11).unwrap();

        // Write fails: abort without notifying.
        let mut notified = false;
        let out = run_manual_start_claim(
            ManualStartClaim::WriteAndNotify,
            |_| Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "locked")),
            || {
                notified = true;
                true
            },
        );
        assert!(matches!(out, ClaimOutcome::Abort(_)));
        assert!(!notified);
        assert_eq!(kimpor_common::read_taskbar(&dir), Windows11);

        // Notify fails: revert shell.ini to Windows11 and abort.
        let out = run_manual_start_claim(
            ManualStartClaim::WriteAndNotify,
            |tb| kimpor_common::write_taskbar(&dir, tb),
            || false,
        );
        assert!(matches!(out, ClaimOutcome::Abort(_)));
        assert_eq!(kimpor_common::read_taskbar(&dir), Windows11);

        // Notify succeeds: keep Kimpor and continue.
        let out = run_manual_start_claim(
            ManualStartClaim::WriteAndNotify,
            |tb| kimpor_common::write_taskbar(&dir, tb),
            || true,
        );
        assert_eq!(out, ClaimOutcome::Continue);
        assert_eq!(kimpor_common::read_taskbar(&dir), Kimpor);

        // NotifyOnly failure leaves shell.ini untouched (Kimpor) and aborts.
        let out = run_manual_start_claim(
            ManualStartClaim::NotifyOnly,
            |tb| kimpor_common::write_taskbar(&dir, tb),
            || false,
        );
        assert!(matches!(out, ClaimOutcome::Abort(_)));
        assert_eq!(kimpor_common::read_taskbar(&dir), Kimpor);

        // NotifyOnly success continues.
        let out = run_manual_start_claim(
            ManualStartClaim::NotifyOnly,
            |tb| kimpor_common::write_taskbar(&dir, tb),
            || true,
        );
        assert_eq!(out, ClaimOutcome::Continue);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn settings_menu_adapts_to_shell() {
        assert_eq!(
            settings_menu_options(false, true),
            SettingsMenuOptions { replace_taskbar: true, open_at_login: true, windows11_taskbar: false }
        );
        assert_eq!(
            settings_menu_options(true, false),
            SettingsMenuOptions { replace_taskbar: false, open_at_login: false, windows11_taskbar: true }
        );
        assert!(menu_quit_hands_over(true));
        assert!(!menu_quit_hands_over(false));
    }

    #[test]
    fn bar_decisions_match_shell_mode() {
        assert_eq!(bar_wifi_target(true), "ms-availablenetworks:");
        assert_eq!(bar_wifi_target(false), "ms-settings:network-wifi");
        assert!(bar_clock_opens_notifications(true));
        assert!(!bar_clock_opens_notifications(false));
    }

    #[test]
    fn handover_to_windows11_releases_before_notify_and_restores_on_failure() {
        let dir = std::env::temp_dir().join(format!("kimpors-dock-switch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        kimpor_common::write_taskbar(&dir, kimpor_common::Taskbar::Kimpor).unwrap();

        // Write fails: keep running, never release/notify/restore, stored value stays Kimpor.
        let mut log: Vec<&str> = vec![];
        let out = run_handover_to_windows11(
            &mut log,
            |_| Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "locked")),
            |l| l.push("release"),
            || true,
            |l| l.push("restore"),
        );
        assert!(matches!(out, HandoverOutcome::KeepRunning(ref m) if m.contains("shell.ini")));
        assert!(log.is_empty());
        assert_eq!(kimpor_common::read_taskbar(&dir), kimpor_common::Taskbar::Kimpor);

        // Notify fails after release: revert shell.ini to Kimpor AND restore tray/hooks/work area.
        let mut log: Vec<&str> = vec![];
        let out = run_handover_to_windows11(
            &mut log,
            |tb| kimpor_common::write_taskbar(&dir, tb),
            |l| l.push("release"),
            || false,
            |l| l.push("restore"),
        );
        assert!(matches!(out, HandoverOutcome::KeepRunning(ref m) if m.contains("Kimpor Shell")));
        assert_eq!(log, ["release", "restore"]);
        assert_eq!(kimpor_common::read_taskbar(&dir), kimpor_common::Taskbar::Kimpor);

        // Both succeed: release before notify, do NOT restore, stored value is Windows11, dock quits.
        let mut log: Vec<&str> = vec![];
        let out = run_handover_to_windows11(
            &mut log,
            |tb| kimpor_common::write_taskbar(&dir, tb),
            |l| l.push("release"),
            || true,
            |l| l.push("restore"),
        );
        assert_eq!(out, HandoverOutcome::Quit);
        assert_eq!(log, ["release"]);
        assert_eq!(kimpor_common::read_taskbar(&dir), kimpor_common::Taskbar::Windows11);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

/// Access for the offscreen test bench.
#[cfg(feature = "snapshot")]
impl App {
    pub fn size(&self) -> (f32, f32) {
        let m = self.ctx.monitor;
        ((m.right - m.left) as f32, (m.bottom - m.top) as f32)
    }

    /// Screen position inside the panel: `x` as a fraction of its width, `y` in grid rows.
    pub fn panel_point(&self, x: f32, y: f32) -> (f32, f32) {
        let (w, r) = (self.ctx.px(292.0), self.panel.win);
        (r.left as f32 + self.ctx.px(30.0) + w * x, r.top as f32 + self.ctx.px(30.0 + (y - 1.0) * 76.0))
    }

    /// Where the open menu is, and whether Control Center is open.
    pub fn popups(&self) -> (Option<(i32, i32)>, bool) {
        (self.menu.open.then_some((self.menu.win.left, self.menu.win.top)), self.panel.open)
    }

    pub fn switching(&self) -> bool {
        self.switch.open
    }

    pub fn pad_open(&self) -> bool {
        self.pad.open
    }

    /// Puts an app under the bar and the dock, or takes it away.
    pub fn cover(&mut self, on: bool) {
        self.over_is((on, on));
    }

    /// Whether the bar and the dock are in view.
    pub fn in_view(&self) -> (bool, bool) {
        (self.bar.shown, self.dock.shown)
    }

    pub fn clear_icons(&mut self) {
        self.run(Do::ClearIcons);
    }

    pub fn composite(&self, file: &str) -> Result<()> {
        let layers = [
            (if self.dock.shown { &self.dock.surface } else { &None }, self.dock.win),
            (&self.preview.surface, self.preview.win),
            (&self.panel.surface, self.panel.win),
            (&self.pad.surface, self.pad.win),
            (&self.switch.surface, self.switch.win),
            (&self.hud.surface, self.hud.win),
            (&self.menu.surface, self.menu.win),
        ];
        let mut layers: Vec<_> = layers.iter().filter_map(|(s, r)| s.as_ref().map(|s| (s.shot.borrow().clone(), *r))).collect();
        if self.bar.shown {
            layers.insert(1, (self.bar.shot.clone(), self.bar.at()));
        }
        self.capture.fake.composite(&layers, file)
    }
}
