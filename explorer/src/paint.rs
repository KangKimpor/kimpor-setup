//! Direct2D + DirectWrite painting for all surfaces of Kimpor's Explorer:
//! titlebar tabs, navigation bar & breadcrumbs, command bar, navigation pane,
//! all 8 file view modes, Home, This PC, right Preview/Details pane, rubber band, and status bar.

use crate::icons::{IconKey, PreviewContent};
use crate::layout::{
    column_header_rects, compute_visible_items, grid_params, home_layout_rects, scrollbar_thumb,
    this_pc_drive_rects, CmdButton, WindowLayout,
};
use crate::model::{
    format_bytes_exact, format_filetime, format_size, DriveKind, FileEntry, Location, NavItem,
    RightPane, SortOrder, ViewMode,
};
use crate::pins::Pin;
use crate::render::{rect, Renderer, TextAlign, TextWeight};
use crate::sort::DisplayItem;
use crate::tab::Tab;
use crate::theme::Theme;
use std::collections::HashSet;
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_RECT_F};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HoverTarget {
    None,
    Tab(usize),
    TabClose(usize),
    NewTab,
    BtnMin,
    BtnMax,
    BtnClose,
    NavBack,
    NavForward,
    NavUp,
    NavRefresh,
    Breadcrumb(usize),
    SearchClear,
    Cmd(usize),
    NavItem(usize),
    ColHeader(usize),
    FileItem(usize),
    HomePin(usize),
    HomeRecent(usize),
    DriveTile(usize),
    PortableDevice(usize),
    StatusDetails,
    StatusLarge,
    Scrollbar,
}

pub struct PaintContext<'a> {
    pub theme: Theme,
    pub layout: &'a WindowLayout,
    pub tabs: &'a [Tab],
    pub active_tab: usize,
    pub maximized: bool,
    pub hover: &'a HoverTarget,
    pub nav_items: &'a [NavItem],
    pub nav_scroll: f32,
    pub breadcrumb_rects: &'a [D2D_RECT_F],
    pub address_editing: bool,
    pub search_editing: bool,
    pub search_text: &'a str,
    pub renaming_key: Option<&'a str>,
    pub show_extensions: bool,
    pub cut_paths: &'a HashSet<String>,
    pub rubber_band: Option<D2D_RECT_F>,
    pub drop_highlight_nav: Option<usize>,
    pub drop_highlight_item: Option<usize>,
    pub drop_highlight_content: bool,
    pub pins: &'a [Pin],
    pub preview_content: Option<&'a PreviewContent>,
    pub preview_scroll: f32,
    pub icon_requests: &'a mut Vec<(IconKey, String, bool)>,
}

pub fn paint_window(r: &mut Renderer, ctx: &mut PaintContext<'_>) {
    let t = ctx.theme;
    let l = ctx.layout;

    r.begin_draw();

    // Clear titlebar to transparent when hardware Mica Alt is active, otherwise matching flat Mica.
    if r.transparent_backdrop {
        r.clear(D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 });
    } else {
        r.clear(t.mica_fallback);
    }

    paint_title_bar(r, ctx);
    paint_nav_bar(r, ctx);
    paint_command_bar(r, ctx);
    paint_nav_pane(r, ctx);
    paint_main_content(r, ctx);
    if l.right_pane.right > l.right_pane.left {
        paint_right_pane(r, ctx);
    }
    paint_status_bar(r, ctx);

    // Subtle divider lines between chrome strips & panes
    r.draw_line(0.0, l.cmd_bar.top, l.width, l.cmd_bar.top, t.border_subtle, 1.0);
    r.draw_line(0.0, l.cmd_bar.bottom, l.width, l.cmd_bar.bottom, t.border, 1.0);
    r.draw_line(l.nav_pane.right, l.nav_pane.top, l.nav_pane.right, l.nav_pane.bottom, t.border, 1.0);
    if l.right_pane.right > l.right_pane.left {
        r.draw_line(
            l.right_pane.left,
            l.right_pane.top,
            l.right_pane.left,
            l.right_pane.bottom,
            t.border,
            1.0,
        );
    }
    r.draw_line(0.0, l.status_bar.top, l.width, l.status_bar.top, t.border, 1.0);

    r.end_draw();
}

fn paint_title_bar(r: &mut Renderer, ctx: &PaintContext<'_>) {
    let t = ctx.theme;
    let l = ctx.layout;

    // Subtle Mica-tinted titlebar wash so DWM's native caption glyphs don't ghost behind ours.
    let bar_tint = if t.dark {
        D2D1_COLOR_F { r: 24.0 / 255.0, g: 24.0 / 255.0, b: 24.0 / 255.0, a: 0.92 }
    } else {
        D2D1_COLOR_F { r: 234.0 / 255.0, g: 238.0 / 255.0, b: 244.0 / 255.0, a: 0.92 }
    };
    r.fill_rect(rect(0.0, 0.0, l.width, crate::layout::TITLE_BAR_H), bar_tint);

    // Tabs
    for tr in &l.tabs {
        let active = tr.index == ctx.active_tab;
        let hovered = matches!(ctx.hover, HoverTarget::Tab(i) | HoverTarget::TabClose(i) if *i == tr.index);
        if active {
            r.fill_top_rounded_rect(tr.rect, 8.0, t.tab_active_bg);
        } else if hovered {
            r.fill_top_rounded_rect(tr.rect, 8.0, t.tab_hover_bg);
        }

        if let Some(tab) = ctx.tabs.get(tr.index) {
            let glyph = location_glyph(&tab.location);
            let icon_col = if active { t.accent } else { t.text_secondary };
            r.draw_glyph(glyph, rect(tr.rect.left + 10.0, tr.rect.top + 2.0, 18.0, 30.0), 14.0, icon_col);

            let title_r = rect(
                tr.rect.left + 32.0,
                tr.rect.top + 1.0,
                (tr.close_rect.left - tr.rect.left - 36.0).max(16.0),
                32.0,
            );
            r.draw_text(
                &tab.title(),
                title_r,
                12.5,
                if active { TextWeight::SemiBold } else { TextWeight::Normal },
                if active { t.text_primary } else { t.text_secondary },
                TextAlign::Left,
                false,
                true,
            );

            // Close tab X
            if active || hovered {
                if *ctx.hover == HoverTarget::TabClose(tr.index) {
                    r.fill_rounded_rect(tr.close_rect, 4.0, t.item_hover);
                }
                r.draw_glyph('\u{E711}', tr.close_rect, 9.5, t.text_secondary);
            }
        }
    }

    // New tab `+` button
    if *ctx.hover == HoverTarget::NewTab {
        r.fill_rounded_rect(l.new_tab_btn, 5.0, t.tab_hover_bg);
    }
    r.draw_glyph('\u{E710}', l.new_tab_btn, 12.0, t.text_primary);

    // Window caption buttons (Min, Max/Restore, Close)
    if *ctx.hover == HoverTarget::BtnMin {
        r.fill_rect(l.btn_min, t.tab_hover_bg);
    }
    r.draw_glyph('\u{E921}', l.btn_min, 10.5, t.text_primary);

    if *ctx.hover == HoverTarget::BtnMax {
        r.fill_rect(l.btn_max, t.tab_hover_bg);
    }
    let max_glyph = if ctx.maximized { '\u{E923}' } else { '\u{E922}' };
    r.draw_glyph(max_glyph, l.btn_max, 10.5, t.text_primary);

    let close_hover = *ctx.hover == HoverTarget::BtnClose;
    if close_hover {
        r.fill_rect(l.btn_close, t.close_hover);
    }
    let close_col = if close_hover {
        D2D1_COLOR_F { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }
    } else {
        t.text_primary
    };
    r.draw_glyph('\u{E8BB}', l.btn_close, 10.5, close_col);
}

