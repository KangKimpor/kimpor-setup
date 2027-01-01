//! Managed `kimpors-dock.exe --managed <pipe>` lifecycle and pipe server for shell mode.
//!
//! When Kimpor's Files runs as the Windows shell (`rf_win::shellhost::ready::VAR` is set) and the
//! chosen look is `DockLook::MacOs`, the host keeps owning the desktop, `Shell_TrayWnd`, app bars,
//! work area, keyboard hook and start-up programs, and spawns `kimpors-dock.exe --managed <pipe>`
//! inside a kill-on-close Job Object.
//!
//! If the managed Dock exits three times within 60 seconds, the host fails over to the built-in
//! Windows 11 bar for this session, logs the reason, and notifies the user.

use std::collections::VecDeque;
use std::io::{BufReader, BufWriter};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

use crossbeam_channel::Receiver;
use rf_win::managed_proto::{
    self as proto, BandMsg, DockMsg, HostMsg, KeyAction,
    TrayClickKind, TrayIconMsg, WindowEntry,
};
use rf_win::tray_wire::click::{ClickOptions, HostEvent};
use rf_win::tray_wire::{IconKey, Point, Rect as WireRect};
use rf_win::trayhost::appbar_server::ReservedBand;
use rf_win::trayhost::{ClickRequest, IconId, OwnerRef, TrayEvent, TrayIcon, TrayView};

use crate::shell::live;

pub const RESTART_LIMIT: usize = 3;
pub const RESTART_WINDOW: Duration = Duration::from_secs(60);

// ---------------------------------------------------------------- pure restart tracker

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitDecision {
    Restart,
    FailOverToWin11,
}

/// Counts managed Dock exits inside [`RESTART_WINDOW`]. Three ends within 60 s trigger failover.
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

// ---------------------------------------------------------------- window provider seam

/// Seam for virtual-desktop-aware window enumeration. Until the Task View worker's `vdesk` API
/// is merged, [`AllWindowsProvider`] returns all top-level task windows.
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

/// Installs a custom window provider (e.g. from the Task View / virtual desktop worker).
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

// ---------------------------------------------------------------- pure conversions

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

/// Pipe base path for this host process and launch generation.
pub fn pipe_base_for(pid: u32, seq: u64) -> String {
    format!(r"\\.\pipe\kimpors-managed-dock-{pid}-{seq}")
}

/// Returns the isolated config directory set for this Files process, if any.
pub fn files_config_dir() -> Option<PathBuf> {
    std::env::var_os("KIMPORS_FILES_CONFIG_DIR")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("RUSTYFILES_CONFIG_DIR").filter(|v| !v.is_empty()))
        .map(PathBuf::from)
}

/// Resolves `(KIMPOR_CONFIG_DIR, KIMPOR_WINDOW_CLASS, KIMPOR_WINDOW_TITLE)` for a child Dock.
/// In a test profile, refuses to start unless Files has its own config directory.
pub fn dock_profile_env(
    is_test: bool,
    files_cfg_dir: Option<&std::path::Path>,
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

// ---------------------------------------------------------------- process state & callbacks

static SEQ: AtomicU64 = AtomicU64::new(1);
static ACTIVE_TX: Mutex<Option<mpsc::Sender<HostMsg>>> = Mutex::new(None);
static STOP_FLAG: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);
static JOIN: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);
static READY: AtomicBool = AtomicBool::new(false);
static FAILED_OVER: AtomicBool = AtomicBool::new(false);
static LAST_WINDOWS: Mutex<Vec<WindowEntry>> = Mutex::new(Vec::new());
static CURRENT_PIPE_BASE: Mutex<Option<String>> = Mutex::new(None);
static ON_READY: OnceLock<Mutex<Option<Box<dyn Fn() + Send + Sync>>>> = OnceLock::new();
static ON_FAILOVER: OnceLock<Mutex<Option<Box<dyn Fn(String) + Send + Sync>>>> = OnceLock::new();

