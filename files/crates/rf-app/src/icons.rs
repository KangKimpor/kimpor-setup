//! File categorization → symbol icon (Lucide) + type label.
//! Native shell icons/thumbnails come later via rf-win; this is the instant, zero-I/O fallback.

use crate::t;
use crate::image_cache::ImageCache;
use crate::settings::{PlaceholderIconsPref, Settings};
use gpui::{AnyElement, App, Entity, InteractiveElement, IntoElement, ParentElement, Pixels, Styled, StyledImage, div, img, px};
use rf_core::Entry;
use rf_ui::{IconName as L, LoadingIcon};
use std::path::Path;

pub fn loading_icon(side: Pixels, dark: bool, fallback: Option<Category>) -> AnyElement {
    // Use a calm neutral placeholder while the real shell icon loads so rows never flash saturated category colors (e.g. purple -> green on .svg).
    let tint = gpui::hsla(0., 0., if dark { 1. } else { 0. }, if dark { 0.16 } else { 0.14 });
    LoadingIcon::new(side, fallback.map(|cat| (icon_for(cat), tint))).into_any_element()
}

/// The Finder look's folder `w` logical pixels wide, drawn for a screen at `scale`.
pub(crate) fn finder_folder(w: f32, scale: f32) -> AnyElement {
    let h = w / crate::brand::finder_folder_aspect();
    let frame = div().w(px(w)).h(px(h)).flex_shrink_0();
    match crate::brand::finder_folder_image(crate::brand::finder_folder_height_px(w, scale)) {
        Some(im) => frame.child(img(im).size_full().object_fit(gpui::ObjectFit::Contain)).into_any_element(),
        None => frame.into_any_element(),
    }
}

/// The picture of an item that has none of its own, `side` wide: the Finder look's folder for a folder, else the sign of its kind.
pub(crate) fn kind_picture(cat: Category, side: f32, dark: bool, scale: f32, cx: &App) -> AnyElement {
    if cat == Category::Folder && !cx.global::<crate::settings::Settings>().windows_file_explorer_theme {
        return finder_folder(side, scale);
    }
    rf_ui::Icon::new(icon_for(cat)).size(px(side)).text_color(crate::theme::kind_color(cat, dark)).into_any_element()
}

/// Read the choices once for the visible rows of a list or column.
pub struct RowIcons {
    previews: bool,
    windows: PlaceholderIconsPref,
    dark: bool,
    /// The square the icons are drawn in (see [`row_icon_side`]).
    pub side: Pixels,
    finder: bool,
}

/// How wide the icon of a list row is, `row_h` the row's height: 16 px, and with a larger "Text size" as much larger as the text is
/// (issue 4700: beside Extra large names the icons looked lost). Never under 16, the smallest size Windows has a drawing for, and
/// never so large that a tight row has no air left around it. File Explorer's measures keep Explorer's 16, as they keep its text.
pub fn row_icon_side(row_h: Pixels) -> Pixels {
    let scale = if crate::settings::explorer_metrics() { 1. } else { crate::settings::text_scale() };
    px(row_icon_side_at(scale, f32::from(row_h)))
}

fn row_icon_side_at(text_scale: f32, row_h: f32) -> f32 {
    (16. * text_scale).round().min(row_h - 4.).max(16.)
}

#[cfg(test)]
mod row_icon_tests {
    use super::row_icon_side_at;

    #[test]
    fn a_row_icon_grows_with_the_text_and_stays_inside_its_row() {
        assert_eq!(row_icon_side_at(1., 30.), 16.);
        assert_eq!(row_icon_side_at(1.25, 30.), 20.);
        assert_eq!(row_icon_side_at(0.75, 30.), 16., "smaller text keeps the icon");
        assert_eq!(row_icon_side_at(1.25, 22.), 18., "the tightest row keeps 2 px above and below");
        assert_eq!(row_icon_side_at(1.25, 20.), 16.);
        assert_eq!(row_icon_side_at(1., 20.), 16., "nothing changes at the usual text size");
    }
}

impl RowIcons {
    pub fn new(settings: &Settings, dark: bool, row_h: Pixels) -> Self {
        // (only a folder's row shows what is in it; a file's is its icon either way)
        Self { previews: settings.thumbnails_for(true), windows: settings.windows_placeholder_icons, dark, side: row_icon_side(row_h), finder: false }
    }

    /// Opt this list/column view into plain Finder folder icons (excluded in Explorer, compact, and picker windows).
    pub fn with_finder(mut self, finder: bool) -> Self {
        self.finder = finder;
        if finder {
            self.side = px(20.);
        }
        self
    }

    fn fallback(&self, is_dir: bool, classify: impl FnOnce() -> Category) -> Option<Category> {
        (!self.windows.applies(is_dir)).then(classify)
    }

    pub fn render(&self, images: &Entity<ImageCache>, dir: Option<&Path>, e: &Entry, animated_row: Option<usize>, cx: &mut App) -> AnyElement {
        if self.finder && e.is_dir() {
            let plain = match dir {
                Some(d) => images.update(cx, |cache, cx| cache.plain_finder_folder(d, e, cx)),
                None => true,
            };
            if plain {
                let scale = crate::image_cache::ui_scale();
                let logical_w = f32::from(self.side);
                let h_px = crate::brand::finder_folder_height_px(logical_w, scale);
                if let Some(im) = crate::brand::finder_folder_image(h_px) {
                    let h = px(logical_w / crate::brand::finder_folder_aspect());
                    return div()
                        .size(self.side)
                        .flex_shrink_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(img(im).w(self.side).h(h).object_fit(gpui::ObjectFit::Contain))
                        .into_any_element();
                }
            }
        }
        let Some(dir) = dir else {
            // (no folder to ask Windows about, a phone's items: nothing is on its way, so ours is drawn whatever "Windows' icons
            // while pictures load" says; issue 5740: every row of a phone's folder was blank)
            return loading_icon(self.side, self.dark, Some(category(e)));
        };
        images.update(cx, |cache, cx| {
            // Classifying a .ts file can start a video probe. Only a visible fallback needs it.
            let Some(im) = cache.row_picture(dir, e, f32::from(self.side) as u32, self.previews, cx) else {
                let fallback = self.fallback(e.is_dir(), || cache.entry_category(dir, e, cx));
                return loading_icon(self.side, self.dark, fallback);
            };
            // An animated pack icon keeps its frame under the Details row's id.
            let id = animated_row.filter(|_| im.frame_count() > 1);
            let picture = img(im).size(self.side).flex_shrink_0();
            match id {
                Some(row) => picture.id(("anim-row-icon", row)).into_any_element(),
                None => picture.into_any_element(),
            }
        })
    }
}

