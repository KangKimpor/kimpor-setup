//! rustyfiles' own look outside the interface: the wordmark (the logo beside the name, as outlines, from
//! `assets/rustyfiles-wordmark.svg`, made by `tools/make_wordmark.py`) and the brand fonts (Bricolage Grotesque for words,
//! Doto for the big numbers; `assets/fonts`, SIL OFL 1.1). The speed test card is drawn with them, and the About page shows the
//! wordmark at its top. The fonts are read only by the card's SVG renderer, never loaded into the interface.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use gpui::RenderImage;

/// The wordmark's SVG: ink `#f2f0ec` for "rusty", ember for "files" and the logo's own colours.
pub const WORDMARK: &str = include_str!("../assets/rustyfiles-wordmark.svg");

/// The small app mark SVG (used where a compact rustyfiles badge is needed, e.g. HyperSearch: issue 2295).
pub const SMALL_LOGO: &str = include_str!("../assets/rustyfiles-small.svg");

/// The Finder folder SVG used across the windows and on the About page.
pub const FINDER_FOLDER_ICON: &str = include_str!("../assets/finder/folder.svg");

/// The open Finder folder SVG shown on hover and while dragging files over a folder.
pub const FINDER_FOLDER_OPEN_ICON: &str = include_str!("../assets/finder/folder-open.svg");

const FINDER_CACHE_LIMIT: usize = 64;

const FINDER_FOLDER_BACK_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 108"><defs><linearGradient id="b" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#5b80ec"/><stop offset="1" stop-color="#3c5ccb"/></linearGradient></defs><path fill="url(#b)" d="M4 20C4 9.500 10 4 20 4h19c7 0 10.500 1.800 15 5l3.500 2.500c3.300 2.300 6 3 11 3H108c10.500 0 16 5.500 16 16V60H4Z"/></svg>"##;

const FINDER_FOLDER_PAPER_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 108"><defs><linearGradient id="p" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#fff"/><stop offset="1" stop-color="#ccd3e6"/></linearGradient></defs><g transform="rotate(-3 64 40)"><rect x="13" y="7" width="100" height="60" rx="8" fill="url(#p)"/></g></svg>"##;

const FINDER_FOLDER_FRONT_CLOSED_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 108"><defs><linearGradient id="f" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#86a4ff"/><stop offset=".5" stop-color="#7797fd"/><stop offset="1" stop-color="#668af8"/></linearGradient></defs><path fill="url(#f)" d="M4 42c0-10.500 5.500-16 16-16h88c10.500 0 16 5.500 16 16V88c0 11.500-6.500 18-18 18H22C10.500 106 4 99.500 4 88Z"/><path fill="none" stroke="#a9beff" stroke-opacity=".75" stroke-width="1.600" d="M5 43c0-10.500 5-16.200 15-16.200h88c10 0 15 5.700 15 16.200"/><path fill="none" stroke="#4f74ee" stroke-opacity=".35" stroke-width="3" d="M5.500 86c0 11.500 6 18.500 17 18.500h83c11 0 17-7 17-18.500"/></svg>"##;

const FINDER_FOLDER_FRONT_OPEN_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 128 108"><defs><linearGradient id="f" x1="0" y1="0" x2="0" y2="1"><stop offset="0" stop-color="#86a4ff"/><stop offset=".5" stop-color="#7797fd"/><stop offset="1" stop-color="#668af8"/></linearGradient></defs><g fill-opacity=".94"><path fill="url(#f)" d="M4 54c0-10.500 5.500-16 16-16h88c10.500 0 16 5.500 16 16V88c0 11.500-6.500 18-18 18H22C10.500 106 4 99.500 4 88Z"/><path fill="none" stroke="#a9beff" stroke-opacity=".75" stroke-width="1.600" d="M5 55c0-10.500 5-16.200 15-16.200h88c10 0 15 5.700 15 16.200"/><path fill="none" stroke="#4f74ee" stroke-opacity=".35" stroke-width="3" d="M5.500 86c0 11.500 6 18.500 17 18.500h83c11 0 17-7 17-18.500"/></g></svg>"##;

/// Pre-rasterised layers for animating the Finder folder's paper sliding up without per-frame SVG rasterisation.
#[derive(Clone)]
pub struct FinderFolderLayers {
    pub back: Arc<RenderImage>,
    pub paper: Arc<RenderImage>,
    pub front_closed: Arc<RenderImage>,
    pub front_open: Arc<RenderImage>,
}