pub fn set_callbacks(
    on_ready: impl Fn() + Send + Sync + 'static,
    on_failover: impl Fn(String) + Send + Sync + 'static,
) {
    *ON_READY.get_or_init(|| Mutex::new(None)).lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(on_ready));
    *ON_FAILOVER.get_or_init(|| Mutex::new(None)).lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(on_failover));
}

pub fn is_running() -> bool {
    ACTIVE_TX.lock().unwrap_or_else(|e| e.into_inner()).is_some()
}

pub fn is_ready() -> bool {
    READY.load(Ordering::Relaxed)
}

pub fn failed_over() -> bool {
    FAILED_OVER.load(Ordering::Relaxed)
}

pub fn clear_failover() {
    FAILED_OVER.store(false, Ordering::Relaxed);
}

pub fn send_key(action: KeyAction) -> bool {
    send_host(HostMsg::KeyAction(action))
}

pub fn send_theme(dark: bool) -> bool {
    send_host(HostMsg::Theme { dark })
}

pub fn send_windows(list: Vec<WindowEntry>) -> bool {
    let mut last = LAST_WINDOWS.lock().unwrap_or_else(|e| e.into_inner());
    if *last == list {
        return false;
    }
    *last = list.clone();
    drop(last);
    send_host(HostMsg::Windows { list })
}

pub fn refresh_windows() {
    if is_running() {
        let _ = send_windows(current_windows());
    }
}

pub fn send_tray_snapshot(icons: Vec<TrayIconMsg>) -> bool {
    send_host(HostMsg::TraySnapshot { icons })
}

fn send_host(msg: HostMsg) -> bool {
    let g = ACTIVE_TX.lock().unwrap_or_else(|e| e.into_inner());
    g.as_ref().is_some_and(|tx| tx.send(msg).is_ok())
}

/// Starts the managed `kimpors-dock.exe` supervisor (if not already running).
pub fn start(
    tray: Option<(TrayView, Receiver<TrayEvent>)>,
    dark: bool,
    custom_pipe_base: Option<String>,
) {
    stop();
    let stop_flag = Arc::new(AtomicBool::new(false));
    *STOP_FLAG.lock().unwrap_or_else(|e| e.into_inner()) = Some(stop_flag.clone());
    READY.store(false, Ordering::Relaxed);
    *LAST_WINDOWS.lock().unwrap_or_else(|e| e.into_inner()) = Vec::new();

    let (tx, rx) = mpsc::channel::<HostMsg>();
    *ACTIVE_TX.lock().unwrap_or_else(|e| e.into_inner()) = Some(tx.clone());

    let handle = std::thread::Builder::new()
        .name("rf-managed-dock".into())
        .spawn(move || supervise(stop_flag, tx, rx, tray, dark, custom_pipe_base))
        .ok();
    *JOIN.lock().unwrap_or_else(|e| e.into_inner()) = handle;
}

/// Stops the managed `kimpors-dock.exe` supervisor and clears its reserved appbar bands.
pub fn stop() {
    if let Some(flag) = STOP_FLAG.lock().unwrap_or_else(|e| e.into_inner()).take() {
        flag.store(true, Ordering::Relaxed);
    }
    if let Some(tx) = ACTIVE_TX.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = tx.send(HostMsg::Quit);
    }
    // Unblock any thread waiting inside ConnectNamedPipe.
    if let Some(base) = CURRENT_PIPE_BASE.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = std::fs::OpenOptions::new().read(true).open(format!("{base}-h2d"));
        let _ = std::fs::OpenOptions::new().write(true).open(format!("{base}-d2h"));
    }
    READY.store(false, Ordering::Relaxed);
    rf_win::trayhost::win::set_shell_bands_and_notify(Vec::new());
    if let Some(join) = JOIN.lock().unwrap_or_else(|e| e.into_inner()).take() {
        let _ = join.join();
    }
}

