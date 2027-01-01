//! App bar server for Kimpor's Files `Shell_TrayWnd` when there is no Explorer to ask (shell mode).
//!
//! Handles `ABM_GETTASKBARPOS`, `ABM_GETSTATE`, `ABM_NEW`, `ABM_REMOVE`, `ABM_QUERYPOS`, `ABM_SETPOS`,
//! `ABM_ACTIVATE`, `ABM_WINDOWPOSCHANGED`, `ABM_GETAUTOHIDEBAR(EX)`, `ABM_SETAUTOHIDEBAR(EX)` and
//! `ABM_SETSTATE`, with `ABN_POSCHANGED` / `ABN_FULLSCREENAPP` callbacks, multiple bars per edge and
//! monitor, dead-owner pruning, and the managed macOS Dock's top/bottom bands as reservations.
//!
//! Pure over [`AppBarServer`]: no `windows::` imports live here (see `scans` in `mod.rs`).

use std::sync::{Mutex, OnceLock};

use crate::tray_wire::Rect;
use crate::tray_wire::appbar::{AbMessage, AppBarRequest};

/// `ABE_*`: the edge a bar stands on.
pub const ABE_LEFT: u32 = 0;
pub const ABE_TOP: u32 = 1;
pub const ABE_RIGHT: u32 = 2;
pub const ABE_BOTTOM: u32 = 3;

/// `ABS_*`: what `ABM_GETSTATE` answers.
pub const ABS_AUTOHIDE: isize = 1;
pub const ABS_ALWAYSONTOP: isize = 2;

/// `ABN_*`: notification codes sent to registered appbars' callback messages.
pub const ABN_POSCHANGED: usize = 1;
pub const ABN_FULLSCREENAPP: usize = 2;

/// Extended auto-hide messages (added in Windows 8, outside `tray_wire::AbMessage`).
pub const ABM_GETAUTOHIDEBAREX: u32 = 11;
pub const ABM_SETAUTOHIDEBAREX: u32 = 12;

/// Undocumented window message (`WM_USER + 239`) that `shell32!SHQueryUserNotificationState` sends to `Shell_TrayWnd`.
pub const WM_QUERY_USER_NOTIFICATION_STATE: u32 = 0x04EF;
/// `QUNS_ACCEPTS_NOTIFICATIONS`: ordinary desktop, programs (e.g. Discord) may show notification banners.
pub const QUNS_ACCEPTS_NOTIFICATIONS: isize = 5;
/// `QUNS_APP`: a Windows Store (UWP) app is full screen in the foreground.
pub const QUNS_APP: isize = 7;

/// `WM_USER`: lowest valid callback message id for registered appbars (#22).
pub const WM_USER: u32 = 0x0400;

/// Checks whether a callback message id is allowed (0 means no callback; otherwise must be >= `WM_USER`).
pub const fn valid_callback_msg(msg: u32) -> bool {
    msg == 0 || msg >= WM_USER
}

/// Checks whether the sender process owns the window handle when Windows lets us know both PIDs.
pub const fn sender_owns_window(hwnd_pid: Option<u32>, sender_pid: Option<u32>) -> bool {
    match (hwnd_pid, sender_pid) {
        (None, _) => false,
        (Some(_), None) => true,
        (Some(hp), Some(sp)) => hp == sp,
    }
}

/// What `0x04EF` answers when no Explorer owns `Shell_TrayWnd`: `QUNS_APP` (7) while a Store app is full screen, else
/// `QUNS_ACCEPTS_NOTIFICATIONS` (5). Pure.
pub fn notification_state(store_app_fullscreen: bool) -> isize {
    if store_app_fullscreen { QUNS_APP } else { QUNS_ACCEPTS_NOTIFICATIONS }
}

/// A monitor known to the appbar server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonitorRect {
    pub name: String,
    pub rect: Rect,
    pub primary: bool,
}

/// A band reserved by the managed macOS Dock (top menu bar or bottom dock), pushed from the pipe.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReservedBand {
    /// Device name (`""` means primary monitor).
    pub monitor: String,
    pub edge: u32,
    pub px: i32,
}