fn paint_nav_bar(r: &mut Renderer, ctx: &PaintContext<'_>) {
    let t = ctx.theme;
    let l = ctx.layout;
    let tab = &ctx.tabs[ctx.active_tab];

    r.fill_rect(l.nav_bar, t.nav_bar_bg);

    let draw_nav_btn = |btn_r: D2D_RECT_F, glyph: char, enabled: bool, hovered: bool| {
        if hovered && enabled {
            r.fill_rounded_rect(btn_r, 5.0, t.item_hover);
        }
        let col = if enabled { t.text_primary } else { t.text_disabled };
        r.draw_glyph(glyph, btn_r, 13.5, col);
    };

    draw_nav_btn(l.btn_back, '\u{E72B}', tab.history.can_back(), *ctx.hover == HoverTarget::NavBack);
    draw_nav_btn(l.btn_forward, '\u{E72A}', tab.history.can_forward(), *ctx.hover == HoverTarget::NavForward);
    draw_nav_btn(l.btn_up, '\u{E74A}', tab.location.parent().is_some(), *ctx.hover == HoverTarget::NavUp);
    draw_nav_btn(l.btn_refresh, '\u{E72C}', true, *ctx.hover == HoverTarget::NavRefresh);

    // Address bar pill
    r.fill_rounded_rect(l.address_bar, t.input_radius(), t.input_bg);
    r.stroke_rounded_rect(
        l.address_bar,
        t.input_radius(),
        if ctx.address_editing { t.accent } else { t.input_border },
        if ctx.address_editing { 1.5 } else { 1.0 },
    );

    if !ctx.address_editing {
        r.push_clip(l.address_bar);
        let loc_glyph = location_glyph(&tab.location);
        r.draw_glyph(
            loc_glyph,
            rect(l.address_bar.left + 8.0, l.address_bar.top, 20.0, 32.0),
            13.5,
            t.accent,
        );

        for (i, crumb) in tab.breadcrumbs.iter().enumerate() {
            let Some(&cr) = ctx.breadcrumb_rects.get(i) else { continue };
            if i > 0 {
                r.draw_glyph(
                    '\u{E76C}',
                    rect(cr.left - 14.0, l.address_bar.top, 14.0, 32.0),
                    9.0,
                    t.text_secondary,
                );
            }
            if *ctx.hover == HoverTarget::Breadcrumb(i) {
                r.fill_rounded_rect(cr, 4.0, t.item_hover);
            }
            let is_last = i + 1 == tab.breadcrumbs.len();
            r.draw_text(
                &crumb.label,
                rect(cr.left + 6.0, cr.top, (cr.right - cr.left - 12.0).max(8.0), cr.bottom - cr.top),
                12.5,
                if is_last { TextWeight::SemiBold } else { TextWeight::Normal },
                if is_last { t.text_primary } else { t.text_secondary },
                TextAlign::Left,
                false,
                true,
            );
        }
        r.pop_clip();
    }

    // Search bar pill
    r.fill_rounded_rect(l.search_bar, t.input_radius(), t.input_bg);
    r.stroke_rounded_rect(
        l.search_bar,
        t.input_radius(),
        if ctx.search_editing { t.accent } else { t.input_border },
        if ctx.search_editing { 1.5 } else { 1.0 },
    );
    r.draw_glyph(
        '\u{E721}',
        rect(l.search_bar.left + 8.0, l.search_bar.top, 20.0, 32.0),
        12.5,
        t.text_secondary,
    );
    if !ctx.search_editing {
        let placeholder = if ctx.search_text.is_empty() {
            format!("Search {}", tab.location.title())
        } else {
            ctx.search_text.to_string()
        };
        let col = if ctx.search_text.is_empty() { t.text_secondary } else { t.text_primary };
        r.draw_text(
            &placeholder,
            rect(l.search_bar.left + 30.0, l.search_bar.top, l.search_bar.right - l.search_bar.left - 56.0, 32.0),
            12.5,
            TextWeight::Normal,
            col,
            TextAlign::Left,
            false,
            true,
        );
    }
    if !ctx.search_text.is_empty() || tab.searching {
        if *ctx.hover == HoverTarget::SearchClear {
            r.fill_rounded_rect(l.search_clear_btn, 4.0, t.item_hover);
        }
        r.draw_glyph('\u{E711}', l.search_clear_btn, 10.0, t.text_secondary);
    }
}

fn paint_command_bar(r: &mut Renderer, ctx: &PaintContext<'_>) {
    let t = ctx.theme;
    let l = ctx.layout;
    r.fill_rect(l.cmd_bar, t.command_bar_bg);

    for (idx, btn) in l.cmd_buttons.iter().enumerate() {
        let hovered = *ctx.hover == HoverTarget::Cmd(idx);
        draw_cmd_button(r, btn, t, hovered);
    }
}

fn draw_cmd_button(r: &Renderer, btn: &CmdButton, t: Theme, hovered: bool) {
    let br = btn.rect;
    if btn.active {
        r.fill_rounded_rect(br, t.row_radius(), t.accent_soft);
        r.stroke_rounded_rect(br, t.row_radius(), t.accent_border, 1.0);
    } else if hovered && btn.enabled {
        r.fill_rounded_rect(br, t.row_radius(), t.item_hover);
    } else if btn.primary && btn.enabled {
        r.fill_rounded_rect(br, t.row_radius(), t.card_bg);
        r.stroke_rounded_rect(br, t.row_radius(), t.border, 1.0);
    }

    let fg = if !btn.enabled {
        t.text_disabled
    } else if btn.primary || btn.active {
        t.accent
    } else {
        t.text_primary
    };
    let text_fg = if !btn.enabled { t.text_disabled } else { t.text_primary };

    if btn.label.is_empty() {
        r.draw_glyph(btn.glyph, br, 15.0, fg);
    } else {
        let gx = br.left + 8.0;
        r.draw_glyph(btn.glyph, rect(gx, br.top, 18.0, br.bottom - br.top), 14.5, fg);
        let chev_w = if btn.has_chevron { 16.0 } else { 4.0 };
        r.draw_text(
            btn.label,
            rect(gx + 22.0, br.top, (br.right - (gx + 22.0) - chev_w).max(12.0), br.bottom - br.top),
            12.5,
            TextWeight::Normal,
            text_fg,
            TextAlign::Left,
            false,
            true,
        );
        if btn.has_chevron {
            r.draw_glyph(
                '\u{E70D}',
                rect(br.right - 18.0, br.top, 14.0, br.bottom - br.top),
                9.0,
                if btn.enabled { t.text_secondary } else { t.text_disabled },
            );
        }
    }
}