pub fn windows_home_icon(size: Pixels) -> AnyElement {
    #[cfg(target_os = "windows")]
    {
        if crate::settings::windows_file_explorer_theme() {
            return explorer_svg_icon(ExplorerSvg::Home, size, false);
        }
        windows_theme_glyph("\u{E80F}", size)
    }
    #[cfg(not(target_os = "windows"))]
    {
        Icon::new(L::House).size(size).into_any_element()
    }
}

/// Crisp two-tone / coloured Windows 11 File Explorer icons (rasterized once per size and theme).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ExplorerSvg {
    Home,
    Gallery,
    PinFilled,
    New,
    CutDisabled,
    CopyDisabled,
    PasteDisabled,
    RenameDisabled,
    ShareDisabled,
    DeleteDisabled,
    Sort,
    View,
    Details,
    StatusDetails,
    StatusGrid,
    TabFootLeft,
    TabFootRight,
    ThisPc,
}

fn explorer_svg_bytes(kind: ExplorerSvg, dark: bool) -> &'static [u8] {
    match (kind, dark) {
        (ExplorerSvg::Home, _) => br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
<path d="M12 3.2L3 10.6v9.2c0 .7.5 1.2 1.2 1.2h5.3v-6h5v6h5.3c.7 0 1.2-.5 1.2-1.2v-9.2L12 3.2z" fill="#F2C8A0"/>
<path d="M9.5 15h5v6h-5z" fill="#B5723E"/>
<path d="M12 2.2L2 10.4l1.3 1.5L12 4.8l8.7 7.1L22 10.4 12 2.2z" fill="#3B82C4"/>
</svg>"##,
        (ExplorerSvg::Gallery, _) => br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
<rect x="2.5" y="4.5" width="19" height="15" rx="2.2" fill="#2A7CE0"/>
<circle cx="8" cy="9.5" r="1.8" fill="#FFD166"/>
<path d="M4.5 17.5l5.2-5.4 3.4 3.3 3-2.6 3.4 4.7z" fill="#7CC5FF"/>
</svg>"##,
        (ExplorerSvg::PinFilled, true) => br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
<g transform="rotate(45 12 12)">
<path d="M8 2.8h8v2l-1.6 1.5v5.2l2.3 2.5v1.8H7.3v-1.8l2.3-2.5V6.3L8 4.8v-2z" fill="#95A0A6"/>
<path d="M11 15.8h2v5.4l-1 1.4-1-1.4v-5.4z" fill="#95A0A6"/>
</g>
</svg>"##,
        (ExplorerSvg::PinFilled, false) => br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24">
<g transform="rotate(42 12 12)">
<path d="M8.5 3.5h7v1.8l-1.5 1.4v4.8l2 2.2v1.6H8v-1.6l2-2.2V6.7L8.5 5.3V3.5z" fill="#6E6E6E"/>
<path d="M11.1 15.3h1.8v5.5l-.9 1.2-.9-1.2v-5.5z" fill="#6E6E6E"/>
</g>
</svg>"##,
        (ExplorerSvg::ThisPc, true) => br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" fill="none">
<rect x="1.7" y="2.6" width="16.6" height="12.4" rx="2.6" stroke="#CFCFCF" stroke-width="1.3"/>
<path d="M7.6 15v2.3M12.4 15v2.3M5.6 17.6h8.8" stroke="#CFCFCF" stroke-width="1.3" stroke-linecap="round"/>
</svg>"##,
        (ExplorerSvg::ThisPc, false) => br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" fill="none">
<rect x="1.7" y="2.6" width="16.6" height="12.4" rx="2.6" stroke="#4A4A4A" stroke-width="1.3"/>
<path d="M7.6 15v2.3M12.4 15v2.3M5.6 17.6h8.8" stroke="#4A4A4A" stroke-width="1.3" stroke-linecap="round"/>
</svg>"##,
        (ExplorerSvg::New, true) => br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" fill="none">
<circle cx="10" cy="10" r="8" stroke="#E0E0E0" stroke-width="1.15"/>
<path d="M10 6v8M6 10h8" stroke="#4CC2FF" stroke-width="1.4" stroke-linecap="round"/>
</svg>"##,
        (ExplorerSvg::New, false) => br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 20 20" fill="none">
<circle cx="10" cy="10" r="8" stroke="#333333" stroke-width="1.15"/>
<path d="M10 6v8M6 10h8" stroke="#0067C0" stroke-width="1.4" stroke-linecap="round"/>
</svg>"##,
        (ExplorerSvg::CutDisabled, true) => br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="2.6 2.6 14.8 14.8" fill="none" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round">
<circle cx="6.2" cy="14.6" r="2.2" stroke="#2B556B"/>
<circle cx="13.8" cy="14.6" r="2.2" stroke="#2B556B"/>
<path d="M7.6 12.9L14.2 3.2M12.4 12.9L5.8 3.2" stroke="#636363"/>
</svg>"##,
        (ExplorerSvg::CutDisabled, false) => br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="2.6 2.6 14.8 14.8" fill="none" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round">
<circle cx="6.2" cy="14.6" r="2.2" stroke="#8AB4CC"/>
<circle cx="13.8" cy="14.6" r="2.2" stroke="#8AB4CC"/>
<path d="M7.6 12.9L14.2 3.2M12.4 12.9L5.8 3.2" stroke="#9A9A9A"/>
</svg>"##,
        (ExplorerSvg::CopyDisabled, true) => br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="2.4 2.2 15.2 15.2" fill="none" stroke-width="1.2" stroke-linejoin="round">
<rect x="3.8" y="6.2" width="8.6" height="9.8" rx="1.6" stroke="#636363"/>
<rect x="7.4" y="3.2" width="8.6" height="9.8" rx="1.6" fill="#191919" stroke="#2B556B"/>
</svg>"##,
        (ExplorerSvg::CopyDisabled, false) => br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="2.4 2.2 15.2 15.2" fill="none" stroke-width="1.2" stroke-linejoin="round">
<rect x="3.8" y="6.2" width="8.6" height="9.8" rx="1.6" stroke="#9A9A9A"/>
<rect x="7.4" y="3.2" width="8.6" height="9.8" rx="1.6" fill="#FFFFFF" stroke="#8AB4CC"/>
</svg>"##,
        (ExplorerSvg::PasteDisabled, true) => br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="2.4 2.2 15.2 15.2" fill="none" stroke-width="1.25" stroke-linejoin="round">
<path d="M7 4.2H5.2A1.2 1.2 0 0 0 4 5.4v10.2c0 .7.5 1.2 1.2 1.2H12.8c.7 0 1.2-.5 1.2-1.2V5.4c0-.7-.5-1.2-1.2-1.2H11" stroke="#636363"/>
<rect x="7" y="2.8" width="4" height="2.4" rx="0.8" stroke="#636363"/>
<rect x="9" y="8" width="7" height="8.8" rx="1.2" fill="#191919" stroke="#2B556B"/>
</svg>"##,
        (ExplorerSvg::PasteDisabled, false) => br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="2.4 2.2 15.2 15.2" fill="none" stroke-width="1.25" stroke-linejoin="round">
<path d="M7 4.2H5.2A1.2 1.2 0 0 0 4 5.4v10.2c0 .7.5 1.2 1.2 1.2H12.8c.7 0 1.2-.5 1.2-1.2V5.4c0-.7-.5-1.2-1.2-1.2H11" stroke="#9A9A9A"/>
<rect x="7" y="2.8" width="4" height="2.4" rx="0.8" stroke="#9A9A9A"/>
<rect x="9" y="8" width="7" height="8.8" rx="1.2" fill="#FFFFFF" stroke="#8AB4CC"/>
</svg>"##,
        (ExplorerSvg::RenameDisabled, true) => br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="1.6 2.3 15.4 15.4" fill="none" stroke-width="1.2" stroke-linecap="round" stroke-linejoin="round">
<path d="M11.6 5.4H4.6a2.2 2.2 0 0 0-2.2 2.2v4.8a2.2 2.2 0 0 0 2.2 2.2h7M15.6 5.4h.2a1.6 1.6 0 0 1 1.6 1.6v6a1.6 1.6 0 0 1-1.6 1.6h-.2" stroke="#636363"/>
<path d="M5.8 12.5L7.9 7.5l2.1 5M6.5 11h2.8" stroke="#636363"/>
<path d="M13.6 3.2v13.6M11.8 3.2h3.6M11.8 16.8h3.6" stroke="#2B556B"/>
</svg>"##,
        (ExplorerSvg::RenameDisabled, false) => br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="1.6 2.3 15.4 15.4" fill="none" stroke-width="1.2" stroke-linecap="round" stroke-linejoin="round">
<path d="M11.6 5.4H4.6a2.2 2.2 0 0 0-2.2 2.2v4.8a2.2 2.2 0 0 0 2.2 2.2h7M15.6 5.4h.2a1.6 1.6 0 0 1 1.6 1.6v6a1.6 1.6 0 0 1-1.6 1.6h-.2" stroke="#9A9A9A"/>
<path d="M5.8 12.5L7.9 7.5l2.1 5M6.5 11h2.8" stroke="#9A9A9A"/>
<path d="M13.6 3.2v13.6M11.8 3.2h3.6M11.8 16.8h3.6" stroke="#8AB4CC"/>
</svg>"##,
        (ExplorerSvg::ShareDisabled, true) => br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="2.2 2.0 15.6 15.6" fill="none" stroke-width="1.2" stroke-linecap="round" stroke-linejoin="round">
<path d="M15 11.8v2.9a1.8 1.8 0 0 1-1.8 1.8H5a1.8 1.8 0 0 1-1.8-1.8V7.2A1.8 1.8 0 0 1 5 5.4h2.5" stroke="#636363"/>
<path d="M7.6 12.2C7.8 9.0 9.6 7.4 12.4 7.4V9.6L16.8 5.8 12.4 2.2v2.2C8.8 4.6 6.8 7.2 7.6 12.2z" stroke="#2B556B"/>
</svg>"##,
        (ExplorerSvg::ShareDisabled, false) => br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="2.2 2.0 15.6 15.6" fill="none" stroke-width="1.2" stroke-linecap="round" stroke-linejoin="round">
<path d="M15 11.8v2.9a1.8 1.8 0 0 1-1.8 1.8H5a1.8 1.8 0 0 1-1.8-1.8V7.2A1.8 1.8 0 0 1 5 5.4h2.5" stroke="#9A9A9A"/>
<path d="M7.6 12.2C7.8 9.0 9.6 7.4 12.4 7.4V9.6L16.8 5.8 12.4 2.2v2.2C8.8 4.6 6.8 7.2 7.6 12.2z" stroke="#8AB4CC"/>
</svg>"##,
        (ExplorerSvg::DeleteDisabled, true) => br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="2.5 2.9 15.0 15.0" fill="none" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round">
<path d="M3.8 5.2h12.4M7.8 5.2V3.6h4.4v1.6M5.4 5.2l.8 11a1.2 1.2 0 0 0 1.2 1.1h5.2a1.2 1.2 0 0 0 1.2-1.1l.8-11" stroke="#636363"/>
<path d="M8.4 8.2v6M11.6 8.2v6" stroke="#636363"/>
</svg>"##,
        (ExplorerSvg::DeleteDisabled, false) => br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="2.5 2.9 15.0 15.0" fill="none" stroke-width="1.25" stroke-linecap="round" stroke-linejoin="round">
<path d="M3.8 5.2h12.4M7.8 5.2V3.6h4.4v1.6M5.4 5.2l.8 11a1.2 1.2 0 0 0 1.2 1.1h5.2a1.2 1.2 0 0 0 1.2-1.1l.8-11" stroke="#9A9A9A"/>
<path d="M8.4 8.2v6M11.6 8.2v6" stroke="#9A9A9A"/>
</svg>"##,
        (ExplorerSvg::Sort, true) => br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="2.5 2.5 15.0 15.0" fill="none" stroke-width="1.15" stroke-linecap="round" stroke-linejoin="round">
<path d="M6.2 15.8V4.2M6.2 4.2L3.2 7.2M6.2 4.2L9.2 7.2" stroke="#FFFFFF"/>
<path d="M13.8 4.2v11.6M13.8 15.8l-3-3M13.8 15.8l3-3" stroke="#4CC2FF"/>
</svg>"##,
        (ExplorerSvg::Sort, false) => br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="2.5 2.5 15.0 15.0" fill="none" stroke-width="1.15" stroke-linecap="round" stroke-linejoin="round">
<path d="M6.2 15.8V4.2M6.2 4.2L3.2 7.2M6.2 4.2L9.2 7.2" stroke="#1A1A1A"/>
<path d="M13.8 4.2v11.6M13.8 15.8l-3-3M13.8 15.8l3-3" stroke="#0067C0"/>
</svg>"##,
        (ExplorerSvg::View, true) => br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="2.35 2.35 15.3 15.3" fill="none" stroke-width="1.3" stroke-linecap="round">
<path d="M3 5h14M3 8.3h14M3 11.7h14M3 15h14" stroke="#F0F0F0"/>
</svg>"##,
        (ExplorerSvg::View, false) => br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="2.35 2.35 15.3 15.3" fill="none" stroke-width="1.3" stroke-linecap="round">
<path d="M3 5h14M3 8.3h14M3 11.7h14M3 15h14" stroke="#1A1A1A"/>
</svg>"##,
        (ExplorerSvg::Details, true) => br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="1.15 1.15 17.7 17.7" fill="none">
<rect x="1.8" y="3.5" width="16.4" height="13" rx="1.8" stroke="#FFFFFF" stroke-width="1.25"/>
<rect x="11.2" y="4.2" width="6.3" height="11.6" rx="0.9" fill="#4CC2FF"/>
<path d="M12.6 8h3.4M12.6 10.5h3.4M12.6 13h2.2" stroke="#191919" stroke-width="1.15" stroke-linecap="round"/>
</svg>"##,
        (ExplorerSvg::Details, false) => br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="1.15 1.15 17.7 17.7" fill="none">
<rect x="1.8" y="3.5" width="16.4" height="13" rx="1.8" stroke="#1A1A1A" stroke-width="1.25"/>
<rect x="11.2" y="4.2" width="6.3" height="11.6" rx="0.9" fill="#0067C0"/>
<path d="M12.6 8h3.4M12.6 10.5h3.4M12.6 13h2.2" stroke="#FFFFFF" stroke-width="1.15" stroke-linecap="round"/>
</svg>"##,
        (ExplorerSvg::StatusDetails, true) => br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none">
<rect x="1.5" y="1.5" width="13" height="13" fill="#EAEAEA" stroke="#686868" stroke-width="1"/>
<path d="M3.5 4.5h9M3.5 7h9M3.5 9.5h9M3.5 12h9" stroke="#222222" stroke-width="1.1"/>
</svg>"##,
        (ExplorerSvg::StatusDetails, false) => br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none">
<rect x="1.5" y="1.5" width="13" height="13" fill="#FFFFFF" stroke="#8A8A8A" stroke-width="1"/>
<path d="M3.5 4.5h9M3.5 7h9M3.5 9.5h9M3.5 12h9" stroke="#333333" stroke-width="1.1"/>
</svg>"##,
        (ExplorerSvg::StatusGrid, true) => br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none">
<rect x="1.5" y="1.5" width="13" height="13" fill="none" stroke="#DCDCDC" stroke-width="1.1"/>
<rect x="3.5" y="3.5" width="9" height="9" fill="#EDEDED"/>
</svg>"##,
        (ExplorerSvg::StatusGrid, false) => br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 16 16" fill="none">
<rect x="1.5" y="1.5" width="13" height="13" fill="none" stroke="#5A5A5A" stroke-width="1.1"/>
<rect x="3.5" y="3.5" width="9" height="9" fill="#7A7A7A"/>
</svg>"##,
        (ExplorerSvg::TabFootLeft, true) => br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 8 8" fill="none">
<path d="M8 0v8H0C4.42 8 8 4.42 8 0z" fill="#2C2C2C"/>
</svg>"##,
        (ExplorerSvg::TabFootLeft, false) => br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 8 8" fill="none">
<path d="M8 0v8H0C4.42 8 8 4.42 8 0z" fill="#F7F9FC"/>
</svg>"##,
        (ExplorerSvg::TabFootRight, true) => br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 8 8" fill="none">
<path d="M0 0v8h8C3.58 8 0 4.42 0 0z" fill="#2C2C2C"/>
</svg>"##,
        (ExplorerSvg::TabFootRight, false) => br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 8 8" fill="none">
<path d="M0 0v8h8C3.58 8 0 4.42 0 0z" fill="#F7F9FC"/>
</svg>"##,
    }
}

