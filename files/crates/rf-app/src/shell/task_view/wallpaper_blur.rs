//! Loads, caches, and blurs the current wallpaper off the UI thread for Task View's backdrop.

use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use gpui::RenderImage;
use image::imageops::FilterType;
use rf_win::dock::layout::Rect;

struct CachedWall {
    path: std::path::PathBuf,
    len: u64,
    modified: Option<SystemTime>,
    image: Arc<RenderImage>,
}

static CACHE: Mutex<Option<CachedWall>> = Mutex::new(None);

/// Returns the already-blurred wallpaper immediately if cached (no disk I/O), so Task View
/// can show its blurred backdrop on frame 0 without a solid-to-blurred flash.
pub fn cached() -> Option<Arc<RenderImage>> {
    CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|c| c.image.clone())
}

/// Warms the blurred wallpaper cache on a background thread (safe to call when idle).
pub fn prewarm(monitors: Vec<(String, Rect)>) {
    let _ = std::thread::Builder::new().name("tv-wall-warm".into()).spawn(move || {
        let _ = load_blurred_wallpaper(&monitors);
    });
}

/// Reads the wallpaper image using the real monitor list (Finding 14), downscales softly, blurs it,
/// caches it by `(path, len, mtime)`, and returns a GPUI `RenderImage` (or `None` -> solid tinted fallback).
pub fn load_blurred_wallpaper(monitors: &[(String, Rect)]) -> Option<Arc<RenderImage>> {
    let reg = std::sync::Arc::new(rf_win::desktop::registry::SystemRegistry);
    let wall_monitors: Vec<(String, rf_core::desktop::Rect)> = monitors
        .iter()
        .map(|(name, r)| (name.clone(), rf_core::desktop::Rect { left: r.left, top: r.top, right: r.right, bottom: r.bottom }))
        .collect();
    let wall = rf_win::desktop::wallpaper::current(reg, &wall_monitors);
    let path = wall.monitors.iter().find_map(|m| m.picture.clone())?;
    let meta = std::fs::metadata(&path).ok()?;
    let len = meta.len();
    let modified = meta.modified().ok();
    if let Some(hit) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
        && hit.path == path
        && hit.len == len
        && hit.modified == modified
    {
        return Some(hit.image.clone());
    }
    let bytes = std::fs::read(&path).ok()?;
    let img = image::load_from_memory(&bytes).ok()?;
    let small = img.resize(320, 180, FilterType::Triangle);
    let blurred = image::imageops::blur(&small, 12.0);
    let mut rgba = image::RgbaImage::from(blurred);
    crate::icon_theme::to_bgra(rgba.as_mut());
    let image = Arc::new(RenderImage::new(vec![image::Frame::new(rgba)]));
    *CACHE.lock().unwrap_or_else(|e| e.into_inner()) = Some(CachedWall { path, len, modified, image: image.clone() });
    Some(image)
}