fn paint_nav_pane(r: &mut Renderer, ctx: &mut PaintContext<'_>) {
    let t = ctx.theme;
    let l = ctx.layout;
    let active_loc = &ctx.tabs[ctx.active_tab].location;

    if t.glass() {
        r.fill_rounded_rect(
            rect(l.nav_pane.left + 4.0, l.nav_pane.top + 3.0, (l.nav_pane.right - l.nav_pane.left - 8.0).max(0.0),
                (l.nav_pane.bottom - l.nav_pane.top - 6.0).max(0.0)),
            t.input_radius(), t.nav_pane_bg,
        );
    } else {
        r.fill_rect(l.nav_pane, t.nav_pane_bg);
    }
    r.push_clip(l.nav_pane);

    let mut y = l.nav_pane.top + 8.0 - ctx.nav_scroll;
    let items = ctx.nav_items;
    for (idx, item) in items.iter().enumerate() {
        if item.is_separator {
            let sy = y + 6.0;
            r.draw_line(l.nav_pane.left + 12.0, sy, l.nav_pane.right - 12.0, sy, t.border, 1.0);
            y += 12.0;
            continue;
        }
        let inset = t.nav_inset();
        let row = rect(l.nav_pane.left + inset, y, (l.nav_pane.right - l.nav_pane.left - 2.0 * inset).max(40.0), t.nav_row_height() - 2.0);
        if row.bottom >= l.nav_pane.top && row.top <= l.nav_pane.bottom {
            let selected = !item.opens_dock_settings && &item.location == active_loc;
            let hovered = *ctx.hover == HoverTarget::NavItem(idx);
            let drop_hl = ctx.drop_highlight_nav == Some(idx);

            if drop_hl {
                r.fill_rounded_rect(row, t.row_radius(), t.accent_soft);
                r.stroke_rounded_rect(row, t.row_radius(), t.accent, 1.5);
            } else if selected {
                r.fill_rounded_rect(row, t.row_radius(), t.item_selected);
                if !t.glass() {
                    r.fill_rounded_rect(rect(row.left, row.top + 7.0, 3.0, row.bottom - row.top - 14.0), 1.5, t.accent);
                }
            } else if hovered {
                r.fill_rounded_rect(row, t.row_radius(), t.item_hover);
            }

            let indent_x = row.left + 8.0 + item.indent as f32 * 16.0;
            if item.expandable {
                let chev = if item.expanded { '\u{E70D}' } else { '\u{E76C}' };
                r.draw_glyph(chev, rect(indent_x - 2.0, row.top, 14.0, row.bottom - row.top), 8.5, t.text_secondary);
            }
            let icon_x = indent_x + 14.0;
            let drawn = item.icon.as_ref().is_some_and(|name| {
                let key = IconKey { id: name.clone(), size: 32, thumbnail: false };
                let top = row.top + (row.bottom - row.top - 16.0) / 2.0;
                let drawn = r.draw_bitmap(&key, rect(icon_x + 2.0, top, 16.0, 16.0), 1.0);
                if !drawn {
                    ctx.icon_requests.push((key, name.clone(), true));
                }
                drawn
            });
            if !drawn {
                r.draw_glyph(
                    item.icon_glyph,
                    rect(icon_x, row.top, 20.0, row.bottom - row.top),
                    14.5,
                    if selected { t.accent } else { t.text_primary },
                );
            }
            let pin_w = if item.is_pinned { 18.0 } else { 4.0 };
            r.draw_text(
                &item.label,
                rect(icon_x + 24.0, row.top, (row.right - (icon_x + 24.0) - pin_w).max(16.0), row.bottom - row.top),
                12.5,
                if selected { TextWeight::SemiBold } else { TextWeight::Normal },
                t.text_primary,
                TextAlign::Left,
                false,
                true,
            );
            if item.is_pinned {
                r.draw_glyph('\u{E718}', rect(row.right - 20.0, row.top, 16.0, row.bottom - row.top), 10.0, t.text_secondary);
            }
        }
        y += t.nav_row_height();
    }

    r.pop_clip();
}

fn paint_main_content(r: &mut Renderer, ctx: &mut PaintContext<'_>) {
    let t = ctx.theme;
    let l = ctx.layout;
    let tab = &ctx.tabs[ctx.active_tab];

    // Full content background (including header & scrollbar track)
    let full_content = rect(
        l.nav_pane.right,
        l.nav_pane.top,
        (l.right_pane.left - l.nav_pane.right).max(0.0),
        l.nav_pane.bottom - l.nav_pane.top,
    );
    r.fill_rect(full_content, t.content_bg);

    if ctx.drop_highlight_content {
        r.stroke_rect(
            rect(full_content.left + 2.0, full_content.top + 2.0, full_content.right - full_content.left - 4.0, full_content.bottom - full_content.top - 4.0),
            t.accent,
            2.0,
        );
    }

    // Column headers (when Details view on normal folder / Recycle Bin / Search)
    if l.col_header_bar.bottom > l.col_header_bar.top {
        paint_column_headers(r, ctx);
    }

    // Special views vs standard file list
    let total_h = if !tab.searching && tab.location == Location::Home {
        paint_home_view(r, ctx)
    } else if !tab.searching && tab.location == Location::ThisPc {
        paint_this_pc_view(r, ctx)
    } else {
        paint_file_list(r, ctx)
    };

    // Scrollbar
    if let Some(thumb) = scrollbar_thumb(l.scrollbar_track, total_h, tab.scroll_y) {
        let col = if *ctx.hover == HoverTarget::Scrollbar {
            t.scrollbar_thumb_hover
        } else {
            t.scrollbar_thumb
        };
        r.fill_rounded_rect(thumb, 3.0, col);
    }
}