pub fn explorer_svg_icon(kind: ExplorerSvg, size: Pixels, dark: bool) -> AnyElement {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex, OnceLock};
    let size_px = (f32::from(size) * crate::image_cache::ui_scale()).round().max(1.0) as u32;
    static CACHE: OnceLock<Mutex<HashMap<(ExplorerSvg, bool, u32), Option<Arc<gpui::RenderImage>>>>> = OnceLock::new();
    let map_lock = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let hit = {
        let mut map = map_lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(im) = map.get(&(kind, dark, size_px)) {
            im.clone()
        } else {
            let im = crate::brand::svg_bytes_image(explorer_svg_bytes(kind, dark), size_px);
            map.insert((kind, dark, size_px), im.clone());
            im
        }
    };
    match hit {
        Some(im) => img(im).size(size).flex_shrink_0().object_fit(gpui::ObjectFit::Contain).into_any_element(),
        None => div().size(size).flex_shrink_0().into_any_element(),
    }
}

#[cfg(any(windows, test))]
fn windows_theme_font_for_build(build: u32) -> &'static str {
    if build >= 22000 {
        "Segoe Fluent Icons"
    } else {
        "Segoe MDL2 Assets"
    }
}

#[cfg(target_os = "windows")]
pub fn windows_theme_font_family() -> &'static str {
    windows_theme_font_for_build(rf_win::osver::build())
}

