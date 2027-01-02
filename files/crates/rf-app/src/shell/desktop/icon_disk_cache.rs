//! Persistent disk cache for desktop icon bitmaps so sign-in shows real icons on the very first
//! frame instead of generic placeholders while the shell extracts shortcuts (~2.5 s in real logs).
//!
//! Format: one small binary file per icon under `%LOCALAPPDATA%\KimporsDock\Files\desktop-icon-cache\`:
//!   [magic "RFDI" 4B][version u8 = 1][pad 3B][width u32 LE][height u32 LE][raw BGRA bytes]
//! Writes are atomic (`.tmp` + rename), capped in entry count and dimension, and always run off
//! the UI thread. Fresh shell icons still load in the background and seamlessly replace stale cache
//! entries without a layout jump.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use gpui::RenderImage;

const MAGIC: &[u8; 4] = b"RFDI";
const VERSION: u8 = 1;
const HEADER_LEN: usize = 16;
const MAX_DIM: u32 = 256;
const MAX_ENTRIES: usize = 256;
const SUBDIR: &str = "desktop-icon-cache";

/// Stable FNV-1a 64-bit hash key (deterministic across processes and restarts, unlike `DefaultHasher`).
pub fn cache_key(name: &str, is_dir: bool, size: u64, modified_ms: i64, state: u8, px: u32) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    let feed = |h: &mut u64, bytes: &[u8]| {
        for &b in bytes {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(0x0100_0000_01b3);
        }
    };
    feed(&mut h, name.as_bytes());
    feed(&mut h, &[0xFF, u8::from(is_dir), state]);
    feed(&mut h, &size.to_le_bytes());
    feed(&mut h, &modified_ms.to_le_bytes());
    feed(&mut h, &px.to_le_bytes());
    h
}

pub fn cache_dir() -> Option<PathBuf> {
    Some(crate::settings::local_data_dir()?.join(SUBDIR))
}

fn entry_path(dir: &Path, key: u64) -> PathBuf {
    dir.join(format!("{key:016x}.rfdi"))
}

/// Encodes `(width, height, bgra)` into the compact disk format. Returns `None` on invalid sizes.
pub fn encode(width: u32, height: u32, bgra: &[u8]) -> Option<Vec<u8>> {
    if width == 0 || height == 0 || width > MAX_DIM || height > MAX_DIM {
        return None;
    }
    let expected = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
    if bgra.len() != expected {
        return None;
    }
    let mut out = Vec::with_capacity(HEADER_LEN + expected);
    out.extend_from_slice(MAGIC);
    out.push(VERSION);
    out.extend_from_slice(&[0, 0, 0]);
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(bgra);
    Some(out)
}

/// Decodes a disk entry into `(width, height, bgra)`. Rejects corrupt/truncated/oversized files.
pub fn decode(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if bytes.len() < HEADER_LEN || &bytes[0..4] != MAGIC || bytes[4] != VERSION {
        return None;
    }
    let width = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    let height = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
    if width == 0 || height == 0 || width > MAX_DIM || height > MAX_DIM {
        return None;
    }
    let expected = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
    let data = &bytes[HEADER_LEN..];
    if data.len() != expected {
        return None;
    }
    Some((width, height, data.to_vec()))
}

fn to_render_image(width: u32, height: u32, bgra: Vec<u8>) -> Option<Arc<RenderImage>> {
    let buf = image::RgbaImage::from_raw(width, height, bgra)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
}

