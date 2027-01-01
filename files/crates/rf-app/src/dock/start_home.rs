//! The Start panel's pages, drawn: the search field, the HOME page (the pinned grid with its dots, "Önerilenler"), the ALL APPS page
//! and the bottom row (the account picture and name, the gear, the power button). A child module of `start.rs`: it draws that view's own
//! state and shares its private parts. The numbers are `rf_win::dock::startpage`, the choice of the recommended entries is
//! `rf_win::dock::startrecent`, the account picture is `rf_win::dock::startuser`; none of them is repeated here.
//!
//! WHAT IT COSTS. Nothing runs while the panel is hidden. An opening reads the recent-file shortcuts and (once for each size) the
//! account picture on worker threads, builds at most 18 pinned tiles and 6 recommended entries (a page of the grid, not all the pins),
//! and the all-apps list stays a virtual list that builds only the rows in view.

use std::time::{SystemTime, UNIX_EPOCH};

use rf_ui::scrollbar::Scrollbar;
use rf_core::format::Relative;
use rf_win::dock::clock;
use rf_win::dock::startrecent::{self, Pick, Source, When};
use rf_win::toasts::{self, Ago};

use super::*;
use rf_ui::tokens::icon;
use crate::dock::cc_model::Words;

/// The account picture's size on the screen.
const AVATAR: f32 = 28.0;

/// A recommended entry as the panel draws it: what it opens and its second line, worked out when the reading came.
#[derive(Clone)]
pub(super) struct RecEntry {
    pub pick: Pick,
    pub line: SharedString,
}

/// The picture cache's key of a recommended document.
pub(super) fn rec_key(path: &std::path::Path) -> String {
    format!("rec:{}", path.to_string_lossy().to_lowercase())
}

/// Whether a picture stays in the cache when the panel is hidden: the apps' own pictures, and the pictures of the entries that are
/// recommended now (the next opening shows them at once). The pictures of documents that were recommended before are let go, so that
/// the cache does not grow with every document the user has opened over weeks.
pub(super) fn keep_icon_on_hide(key: &str, now_recommended: &std::collections::HashSet<String>) -> bool {
    key.starts_with("app:") || now_recommended.contains(key)
}

/// The device pixels the account picture is asked for at.
pub(super) fn avatar_px(scale: f32) -> u32 {
    (AVATAR * scale.max(1.0)).ceil() as u32
}

/// The second line of a recommended entry: how long ago a document was opened ("5 dakika önce", "dün", the date), "Son eklenen" for
/// an app. `date` is the date already written in the user's own format. The counted ones are the file list's own texts
/// ([`rf_core::format::ago`]): the place of the number and of "ago" differs between languages ("vor 5 Min.", "منذ 5 دقائق").
pub(super) fn rec_line(when: When, date: &str, w: Words) -> String {
    let tr = w.tr;
    match when {
        When::Added => tr("Son eklenen").to_string(),
        When::Ago(Ago::Now) => tr("Az önce").to_string(),
        When::Ago(Ago::Minutes(n)) => rf_core::format::ago(Relative::Minute, i64::from(n)),
        When::Ago(Ago::Hours(n)) => rf_core::format::ago(Relative::Hour, i64::from(n)),
        When::Ago(Ago::Yesterday) => tr("dün").to_string(),
        When::Ago(Ago::Date) => date.to_string(),
    }
}

/// Reads the recent documents and chooses the entries: the newest first, each once, only those still there. Each comes with its date
/// written in the user's format (for an old one). Blocks (the disk, the shell thread): a worker thread.
fn read_recs() -> Vec<(Pick, String)> {
    let now_ms = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64);
    let picks = startrecent::choose(startrecent::recent_candidates(), now_ms, startrecent::LIMIT, |ms| toasts::local_day(ms.div_euclid(1000)), startrecent::still_there);
    if picks.is_empty() {
        return Vec::new();
    }
    let f = clock::system_formats();
    picks
        .into_iter()
        .map(|p| {
            let date = toasts::local_clock(p.at_ms.div_euclid(1000)).map(|t| clock::format_pattern(&f.date, &t, &f.am, &f.pm)).unwrap_or_default();
            (p, date)
        })
        .collect()
}

fn heading(text: &'static str, color: Hsla) -> Div {
    div().text_size(px(14.)).font_weight(FontWeight::SEMIBOLD).text_color(color).child(text)
}

impl StartView {
    // ------------------------------------------------------------------ "Önerilenler": reading and using

    /// When the panel is hidden: the pictures that stay in the cache (see [`keep_icon_on_hide`]); evicted pictures are retired from
    /// GPUI's sprite atlas.
    pub(super) fn trim_icons_on_hide(&mut self, cx: &mut Context<Self>) {
        let now: std::collections::HashSet<String> = self.recs.iter().filter_map(|e| if let Source::File(p) = &e.pick.source { Some(rec_key(p)) } else { None }).collect();
        let evicted = self.icons.retain_returning(|k| keep_icon_on_hide(k, &now));
        super::super::tray_strip::retire(evicted, cx);
    }

    /// Starts reading the recommended entries for this opening (the setting is read now). The entries of the last opening are put away
    /// first: a file that was deleted since must not be shown, not even for the moment the reading takes.
    pub(super) fn load_recs(&mut self, cx: &mut Context<Self>) {
        self.recs_wanted = !self.overview && cx.global::<Settings>().dock_start_recommended;
        self.recs.clear();
        self._recs_task = None;
        if !self.recs_wanted {
            self.recs_loaded = true;
            return;
        }
        self.recs_loaded = false;
        let work = cx.background_spawn(async move { read_recs() });
        self._recs_task = Some(cx.spawn(async move |this, cx| {
            let read = work.await;
            let _ = this.update(cx, |me, cx| {
                if !me.shown {
                    return;
                }
                let words = Words::current();
                me.recs = read.into_iter().map(|(pick, date)| RecEntry { line: rec_line(pick.when, &date, words).into(), pick }).collect();
                me.recs_loaded = true;
                cx.notify();
            });
        }));
    }

    /// How many recommended entries are on the screen (a short panel shows fewer rows).
    pub(super) fn rec_shown(&self) -> usize {
        if self.recs_wanted { self.recs.len().min(self.layout.rec_rows * page::REC_COLS) } else { 0 }
    }

    /// Enter, Ctrl+Enter or a click on a recommended entry: open the document, or show it in its folder.
    pub(super) fn activate_rec(&mut self, j: usize, how: How, cx: &mut Context<Self>) {
        if !self.live() {
            return;
        }
        let Some(entry) = self.recs.get(j).cloned() else { return };
        match (entry.pick.source, how) {
            (Source::File(path), How::Open) => {
                Self::open_in_shell(path);
                self.finish(cx);
            }
            (Source::File(path), How::ShowInFolder) => self.show_app_location(path, cx),
            (Source::App(id), how) => self.activate_app(AppEntry { id, name: entry.pick.name }, how, cx),
        }
    }

    // ------------------------------------------------------------------ the search field