#[cfg(target_os = "windows")]
pub fn windows_theme_glyph(glyph: &'static str, size: Pixels) -> AnyElement {
    div()
        .size(size)
        .flex()
        .items_center()
        .justify_center()
        .font_family(windows_theme_font_family())
        .text_size(size)
        .child(glyph)
        .into_any_element()
}

// Pass the static UTF-8 directly to GPUI. No string allocation for each toolbar button.
#[cfg(any(windows, test))]
pub fn windows_theme_icon_glyph(icon: L) -> Option<&'static str> {
    Some(match icon {
        L::ArrowLeft => "\u{E72B}",
        L::ArrowRight => "\u{E72A}",
        L::ArrowDownUp | L::ArrowUpDown => "\u{E8CB}",
        L::ChevronDown => "\u{E70D}",
        L::CirclePlus | L::Plus => "\u{E710}",
        L::ClipboardCopy | L::Copy => "\u{E8C8}",
        L::ClipboardPaste => "\u{E77F}",
        L::Ellipsis => "\u{E712}",
        L::Eye => "\u{E890}",
        // (Hide: the struck-out eye in the same set as the open one, issue 443)
        L::EyeOff => "\u{ED1A}",
        L::FolderInput | L::FolderPlus => "\u{E8F4}",
        L::House => "\u{E80F}",
        L::LayoutGrid => "\u{ECA5}",
        L::ListFilter => "\u{E71C}",
        // (the preview pane: a box with a pane on its right, not the eye of "View", issue 400)
        L::PanelRight => "\u{EA4C}",
        L::Scissors => "\u{E8C6}",
        L::Share2 => "\u{E72D}",
        L::TextCursorInput => "\u{E8AC}",
        L::Trash => "\u{E74D}",
        L::Wrench => "\u{E946}",
        L::RotateCw => "\u{E72C}",
        L::RotateCcw => "\u{E80D}",
        L::Undo2 => "\u{E7A7}",
        L::Redo2 => "\u{E7A6}",
        _ => return None,
    })
}

