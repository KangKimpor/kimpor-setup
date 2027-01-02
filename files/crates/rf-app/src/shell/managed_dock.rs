//! Managed `kimpors-dock.exe --managed <pipe>` lifecycle and pipe server for shell mode.
//!
//! When Kimpor's Files runs as the Windows shell (`rf_win::shellhost::ready::VAR` is set) and the
//! chosen look is `DockLook::MacOs`, the host keeps owning the desktop, `Shell_TrayWnd`, app bars,
//! work area, keyboard hook and start-up programs, and spawns `kimpors-dock.exe --managed <pipe>`
//! inside `rf_win::helper::private_job` (kill-on-close with silent breakaway so apps launched from
//! the Dock survive when the Dock ends).
//!
//! All pipe I/O uses overlapped handles with `CancelIoEx`, explicit timeouts, and simultaneous waits
//! on the child process handle and stop event. The interface thread never joins supervisor threads.
//! A per-child bounded [`Outbox`] replaces stale state updates and drops actions older than 2 s or
//! sent before the handshake finishes. Three failures within 60 s fail over to the Windows 11 bar.

use std::collections::VecDeque;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crossbeam_channel::Receiver;
use rf_win::managed_proto::{
    self as proto, BandMsg, DockMsg, HostMsg, KeyAction, TrayClickKind, TrayIconMsg, WindowEntry,
};
use rf_win::tray_wire::click::{ClickOptions, HostEvent};
use rf_win::tray_wire::{IconKey, Point, Rect as WireRect};
use rf_win::trayhost::appbar_server::ReservedBand;
use rf_win::trayhost::{ClickRequest, IconId, OwnerRef, TrayEvent, TrayIcon, TrayView};

use crate::shell::live;

pub const RESTART_LIMIT: usize = 3;
pub const RESTART_WINDOW: Duration = Duration::from_secs(60);
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
pub const HELLO_TIMEOUT: Duration = Duration::from_secs(10);
pub const READY_TIMEOUT: Duration = Duration::from_secs(15);
pub const ALIVE_TIMEOUT: Duration = Duration::from_secs(10);
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
pub const ACTION_MAX_AGE: Duration = Duration::from_secs(2);
pub const MAX_PENDING_ACTIONS: usize = 32;
pub const MAX_PENDING_TRAY_DIFFS: usize = 256;

// ---------------------------------------------------------------- pure restart tracker

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitDecision {
    Restart,
    FailOverToWin11,
}

/// Counts managed Dock exits/failures inside [`RESTART_WINDOW`]. Three within 60 s trigger failover.
#[derive(Clone, Debug)]
pub struct RestartTracker {
    exits: VecDeque<Instant>,
    limit: usize,
    window: Duration,
}

impl Default for RestartTracker {
    fn default() -> Self {
        Self::new(RESTART_LIMIT, RESTART_WINDOW)
    }
}

impl RestartTracker {
    pub fn new(limit: usize, window: Duration) -> Self {
        Self { exits: VecDeque::new(), limit: limit.max(1), window }
    }

    pub fn record_exit(&mut self, now: Instant) -> ExitDecision {
        while let Some(&front) = self.exits.front() {
            if now.saturating_duration_since(front) > self.window {
                self.exits.pop_front();
            } else {
                break;
            }
        }
        self.exits.push_back(now);
        if self.exits.len() >= self.limit {
            ExitDecision::FailOverToWin11
        } else {
            ExitDecision::Restart
        }
    }

    pub fn recent_exits(&self, now: Instant) -> usize {
        self.exits.iter().filter(|&&t| now.saturating_duration_since(t) <= self.window).count()
    }
}

// ---------------------------------------------------------------- bounded per-child outbox

#[derive(Default)]
struct OutboxInner {
    handshake_done: bool,
    quit: bool,
    theme: Option<bool>,
    windows: Option<Vec<WindowEntry>>,
    tray_snapshot: Option<Vec<TrayIconMsg>>,
    tray_diffs: VecDeque<HostMsg>,
    actions: VecDeque<(Instant, KeyAction)>,
}

/// Bounded per-child outgoing queue. States coalesce (newest wins); actions are refused before
/// handshake and dropped if older than [`ACTION_MAX_AGE`] when dequeued.
pub struct Outbox {
    inner: Mutex<OutboxInner>,
    cv: Condvar,
}

impl Default for Outbox {
    fn default() -> Self {
        Self::new()
    }
}

impl Outbox {
    pub fn new() -> Self {
        Self { inner: Mutex::new(OutboxInner::default()), cv: Condvar::new() }
    }