/// Loads all cached icons from `dir` (blocking: call on a worker thread).
pub fn load_all_from(dir: &Path) -> HashMap<u64, Arc<RenderImage>> {
    let mut out = HashMap::new();
    let Ok(rd) = std::fs::read_dir(dir) else { return out };
    for entry in rd.flatten().take(MAX_ENTRIES) {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("rfdi") {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else { continue };
        let Ok(key) = u64::from_str_radix(stem, 16) else { continue };
        let Ok(bytes) = std::fs::read(&path) else { continue };
        if let Some((w, h, bgra)) = decode(&bytes)
            && let Some(img) = to_render_image(w, h, bgra)
        {
            out.insert(key, img);
        }
    }
    out
}

/// Atomically writes one icon bitmap to `dir` (blocking: call on a worker thread).
pub fn save_one_to(dir: &Path, key: u64, width: u32, height: u32, bgra: &[u8]) -> std::io::Result<()> {
    let Some(bytes) = encode(width, height, bgra) else {
        return Ok(());
    };
    std::fs::create_dir_all(dir)?;
    let target = entry_path(dir, key);
    let tmp = dir.join(format!("{key:016x}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, &bytes)?;
    if let Err(e) = std::fs::rename(&tmp, &target) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// Shared process-wide preloaded cache populated off the UI thread during cover start.
static PRELOADED: OnceLock<std::sync::Mutex<HashMap<u64, Arc<RenderImage>>>> = OnceLock::new();

fn preloaded() -> &'static std::sync::Mutex<HashMap<u64, Arc<RenderImage>>> {
    PRELOADED.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

/// Loads cached icons from the app's local data directory into memory (blocking: worker thread).
pub fn warm_from_disk() -> usize {
    let Some(dir) = cache_dir() else { return 0 };
    let loaded = load_all_from(&dir);
    let n = loaded.len();
    if n > 0 {
        *preloaded().lock().unwrap_or_else(|e| e.into_inner()) = loaded;
    }
    n
}

/// Returns a preloaded cached icon image for `key` if present (non-blocking).
pub fn get_preloaded(key: u64) -> Option<Arc<RenderImage>> {
    preloaded().lock().unwrap_or_else(|e| e.into_inner()).get(&key).cloned()
}

/// Queues a newly resolved desktop icon for the one writer thread (never blocks the UI thread; the newest picture of an icon is
/// written last).
pub fn save_async(key: u64, img: Arc<RenderImage>) {
    static WRITER: OnceLock<Option<std::sync::mpsc::Sender<(u64, Arc<RenderImage>)>>> = OnceLock::new();
    {
        let mut guard = preloaded().lock().unwrap_or_else(|e| e.into_inner());
        if guard.get(&key).is_some_and(|existing| Arc::ptr_eq(existing, &img)) {
            return;
        }
        guard.insert(key, img.clone());
    }
    let writer = WRITER.get_or_init(|| {
        let dir = cache_dir()?;
        let (tx, rx) = std::sync::mpsc::channel::<(u64, Arc<RenderImage>)>();
        let write = move || {
            while let Ok((key, img)) = rx.recv() {
                let size = img.size(0);
                let (w, h) = (size.width.0.max(0) as u32, size.height.0.max(0) as u32);
                if let Some(bytes) = img.as_bytes(0) {
                    let _ = save_one_to(&dir, key, w, h, bytes);
                }
                prune(&dir, MAX_ENTRIES);
            }
        };
        std::thread::Builder::new().name("rf-desk-icon-save".into()).spawn(write).ok().map(|_| tx)
    });
    if let Some(tx) = writer {
        let _ = tx.send((key, img));
    }
}

/// Keeps the newest `keep` icons in `dir`: a file that was changed, renamed or deleted leaves its old picture behind.
fn prune(dir: &Path, keep: usize) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = rd
        .flatten()
        .filter(|e| e.path().extension().is_some_and(|x| x == "rfdi"))
        .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
        .collect();
    if files.len() <= keep {
        return;
    }
    files.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, path) in files.drain(keep..) {
        let _ = std::fs::remove_file(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encode_decode_roundtrips_and_rejects_corruption() {
        let px = vec![0x11u8, 0x22, 0x33, 0xFF, 0x44, 0x55, 0x66, 0xFF, 0x77, 0x88, 0x99, 0xFF, 0xAA, 0xBB, 0xCC, 0xFF];
        let enc = encode(2, 2, &px).expect("valid 2x2 icon");
        assert_eq!(decode(&enc), Some((2, 2, px.clone())));

        assert!(encode(0, 2, &[]).is_none());
        assert!(encode(300, 1, &vec![0; 1200]).is_none());
        assert!(encode(2, 2, &[0; 12]).is_none());

        let mut bad = enc.clone();
        bad[0] = b'X';
        assert!(decode(&bad).is_none());

        let mut bad_ver = enc.clone();
        bad_ver[4] = 99;
        assert!(decode(&bad_ver).is_none());

        assert!(decode(&enc[..enc.len() - 1]).is_none());
    }

    #[test]
    fn cache_key_is_stable_and_distinguishes_fields() {
        let a = cache_key("Code.lnk", false, 1234, 5678, 0, 48);
        let b = cache_key("Code.lnk", false, 1234, 5678, 0, 48);
        assert_eq!(a, b);
        assert_ne!(a, cache_key("Code.lnk", false, 1234, 5679, 0, 48));
        assert_ne!(a, cache_key("Code.lnk", false, 1234, 5678, 0, 64));
        assert_ne!(a, cache_key("Code.lnk", false, 1234, 5678, 1, 48));
        assert_ne!(a, cache_key("Other.lnk", false, 1234, 5678, 0, 48));
    }

    #[test]
    fn save_and_load_roundtrip_on_temp_dir() {
        let dir = std::env::temp_dir().join(format!("rf_desk_icon_cache_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let k = cache_key("Photoshop.lnk", false, 999, 1000, 0, 48);
        let bgra = vec![42u8; 4 * 4 * 4];
        save_one_to(&dir, k, 4, 4, &bgra).unwrap();
        let loaded = load_all_from(&dir);
        assert!(loaded.contains_key(&k));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_the_newest_icons_stay_on_disk() {
        let dir = std::env::temp_dir().join(format!("rf_desk_icon_prune_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for key in 0..5u64 {
            save_one_to(&dir, key, 1, 1, &[1, 2, 3, 4]).unwrap();
            let at = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_000 + key);
            std::fs::File::options().write(true).open(entry_path(&dir, key)).unwrap().set_modified(at).unwrap();
        }
        std::fs::write(dir.join("other.txt"), b"not ours").unwrap();
        prune(&dir, 2);
        let mut left: Vec<u64> = load_all_from(&dir).into_keys().collect();
        left.sort_unstable();
        assert_eq!(left, [3, 4]);
        assert!(dir.join("other.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