    /// The search field at the top of the panel: a pill, 36 px high, with the keyboard in it. (While the island's glass has grown into
    /// the panel the field stands in the island's row instead and this room holds the header: `start_row.rs`.)
    pub(super) fn render_search_field(&mut self, pal: Palette, frost: bool, cx: &App) -> impl IntoElement {
        let win11 = super::super::skin::win11();
        let h = if win11 { 31.0 } else { page::SEARCH_H };
        let rad = if win11 { 15.5 } else { page::SEARCH_RADIUS };
        let px_side = if win11 { 32.0 } else { page::SIDE_PAD };
        let pt_top = if win11 { 22.0 } else { page::TOP_PAD };
        let pill = h_flex()
            .h(px(h))
            .w_full()
            .px(px(if win11 { 16. } else { 14. }))
            .gap_2()
            .items_center()
            .rounded(px(rad))
            .bg(pal.field_fill().hsla())
            .border_1()
            .border_color(pal.separator().hsla())
            .relative()
            // the New Year's frost (seasonal.rs)
            .children((!win11 && frost).then(|| crate::seasonal::frost(page::SEARCH_RADIUS, pal.mix < 0.5)))
            .child(Icon::new(L::Search).size(if win11 { px(16.) } else { icon::MD }).text_color(pal.text_secondary().hsla()))
            .child(div().flex_1().min_w_0().text_size(px(if win11 { 13. } else { 14. })).child(crate::text_menu::input(&self.input).appearance(false).font_family(rf_ui::theme::system_font(cx))));
        div().flex_shrink_0().px(px(px_side)).pt(px(pt_top)).child(pill)
    }

    // ------------------------------------------------------------------ the buttons that change the page

    /// "Tümü" (home to all apps) or "Geri" (back): a small soft button with a chevron and a keyboard stop.
    fn page_button(&self, id: &'static str, label: &'static str, back: bool, pal: Palette, _theme: ThemePalette, cx: &mut Context<Self>, activate: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static) -> Stateful<Div> {
        let (hover, pressed, ring) = (pal.hover_fill().hsla(), pal.pressed_fill().hsla(), pal.ring());
        let secondary = pal.text_secondary().hsla();
        h_flex()
            .id(id)
            .h(px(28.))
            .px(px(8.))
            .gap(px(4.))
            .items_center()
            .rounded(px(6.))
            // (room for the keyboard ring, which is the border's colour)
            .border_2()
            .border_color(transparent_black())
            .cursor_pointer()
            .track_focus(&self.page_focus)
            .focus_visible(move |s| s.border_color(ring))
            .hover(move |s| s.bg(hover))
            .active(move |s| s.bg(pressed))
            .when(back, |d| d.child(Icon::new(L::ChevronLeft).size(icon::XS).text_color(secondary)))
            .child(div().text_size(px(12.)).child(label))
            .when(!back, |d| d.child(Icon::new(L::ChevronRight).size(icon::XS).text_color(secondary)))
            .on_click(cx.listener(move |this, _, window, cx| activate(this, window, cx)))
    }

    // ------------------------------------------------------------------ the home page

