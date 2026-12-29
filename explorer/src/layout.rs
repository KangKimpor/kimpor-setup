//! Pure Windows 11 File Explorer geometry & virtualized layout calculations (in DIPs).

use crate::model::{ColumnDef, Location, RightPane, ViewMode};
use crate::render::{pt_in_rect, rect};
use crate::sort::DisplayItem;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;

pub const TITLE_BAR_H: f32 = 40.0;
pub const NAV_BAR_H: f32 = 44.0;
pub const CMD_BAR_H: f32 = 48.0;
pub const STATUS_BAR_H: f32 = 28.0;
pub const COL_HEADER_H: f32 = 32.0;
pub const GROUP_HEADER_H: f32 = 34.0;
pub const CAPTION_BTN_W: f32 = 46.0;
pub const SPLITTER_W: f32 = 5.0;
pub const SCROLLBAR_W: f32 = 12.0;
pub const NAV_ROW_H: f32 = 32.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CmdId {
    New,
    Cut,
    Copy,
    Paste,
    Rename,
    Share,
    Delete,
    Sort,
    View,
    More,
    Restore,
    EmptyBin,
    PreviewPane,
    DetailsPane,
}

#[derive(Clone, Debug)]
pub struct CmdButton {
    pub id: CmdId,
    pub rect: D2D_RECT_F,
    pub glyph: char,
    pub label: &'static str,
    pub has_chevron: bool,
    pub enabled: bool,
    pub active: bool,
    pub primary: bool,
}

#[derive(Clone, Debug)]
pub struct TabRect {
    pub index: usize,
    pub rect: D2D_RECT_F,
    pub close_rect: D2D_RECT_F,
}

#[derive(Clone, Debug)]
pub struct WindowLayout {
    pub width: f32,
    pub tabs: Vec<TabRect>,
    pub new_tab_btn: D2D_RECT_F,
    pub btn_min: D2D_RECT_F,
    pub btn_max: D2D_RECT_F,
    pub btn_close: D2D_RECT_F,

    pub nav_bar: D2D_RECT_F,
    pub btn_back: D2D_RECT_F,
    pub btn_forward: D2D_RECT_F,
    pub btn_up: D2D_RECT_F,
    pub btn_refresh: D2D_RECT_F,
    pub address_bar: D2D_RECT_F,
    pub search_bar: D2D_RECT_F,
    pub search_clear_btn: D2D_RECT_F,

    pub cmd_bar: D2D_RECT_F,
    pub cmd_buttons: Vec<CmdButton>,
    pub overflow_buttons: Vec<CmdButton>,

    pub nav_pane: D2D_RECT_F,
    pub nav_splitter: D2D_RECT_F,

    pub col_header_bar: D2D_RECT_F,
    pub content_viewport: D2D_RECT_F,
    pub scrollbar_track: D2D_RECT_F,

    pub right_splitter: D2D_RECT_F,
    pub right_pane: D2D_RECT_F,

    pub status_bar: D2D_RECT_F,
    pub status_details_btn: D2D_RECT_F,
    pub status_large_btn: D2D_RECT_F,
}

#[derive(Clone, Copy, Debug)]
pub struct CmdState {
    pub can_write: bool,
    pub has_selection: bool,
    pub single_selection: bool,
    pub has_clipboard: bool,
    pub is_recycle_bin: bool,
    pub has_items: bool,
    pub right_pane: RightPane,
}