#[cfg(test)]
mod windows_theme_tests {
    use super::windows_theme_icon_glyph;

    #[test]
    fn standard_actions_use_windows_glyphs_when_available() {
        use rf_ui::IconName as L;

        for (icon, glyph) in [
            (L::ArrowLeft, "\u{E72B}"),
            (L::ArrowRight, "\u{E72A}"),
            (L::ArrowDownUp, "\u{E8CB}"),
            (L::ArrowUpDown, "\u{E8CB}"),
            (L::ChevronDown, "\u{E70D}"),
            (L::CirclePlus, "\u{E710}"),
            (L::Plus, "\u{E710}"),
            (L::ClipboardCopy, "\u{E8C8}"),
            (L::ClipboardPaste, "\u{E77F}"),
            (L::Copy, "\u{E8C8}"),
            (L::Ellipsis, "\u{E712}"),
            (L::Eye, "\u{E890}"),
            (L::EyeOff, "\u{ED1A}"),
            (L::FolderInput, "\u{E8F4}"),
            (L::FolderPlus, "\u{E8F4}"),
            (L::LayoutGrid, "\u{ECA5}"),
            (L::ListFilter, "\u{E71C}"),
            (L::PanelRight, "\u{EA4C}"),
            (L::House, "\u{E80F}"),
            (L::Scissors, "\u{E8C6}"),
            (L::Share2, "\u{E72D}"),
            (L::TextCursorInput, "\u{E8AC}"),
            (L::Trash, "\u{E74D}"),
            (L::Wrench, "\u{E946}"),
            (L::RotateCw, "\u{E72C}"),
            (L::RotateCcw, "\u{E80D}"),
            (L::Undo2, "\u{E7A7}"),
            (L::Redo2, "\u{E7A6}"),
        ] {
            assert_eq!(windows_theme_icon_glyph(icon), Some(glyph), "{}", icon.path());
        }
    }

    #[test]
    fn other_icons_keep_the_program_default() {
        use rf_ui::IconName as L;

        for icon in [
            L::Archive,
            L::ChartPie,
            L::Link,
            L::Search,
            L::Settings,
            L::SquareTerminal,
            L::Star,
        ] {
            assert_eq!(windows_theme_icon_glyph(icon), None, "{}", icon.path());
        }
    }

    #[test]
    fn windows_10_uses_mdl2_and_windows_11_uses_fluent_icons() {
        assert_eq!(super::windows_theme_font_for_build(19045), "Segoe MDL2 Assets");
        assert_eq!(super::windows_theme_font_for_build(22000), "Segoe Fluent Icons");
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    Folder,
    Image,
    Video,
    Audio,
    Archive,
    Code,
    Document,
    Spreadsheet,
    Pdf,
    Executable,
    Text,
    Other,
}

pub fn category(e: &Entry) -> Category {
    if e.is_dir() {
        return Category::Folder;
    }
    if part_of_archive(e).is_some() {
        return Category::Archive;
    }
    category_for_ext(&e.ext)
}

/// The extension of the split archive `e` is a part of (`x.zip.004`: "zip").
pub fn part_of_archive(e: &Entry) -> Option<&'static str> {
    if e.is_dir() || e.ext.len() < 3 || !e.ext.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    crate::archive_view::split_part(&e.name).map(|(ext, _)| ext)
}

/// The extension whose icon `e` shows: a split archive's part shows the archive's.
pub fn icon_ext(e: &Entry) -> &str {
    match part_of_archive(e) {
        Some(ext) => ext.rsplit('.').next().unwrap_or(ext),
        None => &e.ext,
    }
}

