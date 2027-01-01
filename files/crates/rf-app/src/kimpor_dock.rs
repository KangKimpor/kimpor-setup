//! The Dock the user switched on, in the look they chose: Kimpor's Dock, the executable included in the portable build (macOS), or the
//! taskbar in `dock/` (Windows 11), a process of this program. Exactly one of them runs: both hide Windows' taskbar and take the Windows
//! key and the tray icons, so the one that leaves has given everything back before the other starts.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{LazyLock, Mutex, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use futures::channel::oneshot;
use gpui::{App, BorrowAppContext as _};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, WPARAM};
use windows::core::BOOL;
use windows::Win32::System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, TerminateProcess};
use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId, PostMessageW, WM_CLOSE};

use crate::settings::{DockLook, Settings};
use crate::t;

const DOCK_EXE: &str = "kimpors-dock.exe";
#[cfg(kimpor_dock_embedded)]
const DOCK_BYTES: &[u8] = include_bytes!(env!("KIMPOR_DOCK_BINARY"));
#[cfg(not(kimpor_dock_embedded))]
const DOCK_BYTES: &[u8] = &[];
const WAIT_LIMIT: Duration = Duration::from_secs(15);
const POLL_INTERVAL: Duration = Duration::from_millis(50);

/// True when the macOS Dock binary is embedded or sitting beside the Files executable.
pub(crate) fn dock_available(files_exe: &Path) -> bool {
    !DOCK_BYTES.is_empty() || files_exe.with_file_name(DOCK_EXE).is_file()
}

/// What the Dock is to be from now on, and who hears whether it worked.
struct Job {
    settings: Settings,
    done: Option<oneshot::Sender<Result<()>>>,
}

// Keep start and stop in order even when the user flips the switch during startup. Only the newest wish counts.
static CONTROL: LazyLock<mpsc::Sender<Job>> = LazyLock::new(|| {
    let (send, recv) = mpsc::channel::<Job>();
    std::thread::spawn(move || {
        while let Ok(job) = recv.recv() {
            let job = recv.try_iter().last().unwrap_or(job);
            let result = bring(&job.settings);
            if let Err(err) = &result {
                log::warn!("Kimpor's Dock: {err:#}");
            }
            if let Some(done) = job.done {
                let _ = done.send(result);
            }
        }
    });
    send
});

fn bring(s: &Settings) -> Result<()> {
    // (without Explorer the shell host owns the bar, in either look)
    if crate::dock::control::shell_session_owns_the_dock() {
        crate::dock::control::sync_process(s);
        return Ok(());
    }
    if s.wanted_dock() != Some(DockLook::MacOs) {
        stop()?;
    }
    if !crate::dock::control::sync_and_wait(s, WAIT_LIMIT) {
        bail!("the taskbar did not {} in time", if s.dock_enabled { "start" } else { "quit" });
    }
    if s.wanted_dock() == Some(DockLook::MacOs) { start() } else { Ok(()) }
}

/// A change of the settings that the Dock has to hear of, once they are saved ([`Change::start`]).
pub(crate) struct Change(Option<oneshot::Sender<Result<()>>>);

/// What `new` means for the Dock. When the chosen Dock does not come up, the one before it comes back and the user is told.
pub(crate) fn change(old: &Settings, new: &Settings, cx: &mut App) -> Option<Change> {
    let (before, want) = (old.wanted_dock(), new.wanted_dock());
    if before == want {
        // (the taskbar follows many other settings)
        return new.dock_enabled.then_some(Change(None));
    }
    let (done, told) = oneshot::channel();
    cx.spawn(async move |cx| {
        if let Ok(Err(err)) = told.await {
            cx.update(|cx| failed(before, want, &err, cx));
        }
    })
    .detach();
    Some(Change(Some(done)))
}

impl Change {
    pub(crate) fn start(self, s: &Settings) {
        let _ = CONTROL.send(Job { settings: s.clone(), done: self.0 });
    }
}

fn failed(before: Option<DockLook>, want: Option<DockLook>, err: &anyhow::Error, cx: &mut App) {
    // (chosen again meanwhile: that choice speaks for itself)
    if cx.global::<Settings>().wanted_dock() != want {
        return;
    }
    if want.is_some() {
        crate::settings::update(cx, |s| put_back(s, before));
    }
    let message = format!("{}\n\n{err:#}", if want.is_some() { t!("Seçtiğiniz Dock başlamadı. Önceki ayar geri geldi.") } else { t!("Dock kapanmadı.") });
    if let Some(window) = cx.active_window().or_else(|| cx.windows().into_iter().next()) {
        let _ = window.update(cx, |_, window, cx| crate::prompt::notice(t!("Kimpor's Dock"), message, window, cx));
    }
}

fn put_back(s: &mut Settings, before: Option<DockLook>) {
    s.kimpor_dock_enabled = before.is_some();
    if let Some(look) = before {
        s.kimpor_dock_look = look;
    }
}

/// The start of Files: the Dock comes with it when it is switched on.
pub(crate) fn start_if_wanted(cx: &mut App) {
    let old = cx.global::<Settings>().dock_enabled;
    cx.update_global::<Settings, _>(|s, _| s.follow_dock_look());
    let s = cx.global::<Settings>().clone();
    let stale = s.dock_enabled != old;
    if s.wanted_dock().is_none() && !stale {
        return;
    }
    std::thread::spawn(move || {
        // (a file from before the looks may say something else about the taskbar, and its process reads the file)
        if stale {
            s.save();
        }
        let _ = CONTROL.send(Job { settings: s, done: None });
    });
}

