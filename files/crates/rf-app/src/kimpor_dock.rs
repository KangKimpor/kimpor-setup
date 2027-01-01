//! The Dock the user switched on, in the look they chose: Kimpor's Dock, the executable included in the portable build (macOS), or the
//! taskbar in `dock/` (Windows 11), a process of this program. Exactly one of them runs: both hide Windows' taskbar and take the Windows
//! key and the tray icons, so the one that leaves has given everything back before the other starts.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{LazyLock, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use futures::channel::oneshot;
use gpui::{App, BorrowAppContext as _};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW, WM_CLOSE};
use windows::core::w;

use crate::settings::{DockLook, Settings};
use crate::t;

const DOCK_EXE: &str = "kimpors-dock.exe";
const DOCK_BYTES: &[u8] = include_bytes!(env!("KIMPOR_DOCK_BINARY"));
const WAIT_LIMIT: Duration = Duration::from_secs(15);
const POLL_INTERVAL: Duration = Duration::from_millis(50);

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

fn dock_window() -> Option<HWND> {
    unsafe { FindWindowW(w!("KimporsDock"), w!("KimporsDockMain")).ok().filter(|window| !window.is_invalid()) }
}

fn start() -> Result<()> {
    if dock_window().is_some() {
        return Ok(());
    }
    let files_exe = std::env::current_exe()?;
    let dock_exe = dock_executable(&files_exe)?;
    let mut child = Command::new(dock_exe)
        .arg("--autostart")
        .env("KIMPORS_FILES_EXE", &files_exe)
        .spawn()
        .context("start the Dock")?;
    let deadline = Instant::now() + WAIT_LIMIT;
    while dock_window().is_none() {
        if let Some(status) = child.try_wait()? {
            bail!("Dock exited before opening its window ({status})");
        }
        if Instant::now() >= deadline {
            bail!("Dock did not open its window in time");
        }
        std::thread::sleep(POLL_INTERVAL);
    }
    Ok(())
}

fn stop() -> Result<()> {
    let Some(window) = dock_window() else { return Ok(()) };
    unsafe { PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0)) }.context("ask the Dock to quit")?;
    let deadline = Instant::now() + WAIT_LIMIT;
    while dock_window() == Some(window) {
        if Instant::now() >= deadline {
            bail!("Dock did not quit in time");
        }
        std::thread::sleep(POLL_INTERVAL);
    }
    Ok(())
}

pub(crate) fn dock_executable(files_exe: &Path) -> Result<PathBuf> {
    let installed = files_exe.with_file_name(DOCK_EXE);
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