/// A callback to deliver asynchronously to an appbar owner window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AppBarCallback {
    pub hwnd: isize,
    pub msg: u32,
    pub wparam: usize,
    pub lparam: isize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct BarEntry {
    hwnd: isize,
    callback_msg: u32,
    edge: u32,
    rect: Rect,
    monitor: String,
    positioned: bool,
    /// Fixed registration order: `ABM_ACTIVATE` never reorders bars against each other (#20).
    order: u64,
    z_order: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AutoHideEntry {
    hwnd: isize,
    edge: u32,
    monitor: String,
}

/// Pure appbar state and stacking arithmetic.
#[derive(Clone, Debug, Default)]
pub struct AppBarRegistry {
    bars: Vec<BarEntry>,
    auto_hide: Vec<AutoHideEntry>,
    shell_bands: Vec<ReservedBand>,
    state_override: Option<isize>,
    next_order: u64,
    next_z: u64,
}

impl AppBarRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the managed Dock's reserved bands and notifies registered appbars if they changed.
    pub fn set_shell_bands(&mut self, bands: Vec<ReservedBand>) -> Vec<AppBarCallback> {
        if self.shell_bands == bands {
            return Vec::new();
        }
        self.shell_bands = bands;
        self.pos_changed_callbacks(None)
    }

    pub fn shell_bands(&self) -> &[ReservedBand] {
        &self.shell_bands
    }

    /// Drops bars and auto-hide entries whose owner window is gone. Returns `ABN_POSCHANGED` callbacks
    /// when a positioned bar was dropped.
    pub fn prune_dead(&mut self, is_alive: impl Fn(isize) -> bool) -> Vec<AppBarCallback> {
        let mut lost_positioned = false;
        self.bars.retain(|b| {
            let alive = is_alive(b.hwnd);
            if !alive && b.positioned {
                lost_positioned = true;
            }
            alive
        });
        self.auto_hide.retain(|a| is_alive(a.hwnd));
        if lost_positioned {
            self.pos_changed_callbacks(None)
        } else {
            Vec::new()
        }
    }

    /// `ABM_NEW`. Returns `false` if `hwnd` is zero, already registered, or `callback_msg` is below `WM_USER`.
    pub fn register(&mut self, hwnd: isize, callback_msg: u32) -> bool {
        if hwnd == 0 || !valid_callback_msg(callback_msg) || self.bars.iter().any(|b| b.hwnd == hwnd) {
            return false;
        }
        self.next_order += 1;
        self.next_z += 1;
        self.bars.push(BarEntry {
            hwnd,
            callback_msg,
            edge: ABE_BOTTOM,
            rect: Rect { left: 0, top: 0, right: 0, bottom: 0 },
            monitor: String::new(),
            positioned: false,
            order: self.next_order,
            z_order: self.next_z,
        });
        true
    }

    /// `ABM_REMOVE`. Returns whether the bar existed and callbacks for the remaining bars.
    pub fn remove(&mut self, hwnd: isize) -> (bool, Vec<AppBarCallback>) {
        let Some(pos) = self.bars.iter().position(|b| b.hwnd == hwnd) else {
            return (false, Vec::new());
        };
        let removed = self.bars.remove(pos);
        self.auto_hide.retain(|a| a.hwnd != hwnd);
        let cbs = if removed.positioned { self.pos_changed_callbacks(None) } else { Vec::new() };
        (true, cbs)
    }

    /// `ABM_QUERYPOS`: computes the granted rectangle on `edge` after shell bands and earlier bars (in fixed order).
    pub fn query_pos(&self, hwnd: isize, edge: u32, requested: Rect, monitors: &[MonitorRect]) -> Option<(u32, Rect)> {
        let mon = pick_monitor(monitors, Some(requested))?;
        let up_to = self.bars.iter().find(|b| b.hwnd == hwnd).map(|b| b.order);
        let available = self.available_rect_before(mon, up_to);
        let edge = valid_edge(edge);
        Some((edge, carve_bar_rect(available, edge, requested)))
    }

    /// Computes a pending `ABM_SETPOS` result without mutating state, so the position is only stored
    /// after the reply has actually been written back to the sender's shared block (#20).
    pub fn plan_set_pos(&self, hwnd: isize, edge: u32, requested: Rect, monitors: &[MonitorRect]) -> Option<(u32, Rect, String)> {
        let mon = pick_monitor(monitors, Some(requested))?;
        let bar = self.bars.iter().find(|b| b.hwnd == hwnd)?;
        let edge = valid_edge(edge);
        let available = self.available_rect_before(mon, Some(bar.order));
        let granted = carve_bar_rect(available, edge, requested);
        Some((edge, granted, mon.name.clone()))
    }

    /// Stores a previously planned `ABM_SETPOS` result after `server.write` succeeded.
    pub fn commit_set_pos(&mut self, hwnd: isize, edge: u32, granted: Rect, monitor_name: String) -> Vec<AppBarCallback> {
        let Some(entry) = self.bars.iter_mut().find(|b| b.hwnd == hwnd) else {
            return Vec::new();
        };
        let changed = !entry.positioned || entry.edge != edge || entry.rect != granted || entry.monitor != monitor_name;
        entry.edge = edge;
        entry.rect = granted;
        entry.monitor = monitor_name;
        entry.positioned = true;
        if changed {
            self.pos_changed_callbacks(Some(hwnd))
        } else {
            Vec::new()
        }
    }

    /// `ABM_SETPOS`: records the bar's granted rectangle and notifies all other positioned bars.
    pub fn set_pos(&mut self, hwnd: isize, edge: u32, requested: Rect, monitors: &[MonitorRect]) -> Option<(u32, Rect, Vec<AppBarCallback>)> {
        let (edge, granted, mon_name) = self.plan_set_pos(hwnd, edge, requested, monitors)?;
        let cbs = self.commit_set_pos(hwnd, edge, granted, mon_name);
        Some((edge, granted, cbs))
    }

    /// `ABM_ACTIVATE`: promotes the bar in stacking order.
    pub fn activate(&mut self, hwnd: isize) -> bool {
        let Some(entry) = self.bars.iter_mut().find(|b| b.hwnd == hwnd) else {
            return false;
        };
        self.next_z += 1;
        entry.z_order = self.next_z;
        true
    }

    /// `ABM_WINDOWPOSCHANGED`: acknowledges the move/resize notification.
    pub fn window_pos_changed(&mut self, hwnd: isize) -> bool {
        self.bars.iter().any(|b| b.hwnd == hwnd)
    }

    /// `ABM_GETAUTOHIDEBAR` / `ABM_GETAUTOHIDEBAREX`.
    pub fn get_auto_hide_bar(&self, edge: u32, rect: Option<Rect>, monitors: &[MonitorRect]) -> isize {
        let Some(mon) = pick_monitor(monitors, rect) else { return 0 };
        let edge = valid_edge(edge);
        self.auto_hide.iter().find(|a| a.edge == edge && a.monitor == mon.name).map_or(0, |a| a.hwnd)
    }

    /// `ABM_SETAUTOHIDEBAR` / `ABM_SETAUTOHIDEBAREX`.
    /// Passing `register = false` (or `hwnd = 0`) removes the registration for that edge and monitor.
    pub fn set_auto_hide_bar(&mut self, hwnd: isize, edge: u32, rect: Option<Rect>, register: bool, monitors: &[MonitorRect]) -> bool {
        let Some(mon) = pick_monitor(monitors, rect) else { return false };
        let edge = valid_edge(edge);
        if !register || hwnd == 0 {
            self.auto_hide.retain(|a| !(a.edge == edge && a.monitor == mon.name && (hwnd == 0 || a.hwnd == hwnd)));
            return true;
        }
        if let Some(existing) = self.auto_hide.iter().find(|a| a.edge == edge && a.monitor == mon.name) {
            return existing.hwnd == hwnd;
        }
        self.auto_hide.push(AutoHideEntry { hwnd, edge, monitor: mon.name.clone() });
        true
    }

    /// `ABM_SETSTATE`.
    pub fn set_state(&mut self, state: isize) {
        self.state_override = Some(state & (ABS_AUTOHIDE | ABS_ALWAYSONTOP));
    }

    /// `ABM_GETSTATE`.
    pub fn get_state(&self, fallback_band: Option<(u32, Rect)>) -> isize {
        self.state_override.unwrap_or_else(|| state_of(fallback_band))
    }

    /// Produces `ABN_FULLSCREENAPP` callbacks for all registered bars.
    pub fn fullscreen_callbacks(&self, active: bool) -> Vec<AppBarCallback> {
        self.bars
            .iter()
            .filter(|b| b.callback_msg != 0)
            .map(|b| AppBarCallback {
                hwnd: b.hwnd,
                msg: b.callback_msg,
                wparam: ABN_FULLSCREENAPP,
                lparam: isize::from(active),
            })
            .collect()
    }

    /// The work area left on `monitor` after subtracting the managed Dock's bands and all positioned appbars.
    pub fn work_area_for(&self, monitor: &MonitorRect) -> Rect {
        self.available_rect_before(monitor, None)
    }

    /// Combined work areas for every monitor in `monitors`.
    pub fn combined_work_areas(&self, monitors: &[MonitorRect]) -> Vec<(String, Rect)> {
        monitors.iter().map(|m| (m.name.clone(), self.work_area_for(m))).collect()
    }

    /// The available rectangle on `monitor` after subtracting shell bands and positioned bars
    /// strictly before `before_order` (fixed registration order; `None` includes every positioned bar).
    fn available_rect_before(&self, monitor: &MonitorRect, before_order: Option<u64>) -> Rect {
        let mut avail = monitor.rect;
        // 1. Shell bands (top/bottom/side) come first.
        for b in &self.shell_bands {
            let matches = if b.monitor.is_empty() { monitor.primary } else { b.monitor.eq_ignore_ascii_case(&monitor.name) };
            if matches && b.px > 0 {
                shrink_edge(&mut avail, valid_edge(b.edge), b.px);
            }
        }
        // 2. Registered appbars on this monitor stack in fixed registration order (#20).
        let mut bars: Vec<&BarEntry> = self
            .bars
            .iter()
            .filter(|b| {
                b.positioned
                    && before_order.is_none_or(|ord| b.order < ord)
                    && b.monitor.eq_ignore_ascii_case(&monitor.name)
            })
            .collect();
        bars.sort_by_key(|b| b.order);
        for b in bars {
            let px = thickness_of(b.rect, b.edge);
            if px > 0 {
                shrink_edge(&mut avail, b.edge, px);
            }
        }
        avail
    }

    fn pos_changed_callbacks(&self, skip: Option<isize>) -> Vec<AppBarCallback> {
        self.bars
            .iter()
            .filter(|b| b.callback_msg != 0 && Some(b.hwnd) != skip)
            .map(|b| AppBarCallback {
                hwnd: b.hwnd,
                msg: b.callback_msg,
                wparam: ABN_POSCHANGED,
                lparam: 0,
            })
            .collect()
    }

    pub fn bar_count(&self) -> usize {
        self.bars.len()
    }
}