impl WindowLayout {
    pub fn compute(
        width: f32,
        height: f32,
        tab_count: usize,
        nav_width: f32,
        right_pane: RightPane,
        right_pane_width: f32,
        show_col_header: bool,
        cmd_state: CmdState,
    ) -> Self {
        let w = width.max(480.0);
        let h = height.max(320.0);

        // Title bar & tabs
        let btn_close = rect(w - CAPTION_BTN_W, 0.0, CAPTION_BTN_W, TITLE_BAR_H);
        let btn_max = rect(w - CAPTION_BTN_W * 2.0, 0.0, CAPTION_BTN_W, TITLE_BAR_H);
        let btn_min = rect(w - CAPTION_BTN_W * 3.0, 0.0, CAPTION_BTN_W, TITLE_BAR_H);

        let tabs_left = 10.0;
        let tabs_right_limit = btn_min.left - 44.0;
        let avail_tabs = (tabs_right_limit - tabs_left).max(120.0);
        let count = tab_count.max(1);
        let tab_w = ((avail_tabs / count as f32) - 4.0).clamp(88.0, 224.0);
        let mut tabs = Vec::with_capacity(count);
        let mut tx = tabs_left;
        for i in 0..count {
            let tr = rect(tx, 6.0, tab_w, TITLE_BAR_H - 6.0);
            let close_r = rect(tr.right - 26.0, tr.top + 6.0, 20.0, 20.0);
            tabs.push(TabRect { index: i, rect: tr, close_rect: close_r });
            tx += tab_w + 4.0;
        }
        let new_tab_btn = rect(tx + 2.0, 9.0, 28.0, 26.0);

        // Navigation row
        let nav_y = TITLE_BAR_H;
        let nav_bar = rect(0.0, nav_y, w, NAV_BAR_H);
        let by = nav_y + 6.0;
        let btn_back = rect(8.0, by, 32.0, 32.0);
        let btn_forward = rect(42.0, by, 32.0, 32.0);
        let btn_up = rect(76.0, by, 32.0, 32.0);
        let btn_refresh = rect(110.0, by, 32.0, 32.0);

        let search_w = (w * 0.22).clamp(160.0, 260.0);
        let search_bar = rect(w - search_w - 10.0, by, search_w, 32.0);
        let search_clear_btn = rect(search_bar.right - 26.0, by + 4.0, 22.0, 24.0);

        let addr_x = btn_refresh.right + 8.0;
        let addr_w = (search_bar.left - 8.0 - addr_x).max(120.0);
        let address_bar = rect(addr_x, by, addr_w, 32.0);

        // Command bar (with overflow tracking so no button ever vanishes on narrow windows!)
        let cmd_y = nav_y + NAV_BAR_H;
        let cmd_bar = rect(0.0, cmd_y, w, CMD_BAR_H);
        let (cmd_buttons, overflow_buttons) = build_command_buttons(w, cmd_y, cmd_state);

        // Main body
        let body_top = cmd_y + CMD_BAR_H;
        let body_bottom = (h - STATUS_BAR_H).max(body_top + 60.0);
        let body_h = body_bottom - body_top;

        let nav_w = nav_width.clamp(150.0, (w * 0.35).max(160.0));
        let nav_pane = rect(0.0, body_top, nav_w, body_h);
        let nav_splitter = rect(nav_w - 2.0, body_top, SPLITTER_W, body_h);

        let (right_pane_rect, right_splitter, content_right) = if right_pane != RightPane::None && w > 640.0 {
            let rw = right_pane_width.clamp(220.0, (w * 0.40).max(220.0));
            let rx = (w - rw).max(nav_w + 180.0);
            (
                rect(rx, body_top, w - rx, body_h),
                rect(rx - 2.0, body_top, SPLITTER_W, body_h),
                rx,
            )
        } else {
            (rect(w, body_top, 0.0, body_h), rect(w, body_top, 0.0, 0.0), w)
        };

        let content_x = nav_w + 1.0;
        let content_w = (content_right - content_x).max(100.0);

        let (col_header_bar, viewport_top) = if show_col_header {
            (rect(content_x, body_top, content_w, COL_HEADER_H), body_top + COL_HEADER_H)
        } else {
            (rect(content_x, body_top, 0.0, 0.0), body_top)
        };

        let content_viewport = rect(
            content_x,
            viewport_top,
            (content_w - SCROLLBAR_W).max(80.0),
            (body_bottom - viewport_top).max(40.0),
        );
        let scrollbar_track = rect(
            content_right - SCROLLBAR_W,
            viewport_top,
            SCROLLBAR_W,
            (body_bottom - viewport_top).max(40.0),
        );

        let status_bar = rect(0.0, body_bottom, w, STATUS_BAR_H);
        let status_large_btn = rect(w - 32.0, body_bottom + 2.0, 26.0, 24.0);
        let status_details_btn = rect(w - 60.0, body_bottom + 2.0, 26.0, 24.0);

        Self {
            width: w,
            tabs,
            new_tab_btn,
            btn_min,
            btn_max,
            btn_close,
            nav_bar,
            btn_back,
            btn_forward,
            btn_up,
            btn_refresh,
            address_bar,
            search_bar,
            search_clear_btn,
            cmd_bar,
            cmd_buttons,
            overflow_buttons,
            nav_pane,
            nav_splitter,
            col_header_bar,
            content_viewport,
            scrollbar_track,
            right_splitter,
            right_pane: right_pane_rect,
            status_bar,
            status_details_btn,
            status_large_btn,
        }
    }
}

