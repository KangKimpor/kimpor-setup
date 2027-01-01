//! Loads and blurs the current wallpaper off the UI thread for Task View's backdrop.

use std::sync::Arc;

use gpui::RenderImage;
use image::imageops::FilterType;
use rf_win::dock::layout::Rect;

/// Reads the wallpaper image using the real monitor list (Finding 14), downscales softly, blurs it,
/// and returns a GPUI `RenderImage` (or `None` -> solid tinted fallback).
pub fn load_blurred_wallpaper(monitors: &[(String, Rect)]) -> Option<Arc<RenderImage>> {
    let reg = std::sync::Arc::new(rf_win::desktop::registry::SystemRegistry);
    let wall_monitors: Vec<(String, rf_core::desktop::Rect)> = monitors
        .iter()
        .map(|(name, r)| (name.clone(), rf_core::desktop::Rect { left: r.left, top: r.top, right: r.right, bottom: r.bottom }))
        .collect();
    let wall = rf_win::desktop::wallpaper::current(reg, &wall_monitors);
    let path = wall.monitors.iter().find_map(|m| m.picture.clone())?;
    let bytes = std::fs::read(&path).ok()?;
    let img = image::load_from_memory(&bytes).ok()?;
    let small = img.resize(320, 180, FilterType::Triangle);
    let blurred = image::imageops::blur(&small, 12.0);
    let mut rgba = image::RgbaImage::from(blurred);
    crate::icon_theme::to_bgra(rgba.as_mut());
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(rgba)])))
}