fn paint_column_headers(r: &Renderer, ctx: &PaintContext<'_>) {
    let t = ctx.theme;
    let l = ctx.layout;
    let tab = &ctx.tabs[ctx.active_tab];
    let is_recycle = tab.location == Location::RecycleBin;

    r.push_clip(l.col_header_bar);
    let headers = column_header_rects(l.col_header_bar, &tab.columns);
    for (i, (hr, _)) in headers.iter().enumerate() {
        let col_def = &tab.columns[i];
        if *ctx.hover == HoverTarget::ColHeader(i) {
            r.fill_rect(*hr, t.item_hover);
        }
        let label = if is_recycle && i == 1 {
            "Date deleted"
        } else if is_recycle && i == 2 {
            "Original location"
        } else {
            col_def.label
        };
        let text_r = rect(hr.left + 8.0, hr.top, (hr.right - hr.left - 22.0).max(8.0), hr.bottom - hr.top);
        r.draw_text(
            label,
            text_r,
            12.0,
            TextWeight::SemiBold,
            t.text_secondary,
            if col_def.align_right { TextAlign::Right } else { TextAlign::Left },
            false,
            true,
        );
        if tab.sort_col == col_def.kind {
            let arrow = match tab.sort_order {
                SortOrder::Ascending => '\u{E70E}',
                SortOrder::Descending => '\u{E70D}',
            };
            r.draw_glyph(arrow, rect(hr.right - 18.0, hr.top, 14.0, hr.bottom - hr.top), 9.0, t.accent);
        }
        r.draw_line(hr.right, hr.top + 6.0, hr.right, hr.bottom - 6.0, t.border, 1.0);
    }
    r.draw_line(
        l.col_header_bar.left,
        l.col_header_bar.bottom - 0.5,
        l.col_header_bar.right,
        l.col_header_bar.bottom - 0.5,
        t.border,
        1.0,
    );
    r.pop_clip();
}

fn paint_home_view(r: &mut Renderer, ctx: &mut PaintContext<'_>) -> f32 {
    let t = ctx.theme;
    let vp = ctx.layout.content_viewport;
    let tab = &ctx.tabs[ctx.active_tab];
    let (pin_rects, recent_hdr_doc_y, recent_rects, total_h) = home_layout_rects(
        vp,
        ctx.pins.len(),
        tab.recent_items.len(),
        tab.scroll_y,
    );

    r.push_clip(vp);

    // Quick access header
    let pin_hdr_y = vp.top + 10.0 - tab.scroll_y;
    r.draw_text(
        "Quick access",
        rect(vp.left + 16.0, pin_hdr_y, vp.right - vp.left - 32.0, 26.0),
        14.0,
        TextWeight::SemiBold,
        t.text_primary,
        TextAlign::Left,
        false,
        true,
    );

    // Pinned folder cards
    for (i, pin) in ctx.pins.iter().enumerate() {
        let Some(&cr) = pin_rects.get(i) else { continue };
        if cr.bottom < vp.top || cr.top > vp.bottom {
            continue;
        }
        let hovered = *ctx.hover == HoverTarget::HomePin(i);
        r.fill_rounded_rect(cr, 6.0, if hovered { t.card_hover_bg } else { t.card_bg });
        r.stroke_rounded_rect(cr, 6.0, t.border_subtle, 1.0);

        let key_str = pin.path.clone();
        let icon_box = rect(cr.left + 10.0, cr.top + 10.0, 36.0, 36.0);
        let ik = IconKey { id: key_str.clone(), size: 32, thumbnail: false };
        if !r.draw_bitmap(&ik, icon_box, 1.0) {
            ctx.icon_requests.push((ik, key_str.clone(), true));
            r.draw_glyph('\u{E8B7}', icon_box, 22.0, t.accent);
        }

        r.draw_text(
            &pin.name,
            rect(cr.left + 54.0, cr.top + 10.0, cr.right - cr.left - 64.0, 19.0),
            13.0,
            TextWeight::SemiBold,
            t.text_primary,
            TextAlign::Left,
            false,
            true,
        );
        // A virtual folder has no path worth reading.
        let place = pin.folder().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
        r.draw_text(
            &place,
            rect(cr.left + 54.0, cr.top + 29.0, cr.right - cr.left - 64.0, 17.0),
            11.0,
            TextWeight::Normal,
            t.text_secondary,
            TextAlign::Left,
            false,
            true,
        );
    }

    // Recent header
    let recent_hdr_y = vp.top + recent_hdr_doc_y - tab.scroll_y;
    r.draw_text(
        "Recent",
        rect(vp.left + 16.0, recent_hdr_y, vp.right - vp.left - 32.0, 26.0),
        14.0,
        TextWeight::SemiBold,
        t.text_primary,
        TextAlign::Left,
        false,
        true,
    );

    if tab.recent_items.is_empty() && !tab.loading {
        r.draw_text(
            "No recent items found.",
            rect(vp.left + 16.0, recent_hdr_y + 34.0, 300.0, 24.0),
            12.5,
            TextWeight::Normal,
            t.text_secondary,
            TextAlign::Left,
            false,
            true,
        );
    }

    for (i, item) in tab.recent_items.iter().enumerate() {
        let Some(&rr) = recent_rects.get(i) else { continue };
        if rr.bottom < vp.top || rr.top > vp.bottom {
            continue;
        }
        let selected = tab.selection.is_selected(i);
        let hovered = *ctx.hover == HoverTarget::HomeRecent(i);
        if selected {
            r.fill_rounded_rect(rr, t.row_radius(), if hovered { t.item_selected_hover } else { t.item_selected });
        } else if hovered {
            r.fill_rounded_rect(rr, t.row_radius(), t.item_hover);
        }

        let icon_box = rect(rr.left + 8.0, rr.top + 6.0, 18.0, 18.0);
        let ik = IconKey { id: item.key.clone(), size: 16, thumbnail: false };
        if !r.draw_bitmap(&ik, icon_box, 1.0) {
            let shell_name = if item.parsing_name.is_empty() {
                item.key.clone()
            } else {
                item.parsing_name.clone()
            };
            ctx.icon_requests.push((ik, shell_name, item.is_dir));
            r.draw_glyph(if item.is_dir { '\u{E8B7}' } else { '\u{E8A5}' }, icon_box, 14.0, t.text_secondary);
        }

        let name_w = ((rr.right - rr.left) * 0.45).max(120.0);
        r.draw_text(
            item.display_name(ctx.show_extensions),
            rect(rr.left + 34.0, rr.top, name_w, rr.bottom - rr.top),
            12.5,
            TextWeight::Normal,
            t.text_primary,
            TextAlign::Left,
            false,
            true,
        );
        r.draw_text(
            &item.original_location,
            rect(rr.left + 42.0 + name_w, rr.top, (rr.right - (rr.left + 50.0 + name_w)).max(40.0), rr.bottom - rr.top),
            11.5,
            TextWeight::Normal,
            t.text_secondary,
            TextAlign::Left,
            false,
            true,
        );
    }

    r.pop_clip();
    total_h
}