    pub fn mark_handshake_done(&self) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.handshake_done = true;
        self.cv.notify_all();
    }

    pub fn is_handshake_done(&self) -> bool {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.handshake_done && !g.quit
    }

    pub fn set_theme(&self, dark: bool) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.quit {
            return;
        }
        g.theme = Some(dark);
        self.cv.notify_one();
    }

    pub fn set_windows(&self, list: Vec<WindowEntry>) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.quit {
            return;
        }
        g.windows = Some(list);
        self.cv.notify_one();
    }

    pub fn set_tray_snapshot(&self, icons: Vec<TrayIconMsg>) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.quit {
            return;
        }
        g.tray_diffs.clear();
        g.tray_snapshot = Some(icons);
        self.cv.notify_one();
    }

    /// Queues a tray diff. Returns `false` if the diff queue overflowed and the caller should push a
    /// fresh full snapshot instead.
    pub fn push_tray_diff(&self, msg: HostMsg) -> bool {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if g.quit {
            return true;
        }
        if g.tray_diffs.len() >= MAX_PENDING_TRAY_DIFFS {
            g.tray_diffs.clear();
            return false;
        }
        g.tray_diffs.push_back(msg);
        self.cv.notify_one();
        true
    }

    /// Queues a key action only after the handshake completed. Returns `false` if dropped.
    pub fn push_action(&self, action: KeyAction, now: Instant) -> bool {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !g.handshake_done || g.quit {
            return false;
        }
        while let Some(&(at, _)) = g.actions.front() {
            if now.saturating_duration_since(at) > ACTION_MAX_AGE {
                g.actions.pop_front();
            } else {
                break;
            }
        }
        if g.actions.len() >= MAX_PENDING_ACTIONS {
            g.actions.pop_front();
        }
        g.actions.push_back((now, action));
        self.cv.notify_one();
        true
    }

    pub fn request_quit(&self) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.quit = true;
        g.actions.clear();
        self.cv.notify_all();
    }

    fn take_next(&self, g: &mut OutboxInner, now: Instant) -> Option<HostMsg> {
        if g.quit {
            return Some(HostMsg::Quit);
        }
        if let Some(dark) = g.theme.take() {
            return Some(HostMsg::Theme { dark });
        }
        if let Some(icons) = g.tray_snapshot.take() {
            return Some(HostMsg::TraySnapshot { icons });
        }
        while let Some((at, action)) = g.actions.pop_front() {
            if now.saturating_duration_since(at) <= ACTION_MAX_AGE {
                return Some(HostMsg::KeyAction(action));
            }
        }
        if let Some(diff) = g.tray_diffs.pop_front() {
            return Some(diff);
        }
        if let Some(list) = g.windows.take() {
            return Some(HostMsg::Windows { list });
        }
        None
    }

    pub fn pop_next(&self, now: Instant) -> Option<HostMsg> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.take_next(&mut g, now)
    }

    pub fn wait_next(&self, timeout: Duration) -> Option<HostMsg> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(m) = self.take_next(&mut g, Instant::now()) {
            return Some(m);
        }
        let (mut g, _) = self.cv.wait_timeout(g, timeout).unwrap_or_else(|e| e.into_inner());
        self.take_next(&mut g, Instant::now())
    }
}

// ---------------------------------------------------------------- window provider seam

pub trait WindowProvider: Send + Sync + 'static {
    fn windows(&self) -> Vec<WindowEntry>;
}

pub struct AllWindowsProvider;

impl WindowProvider for AllWindowsProvider {
    fn windows(&self) -> Vec<WindowEntry> {
        let active_hwnd = rf_win::window::foreground();
        rf_win::tasklist::tasks_on(false)
            .into_iter()
            .map(|t| WindowEntry {
                hwnd: t.hwnd as i64,
                title: t.title,
                exe: t.exe.map(|p| p.to_string_lossy().into_owned()).unwrap_or_default(),
                aumid: t.app_id.unwrap_or_default(),
                minimized: t.minimized,
                active: t.hwnd == active_hwnd,
            })
            .collect()
    }
}

static WINDOW_PROVIDER: Mutex<Option<Box<dyn WindowProvider>>> = Mutex::new(None);

pub fn set_window_provider(provider: Box<dyn WindowProvider>) {
    *WINDOW_PROVIDER.lock().unwrap_or_else(|e| e.into_inner()) = Some(provider);
}

fn current_windows() -> Vec<WindowEntry> {
    let custom = WINDOW_PROVIDER.lock().unwrap_or_else(|e| e.into_inner());
    match custom.as_ref() {
        Some(p) => p.windows(),
        None => AllWindowsProvider.windows(),
    }
}

// ---------------------------------------------------------------- pure conversions & profile isolation

pub fn bgra_to_rgba(bgra: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bgra.len() - bgra.len() % 4);
    for px in bgra.as_chunks::<4>().0 {
        out.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
    }
    out
}

pub fn tray_icon_to_msg(icon: &TrayIcon) -> TrayIconMsg {
    let guid = match icon.key {
        IconKey::Guid(g) => u128::from_le_bytes(g.0),
        IconKey::Wnd { .. } => 0,
    };
    let (width, height, rgba) = match &icon.image {
        Some(bmp) => (bmp.width, bmp.height, bgra_to_rgba(&bmp.bgra)),
        None => (0, 0, Vec::new()),
    };
    TrayIconMsg {
        id: icon.id.0,
        guid,
        uid: icon.uid,
        owner_exe: icon.owner_exe.clone(),
        width,
        height,
        rgba,
        tip: icon.tip.clone(),
        visible: !icon.hidden(),
        version: icon.version.raw(),
    }
}

pub fn click_kind_to_host_event(kind: TrayClickKind) -> HostEvent {
    match kind {
        TrayClickKind::Left => HostEvent::LeftClick,
        TrayClickKind::LeftDouble => HostEvent::DoubleClick,
        TrayClickKind::Right => HostEvent::RightClick,
        TrayClickKind::Middle => HostEvent::MiddleClick,
        TrayClickKind::KeySelect => HostEvent::KeyboardSelect,
        TrayClickKind::KeyContext => HostEvent::ContextMenuKey,
        TrayClickKind::HoverIn => HostEvent::HoverIn,
        TrayClickKind::HoverMove => HostEvent::HoverMove,
        TrayClickKind::HoverOut => HostEvent::HoverOut,
    }
}

pub fn click_options(kind: TrayClickKind) -> ClickOptions {
    ClickOptions {
        rich_popups: matches!(kind, TrayClickKind::HoverIn | TrayClickKind::HoverMove | TrayClickKind::HoverOut),
    }
}

pub fn band_to_reserved(b: &BandMsg) -> ReservedBand {
    ReservedBand { monitor: b.monitor.clone(), edge: b.edge as u32, px: b.px.max(0) }
}

