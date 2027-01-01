//! Programs that come inside the single Files executable (the Dock, the shell guard), unpacked where they can run.

use std::fs;
use std::path::PathBuf;

use anyhow::{Context as _, Result};
use sha2::{Digest, Sha256};

/// The path of `file` with exactly these bytes, under `%LOCALAPPDATA%\KimporsDock\<folder>`; written there when it is not yet.
pub(crate) fn unpack(bytes: &[u8], folder: &str, file: &str) -> Result<PathBuf> {
    // A new build gets a new path so it can be unpacked while the previous one is running.
    let version: String = Sha256::digest(bytes).iter().map(|byte| format!("{byte:02x}")).collect();
    let dir = dirs::data_local_dir().context("find the local application data directory")?.join("KimporsDock").join(folder).join(version);
    fs::create_dir_all(&dir)?;
    let exe = dir.join(file);
    let there = || fs::read(&exe).is_ok_and(|b| b == bytes);
    if there() {
        return Ok(exe);
    }
    let temp = dir.join(format!("{}.tmp", std::process::id()));
    fs::write(&temp, bytes)?;
    if let Err(err) = fs::rename(&temp, &exe) {
        let _ = fs::remove_file(&temp);
        // Another Files instance can install the same embedded version while we write.
        if !there() {
            return Err(err).with_context(|| format!("unpack {file}"));
        }
    }
    Ok(exe)
}