fn paint_this_pc_view(r: &mut Renderer, ctx: &mut PaintContext<'_>) -> f32 {
    let t = ctx.theme;
    let vp = ctx.layout.content_viewport;
    let tab = &ctx.tabs[ctx.active_tab];
    let (drive_rects, mut total_h) = this_pc_drive_rects(vp, tab.drives.len(), tab.scroll_y);

    r.push_clip(vp);

    let hdr_y = vp.top + 8.0 - tab.scroll_y;
    r.draw_text(
        &format!("Devices and drives ({})", tab.drives.len()),
        rect(vp.left + 16.0, hdr_y, vp.right - vp.left - 32.0, 26.0),
        14.0,
        TextWeight::SemiBold,
        t.text_primary,
        TextAlign::Left,
        false,
        true,
    );

    for (i, d) in tab.drives.iter().enumerate() {
        let Some(&dr) = drive_rects.get(i) else { continue };
        if dr.bottom < vp.top || dr.top > vp.bottom {
            continue;
        }
        let hovered = *ctx.hover == HoverTarget::DriveTile(i);
        r.fill_rounded_rect(dr, 6.0, if hovered { t.card_hover_bg } else { t.card_bg });
        r.stroke_rounded_rect(dr, 6.0, t.border_subtle, 1.0);

        let icon_box = rect(dr.left + 10.0, dr.top + 14.0, 44.0, 44.0);
        let root_s = d.root.to_string_lossy().into_owned();
        let ik = IconKey { id: root_s.clone(), size: 48, thumbnail: false };
        if !r.draw_bitmap(&ik, icon_box, 1.0) {
            ctx.icon_requests.push((ik, root_s, true));
            let glyph = match d.drive_type {
                DriveKind::Network => '\u{E8CE}',
                DriveKind::Removable => '\u{E88E}',
                DriveKind::CdRom => '\u{E958}',
                _ => '\u{EDA2}',
            };
            r.draw_glyph(glyph, icon_box, 28.0, t.accent);
        }

        let tx = dr.left + 62.0;
        let tw = (dr.right - tx - 12.0).max(60.0);
        r.draw_text(
            &d.display_name,
            rect(tx, dr.top + 8.0, tw, 19.0),
            13.0,
            TextWeight::SemiBold,
            t.text_primary,
            TextAlign::Left,
            false,
            true,
        );

        // Windows 11 storage space bar
        let bar_r = rect(tx, dr.top + 31.0, tw, 12.0);
        r.fill_rounded_rect(bar_r, 3.0, t.drive_bar_track);
        if d.total_bytes > 0 {
            let fill_w = (tw * d.used_ratio()).max(3.0);
            let bar_col = if d.is_nearly_full() { t.danger } else { t.accent };
            r.fill_rounded_rect(rect(bar_r.left, bar_r.top, fill_w, bar_r.bottom - bar_r.top), 3.0, bar_col);
        }

        let cap_text = if d.total_bytes > 0 {
            format!("{} free of {}", format_bytes_exact(d.free_bytes), format_bytes_exact(d.total_bytes))
        } else {
            "Ready".to_string()
        };
        r.draw_text(
            &cap_text,
            rect(tx, dr.top + 47.0, tw, 18.0),
            11.0,
            TextWeight::Normal,
            t.text_secondary,
            TextAlign::Left,
            false,
            true,
        );
    }

    // Portable devices (MTP phones, cameras) if connected
    if !tab.portable_devices.is_empty() {
        let dev_hdr_y = vp.top + total_h - tab.scroll_y;
        r.draw_text(
            &format!("Portable devices ({})", tab.portable_devices.len()),
            rect(vp.left + 16.0, dev_hdr_y, vp.right - vp.left - 32.0, 26.0),
            14.0,
            TextWeight::SemiBold,
            t.text_primary,
            TextAlign::Left,
            false,
            true,
        );
        let mut x = vp.left + 14.0;
        let y = dev_hdr_y + 34.0;
        for (i, dev) in tab.portable_devices.iter().enumerate() {
            let dr = rect(x, y, 224.0, 56.0);
            let hovered = *ctx.hover == HoverTarget::PortableDevice(i);
            r.fill_rounded_rect(dr, 6.0, if hovered { t.card_hover_bg } else { t.card_bg });
            r.stroke_rounded_rect(dr, 6.0, t.border_subtle, 1.0);
            r.draw_glyph('\u{E8EA}', rect(dr.left + 10.0, dr.top + 10.0, 36.0, 36.0), 24.0, t.accent);
            r.draw_text(
                &dev.name,
                rect(dr.left + 54.0, dr.top + 10.0, dr.right - dr.left - 62.0, 20.0),
                13.0,
                TextWeight::SemiBold,
                t.text_primary,
                TextAlign::Left,
                false,
                true,
            );
            r.draw_text(
                &dev.file_type,
                rect(dr.left + 54.0, dr.top + 30.0, dr.right - dr.left - 62.0, 16.0),
                11.0,
                TextWeight::Normal,
                t.text_secondary,
                TextAlign::Left,
                false,
                true,
            );
            x += 234.0;
        }
        total_h += 108.0;
    }

    r.pop_clip();
    total_h
}

fn paint_file_list(r: &mut Renderer, ctx: &mut PaintContext<'_>) -> f32 {
    let t = ctx.theme;
    let vp = ctx.layout.content_viewport;
    let tab = &ctx.tabs[ctx.active_tab];

    r.push_clip(vp);

    if let Some(err) = &tab.error_message {
        r.draw_text(
            err,
            rect(vp.left + 20.0, vp.top + 24.0, (vp.right - vp.left - 40.0).max(80.0), 60.0),
            13.5,
            TextWeight::Normal,
            t.text_secondary,
            TextAlign::Left,
            true,
            false,
        );
        r.pop_clip();
        return 0.0;
    }

    if tab.display.is_empty() {
        let msg = if tab.loading {
            if tab.searching { "Searching..." } else { "Loading..." }
        } else if tab.searching {
            "No items match your search."
        } else {
            "This folder is empty."
        };
        r.draw_text(
            msg,
            rect(vp.left, vp.top + 36.0, vp.right - vp.left, 28.0),
            13.5,
            TextWeight::Normal,
            t.text_secondary,
            TextAlign::Center,
            false,
            true,
        );
        r.pop_clip();
        return 0.0;
    }

    let grouped = tab.group_by != crate::model::GroupBy::None;
    let (visible, total_h) = compute_visible_items(&tab.display, tab.view_mode, vp, tab.scroll_y, grouped);
    let gp = grid_params(tab.view_mode, vp.right - vp.left);
    let is_recycle = tab.location == Location::RecycleBin;

    for pos in visible {
        match pos.item {
            DisplayItem::GroupHeader { title, count } => {
                let hr = pos.rect;
                let label = format!("{title} ({count})");
                r.draw_text(
                    &label,
                    rect(hr.left + 4.0, hr.top, 260.0, hr.bottom - hr.top),
                    13.0,
                    TextWeight::SemiBold,
                    t.accent,
                    TextAlign::Left,
                    false,
                    true,
                );
                let line_x = (hr.left + 12.0 + r.measure_text_width(&label, 13.0, TextWeight::SemiBold)).min(hr.right - 20.0);
                let ly = (hr.top + hr.bottom) * 0.5;
                r.draw_line(line_x, ly, hr.right - 8.0, ly, t.border, 1.0);
            }
            DisplayItem::Entry(idx) => {
                let Some(entry) = tab.entries.get(idx) else { continue };
                let er = pos.rect;
                let selected = tab.selection.is_selected(idx);
                let focused = tab.selection.focus == Some(idx);
                let hovered = *ctx.hover == HoverTarget::FileItem(idx);
                let drop_hl = ctx.drop_highlight_item == Some(idx);

                if drop_hl {
                    r.fill_rounded_rect(er, t.row_radius(), t.accent_soft);
                    r.stroke_rounded_rect(er, t.row_radius(), t.accent, 1.5);
                } else if selected {
                    r.fill_rounded_rect(er, t.row_radius(), if hovered { t.item_selected_hover } else { t.item_selected });
                    if focused {
                        r.stroke_rounded_rect(er, t.row_radius(), t.accent_border, 1.0);
                    }
                } else if hovered {
                    r.fill_rounded_rect(er, t.row_radius(), t.item_hover);
                } else if focused {
                    r.stroke_rounded_rect(er, t.row_radius(), t.border, 1.0);
                }

                let is_cut = !ctx.cut_paths.is_empty()
                    && (ctx.cut_paths.contains(entry.key.as_str())
                        || ctx.cut_paths.contains(&entry.key.to_ascii_lowercase()));
                let opacity = if is_cut || entry.is_hidden { 0.52 } else { 1.0 };
                let hiding_name = ctx.renaming_key == Some(entry.key.as_str());

                paint_entry_cell(
                    r,
                    entry,
                    er,
                    tab.view_mode,
                    &tab.columns,
                    gp.icon_size,
                    gp.use_thumbnail,
                    is_recycle,
                    ctx.show_extensions,
                    hiding_name,
                    opacity,
                    t,
                    ctx.icon_requests,
                );
            }
        }
    }

    // Rubber-band (marquee) selection box
    if let Some(rb) = ctx.rubber_band {
        r.fill_rect(rb, t.accent_soft);
        r.stroke_rect(rb, t.accent, 1.0);
    }

    r.pop_clip();
    total_h
}