fn build_command_buttons(w: f32, cmd_y: f32, st: CmdState) -> (Vec<CmdButton>, Vec<CmdButton>) {
    let mut btns = Vec::new();
    let mut overflow = Vec::new();
    let y = cmd_y + 8.0;
    let h = 32.0;
    let mut x = 10.0;

    // Right-side pane toggles first so we know the left limit.
    let details_w = 82.0;
    let preview_w = 86.0;
    let details_x = w - details_w - 10.0;
    let preview_x = details_x - preview_w - 6.0;
    let left_limit = preview_x - 10.0;
    // Always reserve space for the `More` (...) overflow button so narrow windows never lose commands!
    let more_w = 34.0;
    let items_limit = (left_limit - more_w - 4.0).max(10.0);

    let mut push = |x: &mut f32, id, glyph, label, width: f32, has_chevron, enabled, active, primary| {
        if *x + width <= items_limit {
            btns.push(CmdButton {
                id,
                rect: rect(*x, y, width, h),
                glyph,
                label,
                has_chevron,
                enabled,
                active,
                primary,
            });
            *x += width + 4.0;
        } else {
            overflow.push(CmdButton {
                id,
                rect: rect(0.0, 0.0, 0.0, 0.0),
                glyph,
                label,
                has_chevron,
                enabled,
                active,
                primary,
            });
        }
    };

    if st.is_recycle_bin {
        push(&mut x, CmdId::Restore, '\u{E777}', "Restore", 92.0, false, st.has_selection, false, true);
        push(&mut x, CmdId::EmptyBin, '\u{E74D}', "Empty Recycle Bin", 148.0, false, st.has_items, false, false);
        x += 8.0;
    } else {
        push(&mut x, CmdId::New, '\u{E710}', "New", 82.0, true, st.can_write, false, true);
        x += 8.0;
        push(&mut x, CmdId::Cut, '\u{E8C6}', "", 34.0, false, st.can_write && st.has_selection, false, false);
        push(&mut x, CmdId::Copy, '\u{E8C8}', "", 34.0, false, st.has_selection, false, false);
        push(&mut x, CmdId::Paste, '\u{E77F}', "", 34.0, false, st.can_write && st.has_clipboard, false, false);
        push(&mut x, CmdId::Rename, '\u{E8AC}', "", 34.0, false, st.can_write && st.single_selection, false, false);
        push(&mut x, CmdId::Share, '\u{E72D}', "", 34.0, false, st.has_selection, false, false);
        push(&mut x, CmdId::Delete, '\u{E74D}', "", 34.0, false, st.can_write && st.has_selection, false, false);
        x += 8.0;
    }

    push(&mut x, CmdId::Sort, '\u{E8CB}', "Sort", 76.0, true, true, false, false);
    push(&mut x, CmdId::View, '\u{E80A}', "View", 78.0, true, true, false, false);

    // Always place `More` (...) within bounds so overflowed buttons remain reachable!
    let more_x = x.min((left_limit - more_w).max(10.0));
    btns.push(CmdButton {
        id: CmdId::More,
        rect: rect(more_x, y, more_w, h),
        glyph: '\u{E712}',
        label: "",
        has_chevron: false,
        enabled: true,
        active: false,
        primary: false,
    });

    btns.push(CmdButton {
        id: CmdId::PreviewPane,
        rect: rect(preview_x, y, preview_w, h),
        glyph: '\u{E8A1}',
        label: "Preview",
        has_chevron: false,
        enabled: true,
        active: st.right_pane == RightPane::Preview,
        primary: false,
    });
    btns.push(CmdButton {
        id: CmdId::DetailsPane,
        rect: rect(details_x, y, details_w, h),
        glyph: '\u{E946}',
        label: "Details",
        has_chevron: false,
        enabled: true,
        active: st.right_pane == RightPane::Details,
        primary: false,
    });

    (btns, overflow)
}