    /// One tile of the pinned grid: the icon, the name under it on up to two centred lines. A click starts the app (not the click that
    /// ends a drag), a press that moves is picked up for a drag (`start_drag.rs`), a right click opens the app menu.
    fn pin_tile(&mut self, i: usize, app: &AppEntry, pal: Palette, theme: ThemePalette, cx: &mut Context<Self>) -> Stateful<Div> {
        let (hover, sel_fill) = (pal.hover_fill().hsla(), theme.selection);
        let selected = self.spot == Some(Spot::Pin(i));
        let icon = self.app_picture(app, page::TILE_ICON, pal, cx);
        let (a1, a2, a3) = (app.clone(), app.clone(), app.clone());
        v_flex()
            .id(("pin", i))
            .relative()
            .w(px(self.dims.cell))
            .h(px(page::TILE_H))
            .flex_shrink_0()
            .items_center()
            .pt(px(12.))
            .gap(px(6.))
            .rounded(px(8.))
            .cursor_pointer()
            .when(selected, |d| d.bg(sel_fill).child(theme::selection_pill(&theme)))
            .when(!selected, |d| d.hover(move |s| s.bg(hover)))
            .child(icon)
            // the name under the icon: up to two centred lines
            .child(div().w_full().h(px(30.)).px(px(6.)).text_size(px(12.)).line_height(px(15.)).text_center().line_clamp(2).child(app.name.clone()))
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.click_allowed() {
                    this.launch_app(a1.clone(), cx)
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    let origin = this.tile_origin(i);
                    this.drag_press(drag::Picked::Pin { app: a3.clone(), slot: i }, ev.position, origin, cx)
                }),
            )
            .on_mouse_down(MouseButton::Right, cx.listener(move |this, ev: &MouseDownEvent, _, cx| this.open_menu(a2.clone(), ev.position, cx)))
    }

    /// Tile `i` of the pinned grid: an app's or a folder's.
    fn grid_tile(&mut self, i: usize, pal: Palette, theme: ThemePalette, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        if let Some(f) = self.folder_at(i).cloned() {
            return Some(self.folder_tile(i, &f, pal, theme, cx));
        }
        let app = self.pin_cells.get(i).and_then(|&a| self.apps.get(a)).cloned()?;
        Some(self.pin_tile(i, &app, pal, theme, cx))
    }

    pub(super) fn render_home(&mut self, pal: Palette, theme: ThemePalette, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        if !self.apps_ready {
            let text = if self.apps_failed && !self.loading { t!("Uygulama listesi okunamadı. Yeniden denemek için paneli kapatıp açın.") } else { t!("Uygulamalar yükleniyor…") };
            return div().px(px(PAD)).text_color(pal.text_secondary().hsla()).child(text).into_any_element();
        }
        if super::super::skin::win11() {
            return self.render_home_win11(pal, theme, cx);
        }
        let secondary = pal.text_secondary().hsla();
        let text = pal.text().hsla();
        let (hover, sel_fill) = (pal.hover_fill().hsla(), theme.selection);

        // what the window's height pays for: the grid's rows, the recommended rows (the room of a section that has not been read yet is
        // kept, so that the grid does not grow when it arrives)
        let pins = self.pin_cells.len();
        let for_layout = if !self.recs_wanted {
            0
        } else if self.recs_loaded {
            self.recs.len()
        } else {
            page::REC_MAX
        };
        // (the window is taller than the panel by the gap and the island's row while the island's glass has grown into it: `grow_host.rs`)
        // (and a panel that has given up its own bottom row to the island's row has the height it had: the layout counts the row back in)
        let panel_h = f32::from(window.viewport_size().height) - crate::dock::grow_host::extra_bottom(cx) + crate::dock::grow_host::own_row_given_up(cx);
        let room = page::page_room(panel_h, self.notice.is_some());
        // (an app started while the panel is open widens the middle island: the panel is placed again with the width that is left, and its
        // tiles go by the same one)
        self.dims = super::dims(cx);
        let layout = if self.overview { page::overview_layout_in(self.dims, room, pins) } else { page::home_layout_in(self.dims, room, pins, for_layout) };
        self.layout = layout;
        self.grid_page = page::clamp_page(self.grid_page, layout.pages);
        if let Some(Spot::Rec(j)) = self.spot
            && j >= self.rec_shown()
        {
            self.spot = None;
        }

        // ---- the pinned grid: one page of it, rows of six tiles
        let range = page::page_range(self.grid_page, layout.per_page, pins);
        let shown: Vec<usize> = range.collect();
        let mut grid = v_flex().id("pins").relative().w_full().flex_shrink_0().h(px(layout.rows as f32 * page::TILE_H)).on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
            // (no page is turned under a tile that is held: its slots are those of the page it was picked up from)
            if this.layout.pages < 2 || !this.live() || this.drag_active() {
                return;
            }
            let dy = f32::from(ev.delta.pixel_delta(px(20.)).y);
            let turn = this.wheel.feed(dy, crate::dock::backdrop::now_ms());
            if turn != 0 {
                let to = page::turned(this.grid_page, this.layout.pages, turn);
                if to != this.grid_page {
                    this.grid_page = to;
                    // (a cursor on a pin of the page that left would start an app that is not on the screen)
                    this.spot = page::spot_after_turn(this.spot);
                    cx.notify();
                }
            }
        }));
        if pins == 0 && !self.overview {
            grid = grid.child(div().h(px(44.)).flex().items_center().text_color(secondary).child(t!("Henüz sabitlenmiş uygulama yok. Bir uygulamaya sağ tıklayıp (ya da Menü tuşuna basıp) “Başlat'a sabitle”yi seçin.")));
        }
        // where the pointer is on the grid is known from its bounds of the last frame (a drag judges the slots by them)
        grid = grid.child(self.grid_probe());
        if let Some(held) = self.held_pin() {
            // A tile is held for a drag: the others stand at their own places, which slide when the held tile is carried over the grid
            // (the held tile itself is drawn by the panel, following the pointer), and the cell it would land in is marked quietly.
            let now = crate::dock::backdrop::now_ms();
            if self.sliding(now) {
                window.request_animation_frame();
            }
            // held on the middle of another tile: that tile is marked (the app goes into its folder); else the cell it would land in
            if let Some((col, row)) = self.onto_cell() {
                grid = grid.child(div().absolute().left(px(col * self.dims.cell + 6.0)).top(px(row * page::TILE_H + 4.0)).w(px(self.dims.cell - 12.0)).h(px(page::TILE_H - 8.0)).rounded(px(10.)).border_2().border_color(pal.ring()).bg(hover));
            } else if let Some((col, row)) = self.landing_cell() {
                grid = grid.child(div().absolute().left(px(col * self.dims.cell)).top(px(row * page::TILE_H)).w(px(self.dims.cell)).h(px(page::TILE_H)).rounded(px(8.)).bg(hover));
            }
            for (local, &i) in shown.iter().enumerate() {
                if i == held {
                    continue;
                }
                let (col, row) = self.slide_cell(local, now);
                let Some(tile) = self.grid_tile(i, pal, theme, cx) else { continue };
                grid = grid.child(tile.absolute().left(px(col * self.dims.cell)).top(px(row * page::TILE_H)));
            }
        } else {
            for row in shown.chunks(self.dims.cols) {
                let mut line = h_flex().h(px(page::TILE_H)).flex_shrink_0();
                for &i in row {
                    let Some(tile) = self.grid_tile(i, pal, theme, cx) else { continue };
                    line = line.child(tile);
                }
                grid = grid.child(line);
            }
        }
        // the dots at the grid's right edge, in the padding: one for each page
        if layout.pages > 1 {
            let mut dots = v_flex().absolute().right(px(-(page::SIDE_PAD - 4.0))).top_0().h_full().justify_center();
            for p in 0..layout.pages {
                let on = p == self.grid_page;
                dots = dots.child(
                    div()
                        .id(("pins-page", p))
                        .size(px(16.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .child(div().size(px(6.)).rounded_full().bg(if on { text } else { secondary.opacity(0.45) }))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if this.live() {
                                this.grid_page = p;
                                this.spot = page::spot_after_turn(this.spot);
                                cx.notify();
                            }
                        })),
                );
            }
            grid = grid.child(dots);
        }

        // ---- "Önerilenler"
        let recommended = (layout.rec_rows > 0).then(|| {
            let block = v_flex().w_full().mt(px(page::SECTION_GAP)).h(px(page::HEAD_H + layout.rec_rows as f32 * page::REC_ROW_H)).flex_shrink_0();
            if !self.recs_loaded {
                return block.into_any_element();
            }
            let shown_n = self.rec_shown();
            let entries: Vec<RecEntry> = self.recs.iter().take(shown_n).cloned().collect();
            let mut col = v_flex().w_full();
            for (r, pair) in entries.chunks(page::REC_COLS).enumerate() {
                let mut line = h_flex().h(px(page::REC_ROW_H)).w_full();
                for (c, entry) in pair.iter().enumerate() {
                    let j = r * page::REC_COLS + c;
                    let selected = self.spot == Some(Spot::Rec(j));
                    let icon = match &entry.pick.source {
                        Source::File(path) => self.picture(rec_key(path), IconSource::File(path.clone()), &entry.pick.name, 32.0, pal, cx),
                        Source::App(id) => self.app_picture(&AppEntry { id: id.clone(), name: entry.pick.name.clone() }, 32.0, pal, cx),
                    };
                    line = line.child(
                        h_flex()
                            .id(("rec", j))
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .h(px(page::REC_ROW_H))
                            .px(px(8.))
                            .gap(px(12.))
                            .items_center()
                            .rounded(px(8.))
                            .cursor_pointer()
                            .when(selected, |d| d.bg(sel_fill).child(theme::selection_pill(&theme)))
                            .when(!selected, |d| d.hover(move |s| s.bg(hover)))
                            .child(div().size(px(32.)).flex_shrink_0().flex().items_center().justify_center().child(icon))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(div().text_size(px(13.)).truncate().child(entry.pick.name.clone()))
                                    .child(div().text_size(px(12.)).text_color(secondary).truncate().child(entry.line.clone())),
                            )
                            .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                                if this.click_allowed() {
                                    this.activate_rec(j, if ev.modifiers().control { How::ShowInFolder } else { How::Open }, cx)
                                }
                            }))
                            // a press that moves is a real file drag (a file only: an app among the recommended has nothing to drop)
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                    if let Some(Source::File(path)) = this.recs.get(j).map(|e| e.pick.source.clone()) {
                                        this.drag_press(drag::Picked::Rec { path }, ev.position, None, cx);
                                    }
                                }),
                            ),
                    );
                }
                if pair.len() < page::REC_COLS {
                    line = line.child(div().flex_1());
                }
                col = col.child(line);
            }
            block.child(div().h(px(page::HEAD_H)).flex().items_center().child(heading(t!("Önerilenler"), text))).child(col).into_any_element()
        });

        // (an open folder stands over the page: the page fades out under it, so that the folder's glass shows the glass and not the tiles)
        let folder_open = self.folder.is_some();
        v_flex()
            .size_full()
            .px(px(PAD))
            .when(folder_open, |d| d.opacity(0.08))
            .when(!self.overview || pins > 0, |d| d
                .child(h_flex().h(px(page::HEAD_H)).flex_shrink_0().items_center().justify_between().child(heading(t!("Sabitlenenler"), text))
                    .when(!self.overview, |h| h.child(self.page_button("start-all", t!("Tümü"), false, pal, theme, cx, |this, window, cx| this.set_page(Page::All, window, cx)))))
                .child(grid))
            .children(recommended)
            .when(self.overview, |d| d.child(self.apps_section(pal, theme, true, pins > 0, cx)))
            .into_any_element()
    }

    /// Single-page Windows 11 26300 Start menu measured from `native-start.txt` (`NATIVE.md`):
    /// Pinned (2 rows of 6, 96×84 cells, Show all), Recommended (2×2, 268×56, 20 gap, Show all),
    /// and All (Category / Grid / List view switcher 142×34; Category cards 156×104, 22 gap) on one scrolling page.
    fn render_home_win11(&mut self, pal: Palette, _theme: ThemePalette, cx: &mut Context<Self>) -> AnyElement {
        let dark = pal.mix < 0.5;
        let text = pal.text().hsla();
        let secondary = pal.text_secondary().hsla();
        let hover = super::super::skin::plate_hover(dark).hsla();
        let pressed = super::super::skin::plate_pressed(dark).hsla();
        let card_bg = if dark { gpui::hsla(0.0, 0.0, 1.0, 0.045) } else { gpui::hsla(0.0, 0.0, 0.0, 0.03) };
        let card_border = super::super::skin::flyout_border(dark).hsla();
        let ring = pal.ring();

        let toggle_btn = |id: &'static str, label: &'static str| {
            h_flex()
                .id(id)
                .h(px(30.))
                .px(px(12.))
                .gap(px(4.))
                .items_center()
                .justify_center()
                .rounded(px(4.))
                .bg(card_bg)
                .border_1()
                .border_color(card_border)
                .focus_visible(move |s| s.border_color(ring))
                .cursor_pointer()
                .text_size(px(12.))
                .text_color(text)
                .hover(move |s| s.bg(hover))
                .active(move |s| s.bg(pressed))
                .child(label)
        };

        // 1. Pinned (6 columns, 96 × 84 cells, 32 px icon, 12 dip name)
        let pins_total = self.pin_cells.len();
        let pins_limit = if self.win11_pins_all { pins_total } else { pins_total.min(12) };
        let mut pin_rows = v_flex().w_full();
        for row_idx in (0..pins_limit).step_by(6) {
            let mut line = h_flex().w_full().h(px(84.));
            for i in row_idx..(row_idx + 6).min(pins_limit) {
                let Some(app) = self.pin_cells.get(i).and_then(|&a| self.apps.get(a)).cloned() else { continue };
                // M11: folders open the folder overlay instead of launching their first app.
                let folder_opt = self.pin_folders.get(i).and_then(Option::as_ref).cloned();
                let (tile_icon, tile_name): (AnyElement, SharedString) = if let Some(f) = &folder_opt {
                    let mut mini = v_flex().size(px(36.)).p(px(4.)).gap(px(2.)).rounded(px(6.)).bg(card_bg).border_1().border_color(card_border).items_center().justify_center();
                    for pair in f.apps.iter().take(4).copied().collect::<Vec<_>>().chunks(2) {
                        let mut mr = h_flex().gap(px(2.));
                        for &ai in pair {
                            if let Some(a) = self.apps.get(ai).cloned() {
                                mr = mr.child(self.app_picture(&a, 12.0, pal, cx));
                            }
                        }
                        mini = mini.child(mr);
                    }
                    (mini.into_any_element(), f.name.clone().into())
                } else {
                    (self.app_picture(&app, 32.0, pal, cx).into_any_element(), app.name.clone().into())
                };
                let (a1, a2) = (app.clone(), app.clone());
                let is_folder = folder_opt.is_some();
                line = line.child(
                    v_flex()
                        .id(("win11-pin", i))
                        .w(px(96.))
                        .h(px(84.))
                        .flex_shrink_0()
                        .items_center()
                        .pt(px(12.))
                        .gap(px(6.))
                        .rounded(px(4.))
                        .cursor_pointer()
                        .border_2()
                        .border_color(transparent_black())
                        .focus_visible(move |s| s.border_color(ring))
                        .hover(move |s| s.bg(hover))
                        .active(move |s| s.bg(pressed))
                        .child(tile_icon)
                        .child(div().w_full().px(px(6.)).text_size(px(12.)).line_height(px(15.)).text_center().line_clamp(2).text_color(text).child(tile_name))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if this.click_allowed() {
                                if is_folder {
                                    this.open_folder(i, cx);
                                } else {
                                    this.launch_app(a1.clone(), cx);
                                }
                            }
                        }))
                        .on_mouse_down(MouseButton::Right, cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            if is_folder {
                                this.open_folder_menu(i, ev.position, cx);
                            } else {
                                this.open_menu(a2.clone(), ev.position, cx);
                            }
                        })),
                );
            }
            pin_rows = pin_rows.child(line);
        }

        let pinned_section = v_flex()
            .w_full()
            .child(
                h_flex()
                    .h(px(36.))
                    .pl(px(62.))
                    .pr(px(52.))
                    .items_center()
                    .justify_between()
                    .child(heading(t!("Sabitlenenler"), text))
                    .when(pins_total > 12, |h| {
                        let label = if self.win11_pins_all { t!("Daha az göster") } else { t!("Tümünü göster") };
                        h.child(toggle_btn("win11-pins-more", label).on_click(cx.listener(|this, _, _, cx| {
                            this.win11_pins_all = !this.win11_pins_all;
                            cx.notify();
                        })))
                    }),
            )
            .child(div().pl(px(31.)).child(pin_rows));

        // 2. Recommended (2 columns, 268 × 56 cells, 20 gap)
        let recs_total = if self.recs_wanted && self.recs_loaded { self.recs.len() } else { 0 };
        let recs_limit = if self.win11_recs_all { recs_total } else { recs_total.min(4) };
        let mut rec_rows = v_flex().w_full().gap(px(4.));
        if recs_limit > 0 {
            let entries: Vec<RecEntry> = self.recs.iter().take(recs_limit).cloned().collect();
            for (r, pair) in entries.chunks(2).enumerate() {
                let mut line = h_flex().w_full().gap(px(20.));
                for (c, entry) in pair.iter().enumerate() {
                    let j = r * 2 + c;
                    let icon = match &entry.pick.source {
                        Source::File(path) => self.picture(rec_key(path), IconSource::File(path.clone()), &entry.pick.name, 32.0, pal, cx),
                        Source::App(id) => self.app_picture(&AppEntry { id: id.clone(), name: entry.pick.name.clone() }, 32.0, pal, cx),
                    };
                    line = line.child(
                        h_flex()
                            .id(("win11-rec", j))
                            .w(px(268.))
                            .h(px(56.))
                            .flex_shrink_0()
                            .px(px(10.))
                            .gap(px(12.))
                            .items_center()
                            .rounded(px(4.))
                            .border_1()
                            .border_color(transparent_black())
                            .focus_visible(move |s| s.border_color(ring))
                            .cursor_pointer()
                            .hover(move |s| s.bg(hover))
                            .active(move |s| s.bg(pressed))
                            .child(div().size(px(32.)).flex_shrink_0().flex().items_center().justify_center().child(icon))
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .child(div().text_size(px(12.)).text_color(text).truncate().child(entry.pick.name.clone()))
                                    .child(div().text_size(px(11.)).text_color(secondary).truncate().child(entry.line.clone())),
                            )
                            .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                                if this.click_allowed() {
                                    this.activate_rec(j, if ev.modifiers().control { How::ShowInFolder } else { How::Open }, cx)
                                }
                            })),
                    );
                }
                rec_rows = rec_rows.child(line);
            }
        }
        let rec_section = self.recs_wanted.then(|| {
            v_flex()
                .w_full()
                .mt(px(18.))
                .child(
                    h_flex()
                        .h(px(36.))
                        .pl(px(62.))
                        .pr(px(52.))
                        .items_center()
                        .justify_between()
                        .child(heading(t!("Önerilenler"), text))
                        .when(recs_total > 4, |h| {
                            let label = if self.win11_recs_all { t!("Daha az göster") } else { t!("Tümünü göster") };
                            h.child(toggle_btn("win11-recs-more", label).on_click(cx.listener(|this, _, _, cx| {
                                this.win11_recs_all = !this.win11_recs_all;
                                cx.notify();
                            })))
                        }),
                )
                .when(recs_limit > 0, |d| d.child(div().pl(px(51.)).child(rec_rows)))
        });

        // 3. All section (view chooser: Category / Grid / List) — single page scroll virtualization (M12 / B-FIX3 #7):
        // compute only the rows intersecting the outer scroll viewport, keeping exact top/bottom spacers.
        let scroll_y = (-f32::from(self.win11_scroll.offset().y)).max(0.0);
        let view_h = f32::from(self.win11_scroll.bounds().size.height).max(480.0);
        let pins_rows_n = pins_limit.div_ceil(6);
        let recs_rows_n = recs_limit.div_ceil(2);
        let all_section_top = 36.0 + (pins_rows_n as f32) * 84.0
            + if self.recs_wanted { 18.0 + 36.0 + (recs_rows_n as f32) * 60.0 } else { 0.0 }
            + 18.0 + 40.0 + 6.0;
        let view_label = self.win11_all_view.label();
        let all_body: AnyElement = match self.win11_all_view {
            Win11AllView::Category => {
                let mut cats: Vec<(&'static str, Vec<AppEntry>)> = Vec::new();
                for app in self.apps.iter() {
                    let cat = win11_category(app);
                    if let Some((_, list)) = cats.iter_mut().find(|(c, _)| *c == cat) {
                        list.push(app.clone());
                    } else {
                        cats.push((cat, vec![app.clone()]));
                    }
                }
                let chunks: Vec<&[(&'static str, Vec<AppEntry>)]> = cats.chunks(3).collect();
                let row_h = 104.0 + 20.0 + 14.0;
                let range = win11_visible_range(scroll_y, view_h, all_section_top, row_h, chunks.len(), 2);
                let top_pad = (range.start as f32) * row_h;
                let bot_pad = (chunks.len().saturating_sub(range.end) as f32) * row_h;
                let mut grid = v_flex().w_full().pl(px(62.)).gap(px(14.));
                if top_pad > 0.0 {
                    grid = grid.child(div().h(px(top_pad)).flex_shrink_0());
                }
                for chunk in &chunks[range] {
                    let mut row = h_flex().gap(px(22.));
                    for (cat_name, apps) in *chunk {
                        let big_n = apps.len().min(2);
                        let small_n = apps.len().saturating_sub(2).min(4);
                        let mut top_icons = h_flex().gap(px(8.)).items_center().justify_center();
                        for app in apps.iter().take(big_n) {
                            let ic = self.app_picture(app, 44.0, pal, cx);
                            let (a1, a2) = (app.clone(), app.clone());
                            top_icons = top_icons.child(
                                div()
                                    .id(SharedString::from(format!("w11c-{}", app.id)))
                                    .size(px(54.))
                                    .rounded(px(6.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover))
                                    .child(ic)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if this.click_allowed() {
                                            this.launch_app(a1.clone(), cx)
                                        }
                                    }))
                                    .on_mouse_down(MouseButton::Right, cx.listener(move |this, ev: &MouseDownEvent, _, cx| this.open_menu(a2.clone(), ev.position, cx))),
                            );
                        }
                        let mut bot_icons = h_flex().gap(px(6.)).items_center().justify_center();
                        for app in apps.iter().skip(2).take(small_n) {
                            let ic = self.app_picture(app, 18.0, pal, cx);
                            let a1 = app.clone();
                            bot_icons = bot_icons.child(
                                div()
                                    .id(SharedString::from(format!("w11cs-{}", app.id)))
                                    .size(px(22.))
                                    .rounded(px(4.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover))
                                    .child(ic)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        if this.click_allowed() {
                                            this.launch_app(a1.clone(), cx)
                                        }
                                    })),
                            );
                        }
                        row = row.child(
                            v_flex()
                                .w(px(156.))
                                .gap(px(4.))
                                .items_center()
                                .child(
                                    v_flex()
                                        .w(px(156.))
                                        .h(px(104.))
                                        .rounded(px(8.))
                                        .bg(card_bg)
                                        .border_1()
                                        .border_color(card_border)
                                        .items_center()
                                        .justify_center()
                                        .gap(px(4.))
                                        .child(top_icons)
                                        .when(small_n > 0, |d| d.child(bot_icons)),
                                )
                                .child(div().text_size(px(12.)).text_color(secondary).truncate().child(*cat_name)),
                        );
                    }
                    grid = grid.child(row);
                }
                if bot_pad > 0.0 {
                    grid = grid.child(div().h(px(bot_pad)).flex_shrink_0());
                }
                grid.into_any_element()
            }
            Win11AllView::Grid => {
                let apps: Vec<AppEntry> = self.apps.iter().cloned().collect();
                let total_rows = apps.len().div_ceil(6);
                let row_h = 84.0;
                let range = win11_visible_range(scroll_y, view_h, all_section_top, row_h, total_rows, 2);
                let top_pad = (range.start as f32) * row_h;
                let bot_pad = (total_rows.saturating_sub(range.end) as f32) * row_h;
                let mut grid = v_flex().w_full().pl(px(31.));
                if top_pad > 0.0 {
                    grid = grid.child(div().h(px(top_pad)).flex_shrink_0());
                }
                for r_i in range {
                    let start_i = r_i * 6;
                    let end_i = (start_i + 6).min(apps.len());
                    let mut line = h_flex().w_full().h(px(row_h)).flex_shrink_0();
                    for (c_i, app) in apps[start_i..end_i].iter().enumerate() {
                        let ic = self.app_picture(app, 32.0, pal, cx);
                        let (a1, a2) = (app.clone(), app.clone());
                        line = line.child(
                            v_flex()
                                .id(("win11-allg", start_i + c_i))
                                .w(px(96.))
                                .h(px(row_h))
                                .flex_shrink_0()
                                .items_center()
                                .pt(px(12.))
                                .gap(px(6.))
                                .rounded(px(4.))
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover))
                                .active(move |s| s.bg(pressed))
                                .child(ic)
                                .child(div().w_full().px(px(6.)).text_size(px(12.)).line_height(px(15.)).text_center().line_clamp(2).text_color(text).child(app.name.clone()))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if this.click_allowed() {
                                        this.launch_app(a1.clone(), cx)
                                    }
                                }))
                                .on_mouse_down(MouseButton::Right, cx.listener(move |this, ev: &MouseDownEvent, _, cx| this.open_menu(a2.clone(), ev.position, cx))),
                        );
                    }
                    grid = grid.child(line);
                }
                if bot_pad > 0.0 {
                    grid = grid.child(div().h(px(bot_pad)).flex_shrink_0());
                }
                grid.into_any_element()
            }
            Win11AllView::List => {
                // Single-page scroll virtualization (no nested scrolling container).
                let row_h = 38.0;
                let n = self.rows.len();
                let range = win11_visible_range(scroll_y, view_h, all_section_top, row_h, n, 4);
                let top_pad = (range.start as f32) * row_h;
                let bot_pad = (n.saturating_sub(range.end) as f32) * row_h;
                let rows_slice: Vec<(usize, Row)> = range.filter_map(|r| self.rows.get(r).cloned().map(|row| (r, row))).collect();
                let mut list = v_flex().w_full().pl(px(48.)).pr(px(48.));
                if top_pad > 0.0 {
                    list = list.child(div().h(px(top_pad)).flex_shrink_0());
                }
                for (r, row) in rows_slice {
                    let el = match row {
                        Row::Header(h) => div()
                            .h(px(row_h))
                            .px(px(10.))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(secondary)
                            .child(h)
                            .into_any_element(),
                        Row::App(ai) => {
                            let Some(app) = self.apps.get(ai).cloned() else { continue };
                            let ic = self.app_picture(&app, 24.0, pal, cx);
                            let (a1, a2) = (app.clone(), app.clone());
                            h_flex()
                                .id(("win11-alll", r))
                                .h(px(row_h))
                                .px(px(10.))
                                .gap(px(12.))
                                .flex_shrink_0()
                                .items_center()
                                .rounded(px(4.))
                                .cursor_pointer()
                                .hover(move |s| s.bg(hover))
                                .child(ic)
                                .child(div().flex_1().min_w_0().truncate().text_size(px(13.)).text_color(text).child(app.name))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if this.click_allowed() {
                                        this.launch_app(a1.clone(), cx)
                                    }
                                }))
                                .on_mouse_down(MouseButton::Right, cx.listener(move |this, ev: &MouseDownEvent, _, cx| this.open_menu(a2.clone(), ev.position, cx)))
                                .into_any_element()
                        }
                    };
                    list = list.child(el);
                }
                if bot_pad > 0.0 {
                    list = list.child(div().h(px(bot_pad)).flex_shrink_0());
                }
                list.into_any_element()
            }
        };

        let all_section = v_flex()
            .w_full()
            .mt(px(18.))
            .pb(px(16.))
            .child(
                h_flex()
                    .h(px(40.))
                    .pl(px(62.))
                    .pr(px(52.))
                    .items_center()
                    .justify_between()
                    .child(heading(t!("Tümü"), text))
                    .child(
                        h_flex()
                            .id("win11-view-switch")
                            .w(px(142.))
                            .h(px(34.))
                            .px(px(10.))
                            .items_center()
                            .justify_between()
                            .rounded(px(4.))
                            .bg(card_bg)
                            .border_1()
                            .border_color(card_border)
                            .focus_visible(move |s| s.border_color(ring))
                            .cursor_pointer()
                            .text_size(px(12.))
                            .text_color(text)
                            .hover(move |s| s.bg(hover))
                            .active(move |s| s.bg(pressed))
                            .child(div().truncate().child(view_label))
                            .child(Icon::new(L::ChevronDown).size(px(12.)).text_color(secondary))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.win11_all_view = this.win11_all_view.next();
                                cx.notify();
                            })),
                    ),
            )
            .child(div().mt(px(6.)).child(all_body));

        v_flex()
            .id("start-win11-scroll")
            .track_scroll(&self.win11_scroll)
            .size_full()
            .overflow_y_scroll()
            .child(pinned_section)
            .children(rec_section)
            .child(all_section)
            .into_any_element()
    }

    pub(super) fn render_all(&mut self, pal: Palette, theme: ThemePalette, cx: &mut Context<Self>) -> AnyElement {
        if !self.apps_ready {
            let text = if self.apps_failed && !self.loading { t!("Uygulama listesi okunamadı. Yeniden denemek için paneli kapatıp açın.") } else { t!("Uygulamalar yükleniyor…") };
            return div().px(px(PAD)).text_color(pal.text_secondary().hsla()).child(text).into_any_element();
        }
        div().size_full().flex().flex_col().px(px(PAD)).child(self.apps_section(pal, theme, false, false, cx)).into_any_element()
    }

    fn apps_section(&self, pal: Palette, theme: ThemePalette, overview: bool, after_pins: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let n = self.rows.len();
        let list = uniform_list(
            "start-all-apps",
            n,
            cx.processor(move |this, range: std::ops::Range<usize>, _window, cx| {
                let pal = super::super::panel::palette(cx);
                let theme = theme_of(pal);
                let (hover, sel_fill) = (pal.hover_fill().hsla(), theme.selection);
                let wanted: Vec<(usize, Row)> = range.filter_map(|r| this.rows.get(r).cloned().map(|row| (r, row))).collect();
                wanted
                    .into_iter()
                    .map(|(r, row)| match row {
                        Row::Header(h) => div()
                            .id(("start-header", r))
                            .h(px(ROW_H))
                            .flex()
                            .items_center()
                            .px(px(10.))
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(pal.text_secondary().hsla())
                            .child(h)
                            .rounded(px(6.))
                            .hover(move |s| s.bg(hover))
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, window, cx| this.open_alphabet(window, cx)))
                            .into_any_element(),
                        Row::App(ai) => {
                            let Some(app) = this.apps.get(ai).cloned() else { return div().h(px(ROW_H)).into_any_element() };
                            let selected = this.cursor == Some(Cursor::App(ai));
                            let icon = this.app_picture(&app, 24.0, pal, cx);
                            let (a1, a2, a3) = (app.clone(), app.clone(), app.clone());
                            h_flex()
                                .id(("start-app", r))
                                .relative()
                                .h(px(ROW_H))
                                .px(px(10.))
                                .gap_3()
                                .items_center()
                                .rounded(px(8.))
                                .cursor_pointer()
                                .when(selected, |d| d.bg(sel_fill).child(theme::selection_pill(&theme)))
                                .when(!selected, |d| d.hover(move |s| s.bg(hover)))
                                .child(icon)
                                .child(div().flex_1().min_w_0().truncate().text_sm().child(app.name.clone()))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if this.click_allowed() {
                                        this.launch_app(a1.clone(), cx)
                                    }
                                }))
                                // a press that moves picks the app up (to the dock, or out of the panel as a shortcut)
                                .on_mouse_down(MouseButton::Left, cx.listener(move |this, ev: &MouseDownEvent, _, cx| this.drag_press(drag::Picked::Listed { app: a3.clone() }, ev.position, None, cx)))
                                .on_mouse_down(MouseButton::Right, cx.listener(move |this, ev: &MouseDownEvent, _, cx| this.open_menu(a2.clone(), ev.position, cx)))
                                .into_any_element()
                        }
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .track_scroll(&self.list_scroll)
        .flex_1()
        .min_h_0();

        let button = if overview {
            self.page_button("start-index", "A–Z", false, pal, theme, cx, |this, window, cx| this.open_alphabet(window, cx))
        } else {
            self.page_button("start-back", t!("Geri"), true, pal, theme, cx, |this, window, cx| this.set_page(Page::Home, window, cx))
        };
        v_flex()
            .w_full()
            .flex_1()
            .min_h_0()
            .when(after_pins, |d| d.mt(px(page::SECTION_GAP)))
            .child(h_flex().h(px(page::HEAD_H)).flex_shrink_0().items_center().justify_between().child(heading(t!("Tüm uygulamalar"), pal.text().hsla())).child(button))
            .child(div().h(px(8.)).flex_shrink_0())
            .child(v_flex().relative().flex_1().min_h_0()
                .child(list)
                .when(cx.global::<crate::settings::Settings>().show_scrollbar, |d| {
                    d.child(Scrollbar::list("start-apps-scrollbar", &self.list_scroll, crate::folder_view::scrollbar_mode()))
                }))
            .child(div().h(px(12.)).flex_shrink_0())
    }

    pub(super) fn render_alphabet(&self, pal: Palette, theme: ThemePalette, cx: &mut Context<Self>) -> AnyElement {
        let (hover, text, secondary) = (pal.hover_fill().hsla(), pal.text().hsla(), pal.text_secondary().hsla());
        let cells = startlist::jump_index(&self.rows, self.turkish);
        let mut grid = v_flex().items_center().w_full().py(px(16.));
        for (line, items) in cells.chunks(INDEX_COLS).enumerate() {
            let mut row = h_flex().w(px(44. * INDEX_COLS as f32)).flex_shrink_0();
            for (column, &(label, target)) in items.iter().enumerate() {
                let i = line * INDEX_COLS + column;
                let cell = div().id(("start-index-cell", i)).size(px(44.)).flex().items_center().justify_center().rounded(px(6.));
                row = row.child(if let Some(target) = target {
                    cell.text_color(text).cursor_pointer().hover(move |s| s.bg(hover))
                        .when(self.alphabet == Some(i), |d| d.bg(theme.selection))
                        .child(label.to_string())
                        .on_click(cx.listener(move |this, _, window, cx| this.jump_to_header(target, window, cx)))
                } else {
                    cell.text_color(secondary.opacity(0.55)).child(label.to_string())
                });
            }
            grid = grid.child(row);
        }
        v_flex().size_full().px(px(PAD))
            .child(h_flex().h(px(page::HEAD_H)).flex_shrink_0().items_center().justify_between().child(heading(t!("Tüm uygulamalar"), text))
                .child(self.page_button("start-index-back", t!("Geri"), true, pal, theme, cx, |this, window, cx| this.close_alphabet(window, cx))))
            .child(div().id("start-alphabet").flex_1().min_h_0().overflow_y_scroll().child(grid))
            .into_any_element()
    }

    // ------------------------------------------------------------------ the bottom row

    /// The bottom row: the account picture and name at the left, the gear (Windows' Settings) and the power button at the right. (While
    /// the island's glass has grown into the panel the panel has no bottom row of its own: the island's row is the glass's, and the same
    /// three stand in a header at the top of the panel, `start_row.rs`.)
    pub(super) fn render_footer(&mut self, pal: Palette, theme: ThemePalette, cx: &mut Context<Self>) -> impl IntoElement {
        if super::super::skin::win11() {
            let power_focus = self.power_focus.clone();
            let power_on = self.power != PowerMenu::Closed;
            let power = self.row_button("start-power", L::Power, power_on, &power_focus, t!("Güç"), 40.0, 18.0, 4.0, pal, theme).on_click(cx.listener(|this, _, _, cx| this.toggle_power(cx)));
            return h_flex().h(px(60.)).flex_shrink_0().px(px(52.)).items_center().justify_between().child(self.account(AVATAR, 13.0, 10.0, pal)).child(power);
        }
        let (settings_focus, power_focus) = (self.settings_focus.clone(), self.power_focus.clone());
        let power_on = self.power != PowerMenu::Closed;
        let gear = self.row_button("start-settings", L::Settings, false, &settings_focus, t!("Ayarlar"), 36.0, 18.0, 8.0, pal, theme).on_click(cx.listener(|this, _, _, cx| this.open_settings(cx)));
        let power = self.row_button("start-power", L::Power, power_on, &power_focus, t!("Güç"), 36.0, 18.0, 8.0, pal, theme).on_click(cx.listener(|this, _, _, cx| this.toggle_power(cx)));
        h_flex().h(px(BOTTOM_H)).flex_shrink_0().px(px(PAD)).gap_2().items_center().child(self.account(AVATAR, 14.0, 12.0, pal)).child(gear).child(power)
    }
}