fn valid_edge(edge: u32) -> u32 {
    if edge <= ABE_BOTTOM { edge } else { ABE_BOTTOM }
}

fn thickness_of(r: Rect, edge: u32) -> i32 {
    match edge {
        ABE_LEFT | ABE_RIGHT => (r.right - r.left).max(0),
        _ => (r.bottom - r.top).max(0),
    }
}

fn shrink_edge(avail: &mut Rect, edge: u32, px: i32) {
    let px = px.max(0);
    match edge {
        ABE_LEFT => avail.left = avail.left.saturating_add(px).min(avail.right),
        ABE_TOP => avail.top = avail.top.saturating_add(px).min(avail.bottom),
        ABE_RIGHT => avail.right = avail.right.saturating_sub(px).max(avail.left),
        _ => avail.bottom = avail.bottom.saturating_sub(px).max(avail.top),
    }
}

fn carve_bar_rect(avail: Rect, edge: u32, requested: Rect) -> Rect {
    let avail_w = (avail.right - avail.left).max(0);
    let avail_h = (avail.bottom - avail.top).max(0);
    match edge {
        ABE_LEFT => {
            let w = thickness_of(requested, ABE_LEFT).min(avail_w);
            Rect { left: avail.left, top: avail.top, right: avail.left + w, bottom: avail.bottom }
        }
        ABE_TOP => {
            let h = thickness_of(requested, ABE_TOP).min(avail_h);
            Rect { left: avail.left, top: avail.top, right: avail.right, bottom: avail.top + h }
        }
        ABE_RIGHT => {
            let w = thickness_of(requested, ABE_RIGHT).min(avail_w);
            Rect { left: avail.right - w, top: avail.top, right: avail.right, bottom: avail.bottom }
        }
        _ => {
            let h = thickness_of(requested, ABE_BOTTOM).min(avail_h);
            Rect { left: avail.left, top: avail.bottom - h, right: avail.right, bottom: avail.bottom }
        }
    }
}

