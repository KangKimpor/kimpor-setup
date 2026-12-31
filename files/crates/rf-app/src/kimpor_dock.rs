//! Controls the Kimpor's Dock executable included in the portable build.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{LazyLock, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, bail};
use sha2::{Digest, Sha256};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW, WM_CLOSE};
use windows::core::w;

const DOCK_EXE: &str = "kimpors-dock.exe";
const DOCK_BYTES: &[u8] = include_bytes!(env!("KIMPOR_DOCK_BINARY"));
const WAIT_LIMIT: Duration = Duration::from_secs(15);
const POLL_INTERVAL: Duration = Duration::from_millis(50);

// Keep start and stop in order even when the user flips the switch during startup.
static CONTROL: LazyLock<mpsc::Sender<bool>> = LazyLock::new(|| {
    let (send, recv) = mpsc::channel();
    std::thread::spawn(move || {
        for enabled in recv {
            let result = if enabled { start() } else { stop() };
            if let Err(err) = result {
                log::warn!("Kimpor's Dock: {err:#}");
            }
        }
    });
    send
});

pub(crate) fn set_enabled(enabled: bool) {
    let _ = CONTROL.send(enabled);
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

pub(crate) fn stop() -> Result<()> {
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

fn dock_executable(files_exe: &Path) -> Result<PathBuf> {
    let installed = files_exe.with_file_name(DOCK_EXE);
    if fs::read(&installed).is_ok_and(|bytes| bytes == DOCK_BYTES) {
        return Ok(installed);
    }

    // A new build gets a new path so it can be unpacked while the previous Dock is running.
    let version: String = Sha256::digest(DOCK_BYTES).iter().map(|byte| format!("{byte:02x}")).collect();
    let dir = dirs::data_local_dir()
        .context("find the local application data directory")?
        .join("KimporsDock")
        .join("BundledDock")
        .join(version);
    fs::create_dir_all(&dir)?;
    let exe = dir.join(DOCK_EXE);
    if fs::read(&exe).is_ok_and(|bytes| bytes == DOCK_BYTES) {
        return Ok(exe);
    }

    let temp = dir.join(format!("dock-{}.tmp", std::process::id()));
    fs::write(&temp, DOCK_BYTES)?;
    if let Err(err) = fs::rename(&temp, &exe) {
        let _ = fs::remove_file(&temp);
        // Another Files instance can install the same embedded version while we write.
        if !fs::read(&exe).is_ok_and(|bytes| bytes == DOCK_BYTES) {
            return Err(err).context("unpack the Dock");
        }
    }
    Ok(exe)
}