/// Every extension [`category_for_ext`] gives a kind (the same words, in the same order): what a search by kind asks for
/// (`search_kinds`). An extension added to the match below belongs here too; a test holds the two together one way.
pub const KNOWN_EXTS: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "bmp", "webp", "tif", "tiff", "ico", "heic", "heif", "avif", "svg", "psd", "psb", "pdd", "raw", "cr2", "cr3",
    "nef", "arw", "dng", "jfif", "exr", "jxl", "jxr", "wdp", "mp4", "mov", "mkv", "avi", "wmv", "webm", "m4v", "mpg", "mpeg",
    "flv", "mxf", "braw", "r3d", "m2ts", "mts", "3gp", "prproj", "aep", "drp", "mp3", "wav", "flac", "aac", "ogg", "m4a", "wma",
    "opus", "aiff", "aif", "mid", "zip", "7z", "rar", "tar", "gz", "tgz", "bz2", "xz", "zst", "cab", "iso", "img", "vhd",
    "vhdx", "rs", "c", "h", "cpp", "hpp", "cs", "js", "jsx", "ts", "tsx", "py", "go", "java", "kt", "swift", "rb", "php", "html",
    "htm", "css", "scss", "json", "toml", "yaml", "yml", "xml", "sh", "ps1", "bat", "cmd", "lua", "sql", "vue", "svelte",
    "dart", "zig", "mjs", "cjs", "ini", "cfg", "lock", "doc", "docx", "odt", "rtf", "udf", "pages", "ppt", "pptx", "key", "odp", "xls",
    "xlsx", "csv", "ods", "numbers", "pdf", "exe", "msi", "appx", "msix", "dll", "sys", "lnk", "url", "com", "scr", "txt", "md",
    "log", "nfo", "srt", "vtt",
];

pub fn category_for_ext(ext: &str) -> Category {
    use Category::*;
    match ext {
        "png" | "jpg" | "jpeg" | "gif" | "bmp" | "webp" | "tif" | "tiff" | "ico" | "heic" | "heif" | "avif"
        | "svg" | "psd" | "psb" | "pdd" | "raw" | "cr2" | "cr3" | "nef" | "arw" | "dng" | "jfif" | "exr"
        // (JPEG XL, JPEG XR: pictured by the shell when a codec for them is installed, as jxl-winthumb is: issue 179)
        | "jxl" | "jxr" | "wdp" => Image,
        // .ts is TypeScript far more often than an MPEG transport stream (issue 2237); Quick Look still probes the header for 0x47 sync bytes.
        "mp4" | "mov" | "mkv" | "avi" | "wmv" | "webm" | "m4v" | "mpg" | "mpeg" | "flv" | "mxf" | "braw"
        | "r3d" | "m2ts" | "mts" | "3gp" | "prproj" | "aep" | "drp" => Video,
        "mp3" | "wav" | "flac" | "aac" | "ogg" | "m4a" | "wma" | "opus" | "aiff" | "aif" | "mid" => Audio,
        "zip" | "7z" | "rar" | "tar" | "gz" | "tgz" | "bz2" | "xz" | "zst" | "cab" | "iso" | "img" | "vhd"
        | "vhdx" => Archive,
        "rs" | "c" | "h" | "cpp" | "hpp" | "cs" | "js" | "jsx" | "ts" | "tsx" | "py" | "go" | "java" | "kt"
        | "swift" | "rb" | "php" | "html" | "htm" | "css" | "scss" | "json" | "toml" | "yaml" | "yml"
        | "xml" | "sh" | "ps1" | "bat" | "cmd" | "lua" | "sql" | "vue" | "svelte" | "dart" | "zig" | "jsx_"
        | "mjs" | "cjs" | "ini" | "cfg" | "lock" => Code,
        // (udf: a UYAP document, the Turkish courts' own format)
        "doc" | "docx" | "odt" | "rtf" | "udf" | "pages" | "ppt" | "pptx" | "key" | "odp" => Document,
        "xls" | "xlsx" | "csv" | "ods" | "numbers" => Spreadsheet,
        "pdf" => Pdf,
        "exe" | "msi" | "appx" | "msix" | "dll" | "sys" | "lnk" | "url" | "com" | "scr" => Executable,
        "txt" | "md" | "log" | "nfo" | "srt" | "vtt" => Text,
        _ => Other,
    }
}

/// Files the shell can render a content thumbnail for: the types of our own list, and those of `may_have_thumbnail`.
pub fn has_thumbnail(e: &Entry) -> bool {
    has_sure_thumbnail(e) || may_have_thumbnail(e) || has_cloud_thumbnail(e)
}

/// A cloud placeholder (OneDrive "online-only" and the like) of a type that is pictured as a matter of course: it is shown with
/// the picture Windows keeps for it or its sync provider hands over, as File Explorer shows it, without the file being read
/// (issue 1745: such files only ever had their icon). See rf-win's `thumbs::Kind::Cloud`.
pub fn has_cloud_thumbnail(e: &Entry) -> bool {
    !e.is_dir() && e.is_cloud_placeholder() && matches!(category(e), Category::Image | Category::Video | Category::Pdf)
}

/// Online-only files of types that can have a thumbnail can have a picture already in Windows' cache. They must not go
/// through a decoder: that would download the original file just to draw its tile.
pub fn has_cached_thumbnail(e: &Entry) -> bool {
    cfg!(windows) && !e.is_dir() && e.is_cloud_placeholder() && (sure_thumbnail_type(e) || thumbnail_provider(e))
}

/// Files whose icon is their own picture: a program's logo, a shortcut's target icon, a `.url`'s site icon (`has_unique_icon`). Windows
/// draws it from the file itself, so there is no content thumbnail to ask for; its icon is what the list shows in its row, and the
/// preview pane shows that same picture instead of the type's glyph (issue 3290).
pub fn has_own_icon(e: &Entry) -> bool {
    !e.is_dir() && !e.is_cloud_placeholder() && rf_win::thumbs::has_unique_icon(&e.ext)
}