/// Computes the visible row range for a section inside the single-scrolling Windows 11 Start page,
/// reserving full height with spacers so only rows near the viewport are built (no nested scroll container).
pub(super) fn win11_visible_range(scroll_y: f32, view_h: f32, section_top: f32, row_h: f32, count: usize, overscan: usize) -> std::ops::Range<usize> {
    if count == 0 || row_h <= 0.0 {
        return 0..0;
    }
    let rel_top = (scroll_y - section_top).max(0.0);
    let rel_bot = (scroll_y + view_h - section_top).max(0.0);
    let first = (rel_top / row_h).floor() as usize;
    let last = (rel_bot / row_h).ceil() as usize;
    let start = first.saturating_sub(overscan).min(count);
    let end = last.saturating_add(overscan).min(count);
    start..end.max(start)
}

/// Simple deterministic category bucket for the Windows 11 26300 Start menu's Category view.
pub(super) fn win11_category(app: &AppEntry) -> &'static str {
    let name = app.name.to_lowercase();
    let id = app.id.to_lowercase();
    let has = |keys: &[&str]| keys.iter().any(|k| name.contains(k) || id.contains(k));
    if has(&["code", "terminal", "git", "rust", "studio", "powershell", "cmd", "claude", "codex", "t3", "gemini", "python", "node"]) {
        t!("Geliştirme")
    } else if has(&["chrome", "firefox", "edge", "browser", "telegram", "whatsapp", "discord", "slack", "mail", "outlook", "linkedin", "facebook", "teams"]) {
        t!("İnternet")
    } else if has(&["office", "word", "excel", "powerpoint", "notepad", "note", "docs", "pdf", "calendar", "alarm", "clock", "mail", "onedrive"]) {
        t!("Verimlilik")
    } else if has(&["spotify", "music", "media", "video", "vlc", "itunes", "clipchamp", "photos", "camera", "paint", "xbox", "game", "solitaire", "snip", "sketch"]) {
        t!("Medya")
    } else if has(&["setting", "control panel", "explorer", "task manager", "defender", "security", "system", "registry", "store", "files"]) {
        t!("Sistem")
    } else if has(&["calculator", "calc", "zip", "archive", "compress", "magnifier", "map", "weather", "tool", "utility"]) {
        t!("Yardımcı programlar")
    } else {
        t!("Diğer uygulamalar")
    }
}