/// Virtualized content item geometry computed for the current view mode & display list.
#[derive(Clone, Debug)]
pub struct PositionedItem {
    pub item: DisplayItem,
    pub rect: D2D_RECT_F,
}

#[derive(Clone, Copy, Debug)]
pub struct GridParams {
    pub cols: usize,
    pub cell_w: f32,
    pub cell_h: f32,
    pub icon_size: u32,
    pub pad_x: f32,
    pub pad_y: f32,
    pub use_thumbnail: bool,
}

pub fn grid_params(mode: ViewMode, viewport_w: f32) -> GridParams {
    let vw = (viewport_w - 16.0).max(120.0);
    match mode {
        ViewMode::Details => GridParams {
            cols: 1,
            cell_w: vw,
            cell_h: 30.0,
            icon_size: 16,
            pad_x: 8.0,
            pad_y: 4.0,
            use_thumbnail: false,
        },
        ViewMode::Content => GridParams {
            cols: 1,
            cell_w: vw,
            cell_h: 54.0,
            icon_size: 32,
            pad_x: 8.0,
            pad_y: 6.0,
            use_thumbnail: true,
        },
        ViewMode::List => {
            let cell_w = 228.0;
            let cols = (vw / cell_w).floor().max(1.0) as usize;
            GridParams {
                cols,
                cell_w: (vw / cols as f32).min(260.0),
                cell_h: 28.0,
                icon_size: 16,
                pad_x: 8.0,
                pad_y: 6.0,
                use_thumbnail: false,
            }
        }
        ViewMode::SmallIcons => {
            let cell_w = 196.0;
            let cols = (vw / cell_w).floor().max(1.0) as usize;
            GridParams {
                cols,
                cell_w,
                cell_h: 32.0,
                icon_size: 20,
                pad_x: 8.0,
                pad_y: 6.0,
                use_thumbnail: false,
            }
        }
        ViewMode::MediumIcons => {
            let cell_w = 104.0;
            let cols = (vw / cell_w).floor().max(1.0) as usize;
            GridParams {
                cols,
                cell_w,
                cell_h: 112.0,
                icon_size: 48,
                pad_x: 10.0,
                pad_y: 10.0,
                use_thumbnail: true,
            }
        }
        ViewMode::LargeIcons => {
            let cell_w = 136.0;
            let cols = (vw / cell_w).floor().max(1.0) as usize;
            GridParams {
                cols,
                cell_w,
                cell_h: 152.0,
                icon_size: 96,
                pad_x: 12.0,
                pad_y: 12.0,
                use_thumbnail: true,
            }
        }
        ViewMode::ExtraLargeIcons => {
            let cell_w = 216.0;
            let cols = (vw / cell_w).floor().max(1.0) as usize;
            GridParams {
                cols,
                cell_w,
                cell_h: 240.0,
                icon_size: 180,
                pad_x: 14.0,
                pad_y: 14.0,
                use_thumbnail: true,
            }
        }
        ViewMode::Tiles => {
            let cell_w = 240.0;
            let cols = (vw / cell_w).floor().max(1.0) as usize;
            GridParams {
                cols,
                cell_w,
                cell_h: 64.0,
                icon_size: 48,
                pad_x: 10.0,
                pad_y: 8.0,
                use_thumbnail: true,
            }
        }
    }
}