/// The types that are pictured as a matter of course: pictures, videos, PDFs and a few more.
pub fn has_sure_thumbnail(e: &Entry) -> bool {
    !e.is_dir() && !e.is_cloud_placeholder() && sure_thumbnail_type(e)
}

fn sure_thumbnail_type(e: &Entry) -> bool {
    matches!(category(e), Category::Image | Category::Video | Category::Pdf)
        || matches!(&*e.ext, "docx" | "pptx" | "xlsx" | "psd" | "psb" | "pdd" | "blend" | "3mf" | "stl" | "glb")
        || rf_win::design::is_design_ext(&e.ext)
}

/// Any other type a thumbnail provider is registered for with Windows: a sound file's cover, a font's sample, and whatever an
/// installed thumbnail extension draws (issue 307: SageThumbs 2K's types stayed icons). Such a file may or may not have a picture:
/// one that has none looks as it did before. Not programs and shortcuts: those keep their own icons (a shortcut's "thumbnail"
/// would be its target's).
pub fn may_have_thumbnail(e: &Entry) -> bool {
    !e.is_dir() && !e.is_cloud_placeholder() && !sure_thumbnail_type(e) && thumbnail_provider(e)
}

fn thumbnail_provider(e: &Entry) -> bool {
    category(e) != Category::Executable
        && (rf_win::thumbs::has_provider(&e.ext) || PACKAGED_PROVIDERS.contains(&&*e.ext))
}

/// Types whose thumbnail provider comes inside a packaged (MSIX) app: the registry the provider check reads does not name it, but
/// the shell finds and uses it (discussion 731: Affinity's files were pictured in File Explorer and stayed icons here). A Revit
/// family file is the same shape (issue 5540: .rvt and .rte were pictured and .rfa stayed an icon though the same provider draws
/// it in File Explorer). A file of such a type without the app installed only costs one question to the shell.
const PACKAGED_PROVIDERS: &[&str] = &["af", "afdesign", "afphoto", "afpub", "aftemplate", "rfa"];

pub fn icon_for(cat: Category) -> L {
    use Category::*;
    match cat {
        Folder => L::Folder,
        Image => L::FileImage,
        Video => L::FileVideoCamera,
        Audio => L::FileMusic,
        Archive => L::FileArchive,
        Code => L::FileCode,
        Document => L::FileText,
        Spreadsheet => L::FileSpreadsheet,
        Pdf => L::FileText,
        Executable => L::AppWindow,
        Text => L::FileText,
        Other => L::File,
    }
}

pub fn type_label(e: &Entry) -> String {
    match part_of_archive(e) {
        Some(ext) => part_label(ext),
        None => type_label_of(e.is_dir(), &e.ext),
    }
}

/// The type of a part of a split archive with the extension `ext` ("ZIP archive part").
pub fn part_label(ext: &str) -> String {
    format!("{} {}", ext.to_uppercase(), t!("arşiv parçası"))
}

#[cfg(windows)]
fn type_name_cache() -> &'static std::sync::Mutex<std::collections::HashMap<String, Option<String>>> {
    static CACHE: std::sync::OnceLock<std::sync::Mutex<std::collections::HashMap<String, Option<String>>>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// Collects unique lower-case non-empty file extensions from `entries` without allocating per file.
#[cfg(any(windows, test))]
pub fn unique_exts_for_warming(entries: &[Entry]) -> Vec<String> {
    let mut raw_seen = std::collections::HashSet::new();
    let mut lower_seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for e in entries {
        if e.is_dir() || e.ext.is_empty() || !raw_seen.insert(e.ext.as_ref()) {
            continue;
        }
        let key = e.ext.as_ref().to_ascii_lowercase();
        if lower_seen.insert(key.clone()) {
            out.push(key);
        }
    }
    out
}

/// Resolves Windows shell file-type display names for `entries` on a worker thread (never on the UI
/// thread) and caches them by lower-case extension. Returns `true` if any new name was resolved.
#[cfg(windows)]
pub fn warm_type_names_for_entries(entries: &[Entry]) -> bool {
    if !crate::settings::windows_file_explorer_theme() {
        return false;
    }
    warm_type_names(unique_exts_for_warming(entries))
}

#[cfg(not(windows))]
pub fn warm_type_names_for_entries(_entries: &[Entry]) -> bool {
    false
}

/// Resolves Windows shell file-type display names for `exts` on a worker thread (never on the UI
/// thread) and caches them by lower-case extension. Returns `true` if any new name was resolved.
#[cfg(windows)]
pub fn warm_type_names(exts: Vec<String>) -> bool {
    if !crate::settings::windows_file_explorer_theme() {
        return false;
    }
    // Deduplicate with a HashSet before acquiring the shared cache mutex (H2).
    let mut unique = std::collections::HashSet::with_capacity(exts.len().min(64));
    for ext in exts {
        if !ext.is_empty() {
            unique.insert(ext.to_ascii_lowercase());
        }
    }
    if unique.is_empty() {
        return false;
    }
    let missing: Vec<String> = {
        let cache = type_name_cache().lock().unwrap_or_else(|e| e.into_inner());
        unique.into_iter().filter(|key| !cache.contains_key(key)).collect()
    };
    if missing.is_empty() {
        return false;
    }
    let resolved: Vec<(String, Option<String>)> = missing
        .into_iter()
        .map(|ext| {
            let name = rf_win::fileinfo::type_name_for_ext(&ext);
            (ext, name)
        })
        .collect();
    let mut changed = false;
    let mut cache = type_name_cache().lock().unwrap_or_else(|e| e.into_inner());
    for (ext, name) in resolved {
        // Only cache resolved names so temporary lookup failures can retry on the next pass (M2).
        if let Some(name) = name {
            if cache.insert(ext, Some(name)).is_none() {
                changed = true;
            }
        }
    }
    changed
}

/// Drops cached Windows shell file-type names so association changes (or F5) re-query Windows (M2).
pub fn clear_type_name_cache() {
    #[cfg(windows)]
    if let Ok(mut cache) = type_name_cache().lock() {
        cache.clear();
    }
}

#[cfg(not(windows))]
pub fn warm_type_names(_exts: Vec<String>) -> bool {
    false
}

