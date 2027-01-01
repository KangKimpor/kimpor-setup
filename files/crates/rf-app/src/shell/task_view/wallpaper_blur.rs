//! Loads and blurs the current wallpaper quickly (downscaled before blur) for Task View's backdrop.

use std::sync::Arc;

use gpui::RenderImage;
use image::imageops::FilterType;

/// Reads the wallpaper image for `device_rect`, downscales to ~320 px wide, blurs it softly, and
/// returns a GPUI `RenderImage` (or `None` when no wallpaper file is available -> solid tinted fallback).
pub fn load_blurred_wallpaper() -> Option<Arc<RenderImage>> {
    let reg = std::sync::Arc::new(rf_win::desktop::registry::SystemRegistry);
    let wall = rf_win::desktop::wallpaper::current(reg, &[]);
    let path = wall.monitors.iter().find_map(|m| m.picture.clone())?;
    let bytes = std::fs::read(&path).ok()?;
    let img = image::load_from_memory(&bytes).ok()?;
    let small = img.resize(320, 180, FilterType::Triangle);
    let blurred = image::imageops::blur(&small, 10.0);
    let rgba = image::RgbaImage::from(blurred);
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(rgba)])))
}