/// The Finder folder SVG's width over its height.
pub fn finder_folder_aspect() -> f32 {
    view_box(FINDER_FOLDER_ICON).map(|(w, h)| w / h).unwrap_or(128.0 / 108.0)
}

/// Device-pixel height for a Finder folder drawn `logical_w` logical pixels wide at window `scale`.
pub fn finder_folder_height_px(logical_w: f32, scale: f32) -> u32 {
    let aspect = finder_folder_aspect();
    ((logical_w / aspect) * scale).ceil().max(1.0) as u32
}

fn cached_svg(
    slot: &OnceLock<Mutex<HashMap<u32, Arc<RenderImage>>>>,
    svg: &str,
    height_px: u32,
) -> Option<Arc<RenderImage>> {
    let h = height_px.max(1);
    let cache = slot.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(hit) = cache.lock().unwrap().get(&h).cloned() {
        return Some(hit);
    }
    let img = render_svg_image(svg, h)?;
    let mut map = cache.lock().unwrap();
    if map.len() >= FINDER_CACHE_LIMIT {
        map.clear();
    }
    map.insert(h, img.clone());
    Some(img)
}

/// The Finder folder icon drawn `height_px` pixels tall (device pixels), cached per height.
pub fn finder_folder_image(height_px: u32) -> Option<Arc<RenderImage>> {
    static CACHE: OnceLock<Mutex<HashMap<u32, Arc<RenderImage>>>> = OnceLock::new();
    cached_svg(&CACHE, FINDER_FOLDER_ICON, height_px)
}

/// The open Finder folder icon drawn `height_px` pixels tall (device pixels), cached per height.
pub fn finder_folder_open_image(height_px: u32) -> Option<Arc<RenderImage>> {
    static CACHE: OnceLock<Mutex<HashMap<u32, Arc<RenderImage>>>> = OnceLock::new();
    cached_svg(&CACHE, FINDER_FOLDER_OPEN_ICON, height_px)
}

/// The separated Finder folder layers at `height_px` (device pixels), cached per height for smooth animation.
pub fn finder_folder_layers(height_px: u32) -> Option<FinderFolderLayers> {
    static CACHE: OnceLock<Mutex<HashMap<u32, FinderFolderLayers>>> = OnceLock::new();
    let h = height_px.max(1);
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(hit) = cache.lock().unwrap().get(&h).cloned() {
        return Some(hit);
    }
    let layers = FinderFolderLayers {
        back: render_svg_image(FINDER_FOLDER_BACK_SVG, h)?,
        paper: render_svg_image(FINDER_FOLDER_PAPER_SVG, h)?,
        front_closed: render_svg_image(FINDER_FOLDER_FRONT_CLOSED_SVG, h)?,
        front_open: render_svg_image(FINDER_FOLDER_FRONT_OPEN_SVG, h)?,
    };
    let mut map = cache.lock().unwrap();
    if map.len() >= FINDER_CACHE_LIMIT {
        map.clear();
    }
    map.insert(h, layers.clone());
    Some(layers)
}

/// The ink the wordmark is made with (for a dark background).
pub const WORDMARK_INK: &str = "#f2f0ec";

/// The fonts the card names: "Bricolage Grotesque 96pt" (SemiBold, headlines), "Bricolage Grotesque" (Regular, lines) and
/// "Doto" (Black, the big numbers).
pub static FONTS: &[&[u8]] = &[
    include_bytes!("../assets/fonts/BricolageGrotesque96pt-SemiBold.otf"),
    include_bytes!("../assets/fonts/BricolageGrotesque-Regular.otf"),
    include_bytes!("../assets/fonts/Doto-Black.ttf"),
];

/// The wordmark's width over its height.
pub fn wordmark_aspect() -> f32 {
    view_box(WORDMARK).map(|(w, h)| w / h).unwrap_or(3.57)
}

fn view_box(svg: &str) -> Option<(f32, f32)> {
    let start = svg.find("viewBox=\"")? + 9;
    let end = start + svg[start..].find('"')?;
    let v: Vec<f32> = svg[start..end].split_whitespace().filter_map(|s| s.parse().ok()).collect();
    (v.len() == 4).then(|| (v[2], v[3]))
}

/// The wordmark as an `<svg>` element to put inside another SVG, `height` tall with its top left at (`x`, `y`), "rusty" in `ink`.
pub fn wordmark_nested(x: f32, y: f32, height: f32, ink: &str) -> String {
    let body = WORDMARK.find("<svg").map(|i| &WORDMARK[i..]).unwrap_or(WORDMARK);
    let width = height * wordmark_aspect();
    let body = body.replacen("<svg ", &format!("<svg x=\"{x}\" y=\"{y}\" width=\"{width}\" height=\"{height}\" "), 1);
    body.replace(WORDMARK_INK, ink)
}