fn paint_entry_cell(
    r: &mut Renderer,
    entry: &FileEntry,
    er: D2D_RECT_F,
    mode: ViewMode,
    columns: &[crate::model::ColumnDef],
    icon_size: u32,
    use_thumbnail: bool,
    is_recycle: bool,
    show_extensions: bool,
    hiding_name: bool,
    opacity: f32,
    t: Theme,
    icon_requests: &mut Vec<(IconKey, String, bool)>,
) {
    let mut primary = t.text_primary;
    let mut secondary = t.text_secondary;
    primary.a *= opacity;
    secondary.a *= opacity;

    let display_name = entry.display_name(show_extensions);
    let mut draw_icon = |r: &mut Renderer, box_r: D2D_RECT_F| {
        let thumbnail = use_thumbnail && !entry.is_dir;
        if !r.draw_bitmap_id(&entry.key, icon_size, thumbnail, box_r, opacity) {
            if icon_requests.len() < 48 {
                let shell_name = if entry.parsing_name.is_empty() {
                    entry.key.clone()
                } else {
                    entry.parsing_name.clone()
                };
                icon_requests.push((
                    IconKey {
                        id: entry.key.clone(),
                        size: icon_size,
                        thumbnail,
                    },
                    shell_name,
                    entry.is_dir,
                ));
            }
            let fallback = if entry.is_dir {
                '\u{E8B7}'
            } else if entry.is_zip() {
                '\u{F012}'
            } else {
                '\u{E8A5}'
            };
            let gsz = ((box_r.bottom - box_r.top) * 0.65).clamp(14.0, 48.0);
            r.draw_glyph(fallback, box_r, gsz, if entry.is_dir { t.accent } else { secondary });
        }
    };

    match mode {
        ViewMode::Details => {
            r.push_clip(er);
            let mut x = er.left;
            // Name column
            let name_w = columns.first().map(|c| c.width).unwrap_or(300.0);
            draw_icon(r, rect(x + 8.0, er.top + 5.0, 18.0, 18.0));
            if !hiding_name {
                r.draw_text(
                    display_name,
                    rect(x + 32.0, er.top, (name_w - 38.0).max(20.0), er.bottom - er.top),
                    12.5,
                    TextWeight::Normal,
                    primary,
                    TextAlign::Left,
                    false,
                    true,
                );
            }
            x += name_w;

            // Date modified (or Date deleted)
            if let Some(c1) = columns.get(1) {
                let dt = format_filetime(if is_recycle && entry.date_deleted != 0 {
                    entry.date_deleted
                } else {
                    entry.modified
                });
                r.draw_text(
                    &dt,
                    rect(x + 8.0, er.top, (c1.width - 14.0).max(16.0), er.bottom - er.top),
                    12.0,
                    TextWeight::Normal,
                    secondary,
                    TextAlign::Left,
                    false,
                    true,
                );
                x += c1.width;
            }
            // Type (or Original location in Recycle Bin)
            if let Some(c2) = columns.get(2) {
                let txt: &str = if is_recycle && !entry.original_location.is_empty() {
                    &entry.original_location
                } else {
                    &entry.file_type
                };
                r.draw_text(
                    txt,
                    rect(x + 8.0, er.top, (c2.width - 14.0).max(16.0), er.bottom - er.top),
                    12.0,
                    TextWeight::Normal,
                    secondary,
                    TextAlign::Left,
                    false,
                    true,
                );
                x += c2.width;
            }
            // Size
            if let Some(c3) = columns.get(3) {
                if !entry.is_dir {
                    let sz = format_size(entry.size);
                    r.draw_text(
                        &sz,
                        rect(x + 4.0, er.top, (c3.width - 12.0).max(16.0), er.bottom - er.top),
                        12.0,
                        TextWeight::Normal,
                        secondary,
                        TextAlign::Right,
                        false,
                        true,
                    );
                }
            }
            r.pop_clip();
        }
        ViewMode::List | ViewMode::SmallIcons => {
            let isz = if mode == ViewMode::List { 18.0 } else { 20.0 };
            let iy = er.top + ((er.bottom - er.top) - isz) * 0.5;
            draw_icon(r, rect(er.left + 8.0, iy, isz, isz));
            if !hiding_name {
                r.draw_text(
                    display_name,
                    rect(er.left + 14.0 + isz, er.top, (er.right - er.left - 20.0 - isz).max(16.0), er.bottom - er.top),
                    12.5,
                    TextWeight::Normal,
                    primary,
                    TextAlign::Left,
                    false,
                    true,
                );
            }
        }
        ViewMode::MediumIcons | ViewMode::LargeIcons | ViewMode::ExtraLargeIcons => {
            let label_h = 36.0;
            let box_h = (er.bottom - er.top - label_h - 10.0).max(24.0);
            let box_w = (er.right - er.left - 12.0).max(24.0);
            draw_icon(r, rect(er.left + 6.0, er.top + 6.0, box_w, box_h));
            if !hiding_name {
                r.draw_text(
                    display_name,
                    rect(er.left + 4.0, er.bottom - label_h - 2.0, er.right - er.left - 8.0, label_h),
                    12.0,
                    TextWeight::Normal,
                    primary,
                    TextAlign::Center,
                    true,
                    false,
                );
            }
        }
        ViewMode::Tiles => {
            draw_icon(r, rect(er.left + 8.0, er.top + 8.0, 46.0, 46.0));
            let tx = er.left + 62.0;
            let tw = (er.right - tx - 8.0).max(24.0);
            if !hiding_name {
                r.draw_text(display_name, rect(tx, er.top + 8.0, tw, 18.0), 12.5, TextWeight::SemiBold, primary, TextAlign::Left, false, true);
            }
            r.draw_text(&entry.file_type, rect(tx, er.top + 26.0, tw, 16.0), 11.0, TextWeight::Normal, secondary, TextAlign::Left, false, true);
            if !entry.is_dir {
                let sz = format_size(entry.size);
                r.draw_text(&sz, rect(tx, er.top + 42.0, tw, 16.0), 11.0, TextWeight::Normal, secondary, TextAlign::Left, false, true);
            }
        }
        ViewMode::Content => {
            draw_icon(r, rect(er.left + 10.0, er.top + 10.0, 32.0, 32.0));
            let left_w = ((er.right - er.left) * 0.55).max(120.0);
            if !hiding_name {
                r.draw_text(display_name, rect(er.left + 52.0, er.top + 8.0, left_w - 56.0, 19.0), 13.0, TextWeight::SemiBold, primary, TextAlign::Left, false, true);
            }
            r.draw_text(&entry.file_type, rect(er.left + 52.0, er.top + 28.0, left_w - 56.0, 17.0), 11.5, TextWeight::Normal, secondary, TextAlign::Left, false, true);

            let rx = er.left + left_w;
            let rw = (er.right - rx - 14.0).max(60.0);
            let dt = format!("Date modified: {}", format_filetime(entry.modified));
            r.draw_text(&dt, rect(rx, er.top + 8.0, rw, 19.0), 11.5, TextWeight::Normal, secondary, TextAlign::Right, false, true);
            if !entry.is_dir {
                let sz = format!("Size: {}", format_bytes_exact(entry.size));
                r.draw_text(&sz, rect(rx, er.top + 28.0, rw, 17.0), 11.5, TextWeight::Normal, secondary, TextAlign::Right, false, true);
            }
            r.draw_line(er.left + 8.0, er.bottom, er.right - 8.0, er.bottom, t.border_subtle, 1.0);
        }
    }
}