pub fn pipe_base_for(pid: u32, seq: u64) -> String {
    format!(r"\\.\pipe\kimpors-managed-dock-{pid}-{seq}")
}

pub fn files_config_dir() -> Option<PathBuf> {
    std::env::var_os("KIMPORS_FILES_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("RUSTYFILES_CONFIG_DIR").filter(|v| !v.is_empty()))
        .map(PathBuf::from)
}

pub fn dock_profile_env(
    is_test: bool,
    files_cfg_dir: Option<&Path>,
    pid: u32,
) -> Result<Option<(PathBuf, String, String)>, String> {
    if !is_test {
        return Ok(None);
    }
    let Some(dir) = files_cfg_dir.filter(|p| !p.as_os_str().is_empty()) else {
        return Err("refusing to start Dock in a test profile without its own config directory".to_string());
    };
    let dock_dir = dir.join("dock");
    let mut h: u32 = 0x811c_9dc5;
    for b in dock_dir.to_string_lossy().to_ascii_lowercase().bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    Ok(Some((
        dock_dir,
        format!("KimporsDockTest-{pid}-{h:08x}"),
        format!("KimporsDockMainTest-{pid}-{h:08x}"),
    )))
}

// ---------------------------------------------------------------- generation & global state

struct EventHandle(OwnedHandle);

impl EventHandle {
    fn new_manual() -> Result<Self, String> {
        use windows::Win32::System::Threading::CreateEventW;
        let h = unsafe { CreateEventW(None, true, false, None) }
            .map_err(|e| format!("CreateEventW: {e}"))?;
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(h.0) }))
    }

    fn signal(&self) {
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::Threading::SetEvent;
        unsafe {
            let _ = SetEvent(HANDLE(self.0.as_raw_handle()));
        }
    }

    fn reset(&self) {
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::Threading::ResetEvent;
        unsafe {
            let _ = ResetEvent(HANDLE(self.0.as_raw_handle()));
        }
    }

    fn raw(&self) -> windows::Win32::Foundation::HANDLE {
        windows::Win32::Foundation::HANDLE(self.0.as_raw_handle())
    }
}

struct Generation {
    stop: Arc<AtomicBool>,
    stop_event: Arc<EventHandle>,
    outbox: Arc<Mutex<Option<Arc<Outbox>>>>,
}

static SEQ: AtomicU64 = AtomicU64::new(1);
static CURRENT_GEN: Mutex<Option<Arc<Generation>>> = Mutex::new(None);
static READY: AtomicBool = AtomicBool::new(false);
static FAILED_OVER: AtomicBool = AtomicBool::new(false);
static LAST_WINDOWS: Mutex<Vec<WindowEntry>> = Mutex::new(Vec::new());
static ON_READY: OnceLock<Mutex<Option<Box<dyn Fn() + Send + Sync>>>> = OnceLock::new();
static ON_FAILOVER: OnceLock<Mutex<Option<Box<dyn Fn(String) + Send + Sync>>>> = OnceLock::new();

pub fn set_callbacks(
    on_ready: impl Fn() + Send + Sync + 'static,
    on_failover: impl Fn(String) + Send + Sync + 'static,
) {
    *ON_READY.get_or_init(|| Mutex::new(None)).lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(on_ready));
    *ON_FAILOVER.get_or_init(|| Mutex::new(None)).lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(on_failover));
}

fn active_outbox() -> Option<Arc<Outbox>> {
    let cur = CURRENT_GEN.lock().unwrap_or_else(|e| e.into_inner()).clone()?;
    if cur.stop.load(Ordering::Relaxed) {
        return None;
    }
    cur.outbox.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// True only when a managed Dock process has completed its handshake and is active.
pub fn is_running() -> bool {
    active_outbox().is_some_and(|o| o.is_handshake_done())
}

/// True when the supervisor thread is active (even before handshake completes).
pub fn is_active() -> bool {
    CURRENT_GEN
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|g| !g.stop.load(Ordering::Relaxed))
}

pub fn is_ready() -> bool {
    READY.load(Ordering::Relaxed)
}

pub fn failed_over() -> bool {
    FAILED_OVER.load(Ordering::Relaxed)
}

/// Updates the saved look when the shell has to take over the bar.
pub(crate) fn roll_back_dock_look(settings: &mut crate::settings::Settings) {
    settings.kimpor_dock_look = crate::settings::DockLook::Windows11;
    settings.follow_dock_look();
    // The shell needs a bar even when the Dock's master switch is off.
    settings.dock_enabled = true;
}

pub fn clear_failover() {
    FAILED_OVER.store(false, Ordering::Relaxed);
}

pub fn send_key(action: KeyAction) -> bool {
    active_outbox().is_some_and(|o| o.push_action(action, Instant::now()))
}

pub fn send_theme(dark: bool) -> bool {
    let Some(o) = active_outbox() else { return false };
    o.set_theme(dark);
    true
}

pub fn send_windows(list: Vec<WindowEntry>) -> bool {
    let mut last = LAST_WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
    if *last == list {
        return false;
    }
    *last = list.clone();
    drop(last);
    let Some(o) = active_outbox() else { return false };
    o.set_windows(list);
    true
}

pub fn refresh_windows() {
    if is_running() {
        let _ = send_windows(current_windows());
    }
}

pub fn send_tray_snapshot(icons: Vec<TrayIconMsg>) -> bool {
    let Some(o) = active_outbox() else { return false };
    o.set_tray_snapshot(icons);
    true
}