#[cfg(test)]
mod tests {
    use super::{AVATAR, Words, avatar_px, keep_icon_on_hide, rec_key, rec_line};
    use rf_win::dock::startrecent::When;
    use rf_win::toasts::Ago;

    fn tr_tr(s: &'static str) -> &'static str {
        s
    }

    fn tr_en(s: &'static str) -> &'static str {
        crate::i18n_en::EN.iter().find(|(k, _)| *k == s).map(|(_, v)| *v).unwrap_or_else(|| panic!("no English pair for {s:?}"))
    }

    const TR: Words = Words { tr: tr_tr, pct: |p| format!("%{p}") };
    const EN: Words = Words { tr: tr_en, pct: |p| format!("{p}%") };

    #[test]
    fn the_second_line_of_a_recommended_entry_is_said_in_both_languages() {
        let say = |w, lang: Words| rec_line(w, "12.11.2026", lang);
        assert_eq!(say(When::Ago(Ago::Now), TR), "Az önce");
        assert_eq!(say(When::Ago(Ago::Now), EN), "Just now");
        assert_eq!(say(When::Ago(Ago::Yesterday), TR), "dün");
        assert_eq!(say(When::Ago(Ago::Yesterday), EN), "yesterday");
        assert_eq!(say(When::Ago(Ago::Date), TR), "12.11.2026");
        assert_eq!(say(When::Ago(Ago::Date), EN), "12.11.2026", "the date is already in the user's own format");
        assert_eq!(say(When::Added, TR), "Son eklenen");
        assert_eq!(say(When::Added, EN), "Recently added");
    }

    /// The counted lines are the file list's own "… ago" texts, because the place of the number and of "ago" is the language's: the
    /// translated words in the Turkish order said "5 Min. her" in German and "5 د منذ" in Arabic.
    #[test]
    fn a_counted_line_puts_the_number_where_the_language_does() {
        let mut wrong = Vec::new();
        for (code, ago, want) in [
            ("tr", Ago::Minutes(5), "5 dakika önce"),
            ("tr", Ago::Hours(3), "3 saat önce"),
            ("en", Ago::Minutes(5), "5 min ago"),
            ("en", Ago::Hours(3), "3 h ago"),
            ("ar", Ago::Minutes(1), "منذ دقيقة"),
            ("ar", Ago::Minutes(5), "منذ 5 دقائق"),
            ("ar", Ago::Hours(2), "منذ ساعتين"),
            ("ar", Ago::Hours(15), "منذ 15 ساعة"),
            ("de-DE", Ago::Minutes(5), "vor 5 Min."),
            ("fr-FR", Ago::Hours(3), "il y a 3 h"),
            ("he-IL", Ago::Minutes(5), "לפני 5 דק׳"),
            ("ja-JP", Ago::Minutes(5), "5 分前"),
        ] {
            crate::i18n::set(crate::i18n::Lang::from_code(code));
            let got = rec_line(When::Ago(ago), "12.11.2026", Words::current());
            if got != want {
                wrong.push(format!("{code} {ago:?}: {got:?}, not {want:?}"));
            }
        }
        crate::i18n::set(crate::i18n::Lang::Tr);
        assert!(wrong.is_empty(), "the Start panel's counted lines:\n{}", wrong.join("\n"));
    }

    #[test]
    fn the_panels_words_have_english_pairs() {
        for key in ["Önerilenler", "Tümü", "Geri", "Sabitlenenler", "Tüm uygulamalar", "Son eklenen", "Az önce", "dk", "sa", "dün", "Başlat'ta önerilenler"] {
            assert!(crate::i18n_en::EN.iter().any(|(k, _)| *k == key), "no English pair for {key:?}");
        }
    }

    #[test]
    fn the_account_picture_is_asked_for_at_the_size_it_is_drawn() {
        assert_eq!(AVATAR, 28.0);
        assert_eq!(avatar_px(1.0), 28);
        assert_eq!(avatar_px(1.5), 42);
        assert_eq!(avatar_px(2.0), 56);
        assert_eq!(avatar_px(0.0), 28, "a scale that was not read is 100 %");
    }

    #[test]
    fn the_recommended_section_is_on_by_default_and_a_file_from_before_it_reads_as_on() {
        use crate::settings::Settings;
        assert!(Settings::default().dock_start_recommended);
        assert!(Settings::parse_lenient_pub("theme = \"dark\"\n").unwrap().dock_start_recommended);
        let off = Settings { dock_start_recommended: false, ..Default::default() };
        let back = Settings::parse_lenient_pub(&toml::to_string_pretty(&off).unwrap()).unwrap();
        assert!(!back.dock_start_recommended, "off survives a save and a load");
        assert!(Settings::parse_lenient_pub("dock_start_recommended = 3\n").unwrap().dock_start_recommended, "a wrong value falls back to the default");
    }

    #[test]
    fn the_start_overview_is_opt_in() {
        use crate::settings::Settings;
        assert!(!Settings::default().dock_start_app_overview);
        assert!(!Settings::parse_lenient_pub("dock_start_recommended = true\n").unwrap().dock_start_app_overview);
        assert!(Settings::parse_lenient_pub("dock_start_app_overview = true\n").unwrap().dock_start_app_overview);
        // the panel's size: 100 % unless chosen, kept through a save and a load
        assert_eq!(Settings::default().dock_start_size, 100);
        assert_eq!(Settings::parse_lenient_pub("theme = \"dark\"\n").unwrap().dock_start_size, 100);
        assert_eq!(Settings::parse_lenient_pub("dock_start_size = 130\n").unwrap().dock_start_size, 130);
    }

    #[test]
    fn a_hidden_panel_keeps_the_apps_and_the_current_recommendations_pictures_only() {
        let key = |p: &str| rec_key(std::path::Path::new(p));
        let now: std::collections::HashSet<String> = [key(r"C:\a\New.docx")].into_iter().collect();
        assert!(keep_icon_on_hide("app:x", &now));
        assert!(keep_icon_on_hide(&key(r"c:\A\new.DOCX"), &now), "the key is case-insensitive like the path");
        assert!(!keep_icon_on_hide(&key(r"C:\a\Old.docx"), &now), "a document that is no longer recommended is let go");
        assert!(!keep_icon_on_hide(r"file:c:\found.txt", &now), "a found file's picture is let go as before");
    }

    #[test]
    fn win11_single_page_visible_range_clips_and_adds_overscan() {
        // Section starts at y=400, 100 rows of 38 dip, viewport 500 dip scrolled to 0 -> rows 0..17 visible+overscan
        assert_eq!(super::win11_visible_range(0.0, 500.0, 400.0, 38.0, 100, 2), 0..5);
        // Scrolled deep into section: only visible window + 2 overscan above and below
        assert_eq!(super::win11_visible_range(1000.0, 400.0, 400.0, 38.0, 100, 2), 13..29);
        assert_eq!(super::win11_visible_range(0.0, 400.0, 400.0, 38.0, 0, 2), 0..0);
    }
}