/// Computes only the visible items intersecting `[scroll_y, scroll_y + viewport_h]` and total content height.
/// Handles 100,000+ ungrouped items in O(1) time via direct math, and grouped lists cleanly.
pub fn compute_visible_items(
    display: &[DisplayItem],
    mode: ViewMode,
    viewport: D2D_RECT_F,
    scroll_y: f32,
    grouped: bool,
) -> (Vec<PositionedItem>, f32) {
    let vw = viewport.right - viewport.left;
    let vh = viewport.bottom - viewport.top;
    let gp = grid_params(mode, vw);

    if !grouped {
        let total = display.len();
        let rows = (total + gp.cols - 1) / gp.cols.max(1);
        let total_h = gp.pad_y * 2.0 + rows as f32 * gp.cell_h;
        let first_row = (((scroll_y - gp.pad_y) / gp.cell_h).floor().max(0.0) as usize).min(rows);
        let last_row =
            ((((scroll_y + vh - gp.pad_y) / gp.cell_h).ceil().max(0.0) as usize) + 1).min(rows);

        let mut out = Vec::with_capacity((last_row - first_row) * gp.cols);
        for r in first_row..last_row {
            let y = viewport.top + gp.pad_y + r as f32 * gp.cell_h - scroll_y;
            for c in 0..gp.cols {
                let idx = r * gp.cols + c;
                if idx >= total {
                    break;
                }
                let x = viewport.left + gp.pad_x + c as f32 * gp.cell_w;
                out.push(PositionedItem {
                    item: display[idx].clone(),
                    rect: rect(x, y, gp.cell_w - 4.0, gp.cell_h - 2.0),
                });
            }
        }
        return (out, total_h);
    }

    // Grouped layout: section headers take full width, entries flow in grid beneath each header.
    let mut y_doc = gp.pad_y;
    let mut col = 0usize;
    let mut visible = Vec::new();
    let vis_top = scroll_y - gp.cell_h;
    let vis_bot = scroll_y + vh + gp.cell_h;

    for item in display.iter() {
        match item {
            DisplayItem::GroupHeader { .. } => {
                if col > 0 {
                    y_doc += gp.cell_h;
                    col = 0;
                }
                let r = rect(
                    viewport.left + gp.pad_x,
                    viewport.top + y_doc - scroll_y,
                    (vw - gp.pad_x * 2.0).max(60.0),
                    GROUP_HEADER_H,
                );
                if y_doc + GROUP_HEADER_H >= vis_top && y_doc <= vis_bot {
                    visible.push(PositionedItem {
                        item: item.clone(),
                        rect: r,
                    });
                }
                y_doc += GROUP_HEADER_H + 4.0;
            }
            DisplayItem::Entry(_) => {
                let x = viewport.left + gp.pad_x + col as f32 * gp.cell_w;
                let r = rect(x, viewport.top + y_doc - scroll_y, gp.cell_w - 4.0, gp.cell_h - 2.0);
                if y_doc + gp.cell_h >= vis_top && y_doc <= vis_bot {
                    visible.push(PositionedItem {
                        item: item.clone(),
                        rect: r,
                    });
                }
                col += 1;
                if col >= gp.cols {
                    col = 0;
                    y_doc += gp.cell_h;
                }
            }
        }
    }
    if col > 0 {
        y_doc += gp.cell_h;
    }
    (visible, y_doc + gp.pad_y)
}