/// Starts the managed `kimpors-dock.exe` supervisor without blocking the interface thread.
pub fn start(
    tray: Option<(TrayView, Receiver<TrayEvent>)>,
    dark: bool,
    custom_pipe_base: Option<String>,
) {
    stop();
    let Ok(stop_event) = EventHandle::new_manual() else {
        trigger_failover("could not create stop event for managed Dock".to_string());
        return;
    };
    let generation = Arc::new(Generation {
        stop: Arc::new(AtomicBool::new(false)),
        stop_event: Arc::new(stop_event),
        outbox: Arc::new(Mutex::new(None)),
    });
    *CURRENT_GEN.lock().unwrap_or_else(|e| e.into_inner()) = Some(generation.clone());
    READY.store(false, Ordering::Relaxed);
    *LAST_WINDOWS.lock().unwrap_or_else(|e| e.into_inner()) = Vec::new();

    let spawned = std::thread::Builder::new()
        .name("rf-managed-dock".into())
        .spawn(move || supervise(generation, tray, dark, custom_pipe_base));
    if let Err(e) = spawned {
        trigger_failover(format!("could not spawn managed Dock supervisor: {e}"));
    }
}

/// Signals the managed Dock supervisor to stop and returns immediately (never joins on UI thread).
pub fn stop() {
    if let Some(generation) = CURRENT_GEN.lock().unwrap_or_else(|e| e.into_inner()).take() {
        generation.stop.store(true, Ordering::Relaxed);
        if let Some(outbox) = generation.outbox.lock().unwrap_or_else(|e| e.into_inner()).take() {
            outbox.request_quit();
        }
        generation.stop_event.signal();
    }
    READY.store(false, Ordering::Relaxed);
    rf_win::trayhost::win::set_shell_bands_and_notify(Vec::new());
}

fn trigger_ready(generation: &Arc<Generation>) {
    if generation.stop.load(Ordering::Relaxed) {
        return;
    }
    READY.store(true, Ordering::Relaxed);
    if let Some(m) = ON_READY.get() {
        if let Some(f) = m.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            f();
        }
    }
}

fn trigger_failover(reason: String) {
    FAILED_OVER.store(true, Ordering::Relaxed);
    READY.store(false, Ordering::Relaxed);
    if let Some(generation) = CURRENT_GEN.lock().unwrap_or_else(|e| e.into_inner()).take() {
        generation.stop.store(true, Ordering::Relaxed);
        generation.stop_event.signal();
    }
    rf_win::trayhost::win::set_shell_bands_and_notify(Vec::new());
    log::error!("managed dock: failing over to Windows 11 bar: {reason}");
    if let Some(m) = ON_FAILOVER.get() {
        if let Some(f) = m.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            f(reason);
        }
    }
}

fn supervise(
    generation: Arc<Generation>,
    tray: Option<(TrayView, Receiver<TrayEvent>)>,
    dark: bool,
    custom_pipe_base: Option<String>,
) {
    let mut tracker = RestartTracker::default();
    let tray_view = tray.as_ref().map(|(v, _)| v.clone());

    if let Some((view, _events)) = tray {
        let gen_tray = generation.clone();
        let _ = std::thread::Builder::new().name("rf-managed-dock-tray".into()).spawn(move || {
            let mut last_gen = view.generation();
            let mut last_icons: std::collections::HashMap<u64, TrayIconMsg> = view
                .snapshot()
                .icons
                .iter()
                .map(|i| {
                    let msg = tray_icon_to_msg(i);
                    (msg.id, msg)
                })
                .collect();
            while !gen_tray.stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(100));
                let now_gen = view.generation();
                if now_gen == last_gen {
                    continue;
                }
                last_gen = now_gen;
                let Some(outbox) = gen_tray.outbox.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
                    continue;
                };
                if !outbox.is_handshake_done() {
                    continue;
                }
                let snap = view.snapshot();
                let mut seen = std::collections::HashSet::with_capacity(snap.icons.len());
                let mut overflow = false;
                for icon in &snap.icons {
                    let msg = tray_icon_to_msg(icon);
                    seen.insert(msg.id);
                    if last_icons.get(&msg.id) != Some(&msg) {
                        last_icons.insert(msg.id, msg.clone());
                        if !outbox.push_tray_diff(HostMsg::TrayUpsert { icon: msg }) {
                            overflow = true;
                            break;
                        }
                    }
                }
                if !overflow {
                    let removed: Vec<u64> = last_icons.keys().copied().filter(|id| !seen.contains(id)).collect();
                    for id in removed {
                        last_icons.remove(&id);
                        if !outbox.push_tray_diff(HostMsg::TrayRemove { id }) {
                            overflow = true;
                            break;
                        }
                    }
                }
                if overflow {
                    let icons: Vec<TrayIconMsg> = snap.icons.iter().map(tray_icon_to_msg).collect();
                    last_icons = icons.iter().map(|m| (m.id, m.clone())).collect();
                    outbox.set_tray_snapshot(icons);
                }
            }
        });
    }

    {
        let gen_win = generation.clone();
        let _ = std::thread::Builder::new().name("rf-managed-dock-win".into()).spawn(move || {
            let mut last = Vec::new();
            while !gen_win.stop.load(Ordering::Relaxed) {
                if let Some(outbox) = gen_win.outbox.lock().unwrap_or_else(|e| e.into_inner()).clone() {
                    if outbox.is_handshake_done() {
                        let list = current_windows();
                        if list != last {
                            last = list.clone();
                            outbox.set_windows(list);
                        }
                    }
                }
                // (nobody at the PC: the list is looked at less often, for the battery)
                let idle = rf_win::indexer::idle_for() > Duration::from_secs(60);
                std::thread::sleep(Duration::from_millis(if idle { 2000 } else { 400 }));
            }
        });
    }

    while !generation.stop.load(Ordering::Relaxed) {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let pipe_base = custom_pipe_base
            .clone()
            .map(|b| format!("{b}-{seq}"))
            .unwrap_or_else(|| pipe_base_for(std::process::id(), seq));

        let outbox = Arc::new(Outbox::new());
        *generation.outbox.lock().unwrap_or_else(|e| e.into_inner()) = Some(outbox.clone());

        let reason = match run_once(&pipe_base, &generation, &outbox, tray_view.as_ref(), dark) {
            Ok(()) => "managed Dock exited".to_string(),
            Err(e) => format!("managed Dock failed: {e}"),
        };
        outbox.request_quit();
        {
            let mut slot = generation.outbox.lock().unwrap_or_else(|e| e.into_inner());
            if slot.as_ref().is_some_and(|o| Arc::ptr_eq(o, &outbox)) {
                *slot = None;
            }
        }
        READY.store(false, Ordering::Relaxed);
        rf_win::trayhost::win::set_shell_bands_and_notify(Vec::new());
        if generation.stop.load(Ordering::Relaxed) {
            return;
        }
        log::warn!("managed dock: {reason}");
        match tracker.record_exit(Instant::now()) {
            ExitDecision::Restart => {
                std::thread::sleep(Duration::from_millis(300));
            }
            ExitDecision::FailOverToWin11 => {
                trigger_failover(format!(
                    "Kimpor's Dock ended {RESTART_LIMIT} times within {} s ({reason})",
                    RESTART_WINDOW.as_secs()
                ));
                return;
            }
        }
    }
}