fn intersection_area(a: Rect, b: Rect) -> i64 {
    let w = (a.right.min(b.right) - a.left.max(b.left)).max(0) as i64;
    let h = (a.bottom.min(b.bottom) - a.top.max(b.top)).max(0) as i64;
    w * h
}

fn pick_monitor(monitors: &[MonitorRect], rect: Option<Rect>) -> Option<&MonitorRect> {
    if monitors.is_empty() {
        return None;
    }
    if let Some(r) = rect {
        if let Some(best) = monitors
            .iter()
            .filter(|m| intersection_area(m.rect, r) > 0)
            .max_by_key(|m| intersection_area(m.rect, r))
        {
            return Some(best);
        }
    }
    monitors.iter().find(|m| m.primary).or_else(|| monitors.first())
}

/// Shared reserved bands reported by the managed macOS Dock over its pipe.
static SHELL_BANDS: Mutex<Vec<ReservedBand>> = Mutex::new(Vec::new());
/// Shared registry for the host's `Shell_TrayWnd` appbar server.
static REGISTRY: Mutex<Option<AppBarRegistry>> = Mutex::new(None);
/// Notifies the shell host's work area keeper whenever bars or shell bands change (#19).
static ON_WORK_AREA_CHANGE: OnceLock<Mutex<Option<Box<dyn Fn() + Send + Sync>>>> = OnceLock::new();

pub fn set_on_work_area_change(f: impl Fn() + Send + Sync + 'static) {
    *ON_WORK_AREA_CHANGE.get_or_init(|| Mutex::new(None)).lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(f));
}

pub fn notify_work_area_changed() {
    if let Some(m) = ON_WORK_AREA_CHANGE.get() {
        if let Some(f) = m.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            f();
        }
    }
}

/// Computes the combined work area for every monitor after applying shell bands and live registered appbars.
pub fn combined_work_areas(monitors: &[MonitorRect], is_alive: impl Fn(isize) -> bool) -> (Vec<(String, Rect)>, Vec<AppBarCallback>) {
    let (res, band_cbs) = with_registry(|reg| {
        let dead_cbs = reg.prune_dead(is_alive);
        (reg.combined_work_areas(monitors), dead_cbs)
    });
    let (areas, mut cbs) = res;
    cbs.extend(band_cbs);
    (areas, cbs)
}

/// Cheap periodic owner check called from the tray host tick (#19). Returns callbacks to deliver if any dead bar was dropped.
pub fn prune_dead(is_alive: impl Fn(isize) -> bool) -> (bool, Vec<AppBarCallback>) {
    let (cbs, band_cbs) = with_registry(|reg| reg.prune_dead(is_alive));
    let changed = !cbs.is_empty() || !band_cbs.is_empty();
    let mut out = band_cbs;
    out.extend(cbs);
    (changed, out)
}