pub fn svg_bytes_image(svg: &[u8], height_px: u32) -> Option<Arc<RenderImage>> {
    use resvg::{tiny_skia, usvg};
    let tree = usvg::Tree::from_data(svg, &usvg::Options::default()).ok()?;
    let size = tree.size();
    let scale = height_px.max(1) as f32 / size.height();
    let width = (size.width() * scale).ceil() as u32;
    let mut pix = tiny_skia::Pixmap::new(width.max(1), height_px.max(1))?;
    resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pix.as_mut());
    let mut data = pix.take();
    for px in data.chunks_exact_mut(4) {
        // premultiplied RGBA -> straight BGRA
        let a = px[3] as u32;
        if a > 0 && a < 255 {
            for c in &mut px[..3] {
                *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
            }
        }
        px.swap(0, 2);
    }
    let buf = image::RgbaImage::from_raw(width.max(1), height_px.max(1), data)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
}

fn render_svg_image(svg: &str, height_px: u32) -> Option<Arc<RenderImage>> {
    svg_bytes_image(svg.as_bytes(), height_px)
}

/// The wordmark drawn `height_px` pixels tall (device pixels), "rusty" in `ink`, ready for GPUI: BGRA, straight alpha.
#[cfg_attr(not(test), allow(dead_code))]
pub fn wordmark_image(height_px: u32, ink: &str) -> Option<Arc<RenderImage>> {
    let svg = WORDMARK.replace(WORDMARK_INK, ink);
    render_svg_image(&svg, height_px)
}

/// The small rustyfiles mark drawn `height_px` pixels tall (device pixels), ready for GPUI.
pub fn small_logo_image(height_px: u32) -> Option<Arc<RenderImage>> {
    render_svg_image(SMALL_LOGO, height_px)
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_wordmark_is_whole_and_draws() {
        assert!(super::WORDMARK.contains(super::WORDMARK_INK), "the ink the app swaps is in the file");
        let a = super::wordmark_aspect();
        assert!((3.0..4.5).contains(&a), "{a}");
        let nested = super::wordmark_nested(10.0, 20.0, 50.0, "#000000");
        assert!(nested.starts_with("<svg x=\"10\" y=\"20\"") && !nested.contains(super::WORDMARK_INK));
        let img = super::wordmark_image(40, "#000000").expect("drawn");
        let size = img.size(0);
        assert_eq!(size.height.0, 40);
        let small = super::small_logo_image(40).expect("small logo drawn");
        assert_eq!(small.size(0).height.0, 40);
    }

    #[test]
    fn the_fonts_are_there() {
        for f in super::FONTS {
            assert!(f.len() > 10_000 && (f.starts_with(b"OTTO") || f.starts_with(&[0, 1, 0, 0])));
        }
    }

    #[test]
    fn finder_folder_icons_and_layers_are_cached_per_size_and_scale() {
        let h1 = super::finder_folder_height_px(68.0, 1.0);
        let h125 = super::finder_folder_height_px(68.0, 1.25);
        let h150 = super::finder_folder_height_px(68.0, 1.5);
        assert!(h1 < h125 && h125 < h150, "heights should grow with display scale: {h1}, {h125}, {h150}");

        let a = super::finder_folder_image(h125).expect("closed folder");
        let b = super::finder_folder_image(h125).expect("closed folder cached");
        assert!(std::sync::Arc::ptr_eq(&a, &b), "same device height must reuse cached RenderImage");
        assert_eq!(a.size(0).height.0 as u32, h125);

        let open_a = super::finder_folder_open_image(h125).expect("open folder");
        let open_b = super::finder_folder_open_image(h125).expect("open folder cached");
        assert!(std::sync::Arc::ptr_eq(&open_a, &open_b));
        assert_eq!(open_a.size(0).height.0 as u32, h125);

        let l1 = super::finder_folder_layers(h125).expect("layers");
        let l2 = super::finder_folder_layers(h125).expect("layers cached");
        assert!(std::sync::Arc::ptr_eq(&l1.back, &l2.back));
        assert!(std::sync::Arc::ptr_eq(&l1.paper, &l2.paper));
        assert!(std::sync::Arc::ptr_eq(&l1.front_closed, &l2.front_closed));
        assert!(std::sync::Arc::ptr_eq(&l1.front_open, &l2.front_open));
    }
}