fn run_once(
    pipe_base: &str,
    generation: &Arc<Generation>,
    outbox: &Arc<Outbox>,
    tray_view: Option<&TrayView>,
    dark: bool,
) -> Result<(), String> {
    let h2d_path = format!("{pipe_base}-h2d");
    let d2h_path = format!("{pipe_base}-d2h");

    let mut h2d = PipeIo::create(&h2d_path, true)?;
    let mut d2h = PipeIo::create(&d2h_path, false)?;

    let files_exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let dock_exe: PathBuf = crate::kimpor_dock::dock_executable(&files_exe)
        .map_err(|e| format!("dock_executable: {e}"))?;

    let test_env = dock_profile_env(crate::is_test_profile(), files_config_dir().as_deref(), std::process::id())?;
    let mut cmd = Command::new(&dock_exe);
    cmd.arg("--managed")
        .arg(pipe_base)
        .env("KIMPORS_FILES_EXE", &files_exe)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(0x0000_0200); // CREATE_NEW_PROCESS_GROUP
    if let Some((dock_dir, win_class, win_title)) = &test_env {
        std::fs::create_dir_all(dock_dir).map_err(|e| format!("create dock config dir: {e}"))?;
        cmd.env("KIMPOR_CONFIG_DIR", dock_dir)
            .env("KIMPOR_WINDOW_CLASS", win_class)
            .env("KIMPOR_WINDOW_TITLE", win_title);
    }

    let mut child = cmd.spawn().map_err(|e| format!("spawn {}: {e}", dock_exe.display()))?;
    let child_pid = child.id();
    let child_raw = windows::Win32::Foundation::HANDLE(child.as_raw_handle());

    let job = match rf_win::helper::private_job(&child) {
        Ok(j) => j,
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("could not assign managed Dock to job object: {e}"));
        }
    };

    let result = (|| -> Result<(), String> {
        let connect_deadline = Instant::now() + CONNECT_TIMEOUT;
        h2d.accept_client(child_pid, child_raw, &generation.stop_event, connect_deadline)?;
        d2h.accept_client(child_pid, child_raw, &generation.stop_event, connect_deadline)?;

        let hello_deadline = Instant::now() + HELLO_TIMEOUT;
        match d2h.read_dock_msg(child_raw, &generation.stop_event, hello_deadline)? {
            DockMsg::Hello { version, pid } => {
                proto::check_version(version).map_err(|e| format!("hello version: {e}"))?;
                if pid != child_pid {
                    return Err(format!("hello pid mismatch: expected {child_pid}, got {pid}"));
                }
                log::info!("managed dock: connected (pid {pid}, proto v{version})");
            }
            other => return Err(format!("expected Hello, got {other:?}")),
        }

        // Handshake complete: now seed initial state and accept live key actions.
        outbox.set_theme(dark);
        if let Some(view) = tray_view {
            let icons: Vec<TrayIconMsg> = view.snapshot().icons.iter().map(tray_icon_to_msg).collect();
            log::info!("managed dock: sending initial tray snapshot ({} icon(s))", icons.len());
            outbox.set_tray_snapshot(icons);
        }
        outbox.set_windows(current_windows());
        outbox.mark_handshake_done();

        let writer_stop = generation.stop.clone();
        let writer_stop_ev = generation.stop_event.clone();
        let writer_outbox = outbox.clone();
        let writer_child = child_raw.0 as isize;
        let writer_thread = std::thread::Builder::new()
            .name("rf-managed-dock-tx".into())
            .spawn(move || {
                let ch = windows::Win32::Foundation::HANDLE(writer_child as *mut _);
                while !writer_stop.load(Ordering::Relaxed) {
                    let Some(msg) = writer_outbox.wait_next(Duration::from_millis(200)) else {
                        continue;
                    };
                    let is_quit = matches!(msg, HostMsg::Quit);
                    if h2d.write_host_msg(&msg, ch, &writer_stop_ev, WRITE_TIMEOUT).is_err() || is_quit {
                        break;
                    }
                }
            })
            .ok();

        let tray_for_read = tray_view.cloned();
        let mut ready_seen = false;
        let ready_deadline = Instant::now() + READY_TIMEOUT;
        let mut last_alive = Instant::now();

        let read_err = loop {
            if generation.stop.load(Ordering::Relaxed) {
                break None;
            }
            let deadline = if ready_seen {
                last_alive + ALIVE_TIMEOUT
            } else {
                ready_deadline
            };
            if Instant::now() >= deadline {
                break Some(if ready_seen {
                    format!("managed Dock UI stopped responding for {} s", ALIVE_TIMEOUT.as_secs())
                } else {
                    format!("managed Dock did not become ready within {} s", READY_TIMEOUT.as_secs())
                });
            }
            match d2h.read_dock_msg(child_raw, &generation.stop_event, deadline) {
                Ok(DockMsg::Ready { version }) => {
                    if let Err(e) = proto::check_version(version) {
                        break Some(format!("bad Ready version: {e}"));
                    }
                    ready_seen = true;
                    last_alive = Instant::now();
                    log::info!("managed dock: ready");
                    trigger_ready(generation);
                }
                Ok(DockMsg::Alive) => {
                    last_alive = Instant::now();
                }
                Ok(DockMsg::IconClick { id, kind, x, y }) => {
                    last_alive = Instant::now();
                    if let Some(view) = &tray_for_read {
                        let snap = view.snapshot();
                        if let Some(icon) = snap.icons.iter().find(|i| i.id.0 == id) {
                            let expect: OwnerRef = (icon.hwnd_handle(), icon.owner_pid);
                            let req = ClickRequest {
                                id: IconId(id),
                                event: click_kind_to_host_event(kind),
                                cursor: Point { x, y },
                                icon_top_left: Point { x, y },
                                opts: click_options(kind),
                            };
                            let _ = view.click_expecting(&req, expect);
                        }
                    }
                }
                Ok(DockMsg::IconRects { rects }) => {
                    last_alive = Instant::now();
                    if let Some(view) = &tray_for_read {
                        let mapped: Vec<(IconId, WireRect)> = rects
                            .into_iter()
                            .map(|r| {
                                (
                                    IconId(r.id),
                                    WireRect { left: r.left, top: r.top, right: r.right, bottom: r.bottom },
                                )
                            })
                            .collect();
                        view.set_icon_rects(&mapped);
                    }
                }
                Ok(DockMsg::Bands { bands }) => {
                    last_alive = Instant::now();
                    let reserved: Vec<ReservedBand> = bands.iter().map(band_to_reserved).collect();
                    rf_win::trayhost::win::set_shell_bands_and_notify(reserved);
                }
                Ok(DockMsg::OpenFiles { uri }) => {
                    last_alive = Instant::now();
                    crate::dock::actions::run_rustyfiles(vec![uri]);
                }
                Ok(DockMsg::Hello { .. }) => {}
                Err(e) => {
                    break if generation.stop.load(Ordering::Relaxed) { None } else { Some(e) };
                }
            }
        };

        outbox.request_quit();
        // End/kill the child before joining the writer so a blocked WriteFile unblocks at once.
        if generation.stop.load(Ordering::Relaxed) {
            wait_or_kill(&mut child, Duration::from_secs(2));
        } else {
            wait_or_kill(&mut child, Duration::from_millis(400));
        }
        if let Some(wt) = writer_thread {
            let _ = wt.join();
        }
        match read_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    })();

    outbox.request_quit();
    drop(job);
    let _ = live::current();
    result
}