fn trigger_ready() {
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
    ACTIVE_TX.lock().unwrap_or_else(|e| e.into_inner()).take();
    rf_win::trayhost::win::set_shell_bands_and_notify(Vec::new());
    log::error!("managed dock: failing over to Windows 11 bar for this session: {reason}");
    if let Some(m) = ON_FAILOVER.get() {
        if let Some(f) = m.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            f(reason);
        }
    }
}

fn supervise(
    stop: Arc<AtomicBool>,
    tx: mpsc::Sender<HostMsg>,
    rx: mpsc::Receiver<HostMsg>,
    tray: Option<(TrayView, Receiver<TrayEvent>)>,
    dark: bool,
    custom_pipe_base: Option<String>,
) {
    let rx = Arc::new(Mutex::new(rx));
    let mut tracker = RestartTracker::default();
    let tray_view = tray.as_ref().map(|(v, _)| v.clone());

    // Optional tray-model pump forwarding live diffs from TrayView to the managed Dock.
    // Polls `view.generation()` instead of competing with `tray_feed` on the shared MPMC event receiver.
    if let Some((view, _events)) = tray {
        let tx_tray = tx.clone();
        let stop_tray = stop.clone();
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
            while !stop_tray.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(100));
                let now_gen = view.generation();
                if now_gen == last_gen {
                    continue;
                }
                last_gen = now_gen;
                let snap = view.snapshot();
                let mut seen = std::collections::HashSet::with_capacity(snap.icons.len());
                let mut sent = 0usize;
                for icon in &snap.icons {
                    let msg = tray_icon_to_msg(icon);
                    seen.insert(msg.id);
                    if last_icons.get(&msg.id) != Some(&msg) {
                        last_icons.insert(msg.id, msg.clone());
                        if tx_tray.send(HostMsg::TrayUpsert { icon: msg }).is_err() {
                            return;
                        }
                        sent += 1;
                    }
                }
                let removed: Vec<u64> = last_icons.keys().copied().filter(|id| !seen.contains(id)).collect();
                for id in removed {
                    last_icons.remove(&id);
                    if tx_tray.send(HostMsg::TrayRemove { id }).is_err() {
                        return;
                    }
                    sent += 1;
                }
                if sent > 0 {
                    log::info!("managed dock: forwarded {sent} tray icon change(s) (total {})", last_icons.len());
                }
            }
        });
    }

    // Periodic window list refresher.
    {
        let tx_win = tx.clone();
        let stop_win = stop.clone();
        let _ = std::thread::Builder::new().name("rf-managed-dock-win".into()).spawn(move || {
            let mut last = Vec::new();
            while !stop_win.load(Ordering::Relaxed) {
                let list = current_windows();
                if list != last {
                    last = list.clone();
                    if tx_win.send(HostMsg::Windows { list }).is_err() {
                        break;
                    }
                }
                std::thread::sleep(Duration::from_millis(400));
            }
        });
    }

    while !stop.load(Ordering::Relaxed) {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let pipe_base = custom_pipe_base
            .clone()
            .map(|b| format!("{b}-{seq}"))
            .unwrap_or_else(|| pipe_base_for(std::process::id(), seq));
        *CURRENT_PIPE_BASE.lock().unwrap_or_else(|e| e.into_inner()) = Some(pipe_base.clone());

        let reason = match run_once(&pipe_base, &stop, &tx, &rx, tray_view.as_ref(), dark) {
            Ok(()) => "managed Dock exited".to_string(),
            Err(e) => format!("managed Dock failed: {e}"),
        };
        *CURRENT_PIPE_BASE.lock().unwrap_or_else(|e| e.into_inner()) = None;
        READY.store(false, Ordering::Relaxed);
        rf_win::trayhost::win::set_shell_bands_and_notify(Vec::new());
        if stop.load(Ordering::Relaxed) {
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
    stop: &Arc<AtomicBool>,
    tx: &mpsc::Sender<HostMsg>,
    rx: &Arc<Mutex<mpsc::Receiver<HostMsg>>>,
    tray_view: Option<&TrayView>,
    dark: bool,
) -> Result<(), String> {
    let h2d_path = format!("{pipe_base}-h2d");
    let d2h_path = format!("{pipe_base}-d2h");

    // Create both same-user-ACL single-client pipes BEFORE spawning the child.
    let h2d = create_private_pipe(&h2d_path, true)?;
    let d2h = create_private_pipe(&d2h_path, false)?;

    let files_exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let dock_exe: PathBuf = crate::kimpor_dock::dock_executable(&files_exe)
        .map_err(|e| format!("dock_executable: {e}"))?;

    let job = create_kill_on_close_job()?;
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
    if let Err(e) = assign_to_job(&job, &child) {
        log::warn!("managed dock: could not assign child to kill-on-close job: {e}");
    }

    // Accept the single client on each pipe.
    let h2d_file = accept_single_client(h2d, child_pid, stop)?;
    let d2h_file = accept_single_client(d2h, child_pid, stop)?;

    let mut reader = BufReader::new(d2h_file);
    match proto::read_dock_msg(&mut reader).map_err(|e| format!("hello read: {e}"))? {
        DockMsg::Hello { version, pid } => {
            proto::check_version(version).map_err(|e| format!("hello version: {e}"))?;
            log::info!("managed dock: connected (pid {pid}, proto v{version})");
        }
        other => return Err(format!("expected Hello, got {other:?}")),
    }

    // Send initial state: theme, full tray snapshot, current window list.
    let _ = tx.send(HostMsg::Theme { dark });
    if let Some(view) = tray_view {
        let icons: Vec<TrayIconMsg> = view.snapshot().icons.iter().map(tray_icon_to_msg).collect();
        log::info!("managed dock: sending initial tray snapshot ({} icon(s))", icons.len());
        let _ = tx.send(HostMsg::TraySnapshot { icons });
    }
    let _ = tx.send(HostMsg::Windows { list: current_windows() });

    let child_done = Arc::new(AtomicBool::new(false));
    let writer_done = child_done.clone();
    let writer_stop = stop.clone();
    let rx_writer = rx.clone();
    let writer_thread = std::thread::Builder::new()
        .name("rf-managed-dock-tx".into())
        .spawn(move || {
            let mut writer = BufWriter::new(h2d_file);
            while !writer_stop.load(Ordering::Relaxed) && !writer_done.load(Ordering::Relaxed) {
                let msg = {
                    let guard = rx_writer.lock().unwrap_or_else(|e| e.into_inner());
                    guard.recv_timeout(Duration::from_millis(200))
                };
                match msg {
                    Ok(m) => {
                        let is_quit = matches!(m, HostMsg::Quit);
                        if proto::write_host_msg(&mut writer, &m).is_err() || is_quit {
                            break;
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        })
        .ok();

    let tray_for_read = tray_view.cloned();
    while !stop.load(Ordering::Relaxed) {
        match proto::read_dock_msg(&mut reader) {
            Ok(DockMsg::Ready { version }) => {
                if let Err(e) = proto::check_version(version) {
                    log::warn!("managed dock: bad Ready version: {e}");
                    break;
                }
                log::info!("managed dock: ready");
                trigger_ready();
            }
            Ok(DockMsg::IconClick { id, kind, x, y }) => {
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
                let reserved: Vec<ReservedBand> = bands.iter().map(band_to_reserved).collect();
                rf_win::trayhost::win::set_shell_bands_and_notify(reserved);
            }
            Ok(DockMsg::OpenFiles { uri }) => {
                crate::dock::actions::run_rustyfiles(vec![uri]);
            }
            Ok(DockMsg::Hello { .. }) => {}
            Err(_) => break,
        }
    }

    child_done.store(true, Ordering::Relaxed);
    if stop.load(Ordering::Relaxed) {
        let _ = tx.send(HostMsg::Quit);
        wait_or_kill(&mut child, Duration::from_secs(3));
    } else {
        wait_or_kill(&mut child, Duration::from_millis(500));
    }
    if let Some(wt) = writer_thread {
        let _ = wt.join();
    }
    // Note: dropping `job` closes the Job Object handle and guarantees the child dies with us.
    drop(job);
    let _ = live::current();
    Ok(())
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

// ---------------------------------------------------------------- Win32 pipe & job object

struct JobHandle(windows::Win32::Foundation::HANDLE);
impl Drop for JobHandle {
    fn drop(&mut self) {
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

fn create_kill_on_close_job() -> Result<JobHandle, String> {
    use windows::Win32::System::JobObjects::{
        CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectExtendedLimitInformation, SetInformationJobObject,
    };
    unsafe {
        let job = CreateJobObjectW(None, None).map_err(|e| format!("CreateJobObjectW: {e}"))?;
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
        .map_err(|e| {
            let _ = windows::Win32::Foundation::CloseHandle(job);
            format!("SetInformationJobObject: {e}")
        })?;
        Ok(JobHandle(job))
    }
}

fn assign_to_job(job: &JobHandle, child: &Child) -> Result<(), String> {
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::AssignProcessToJobObject;
    unsafe {
        AssignProcessToJobObject(job.0, HANDLE(child.as_raw_handle()))
            .map_err(|e| format!("AssignProcessToJobObject: {e}"))
    }
}

fn create_private_pipe(name: &str, outbound: bool) -> Result<OwnedHandle, String> {
    use windows::Win32::Foundation::{HANDLE, HLOCAL, LocalFree};
    use windows::Win32::Security::Authorization::{
        ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    };
    use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
    use windows::Win32::Storage::FileSystem::{
        FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_INBOUND, PIPE_ACCESS_OUTBOUND,
    };
    use windows::Win32::System::Pipes::{
        CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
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
        PIPE_ACCESS_OUTBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE
    } else {
        PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE
    };
    let h: HANDLE = unsafe {
        CreateNamedPipeW(
            PCWSTR(wide_name.as_ptr()),
            access,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1, // single client only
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
    Ok(unsafe { OwnedHandle::from_raw_handle(h.0) })
}

fn accept_single_client(
    handle: OwnedHandle,
    expected_pid: u32,
    stop: &Arc<AtomicBool>,
) -> Result<std::fs::File, String> {
    use windows::Win32::Foundation::{ERROR_PIPE_CONNECTED, GetLastError, HANDLE};
    use windows::Win32::System::Pipes::{ConnectNamedPipe, GetNamedPipeClientProcessId};

    let raw = HANDLE(handle.as_raw_handle());
    let connected = unsafe { ConnectNamedPipe(raw, None) };
    if connected.is_err() && unsafe { GetLastError() } != ERROR_PIPE_CONNECTED {
        return Err("ConnectNamedPipe failed".to_string());
    }
    if stop.load(Ordering::Relaxed) {
        return Err("stopped while waiting for client".to_string());
    }
    let mut client_pid = 0u32;
    if unsafe { GetNamedPipeClientProcessId(raw, &mut client_pid) }.is_err()
        || (expected_pid != 0 && client_pid != expected_pid)
    {
        return Err(format!("unexpected pipe client pid {client_pid} (expected {expected_pid})"));
    }
    Ok(std::fs::File::from(handle))
}

#[cfg(test)]
mod tests {
    use super::*;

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
        // After 61s, the first exit fell out of the 60s window.
        assert_eq!(tr.record_exit(t0 + Duration::from_secs(61)), ExitDecision::Restart);
        assert_eq!(tr.recent_exits(t0 + Duration::from_secs(61)), 2);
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
        assert!(dock_profile_env(true, Some(std::path::Path::new("")), 42).is_err());
        let (dir, cls, ttl) = dock_profile_env(true, Some(std::path::Path::new(r"C:\tmp\rf-test")), 42)
            .unwrap()
            .unwrap();
        assert_eq!(dir, std::path::PathBuf::from(r"C:\tmp\rf-test\dock"));
        assert!(cls.starts_with("KimporsDockTest-42-") && cls != "KimporsDock");
        assert!(ttl.starts_with("KimporsDockMainTest-42-") && ttl != "KimporsDockMain");
    }
}