/// Both Docks run from program files that an update replaces.
pub(crate) fn stop_for_update() -> Result<()> {
    crate::dock::control::stop_for_update();
    stop()
}

static CHILD_PID: Mutex<Option<u32>> = Mutex::new(None);

fn tracked_pid() -> Option<u32> {
    *CHILD_PID.lock().unwrap_or_else(|e| e.into_inner())
}

fn process_alive(pid: u32) -> bool {
    const STILL_ACTIVE: u32 = 259;
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
        let mut code = 0u32;
        let ok = GetExitCodeProcess(h, &mut code).is_ok();
        let _ = CloseHandle(h);
        ok && code == STILL_ACTIVE
    }
}

fn windows_of_pid(pid: u32) -> Vec<HWND> {
    struct Ctx {
        pid: u32,
        found: Vec<HWND>,
    }
    unsafe extern "system" fn cb(hwnd: HWND, lp: LPARAM) -> BOOL {
        let ctx = unsafe { &mut *(lp.0 as *mut Ctx) };
        let mut wpid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut wpid)) };
        if wpid == ctx.pid {
            ctx.found.push(hwnd);
        }
        BOOL(1)
    }
    let mut ctx = Ctx { pid, found: Vec::new() };
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut Ctx as isize));
    }
    ctx.found
}

fn start() -> Result<()> {
    if tracked_pid().is_some_and(process_alive) {
        return Ok(());
    }
    let test_env = crate::shell::managed_dock::dock_profile_env(
        crate::is_test_profile(),
        crate::shell::managed_dock::files_config_dir().as_deref(),
        std::process::id(),
    )
    .map_err(|e| anyhow::anyhow!(e))?;
    let files_exe = std::env::current_exe()?;
    let dock_exe = dock_executable(&files_exe)?;
    let mut cmd = Command::new(dock_exe);
    cmd.arg("--autostart").env("KIMPORS_FILES_EXE", &files_exe);
    if let Some((dock_dir, win_class, win_title)) = &test_env {
        fs::create_dir_all(dock_dir).context("create dock config dir")?;
        cmd.env("KIMPOR_CONFIG_DIR", dock_dir)
            .env("KIMPOR_WINDOW_CLASS", win_class)
            .env("KIMPOR_WINDOW_TITLE", win_title);
    }
    let mut child = cmd.spawn().context("start the Dock")?;
    let pid = child.id();
    *CHILD_PID.lock().unwrap_or_else(|e| e.into_inner()) = Some(pid);
    let deadline = Instant::now() + WAIT_LIMIT;
    while windows_of_pid(pid).is_empty() {
        if let Some(status) = child.try_wait()? {
            *CHILD_PID.lock().unwrap_or_else(|e| e.into_inner()) = None;
            bail!("Dock exited before opening its window ({status})");
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            *CHILD_PID.lock().unwrap_or_else(|e| e.into_inner()) = None;
            bail!("Dock did not open its window in time");
        }
        std::thread::sleep(POLL_INTERVAL);
    }
    Ok(())
}

fn stop() -> Result<()> {
    let Some(pid) = tracked_pid() else { return Ok(()) };
    if !process_alive(pid) {
        *CHILD_PID.lock().unwrap_or_else(|e| e.into_inner()) = None;
        return Ok(());
    }
    for hwnd in windows_of_pid(pid) {
        let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    }
    let deadline = Instant::now() + WAIT_LIMIT;
    while process_alive(pid) {
        if Instant::now() >= deadline {
            if let Ok(h) = unsafe { OpenProcess(PROCESS_TERMINATE, false, pid) } {
                let _ = unsafe { TerminateProcess(h, 1) };
                let _ = unsafe { CloseHandle(h) };
            }
            *CHILD_PID.lock().unwrap_or_else(|e| e.into_inner()) = None;
            bail!("Dock did not quit in time");
        }
        std::thread::sleep(POLL_INTERVAL);
    }
    *CHILD_PID.lock().unwrap_or_else(|e| e.into_inner()) = None;
    Ok(())
}

pub(crate) fn dock_executable(files_exe: &Path) -> Result<PathBuf> {
    let installed = files_exe.with_file_name(DOCK_EXE);
    if DOCK_BYTES.is_empty() {
        if installed.is_file() {
            return Ok(installed);
        }
        bail!("Kimpor's Dock is not included in this build");
    }
    if fs::read(&installed).is_ok_and(|bytes| bytes == DOCK_BYTES) {
        return Ok(installed);
    }

    crate::bundled::unpack(DOCK_BYTES, "BundledDock", DOCK_EXE)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dock_that_does_not_start_leaves_what_was_there_before() {
        let mut s = Settings { kimpor_dock_enabled: true, kimpor_dock_look: DockLook::Windows11, ..Default::default() };
        put_back(&mut s, Some(DockLook::MacOs));
        assert_eq!(s.wanted_dock(), Some(DockLook::MacOs));
        // (no Dock before: off again, and the look that was asked for stays chosen)
        s.kimpor_dock_look = DockLook::Windows11;
        put_back(&mut s, None);
        assert_eq!((s.wanted_dock(), s.kimpor_dock_look), (None, DockLook::Windows11));
    }
}