fn wait_or_kill(child: &mut Child, limit: Duration) {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
        if let Ok(Some(_)) = child.try_wait() {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let _ = child.kill();
    let _ = child.wait();
}

// ---------------------------------------------------------------- overlapped named pipe I/O

struct PipeIo {
    handle: OwnedHandle,
    event: EventHandle,
}

impl PipeIo {
    fn create(name: &str, outbound: bool) -> Result<Self, String> {
        use windows::Win32::Foundation::{HANDLE, HLOCAL, LocalFree};
        use windows::Win32::Security::Authorization::{
            ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
        };
        use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
        use windows::Win32::Storage::FileSystem::{
            FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_INBOUND,
            PIPE_ACCESS_OUTBOUND,
        };
        use windows::Win32::System::Pipes::{
            CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
            PIPE_WAIT,
        };
        use windows::core::PCWSTR;

        let sid = rf_win::dock::startuser::current_sid()
            .ok_or_else(|| "could not determine current user SID".to_string())?;
        let sddl: Vec<u16> = format!("D:P(A;;GA;;;{sid})(A;;GA;;;SY)")
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                PCWSTR(sddl.as_ptr()),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )
            .map_err(|e| format!("pipe ACL: {e}"))?;
        }
        let attrs = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd.0,
            bInheritHandle: false.into(),
        };
        let wide_name: Vec<u16> = std::ffi::OsStr::new(name)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let access = if outbound {
            PIPE_ACCESS_OUTBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED
        } else {
            PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED
        };
        let h: HANDLE = unsafe {
            CreateNamedPipeW(
                PCWSTR(wide_name.as_ptr()),
                access,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                64 * 1024,
                64 * 1024,
                0,
                Some(&attrs),
            )
        };
        unsafe {
            let _ = LocalFree(Some(HLOCAL(sd.0)));
        }
        if h.is_invalid() {
            return Err(format!("CreateNamedPipeW({name}) failed"));
        }
        Ok(Self {
            handle: unsafe { OwnedHandle::from_raw_handle(h.0) },
            event: EventHandle::new_manual()?,
        })
    }

    fn raw(&self) -> windows::Win32::Foundation::HANDLE {
        windows::Win32::Foundation::HANDLE(self.handle.as_raw_handle())
    }

    fn accept_client(
        &mut self,
        expected_pid: u32,
        child: windows::Win32::Foundation::HANDLE,
        stop_event: &EventHandle,
        deadline: Instant,
    ) -> Result<(), String> {
        use windows::Win32::Foundation::{ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, GetLastError};
        use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
        use windows::Win32::System::Pipes::{ConnectNamedPipe, GetNamedPipeClientProcessId};

        self.event.reset();
        let mut ov = OVERLAPPED { hEvent: self.event.raw(), ..Default::default() };
        let res = unsafe { ConnectNamedPipe(self.raw(), Some(&mut ov)) };
        if res.is_err() {
            let err = unsafe { GetLastError() };
            if err == ERROR_PIPE_CONNECTED {
                // Already connected before ConnectNamedPipe ran.
            } else if err == ERROR_IO_PENDING {
                if let Err(why) = wait_io(&self.event, stop_event, child, deadline) {
                    unsafe {
                        let _ = CancelIoEx(self.raw(), Some(&ov));
                        let mut n = 0u32;
                        let _ = GetOverlappedResult(self.raw(), &ov, &mut n, true);
                    }
                    return Err(format!("pipe connect {why}"));
                }
                let mut n = 0u32;
                unsafe { GetOverlappedResult(self.raw(), &ov, &mut n, false) }
                    .map_err(|e| format!("ConnectNamedPipe result: {e}"))?;
            } else {
                return Err(format!("ConnectNamedPipe failed: {err:?}"));
            }
        }
        let mut client_pid = 0u32;
        if unsafe { GetNamedPipeClientProcessId(self.raw(), &mut client_pid) }.is_err()
            || (expected_pid != 0 && client_pid != expected_pid)
        {
            return Err(format!("unexpected pipe client pid {client_pid} (expected {expected_pid})"));
        }
        Ok(())
    }

    fn read_exact(
        &mut self,
        mut buf: &mut [u8],
        child: windows::Win32::Foundation::HANDLE,
        stop_event: &EventHandle,
        deadline: Instant,
    ) -> Result<(), String> {
        use windows::Win32::Foundation::{ERROR_IO_PENDING, GetLastError};
        use windows::Win32::Storage::FileSystem::ReadFile;
        use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

        while !buf.is_empty() {
            self.event.reset();
            let mut ov = OVERLAPPED { hEvent: self.event.raw(), ..Default::default() };
            let mut read = 0u32;
            let res = unsafe { ReadFile(self.raw(), Some(buf), Some(&mut read), Some(&mut ov)) };
            if res.is_err() {
                let err = unsafe { GetLastError() };
                if err != ERROR_IO_PENDING {
                    return Err(format!("pipe read error: {err:?}"));
                }
                if let Err(why) = wait_io(&self.event, stop_event, child, deadline) {
                    unsafe {
                        let _ = CancelIoEx(self.raw(), Some(&ov));
                        let mut ignored = 0u32;
                        let _ = GetOverlappedResult(self.raw(), &ov, &mut ignored, true);
                    }
                    return Err(format!("pipe read {why}"));
                }
                unsafe { GetOverlappedResult(self.raw(), &ov, &mut read, false) }
                    .map_err(|e| format!("pipe read result: {e}"))?;
            }
            if read == 0 {
                return Err("pipe closed".to_string());
            }
            buf = &mut buf[read as usize..];
        }
        Ok(())
    }

    fn read_dock_msg(
        &mut self,
        child: windows::Win32::Foundation::HANDLE,
        stop_event: &EventHandle,
        deadline: Instant,
    ) -> Result<DockMsg, String> {
        let mut len_buf = [0u8; 4];
        self.read_exact(&mut len_buf, child, stop_event, deadline)?;
        let len = u32::from_le_bytes(len_buf) as usize;
        if len == 0 || len > proto::MAX_FRAME_LEN {
            return Err(format!("invalid frame length {len}"));
        }
        let mut payload = vec![0u8; len];
        self.read_exact(&mut payload, child, stop_event, deadline)?;
        DockMsg::decode(&payload).map_err(|e| format!("decode dock msg: {e}"))
    }

    fn write_host_msg(
        &mut self,
        msg: &HostMsg,
        child: windows::Win32::Foundation::HANDLE,
        stop_event: &EventHandle,
        timeout: Duration,
    ) -> Result<(), String> {
        let payload = msg.encode().map_err(|e| format!("encode host msg: {e}"))?;
        let mut frame = Vec::with_capacity(4 + payload.len());
        frame.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        frame.extend_from_slice(&payload);
        self.write_all(&frame, child, stop_event, Instant::now() + timeout)
    }

    fn write_all(
        &mut self,
        mut buf: &[u8],
        child: windows::Win32::Foundation::HANDLE,
        stop_event: &EventHandle,
        deadline: Instant,
    ) -> Result<(), String> {
        use windows::Win32::Foundation::{ERROR_IO_PENDING, GetLastError};
        use windows::Win32::Storage::FileSystem::WriteFile;
        use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

        while !buf.is_empty() {
            self.event.reset();
            let mut ov = OVERLAPPED { hEvent: self.event.raw(), ..Default::default() };
            let mut written = 0u32;
            let res = unsafe { WriteFile(self.raw(), Some(buf), Some(&mut written), Some(&mut ov)) };
            if res.is_err() {
                let err = unsafe { GetLastError() };
                if err != ERROR_IO_PENDING {
                    return Err(format!("pipe write error: {err:?}"));
                }
                if let Err(why) = wait_io(&self.event, stop_event, child, deadline) {
                    unsafe {
                        let _ = CancelIoEx(self.raw(), Some(&ov));
                        let mut ignored = 0u32;
                        let _ = GetOverlappedResult(self.raw(), &ov, &mut ignored, true);
                    }
                    return Err(format!("pipe write {why}"));
                }
                unsafe { GetOverlappedResult(self.raw(), &ov, &mut written, false) }
                    .map_err(|e| format!("pipe write result: {e}"))?;
            }
            if written == 0 {
                return Err("pipe write returned 0 bytes".to_string());
            }
            buf = &buf[written as usize..];
        }
        Ok(())
    }
}