fn paint_right_pane(r: &mut Renderer, ctx: &mut PaintContext<'_>) {
    let t = ctx.theme;
    let pane = ctx.layout.right_pane;
    let tab = &ctx.tabs[ctx.active_tab];
    let mode = ctx.layout.cmd_buttons.iter().find(|b| b.id == crate::layout::CmdId::PreviewPane && b.active).map(|_| RightPane::Preview)
        .or_else(|| ctx.layout.cmd_buttons.iter().find(|b| b.id == crate::layout::CmdId::DetailsPane && b.active).map(|_| RightPane::Details))
        .unwrap_or(RightPane::None);

    r.fill_rect(pane, t.nav_pane_bg);
    r.push_clip(pane);

    let pad = 16.0;
    let inner_w = (pane.right - pane.left - pad * 2.0).max(40.0);
    let selected = tab.selected_entries();

    if selected.is_empty() {
        let title = tab.location.title();
        r.draw_glyph(location_glyph(&tab.location), rect(pane.left + pad, pane.top + 28.0, inner_w, 56.0), 42.0, t.accent);
        r.draw_text(&title, rect(pane.left + pad, pane.top + 92.0, inner_w, 26.0), 15.0, TextWeight::SemiBold, t.text_primary, TextAlign::Center, false, true);
        let sub = if tab.location == Location::ThisPc {
            format!("{} drives", tab.drives.len())
        } else if tab.location == Location::Home {
            format!("{} pinned, {} recent", ctx.pins.len(), tab.recent_items.len())
        } else {
            format!("{} items", tab.entries.len())
        };
        r.draw_text(&sub, rect(pane.left + pad, pane.top + 120.0, inner_w, 20.0), 12.0, TextWeight::Normal, t.text_secondary, TextAlign::Center, false, true);
        r.draw_text(
            "Select a file to preview or inspect its details.",
            rect(pane.left + pad, pane.top + 156.0, inner_w, 40.0),
            12.0,
            TextWeight::Normal,
            t.text_secondary,
            TextAlign::Center,
            true,
            false,
        );
        r.pop_clip();
        return;
    }

    if selected.len() > 1 {
        r.draw_glyph('\u{E762}', rect(pane.left + pad, pane.top + 28.0, inner_w, 52.0), 38.0, t.accent);
        r.draw_text(
            &format!("{} items selected", selected.len()),
            rect(pane.left + pad, pane.top + 88.0, inner_w, 24.0),
            15.0,
            TextWeight::SemiBold,
            t.text_primary,
            TextAlign::Center,
            false,
            true,
        );
        let bytes = tab.selected_total_bytes();
        if bytes > 0 {
            r.draw_text(
                &format!("Total size: {}", format_bytes_exact(bytes)),
                rect(pane.left + pad, pane.top + 116.0, inner_w, 22.0),
                12.5,
                TextWeight::Normal,
                t.text_secondary,
                TextAlign::Center,
                false,
                true,
            );
        }
        r.pop_clip();
        return;
    }

    let entry = selected[0];
    match mode {
        RightPane::Preview => {
            r.draw_text(
                &entry.name,
                rect(pane.left + pad, pane.top + 12.0, inner_w, 24.0),
                13.5,
                TextWeight::SemiBold,
                t.text_primary,
                TextAlign::Left,
                false,
                true,
            );
            let box_r = rect(pane.left + pad, pane.top + 44.0, inner_w, (pane.bottom - pane.top - 74.0).max(80.0));
            match ctx.preview_content {
                Some(PreviewContent::Image { orig_width, orig_height, .. }) => {
                    r.fill_rounded_rect(box_r, 6.0, t.card_bg);
                    let img_r = rect(box_r.left + 8.0, box_r.top + 8.0, (box_r.right - box_r.left - 16.0).max(20.0), (box_r.bottom - box_r.top - 34.0).max(20.0));
                    let _ = r.draw_preview_bitmap(img_r);
                    r.draw_text(
                        &format!("{orig_width} × {orig_height}"),
                        rect(box_r.left, box_r.bottom - 22.0, box_r.right - box_r.left, 18.0),
                        11.0,
                        TextWeight::Normal,
                        t.text_secondary,
                        TextAlign::Center,
                        false,
                        true,
                    );
                }
                Some(PreviewContent::Text(text)) => {
                    r.fill_rounded_rect(box_r, 6.0, t.input_bg);
                    r.stroke_rounded_rect(box_r, 6.0, t.border_subtle, 1.0);
                    r.push_clip(rect(box_r.left + 8.0, box_r.top + 8.0, box_r.right - box_r.left - 16.0, box_r.bottom - box_r.top - 16.0));
                    r.draw_text(
                        text,
                        rect(box_r.left + 10.0, box_r.top + 10.0 - ctx.preview_scroll, (box_r.right - box_r.left - 20.0).max(40.0), 4000.0),
                        11.5,
                        TextWeight::Normal,
                        t.text_primary,
                        TextAlign::Left,
                        true,
                        false,
                    );
                    r.pop_clip();
                }
                Some(PreviewContent::Empty(msg)) => {
                    r.draw_text(msg, box_r, 12.5, TextWeight::Normal, t.text_secondary, TextAlign::Center, true, true);
                }
                None => {
                    r.draw_text("Loading preview...", box_r, 12.5, TextWeight::Normal, t.text_secondary, TextAlign::Center, false, true);
                }
            }
        }
        RightPane::Details => {
            let thumb_box = rect(pane.left + pad, pane.top + 18.0, inner_w, 124.0);
            let ik = IconKey {
                id: entry.key.clone(),
                size: 128,
                thumbnail: !entry.is_dir,
            };
            if !r.draw_bitmap(&ik, thumb_box, 1.0) {
                let shell_name = if entry.parsing_name.is_empty() {
                    entry.key.clone()
                } else {
                    entry.parsing_name.clone()
                };
                ctx.icon_requests.push((ik, shell_name, entry.is_dir));
                r.draw_glyph(if entry.is_dir { '\u{E8B7}' } else { '\u{E8A5}' }, thumb_box, 52.0, t.accent);
            }

            let mut y = pane.top + 154.0;
            r.draw_text(&entry.name, rect(pane.left + pad, y, inner_w, 38.0), 14.0, TextWeight::SemiBold, t.text_primary, TextAlign::Left, true, false);
            y += 44.0;
            r.draw_line(pane.left + pad, y, pane.right - pad, y, t.border, 1.0);
            y += 12.0;

            let mut kv = |k: &str, v: &str| {
                if v.is_empty() || y > pane.bottom - 24.0 {
                    return;
                }
                r.draw_text(k, rect(pane.left + pad, y, inner_w, 16.0), 11.0, TextWeight::SemiBold, t.text_secondary, TextAlign::Left, false, true);
                y += 16.0;
                r.draw_text(v, rect(pane.left + pad, y, inner_w, 32.0), 12.0, TextWeight::Normal, t.text_primary, TextAlign::Left, true, false);
                y += 28.0;
            };

            kv("Type", &entry.file_type);
            if !entry.is_dir {
                kv("Size", &format_bytes_exact(entry.size));
            }
            if let Some(PreviewContent::Image { orig_width, orig_height, .. }) = ctx.preview_content {
                kv("Dimensions", &format!("{orig_width} × {orig_height}"));
            }
            kv("Date modified", &format_filetime(entry.modified));
            if entry.created != 0 {
                kv("Date created", &format_filetime(entry.created));
            }
            let loc_str = if !entry.original_location.is_empty() {
                entry.original_location.clone()
            } else {
                entry.path.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default()
            };
            kv("Folder path", &loc_str);
            let mut attrs = Vec::new();
            if entry.is_readonly { attrs.push("Read-only"); }
            if entry.is_hidden { attrs.push("Hidden"); }
            if !attrs.is_empty() {
                kv("Attributes", &attrs.join(", "));
            }
        }
        RightPane::None => {}
    }

    r.pop_clip();
}