fn type_label_with_lookup(dir: bool, ext: &str, use_shell: bool, lookup: impl FnOnce(&str) -> Option<String>) -> String {
    if dir {
        return t!("Dosya klasörü").into();
    }
    if use_shell && !ext.is_empty() {
        if let Some(name) = lookup(ext) {
            return name;
        }
    }
    match ext {
        "" => t!("Dosya").into(),
        "exe" => t!("Uygulama").into(),
        "lnk" => t!("Kısayol").into(),
        "txt" => t!("Metin Belgesi").into(),
        "pdf" => t!("PDF Belgesi").into(),
        "zip" => t!("Sıkıştırılmış (zip) klasör").into(),
        ext => format!("{} {}", ext.to_uppercase(), t!("Dosyası")),
    }
}

/// [`type_label`] for a folder or for a file's extension (lower case, no dot).
/// In the Windows 11 look on Windows, returns the shell's registered type name (e.g. `"Adobe Acrobat Document"`)
/// once cached by [`warm_type_names`], falling back to the built-in label until resolved.
/// In the macOS look, always returns the built-in label.
pub fn type_label_of(dir: bool, ext: &str) -> String {
    #[cfg(windows)]
    let use_shell = crate::settings::windows_file_explorer_theme();
    #[cfg(not(windows))]
    let use_shell = false;
    type_label_with_lookup(dir, ext, use_shell, |ext| {
        #[cfg(windows)]
        {
            let key = ext.to_ascii_lowercase();
            let hit = type_name_cache().lock().unwrap_or_else(|e| e.into_inner()).get(&key).cloned();
            return hit.flatten();
        }
        #[cfg(not(windows))]
        {
            let _ = ext;
            None
        }
    })
}

#[cfg(test)]
mod category_tests {
    use super::{Category, category_for_ext};

    #[test]
    fn only_rows_showing_a_symbol_need_a_category() {
        use super::{PlaceholderIconsPref as P, RowIcons};

        for (windows, folder, file) in [
            (P::Off, Some(Category::Folder), Some(Category::Video)),
            (P::Folders, None, Some(Category::Video)),
            (P::Files, Some(Category::Folder), None),
            (P::All, None, None),
        ] {
            let rows = RowIcons { previews: true, windows, dark: false, side: gpui::px(16.), finder: false };
            assert_eq!(rows.fallback(true, || folder.expect("unexpected folder lookup")), folder);
            assert_eq!(rows.fallback(false, || file.expect("unexpected file probe")), file);
        }
    }

    #[test]
    fn a_revit_family_file_may_have_a_thumbnail() {
        use super::may_have_thumbnail;
        use rf_core::EntryKind;

        let family = rf_core::Entry::new("chair.rfa", EntryKind::File, 1, 0, 0, 0);
        assert!(may_have_thumbnail(&family));
        let plain = rf_core::Entry::new("chair.rustyfilesnosuchtype", EntryKind::File, 1, 0, 0, 0);
        assert!(!may_have_thumbnail(&plain));
    }

    #[test]
    #[cfg(windows)]
    fn online_only_supported_types_use_cached_thumbnail_instead_of_data_decode() {
        use rf_core::entry::{Entry, EntryKind, attrs};
        let photo = Entry::new("camera.jpg", EntryKind::File, 100, 0, 0, attrs::RECALL_ON_DATA_ACCESS);
        assert!(super::has_cached_thumbnail(&photo));
        assert!(!super::has_sure_thumbnail(&photo));
        for name in ["movie.mp4", "document.pdf", "letter.docx", "table.xlsx", "slides.pptx"] {
            let placeholder = Entry::new(name, EntryKind::File, 100, 0, 0, attrs::RECALL_ON_DATA_ACCESS);
            assert!(super::has_cached_thumbnail(&placeholder), "{name}");
            assert!(!super::has_sure_thumbnail(&placeholder));
        }
        let program = Entry::new("program.exe", EntryKind::File, 100, 0, 0, attrs::OFFLINE);
        assert!(!super::has_cached_thumbnail(&program));
        let local = Entry::new("camera.jpg", EntryKind::File, 100, 0, 0, 0);
        assert!(!super::has_cached_thumbnail(&local));
        assert!(super::has_sure_thumbnail(&local));
        let folder = Entry::new("photos", EntryKind::Dir, 0, 0, 0, attrs::OFFLINE);
        assert!(!super::has_cached_thumbnail(&folder));
    }

    #[test]
    fn ts_is_code_by_extension() {
        assert_eq!(category_for_ext("ts"), Category::Code);
        assert_eq!(category_for_ext("m2ts"), Category::Video);
    }

    #[test]
    fn macos_look_keeps_builtin_type_labels_and_windows_look_uses_shell_names() {
        let lookup = |ext: &str| (ext == "txt").then(|| "Windows Text Document".to_string());
        assert_eq!(super::type_label_with_lookup(false, "txt", false, lookup), crate::t!("Metin Belgesi"));
        assert_eq!(super::type_label_with_lookup(false, "txt", true, lookup), "Windows Text Document");
        assert_eq!(super::type_label_with_lookup(false, "xyz", true, lookup), format!("XYZ {}", crate::t!("Dosyası")));
    }

    #[test]
    fn deduplicates_fifty_thousand_entries_quickly() {
        use rf_core::{Entry, EntryKind};
        let exts = ["txt", "TXT", "pdf", "png", "rs", "toml", "json", "zip", "docx", "xlsx"];
        let entries: Vec<Entry> = (0..50_000)
            .map(|i| Entry::new(&format!("file_{i}.{}", exts[i % exts.len()]), EntryKind::File, 1, 0, 0, 0))
            .collect();
        let start = std::time::Instant::now();
        let unique = super::unique_exts_for_warming(&entries);
        let elapsed = start.elapsed();
        eprintln!("unique_exts_for_warming(50_000) took {elapsed:?} -> {} exts", unique.len());
        assert_eq!(unique.len(), 9, "TXT and txt collapse into one lower-case key");
        assert!(elapsed.as_secs() < 2, "took too long: {elapsed:?}");
    }
}