fn wait_io(
    io_event: &EventHandle,
    stop_event: &EventHandle,
    child: windows::Win32::Foundation::HANDLE,
    deadline: Instant,
) -> Result<(), &'static str> {
    use windows::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows::Win32::System::Threading::WaitForMultipleObjects;

    let remain = deadline.saturating_duration_since(Instant::now());
    let ms = remain.as_millis().min(u32::MAX as u128) as u32;
    let handles = [io_event.raw(), stop_event.raw(), child];
    let res = unsafe { WaitForMultipleObjects(&handles, false, ms) };
    if res == WAIT_OBJECT_0 {
        Ok(())
    } else if res.0 == WAIT_OBJECT_0.0 + 1 {
        Err("stopped")
    } else if res.0 == WAIT_OBJECT_0.0 + 2 {
        Err("child exited")
    } else if res == WAIT_TIMEOUT {
        Err("timed out")
    } else {
        Err("wait failed")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failover_selects_windows_11_and_enables_the_shell_bar() {
        use crate::settings::{DockLook, Settings};
        let mut settings = Settings { kimpor_dock_look: DockLook::MacOs, dock_enabled: false, ..Settings::default() };
        roll_back_dock_look(&mut settings);
        assert_eq!(settings.kimpor_dock_look, DockLook::Windows11);
        assert!(settings.dock_enabled);
    }

    #[test]
    fn restart_tracker_fails_over_on_third_exit_within_window() {
        let t0 = Instant::now();
        let mut tr = RestartTracker::new(3, Duration::from_secs(60));
        assert_eq!(tr.record_exit(t0), ExitDecision::Restart);
        assert_eq!(tr.record_exit(t0 + Duration::from_secs(10)), ExitDecision::Restart);
        assert_eq!(tr.record_exit(t0 + Duration::from_secs(59)), ExitDecision::FailOverToWin11);
    }

    #[test]
    fn restart_tracker_forgets_exits_older_than_window() {
        let t0 = Instant::now();
        let mut tr = RestartTracker::new(3, Duration::from_secs(60));
        assert_eq!(tr.record_exit(t0), ExitDecision::Restart);
        assert_eq!(tr.record_exit(t0 + Duration::from_secs(20)), ExitDecision::Restart);
        assert_eq!(tr.record_exit(t0 + Duration::from_secs(61)), ExitDecision::Restart);
        assert_eq!(tr.recent_exits(t0 + Duration::from_secs(61)), 2);
    }

    #[test]
    fn outbox_coalesces_states_drops_old_actions_and_blocks_before_handshake() {
        let t0 = Instant::now();
        let out = Outbox::new();
        assert!(!out.push_action(KeyAction::Start, t0), "must refuse actions before handshake");
        out.set_theme(false);
        out.set_theme(true);
        out.mark_handshake_done();
        assert!(out.push_action(KeyAction::Search, t0));
        assert!(out.push_action(KeyAction::Start, t0 + Duration::from_secs(3)));
        assert_eq!(out.pop_next(t0 + Duration::from_secs(3)), Some(HostMsg::Theme { dark: true }));
        // Search is 3s old (> 2s) so it must be dropped; Start is fresh.
        assert_eq!(out.pop_next(t0 + Duration::from_secs(3)), Some(HostMsg::KeyAction(KeyAction::Start)));
        assert_eq!(out.pop_next(t0 + Duration::from_secs(3)), None);
    }

    #[test]
    fn outbox_overflow_signals_full_snapshot_recovery() {
        let out = Outbox::new();
        out.mark_handshake_done();
        for i in 0..MAX_PENDING_TRAY_DIFFS {
            assert!(out.push_tray_diff(HostMsg::TrayRemove { id: i as u64 }));
        }
        assert!(!out.push_tray_diff(HostMsg::TrayRemove { id: 999 }));
    }

    #[test]
    fn converts_bgra_to_rgba_and_bands() {
        assert_eq!(bgra_to_rgba(&[10, 20, 30, 255]), vec![30, 20, 10, 255]);
        let b = BandMsg { monitor: r"\\.\DISPLAY1".into(), edge: proto::BandEdge::Top, px: 32 };
        let r = band_to_reserved(&b);
        assert_eq!(r.edge, 1);
        assert_eq!(r.px, 32);
        assert_eq!(r.monitor, r"\\.\DISPLAY1");
        assert_eq!(click_kind_to_host_event(TrayClickKind::Right), HostEvent::RightClick);
        assert_eq!(click_kind_to_host_event(TrayClickKind::KeySelect), HostEvent::KeyboardSelect);
        assert!(click_options(TrayClickKind::HoverIn).rich_popups);
        assert!(!click_options(TrayClickKind::Left).rich_popups);
    }

    #[test]
    fn test_profile_requires_own_dock_config_dir_and_unique_window_names() {
        assert_eq!(dock_profile_env(false, None, 42), Ok(None));
        assert!(dock_profile_env(true, None, 42).is_err());
        assert!(dock_profile_env(true, Some(Path::new("")), 42).is_err());
        let (dir, cls, ttl) = dock_profile_env(true, Some(Path::new(r"C:\tmp\rf-test")), 42)
            .unwrap()
            .unwrap();
        assert_eq!(dir, PathBuf::from(r"C:\tmp\rf-test\dock"));
        assert!(cls.starts_with("KimporsDockTest-42-") && cls != "KimporsDock");
        assert!(ttl.starts_with("KimporsDockMainTest-42-") && ttl != "KimporsDockMain");
    }
}