fn paint_status_bar(r: &Renderer, ctx: &PaintContext<'_>) {
    let t = ctx.theme;
    let l = ctx.layout;
    let tab = &ctx.tabs[ctx.active_tab];

    r.fill_rect(l.status_bar, t.status_bar_bg);

    let count = if !tab.searching && tab.location == Location::ThisPc {
        tab.drives.len() + tab.portable_devices.len()
    } else if !tab.searching && tab.location == Location::Home {
        ctx.pins.len() + tab.recent_items.len()
    } else {
        tab.entries.len()
    };

    let mut status = if count == 1 {
        "1 item".to_string()
    } else {
        format!("{count} items")
    };

    let sel_count = tab.selection.count();
    if sel_count > 0 {
        status.push_str(&format!(
            "   |   {} {} selected",
            sel_count,
            if sel_count == 1 { "item" } else { "items" }
        ));
        let sel_bytes = tab.selected_total_bytes();
        if sel_bytes > 0 {
            status.push_str(&format!("   ({})", format_bytes_exact(sel_bytes)));
        }
    }

    if tab.loading {
        status.push_str(if tab.searching { "   |   Searching..." } else { "   |   Loading..." });
    } else if let Some(hint) = &tab.status_hint {
        status.push_str(&format!("   |   {hint}"));
    }

    r.draw_text(
        &status,
        rect(14.0, l.status_bar.top, (l.status_details_btn.left - 24.0).max(80.0), l.status_bar.bottom - l.status_bar.top),
        11.5,
        TextWeight::Normal,
        t.text_secondary,
        TextAlign::Left,
        false,
        true,
    );

    // Quick view mode buttons on right of status bar (Details & Large icons)
    let is_details = tab.view_mode == ViewMode::Details;
    let is_large = tab.view_mode == ViewMode::LargeIcons;

    if is_details {
        r.fill_rounded_rect(l.status_details_btn, 4.0, t.accent_soft);
    } else if *ctx.hover == HoverTarget::StatusDetails {
        r.fill_rounded_rect(l.status_details_btn, 4.0, t.item_hover);
    }
    r.draw_glyph('\u{E8FD}', l.status_details_btn, 12.5, if is_details { t.accent } else { t.text_secondary });

    if is_large {
        r.fill_rounded_rect(l.status_large_btn, 4.0, t.accent_soft);
    } else if *ctx.hover == HoverTarget::StatusLarge {
        r.fill_rounded_rect(l.status_large_btn, 4.0, t.item_hover);
    }
    r.draw_glyph('\u{F0E2}', l.status_large_btn, 12.5, if is_large { t.accent } else { t.text_secondary });
}

pub fn location_glyph(loc: &Location) -> char {
    match loc {
        Location::Home => '\u{E80F}',
        Location::ThisPc => '\u{E7F4}',
        Location::RecycleBin => '\u{E74D}',
        Location::Network => '\u{E968}',
        Location::Path(_) => '\u{E8B7}',
        Location::Shell { parsing_name, .. } => {
            if parsing_name.to_ascii_lowercase().contains(".zip") {
                '\u{F012}'
            } else {
                '\u{E8EA}'
            }
        }
    }
}