/// Updates the managed macOS Dock's reserved bands (called by `rf-app`'s managed dock controller)
/// and returns `ABN_POSCHANGED` callbacks for registered appbars when the bands changed.
pub fn set_shell_bands(bands: Vec<ReservedBand>) -> Vec<AppBarCallback> {
    let old = {
        let mut s = SHELL_BANDS.lock().unwrap_or_else(|e| e.into_inner());
        let changed = *s != bands;
        *s = bands.clone();
        changed
    };
    let mut g = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let reg = g.get_or_insert_with(AppBarRegistry::new);
    let cbs = reg.set_shell_bands(bands);
    drop(g);
    if old || !cbs.is_empty() {
        notify_work_area_changed();
    }
    cbs
}

/// Reads the current managed macOS Dock's reserved bands.
pub fn shell_bands() -> Vec<ReservedBand> {
    SHELL_BANDS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Runs `f` against the process-wide [`AppBarRegistry`], syncing any updated shell bands first.
pub fn with_registry<T>(f: impl FnOnce(&mut AppBarRegistry) -> T) -> (T, Vec<AppBarCallback>) {
    let bands = shell_bands();
    let mut g = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let reg = g.get_or_insert_with(AppBarRegistry::new);
    let band_cbs = reg.set_shell_bands(bands);
    let out = f(reg);
    (out, band_cbs)
}

/// The band a reserved bar leaves between a monitor and its work area, as (edge, rectangle). `None`: the work area is the whole
/// monitor (the Dock hides by itself, or reserves nothing). Pure.
pub fn band_of(monitor: Rect, work: Rect) -> Option<(u32, Rect)> {
    let m = monitor;
    if work.bottom < m.bottom {
        Some((ABE_BOTTOM, Rect { left: m.left, top: work.bottom, right: m.right, bottom: m.bottom }))
    } else if work.top > m.top {
        Some((ABE_TOP, Rect { left: m.left, top: m.top, right: m.right, bottom: work.top }))
    } else if work.right < m.right {
        Some((ABE_RIGHT, Rect { left: work.right, top: m.top, right: m.right, bottom: m.bottom }))
    } else if work.left > m.left {
        Some((ABE_LEFT, Rect { left: m.left, top: m.top, right: work.left, bottom: m.bottom }))
    } else {
        None
    }
}

/// What `ABM_GETSTATE` answers: always on top, as Explorer's taskbar says, and hidden by itself when it holds no band. Pure.
pub fn state_of(band: Option<(u32, Rect)>) -> isize {
    ABS_ALWAYSONTOP | if band.is_none() { ABS_AUTOHIDE } else { 0 }
}

/// What only the window code can do (it talks to Windows; this module does not, see `scans` in `mod.rs`).
pub trait AppBarServer {
    /// The primary monitor's band ([`band_of`] of its monitor and work area).
    fn band(&self) -> Option<(u32, Rect)>;
    /// Writes the edge and the rectangle into the request's shared `APPBARDATA` (shell32 made it in this process: see
    /// `tray_wire::appbar`). `false`: it could not be opened.
    fn write(&self, req: &AppBarRequest, edge: u32, rect: Rect) -> bool;
    /// All monitors currently attached.
    fn monitors(&self) -> Vec<MonitorRect> {
        Vec::new()
    }
    /// Whether `hwnd` still exists.
    fn is_window(&self, _hwnd: isize) -> bool {
        false
    }
    /// Owning process id of `hwnd`, if known (#22).
    fn window_pid(&self, _hwnd: isize) -> Option<u32> {
        None
    }
    /// Delivers `ABN_*` callbacks asynchronously.
    fn notify(&self, _callbacks: &[AppBarCallback]) {}
    /// Updates the session work area of affected monitors if the host supports it.
    fn apply_work_areas(&self, _areas: &[(String, Rect)]) {}
    /// Whether a Windows Store (UWP) app is full screen in the foreground (read directly without calling `SHQueryUserNotificationState`
    /// so `Shell_TrayWnd` never recurses into its own `0x04EF` handler).
    fn store_app_fullscreen(&self) -> bool {
        false
    }
}

/// Answers window messages other than `WM_COPYDATA` that belong to the shell tray when no Explorer is running.
pub fn answer_window_message(server: &dyn AppBarServer, msg: u32) -> Option<isize> {
    if msg == WM_QUERY_USER_NOTIFICATION_STATE {
        Some(notification_state(server.store_app_fullscreen()))
    } else {
        None
    }
}

/// The answer to an `SHAppBarMessage` request with no Explorer to pass it to, or `None` for one this tray does not answer.
pub fn answer(server: &dyn AppBarServer, req: &AppBarRequest) -> Option<isize> {
    answer_from_sender(server, req, None)
}

/// Like [`answer`], verifying window ownership against `sender_pid` when Windows provided the sender HWND (#22).
pub fn answer_from_sender(server: &dyn AppBarServer, req: &AppBarRequest, sender_pid: Option<u32>) -> Option<isize> {
    let monitors = server.monitors();
    let owner_ok = |hwnd: isize| {
        if hwnd == 0 {
            return true;
        }
        sender_owns_window(server.window_pid(hwnd), sender_pid)
    };
    let mut work_changed = false;
    let ((ans, mut cbs), band_cbs) = with_registry(|reg| {
        let mut cbs = reg.prune_dead(|h| server.is_window(h));
        if !cbs.is_empty() {
            work_changed = true;
        }
        let hwnd = req.hwnd_handle();
        let answer = match req.message {
            AbMessage::GetTaskbarPos => server.band().and_then(|(edge, rect)| server.write(req, edge, rect).then_some(1)),
            AbMessage::GetState => Some(reg.get_state(server.band())),
            AbMessage::SetState => {
                reg.set_state(req.lparam as isize);
                Some(1)
            }
            AbMessage::New => {
                if !owner_ok(hwnd) {
                    Some(0)
                } else {
                    Some(isize::from(reg.register(hwnd, req.callback_message)))
                }
            }
            AbMessage::Remove => {
                if !owner_ok(hwnd) {
                    Some(0)
                } else {
                    let (removed, more) = reg.remove(hwnd);
                    if !more.is_empty() {
                        work_changed = true;
                    }
                    cbs.extend(more);
                    Some(isize::from(removed))
                }
            }
            AbMessage::QueryPos => reg
                .query_pos(hwnd, req.edge, req.rect, &monitors)
                .and_then(|(edge, rect)| server.write(req, edge, rect).then_some(1)),
            AbMessage::SetPos => {
                if !owner_ok(hwnd) {
                    Some(0)
                } else {
                    reg.plan_set_pos(hwnd, req.edge, req.rect, &monitors).and_then(|(edge, granted, mon_name)| {
                        // Store the position only when the reply was written to the sender's shared block (#20).
                        if !server.write(req, edge, granted) {
                            return None;
                        }
                        let more = reg.commit_set_pos(hwnd, edge, granted, mon_name);
                        if !more.is_empty() {
                            work_changed = true;
                        }
                        work_changed = true;
                        cbs.extend(more);
                        Some(1)
                    })
                }
            }
            AbMessage::Activate => Some(isize::from(owner_ok(hwnd) && reg.activate(hwnd))),
            AbMessage::WindowPosChanged => Some(isize::from(owner_ok(hwnd) && reg.window_pos_changed(hwnd))),
            AbMessage::GetAutoHideBar => Some(reg.get_auto_hide_bar(req.edge, None, &monitors)),
            AbMessage::SetAutoHideBar => {
                if !owner_ok(hwnd) {
                    Some(0)
                } else {
                    let register = req.lparam != 0;
                    Some(isize::from(reg.set_auto_hide_bar(hwnd, req.edge, None, register, &monitors)))
                }
            }
            AbMessage::Unknown(ABM_GETAUTOHIDEBAREX) => Some(reg.get_auto_hide_bar(req.edge, Some(req.rect), &monitors)),
            AbMessage::Unknown(ABM_SETAUTOHIDEBAREX) => {
                if !owner_ok(hwnd) {
                    Some(0)
                } else {
                    let register = req.lparam != 0;
                    Some(isize::from(reg.set_auto_hide_bar(hwnd, req.edge, Some(req.rect), register, &monitors)))
                }
            }
            AbMessage::Unknown(_) => None,
        };
        (answer, cbs)
    });
    cbs.extend(band_cbs);
    if !cbs.is_empty() {
        server.notify(&cbs);
    }
    if work_changed {
        notify_work_area_changed();
    }
    ans
}

/// Sends `ABN_FULLSCREENAPP` to all registered appbars (called when fullscreen state changes in shell mode).
pub fn fullscreen_changed(active: bool) -> Vec<AppBarCallback> {
    let (cbs, band_cbs) = with_registry(|reg| reg.fullscreen_callbacks(active));
    let mut out = band_cbs;
    out.extend(cbs);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const MON1: Rect = Rect { left: 0, top: 0, right: 1920, bottom: 1080 };
    const MON2: Rect = Rect { left: 1920, top: 0, right: 3840, bottom: 1080 };

    fn two_monitors() -> Vec<MonitorRect> {
        vec![
            MonitorRect { name: r"\\.\DISPLAY1".into(), rect: MON1, primary: true },
            MonitorRect { name: r"\\.\DISPLAY2".into(), rect: MON2, primary: false },
        ]
    }

    #[test]
    fn the_band_is_what_the_work_area_leaves_out() {
        let work = Rect { left: 0, top: 0, right: 1920, bottom: 1032 };
        assert_eq!(band_of(MON1, work), Some((ABE_BOTTOM, Rect { left: 0, top: 1032, right: 1920, bottom: 1080 })));
        let right = Rect { left: 0, top: 0, right: 1860, bottom: 1080 };
        assert_eq!(band_of(MON1, right), Some((ABE_RIGHT, Rect { left: 1860, top: 0, right: 1920, bottom: 1080 })));
        assert_eq!(band_of(MON1, MON1), None, "nothing reserved: no band");
        let m = Rect { left: -1920, top: 0, right: 0, bottom: 1080 };
        let w = Rect { left: -1920, top: 0, right: 0, bottom: 1040 };
        assert_eq!(band_of(m, w), Some((ABE_BOTTOM, Rect { left: -1920, top: 1040, right: 0, bottom: 1080 })));
    }

    #[test]
    fn multiple_bars_and_shell_bands_stack_per_edge_and_monitor() {
        let mons = two_monitors();
        let mut reg = AppBarRegistry::new();
        // Managed macOS Dock reserves 30 px on top and 72 px on bottom of primary monitor.
        reg.set_shell_bands(vec![
            ReservedBand { monitor: String::new(), edge: ABE_TOP, px: 30 },
            ReservedBand { monitor: String::new(), edge: ABE_BOTTOM, px: 72 },
        ]);
        assert!(reg.register(10, 0x8001));
        assert!(!reg.register(10, 0x8001), "duplicate registration refused");
        assert!(reg.register(20, 0x8002));
        assert!(reg.register(30, 0x8003));

        // First bar on top of primary gets pushed below the 30 px menu bar.
        let (e1, r1, cbs1) = reg.set_pos(10, ABE_TOP, Rect { left: 0, top: 0, right: 1920, bottom: 40 }, &mons).unwrap();
        assert_eq!(e1, ABE_TOP);
        assert_eq!(r1, Rect { left: 0, top: 30, right: 1920, bottom: 70 });
        assert_eq!(cbs1.len(), 2, "other bars notified");

        // Second bar on top of primary stacks below the first bar.
        let (_, r2, _) = reg.set_pos(20, ABE_TOP, Rect { left: 0, top: 0, right: 1920, bottom: 24 }, &mons).unwrap();
        assert_eq!(r2, Rect { left: 0, top: 70, right: 1920, bottom: 94 });

        // Bar on secondary monitor is unaffected by primary's bands.
        let (_, r3, _) = reg.set_pos(30, ABE_BOTTOM, Rect { left: 1920, top: 1000, right: 3840, bottom: 1080 }, &mons).unwrap();
        assert_eq!(r3, Rect { left: 1920, top: 1000, right: 3840, bottom: 1080 });

        assert_eq!(reg.work_area_for(&mons[0]), Rect { left: 0, top: 94, right: 1920, bottom: 1008 });
        assert_eq!(reg.work_area_for(&mons[1]), Rect { left: 1920, top: 0, right: 3840, bottom: 1000 });

        // Dead owner is pruned and remaining bars are notified.
        let dead_cbs = reg.prune_dead(|h| h != 10);
        assert!(!dead_cbs.is_empty());
        assert_eq!(reg.bar_count(), 2);
        assert_eq!(reg.work_area_for(&mons[0]), Rect { left: 0, top: 54, right: 1920, bottom: 1008 });

        // Fullscreen callback reaches every live registered bar.
        let fs = reg.fullscreen_callbacks(true);
        assert_eq!(fs.len(), 2);
        assert!(fs.iter().all(|c| c.wparam == ABN_FULLSCREENAPP && c.lparam == 1));
    }

    #[test]
    fn autohide_bars_are_exclusive_per_monitor_and_edge() {
        let mons = two_monitors();
        let mut reg = AppBarRegistry::new();
        assert!(reg.set_auto_hide_bar(100, ABE_LEFT, Some(MON1), true, &mons));
        assert!(!reg.set_auto_hide_bar(200, ABE_LEFT, Some(MON1), true, &mons), "edge already taken on mon1");
        assert!(reg.set_auto_hide_bar(200, ABE_LEFT, Some(MON2), true, &mons), "different monitor is allowed");
        assert_eq!(reg.get_auto_hide_bar(ABE_LEFT, Some(MON1), &mons), 100);
        assert_eq!(reg.get_auto_hide_bar(ABE_LEFT, Some(MON2), &mons), 200);
        assert!(reg.set_auto_hide_bar(100, ABE_LEFT, Some(MON1), false, &mons));
        assert_eq!(reg.get_auto_hide_bar(ABE_LEFT, Some(MON1), &mons), 0);
    }

    #[test]
    fn state_set_and_get_respect_override() {
        let mut reg = AppBarRegistry::new();
        assert_eq!(reg.get_state(Some((ABE_BOTTOM, MON1))), ABS_ALWAYSONTOP);
        assert_eq!(reg.get_state(None), ABS_ALWAYSONTOP | ABS_AUTOHIDE);
        reg.set_state(ABS_AUTOHIDE);
        assert_eq!(reg.get_state(Some((ABE_BOTTOM, MON1))), ABS_AUTOHIDE);
    }

    struct Fake(Option<(u32, Rect)>, std::cell::Cell<Option<(u32, Rect)>>);
    impl AppBarServer for Fake {
        fn band(&self) -> Option<(u32, Rect)> {
            self.0
        }
        fn write(&self, _: &AppBarRequest, edge: u32, rect: Rect) -> bool {
            self.1.set(Some((edge, rect)));
            true
        }
    }

    fn request(message: AbMessage) -> AppBarRequest {
        let mut r = AppBarRequest::parse(&crate::tray_wire::appbar::tests_support::golden_v3()).unwrap();
        r.message = message;
        r
    }

    #[test]
    fn the_taskbar_position_and_state_are_answered_from_the_band() {
        let band = Some((ABE_BOTTOM, Rect { left: 0, top: 1032, right: 1920, bottom: 1080 }));
        let s = Fake(band, Default::default());
        assert_eq!(answer(&s, &request(AbMessage::GetTaskbarPos)), Some(1));
        assert_eq!(s.1.get(), band, "the band is written into the shared block");
        assert_eq!(answer(&s, &request(AbMessage::GetState)), Some(ABS_ALWAYSONTOP));
        let none = Fake(None, Default::default());
        assert_eq!(answer(&none, &request(AbMessage::GetTaskbarPos)), None, "no band: nothing to tell");
        assert_eq!(answer(&none, &request(AbMessage::GetState)), Some(ABS_ALWAYSONTOP | ABS_AUTOHIDE));
    }

    struct FakeFs(bool);
    impl AppBarServer for FakeFs {
        fn band(&self) -> Option<(u32, Rect)> {
            None
        }
        fn write(&self, _: &AppBarRequest, _: u32, _: Rect) -> bool {
            false
        }
        fn store_app_fullscreen(&self) -> bool {
            self.0
        }
    }

    #[test]
    fn notification_state_query_answers_accepts_or_store_app_fullscreen() {
        assert_eq!(notification_state(false), QUNS_ACCEPTS_NOTIFICATIONS);
        assert_eq!(notification_state(false), 5);
        assert_eq!(notification_state(true), QUNS_APP);
        assert_eq!(notification_state(true), 7);
        assert_eq!(answer_window_message(&FakeFs(false), WM_QUERY_USER_NOTIFICATION_STATE), Some(5));
        assert_eq!(answer_window_message(&FakeFs(true), WM_QUERY_USER_NOTIFICATION_STATE), Some(7));
        assert_eq!(answer_window_message(&FakeFs(false), 0x04EE), None);
    }

    #[test]
    fn top_30_dock_70_and_foreign_left_bar_combine_into_one_work_area() {
        let mons = two_monitors();
        let mut reg = AppBarRegistry::new();
        reg.set_shell_bands(vec![
            ReservedBand { monitor: String::new(), edge: ABE_TOP, px: 30 },
            ReservedBand { monitor: String::new(), edge: ABE_BOTTOM, px: 70 },
        ]);
        assert!(reg.register(100, WM_USER + 1));
        let (e, granted, _) = reg
            .set_pos(100, ABE_LEFT, Rect { left: 0, top: 0, right: 50, bottom: 1080 }, &mons)
            .unwrap();
        assert_eq!(e, ABE_LEFT);
        assert_eq!(granted, Rect { left: 0, top: 30, right: 50, bottom: 1010 });
        assert_eq!(
            reg.work_area_for(&mons[0]),
            Rect { left: 50, top: 30, right: 1920, bottom: 1010 }
        );
        // Activate must not reorder bars against each other (#20).
        assert!(reg.register(200, WM_USER + 2));
        let (_, g2, _) = reg
            .set_pos(200, ABE_LEFT, Rect { left: 0, top: 0, right: 40, bottom: 1080 }, &mons)
            .unwrap();
        assert_eq!(g2, Rect { left: 50, top: 30, right: 90, bottom: 1010 });
        assert!(reg.activate(100));
        let (_, g2_after, _) = reg
            .query_pos(200, ABE_LEFT, Rect { left: 0, top: 0, right: 40, bottom: 1080 }, &mons)
            .unwrap();
        assert_eq!(g2_after, Rect { left: 50, top: 30, right: 90, bottom: 1010 });
    }

    #[test]
    fn rejects_low_callback_messages_and_wrong_sender_and_failed_write() {
        let mut reg = AppBarRegistry::new();
        assert!(!reg.register(10, 0x03FF), "callback below WM_USER refused");
        assert!(reg.register(10, WM_USER), "WM_USER accepted");
        assert!(sender_owns_window(Some(42), Some(42)));
        assert!(!sender_owns_window(Some(42), Some(99)));
        assert!(!sender_owns_window(None, Some(42)));
        assert!(sender_owns_window(Some(42), None));

        // Position is not stored when write fails (#20).
        struct FailWrite;
        impl AppBarServer for FailWrite {
            fn band(&self) -> Option<(u32, Rect)> { None }
            fn write(&self, _: &AppBarRequest, _: u32, _: Rect) -> bool { false }
            fn monitors(&self) -> Vec<MonitorRect> { two_monitors() }
            fn is_window(&self, h: isize) -> bool { h == 10 }
            fn window_pid(&self, h: isize) -> Option<u32> { (h == 10).then_some(7) }
        }
        let mut r = request(AbMessage::SetPos);
        r.hwnd = 10;
        r.edge = ABE_LEFT;
        r.rect = Rect { left: 0, top: 0, right: 50, bottom: 1080 };
        // Foreign sender cannot register or position window 10.
        assert_eq!(answer_from_sender(&FailWrite, &r, Some(8)), Some(0));
        // Failing write returns None and leaves no position stored.
        let mut reg2 = AppBarRegistry::new();
        reg2.register(10, WM_USER);
        let plan = reg2.plan_set_pos(10, ABE_LEFT, r.rect, &two_monitors());
        assert!(plan.is_some());
        assert_eq!(reg2.work_area_for(&two_monitors()[0]), MON1, "uncommitted plan does not shrink work area");
    }
}
