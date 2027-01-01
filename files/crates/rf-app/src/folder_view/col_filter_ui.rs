//! Explorer's column header filters: the arrow beside a Details column's name, its menu of boxes with the number of items in each,
//! and the strip of the filters in use above the list. The boxes and what they accept are `rf_core::col_filter`'s.

use gpui::*;
use gpui::prelude::FluentBuilder;
use rf_core::Entry;
use rf_core::col_filter::{ColFilterKind, ColumnFilters, DateBucket, NameBucket, SizeBucket, type_key_label};
use rf_ui::{Icon, IconName as L, h_flex, tokens::icon};

use super::{FolderView, Narrow};
use crate::fluent_menu::{self, Item, Menu, MenuIcon};
use crate::t;
use crate::theme::Palette;

/// One box of a column's menu: its name, its items, whether it is ticked and what a click changes.
fn choice(view: &WeakEntity<FolderView>, label: &str, count: usize, on: bool, change: impl Fn(&mut ColumnFilters) + 'static) -> Item {
    let view = view.clone();
    Item::action(format!("{label} ({count})"), MenuIcon::None, move |_, cx| {
        let _ = view.update(cx, |v, cx| {
            change(&mut v.col_filters);
            v.apply_column_filters(cx);
        });
    })
    .checked(on)
}

impl FolderView {
    /// What narrows the listing now.
    pub(super) fn narrow(&self) -> Narrow {
        Narrow { filter: self.filter.clone(), cols: self.col_filters.clone() }
    }

    fn apply_column_filters(&mut self, cx: &mut Context<Self>) {
        self.rebuild_visible();
        cx.notify();
    }

    /// The arrow in a column's header. It is accented while the column filters, and a click on it does not sort.
    pub(super) fn column_filter_button(&self, column: ColFilterKind, p: &Palette, cx: &mut Context<Self>) -> Stateful<Div> {
        let on = self.col_filters.is_active(column);
        let hover_only = !on && cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
        let (id, label) = match column {
            ColFilterKind::Name => ("filter-name", t!("Ad")),
            ColFilterKind::Date => ("filter-date", t!("Değiştirilme tarihi")),
            ColFilterKind::Size => ("filter-size", t!("Boyut")),
            ColFilterKind::Type => ("filter-type", t!("Tür")),
        };
        h_flex()
            .id(id)
            .role(Role::Button)
            .aria_label(format!("{}: {label}", t!("Filtrele")))
            .flex_shrink_0()
            .size(px(18.))
            .mr(px(4.))
            .items_center()
            .justify_center()
            .rounded(px(4.))
            .cursor_pointer()
            .hover(|s| s.bg(p.hover))
            .when(hover_only, |d| d.opacity(0.).group_hover("col-cell", |s| s.opacity(1.)))
            .text_color(if on { p.accent } else { p.text_tertiary })
            .child(Icon::new(if on { L::ListFilter } else { L::ChevronDown }).size(icon::XS))
            // (the header under it must neither sort nor be picked up)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                cx.stop_propagation();
                this.open_column_filter_menu(column, ev.position(), window, cx);
            }))
    }

    fn open_column_filter_menu(&mut self, column: ColFilterKind, pos: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        // the counts are of what the folder shows without any column filter
        let all: Vec<u32> = (0..self.entries.len() as u32).collect();
        let listed: Vec<Entry> = Narrow::from(&self.filter).indices(&self.entries, &all).into_iter().map(|i| self.entries[i as usize].clone()).collect();
        let facets = ColumnFilters::facet_counts(&listed, chrono::Utc::now().timestamp_millis());
        let set = &self.col_filters;
        let view = cx.entity().downgrade();
        // (a box with nothing in it is left out, unless it is ticked: it must stay to be unticked)
        let mut items: Vec<Item> = match column {
            ColFilterKind::Name => NameBucket::ALL
                .into_iter()
                .map(|b| (b, facets.name(b), set.names.contains(&b)))
                .filter(|&(_, n, on)| n > 0 || on)
                .map(|(b, n, on)| choice(&view, b.label(), n, on, move |f| f.toggle_name(b)))
                .collect(),
            ColFilterKind::Date => DateBucket::ALL
                .into_iter()
                .map(|b| (b, facets.date(b), set.dates.contains(&b)))
                .filter(|&(_, n, on)| n > 0 || on)
                .map(|(b, n, on)| choice(&view, b.label(), n, on, move |f| f.toggle_date(b)))
                .collect(),
            ColFilterKind::Size => SizeBucket::ALL
                .into_iter()
                .map(|b| (b, facets.size(b), set.sizes.contains(&b)))
                .filter(|&(_, n, on)| n > 0 || on)
                .map(|(b, n, on)| choice(&view, b.label(), n, on, move |f| f.toggle_size(b)))
                .collect(),
            ColFilterKind::Type => {
                let gone = set.types.iter().filter(|k| facets.type_count(k) == 0).map(|k| (k.clone(), 0));
                facets
                    .types
                    .iter()
                    .cloned()
                    .chain(gone)
                    .map(|(key, n)| {
                        let on = set.types.contains(&key);
                        choice(&view, &type_key_label(&key), n, on, move |f| f.toggle_type(&key))
                    })
                    .collect()
            }
        };
        if set.is_active(column) {
            if !items.is_empty() {
                items.push(Item::Separator);
            }
            items.push(Item::action(t!("Filtreyi temizle"), MenuIcon::Lucide(L::X), move |_, cx| {
                let _ = view.update(cx, |v, cx| {
                    v.col_filters.clear_column(column);
                    v.apply_column_filters(cx);
                });
            }));
        }
        if !items.is_empty() {
            fluent_menu::show(Menu { quick: Vec::new(), items }, pos, window, cx);
        }
    }

    /// The filters in use, one chip a column (a click takes it off), and "Clear all". `None` while nothing filters.
    pub(super) fn column_filter_bar(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.col_filters.is_empty() {
            return None;
        }
        let chip = |id: ElementId| {
            h_flex()
                .id(id)
                .role(Role::Button)
                .h(px(22.))
                .px_2()
                .gap_1()
                .items_center()
                .min_w_0()
                .rounded_full()
                .border_1()
                .border_color(p.border)
                .cursor_pointer()
                .hover(|s| s.bg(p.hover))
        };
        let chips = self.col_filters.summary_chips().into_iter().enumerate().map(|(i, (column, label))| {
            chip(("column-filter-chip", i).into())
                .text_color(p.text)
                .child(div().min_w_0().max_w(px(320.)).whitespace_nowrap().overflow_hidden().text_ellipsis().child(label))
                .child(Icon::new(L::X).size(icon::XS).text_color(p.text_secondary))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.col_filters.clear_column(column);
                    this.apply_column_filters(cx);
                }))
        });
        Some(
            h_flex()
                .w_full()
                .flex_shrink_0()
                .flex_wrap()
                .gap_2()
                .px_3()
                .py_1()
                .items_center()
                .text_xs()
                .border_b_1()
                .border_color(p.divider)
                .child(Icon::new(L::ListFilter).size(icon::XS).text_color(p.accent))
                .children(chips)
                .child(chip("column-filter-clear".into()).text_color(p.accent).child(t!("Tümünü temizle")).on_click(cx.listener(|this, _, _, cx| {
                    this.col_filters.clear();
                    this.apply_column_filters(cx);
                })))
                .into_any_element(),
        )
    }
}