/// Computes the vertical document offset of a given entry index (for scrolling focus into view).
pub fn entry_doc_y(
    display: &[DisplayItem],
    entry_idx: usize,
    mode: ViewMode,
    viewport_w: f32,
    grouped: bool,
) -> (f32, f32) {
    let gp = grid_params(mode, viewport_w);
    if !grouped {
        let row = entry_idx / gp.cols.max(1);
        return (gp.pad_y + row as f32 * gp.cell_h, gp.cell_h);
    }
    let mut y_doc = gp.pad_y;
    let mut col = 0usize;
    for item in display {
        match item {
            DisplayItem::GroupHeader { .. } => {
                if col > 0 {
                    y_doc += gp.cell_h;
                    col = 0;
                }
                y_doc += GROUP_HEADER_H + 4.0;
            }
            DisplayItem::Entry(idx) => {
                if *idx == entry_idx {
                    return (y_doc, gp.cell_h);
                }
                col += 1;
                if col >= gp.cols {
                    col = 0;
                    y_doc += gp.cell_h;
                }
            }
        }
    }
    (0.0, gp.cell_h)
}

/// Computes column header rectangles & divider hit zones for Details view.
pub fn column_header_rects(bar: D2D_RECT_F, columns: &[ColumnDef]) -> Vec<(D2D_RECT_F, D2D_RECT_F)> {
    let mut x = bar.left + 8.0;
    let mut out = Vec::with_capacity(columns.len());
    for c in columns {
        let r = rect(x, bar.top, c.width, bar.bottom - bar.top);
        let div = rect(r.right - 4.0, bar.top, 8.0, bar.bottom - bar.top);
        out.push((r, div));
        x += c.width;
    }
    out
}

/// Computes drive tile rectangles for This PC view.
pub fn this_pc_drive_rects(viewport: D2D_RECT_F, count: usize, scroll_y: f32) -> (Vec<D2D_RECT_F>, f32) {
    let vw = (viewport.right - viewport.left - 24.0).max(200.0);
    let tile_w = 256.0;
    let tile_h = 74.0;
    let gap = 10.0;
    let cols = ((vw + gap) / (tile_w + gap)).floor().max(1.0) as usize;
    let header_h = 38.0;

    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let r = i / cols;
        let c = i % cols;
        let x = viewport.left + 14.0 + c as f32 * (tile_w + gap);
        let y = viewport.top + header_h + r as f32 * (tile_h + gap) - scroll_y;
        out.push(rect(x, y, tile_w, tile_h));
    }
    let rows = (count + cols - 1) / cols;
    let total_h = header_h + rows as f32 * (tile_h + gap) + 20.0;
    (out, total_h)
}

/// Computes Quick access (Home) pinned cards + Recent rows layout.
pub fn home_layout_rects(
    viewport: D2D_RECT_F,
    pinned_count: usize,
    recent_count: usize,
    scroll_y: f32,
) -> (Vec<D2D_RECT_F>, f32, Vec<D2D_RECT_F>, f32) {
    let vw = (viewport.right - viewport.left - 24.0).max(200.0);
    let card_w = 224.0;
    let card_h = 56.0;
    let gap = 10.0;
    let cols = ((vw + gap) / (card_w + gap)).floor().max(1.0) as usize;
    let pin_header_y = 10.0;
    let pin_top = pin_header_y + 32.0;

    let mut pin_rects = Vec::with_capacity(pinned_count);
    for i in 0..pinned_count {
        let r = i / cols;
        let c = i % cols;
        let x = viewport.left + 14.0 + c as f32 * (card_w + gap);
        let y = viewport.top + pin_top + r as f32 * (card_h + gap) - scroll_y;
        pin_rects.push(rect(x, y, card_w, card_h));
    }
    let pin_rows = (pinned_count + cols - 1) / cols.max(1);
    let recent_header_doc_y = pin_top + pin_rows as f32 * (card_h + gap) + 18.0;
    let recent_top = recent_header_doc_y + 32.0;
    let row_h = 32.0;

    let mut recent_rects = Vec::with_capacity(recent_count);
    for i in 0..recent_count {
        let y = viewport.top + recent_top + i as f32 * row_h - scroll_y;
        recent_rects.push(rect(viewport.left + 12.0, y, vw, row_h - 2.0));
    }

    let total_h = recent_top + recent_count as f32 * row_h + 24.0;
    (pin_rects, recent_header_doc_y, recent_rects, total_h)
}

/// Computes scrollbar thumb rectangle from viewport height, content height, and current scroll offset.
pub fn scrollbar_thumb(track: D2D_RECT_F, content_h: f32, scroll_y: f32) -> Option<D2D_RECT_F> {
    let vh = track.bottom - track.top;
    if content_h <= vh + 1.0 || vh <= 16.0 {
        return None;
    }
    let ratio = (vh / content_h).clamp(0.05, 1.0);
    let thumb_h = (vh * ratio).max(28.0);
    let max_scroll = (content_h - vh).max(1.0);
    let progress = (scroll_y / max_scroll).clamp(0.0, 1.0);
    let y = track.top + progress * (vh - thumb_h);
    Some(rect(track.left + 3.0, y + 2.0, 6.0, (thumb_h - 4.0).max(20.0)))
}

/// Helper for checking whether a point hits any breadcrumb rect.
pub fn hit_rect_index(x: f32, y: f32, rects: &[D2D_RECT_F]) -> Option<usize> {
    rects.iter().position(|&r| pt_in_rect(x, y, r))
}

pub fn show_columns_for(loc: &Location, view: ViewMode, searching: bool) -> bool {
    if searching {
        return view == ViewMode::Details;
    }
    match loc {
        Location::Home | Location::ThisPc => false,
        _ => view == ViewMode::Details,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtualizes_100k_items_to_only_visible_window() {
        let items: Vec<DisplayItem> = (0..100_000).map(DisplayItem::Entry).collect();
        let vp = rect(220.0, 160.0, 900.0, 600.0);
        let (vis, total_h) = compute_visible_items(&items, ViewMode::Details, vp, 150_000.0, false);
        assert!(total_h > 2_900_000.0);
        assert!(vis.len() <= 25, "expected <= 25 visible rows, got {}", vis.len());
        assert!(!vis.is_empty());
    }

    #[test]
    fn regression_medium_narrow_window_puts_hidden_commands_in_overflow_and_keeps_more() {
        let st = CmdState {
            can_write: true,
            has_selection: true,
            single_selection: true,
            has_clipboard: true,
            is_recycle_bin: false,
            has_items: true,
            right_pane: RightPane::None,
        };
        let wide = WindowLayout::compute(1280.0, 760.0, 1, 224.0, RightPane::None, 300.0, true, st);
        assert!(wide.overflow_buttons.is_empty());
        assert!(wide.cmd_buttons.iter().any(|b| b.id == CmdId::More));

        let narrow = WindowLayout::compute(560.0, 760.0, 1, 224.0, RightPane::None, 300.0, true, st);
        assert!(
            narrow.cmd_buttons.iter().any(|b| b.id == CmdId::More),
            "More (...) overflow trigger must remain visible on narrow windows"
        );
        assert!(
            !narrow.overflow_buttons.is_empty(),
            "commands that do not fit on narrow windows must move into overflow_buttons"
        );
        assert_eq!(
            narrow.cmd_buttons.len() + narrow.overflow_buttons.len(),
            wide.cmd_buttons.len(),
            "zero command-bar buttons may silently vanish"
        );
    }
}
