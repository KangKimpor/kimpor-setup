//! Explorer's Search Options above the list. The chips and the Omnibar share one query.

use std::{cell::Cell, rc::Rc};

use gpui::*;
use rf_core::{Location, search_query::{SearchDate, SearchKind, SearchScope, SearchSize, StructuredSearch}};
use rf_ui::{FluentBuilder as _, Icon, IconName as L, h_flex, tokens::icon};

use super::{Workspace, bar_menu_pos};
use crate::fluent_menu::{self, Item, Menu, MenuIcon};
use crate::t;
use crate::theme::{self, Palette};

impl Workspace {
    pub(super) fn render_search_options(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let settings = cx.global::<crate::settings::Settings>();
        if !settings.search_filter_bar {
            return None;
        }
        let tab = self.active_tab().read(cx);
        let input = self.search.read(cx).value();
        let text = match tab.location() {
            _ if self.search_mode => input.as_ref(),
            Location::Search { query, .. } => query.as_str(),
            _ if !tab.query_by_filter && !tab.filter.query.is_empty() => tab.filter.query.as_str(),
            _ => return None,
        };
        let scope = self.search_scope(cx);
        let search = StructuredSearch::parse(text, scope);
        let can_scope_to_folder = self.search_folder(cx).is_some();
        let windows_theme = settings.windows_file_explorer_theme;
        let workspace = cx.entity().downgrade();
        let tab = self.active_tab().entity_id();
        let apply = move |next, window: &mut Window, cx: &mut App| {
            let _ = workspace.update(cx, |this, cx| {
                if this.active_tab().entity_id() == tab {
                    this.apply_search_options(next, window, cx);
                }
            });
        };
        let scopes = SearchScope::ALL.into_iter().map(|value| {
            let mut next = search.clone();
            next.scope = value;
            let apply = apply.clone();
            Item::action(value.label(), MenuIcon::None, move |window, cx| apply(next.clone(), window, cx))
                .checked(scope == value)
                .enabled(can_scope_to_folder || value == SearchScope::ThisPc)
        }).collect();
        let date = options(&search, SearchDate::ALL, search.date, date_label, StructuredSearch::toggle_date, apply.clone());
        let kind = options(&search, SearchKind::ALL, search.kind, kind_label, StructuredSearch::toggle_kind, apply.clone());
        let size = options(&search, SearchSize::ALL, search.size, size_label, StructuredSearch::toggle_size, apply.clone());

        let title = t!("Arama seçenekleri");
        let clear = search.has_filters().then(|| {
            let mut next = search.clone();
            next.clear_filters();
            let label = t!("Filtreleri temizle");
            pill("search-clear-filters", label, L::X, false, p)
                .on_click(move |_, window, cx| apply(next.clone(), window, cx))
        });
        Some(h_flex().id("search-options").role(Role::Group).aria_label(title)
            .flex_shrink_0().flex_wrap().items_center().gap_1().px_3().py_1()
            .border_b_1().border_color(self.bar_border(p, windows_theme))
            .child(div().mr_1().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(p.text_secondary).child(title))
            .child(menu_pill("search-scope", t!("Kapsam"), scope.label(), L::FolderSearch, scope == SearchScope::ThisPc, scopes, windows_theme, p))
            .child(menu_pill("search-date", t!("Değiştirilme tarihi"), date_label(search.date), L::Calendar, search.date != SearchDate::Any, date, windows_theme, p))
            .child(menu_pill("search-kind", t!("Tür"), kind_label(search.kind), L::FileType, search.kind != SearchKind::Any, kind, windows_theme, p))
            .child(menu_pill("search-size", t!("Boyut"), size_label(search.size), L::HardDrive, search.size != SearchSize::Any, size, windows_theme, p))
            .children(clear)
            .into_any_element())
    }
}

fn date_label(date: SearchDate) -> &'static str {
    if date == SearchDate::Any { t!("Herhangi biri") } else { date.label() }
}

fn kind_label(kind: SearchKind) -> &'static str {
    match kind {
        SearchKind::Any => t!("Herhangi biri"),
        SearchKind::Audio => t!("Ses dosyaları"),
        SearchKind::Executable => t!("Yürütülebilir dosyalar"),
        _ => kind.label(),
    }
}

fn size_label(size: SearchSize) -> &'static str {
    if size == SearchSize::Any { t!("Herhangi biri") } else { size.label() }
}

fn options<T: Copy + Eq + 'static>(
    search: &StructuredSearch,
    choices: impl IntoIterator<Item = T>,
    selected: T,
    label: fn(T) -> &'static str,
    toggle: fn(&mut StructuredSearch, T),
    apply: impl Fn(StructuredSearch, &mut Window, &mut App) + Clone + 'static,
) -> Vec<Item> {
    choices.into_iter().map(|choice| {
        let mut next = search.clone();
        toggle(&mut next, choice);
        let apply = apply.clone();
        Item::action(label(choice), MenuIcon::None, move |window, cx| apply(next.clone(), window, cx))
            .checked(choice == selected)
    }).collect()
}

fn pill(id: &'static str, label: impl Into<SharedString>, glyph: L, active: bool, p: &Palette) -> Stateful<Div> {
    let label = label.into();
    h_flex().id(id).role(Role::Button).aria_label(label.clone())
        .flex_shrink_0().h(px(25.)).px_2().gap_1().items_center().rounded(theme::RADIUS)
        .text_xs().text_color(if active { p.accent } else { p.text })
        .border_1().border_color(if active { p.accent } else { p.border })
        .when(active, |d| d.bg(p.selection)).hover(|style| style.bg(p.hover))
        .cursor_pointer()
        .child(Icon::new(glyph).size(icon::XS))
        .child(label)
}

fn menu_pill(id: &'static str, name: &'static str, value: &'static str, glyph: L, active: bool, items: Vec<Item>, windows_theme: bool, p: &Palette) -> Stateful<Div> {
    let anchor = Rc::new(Cell::new(Bounds::default()));
    let bounds = anchor.clone();
    pill(id, format!("{name}: {value}"), glyph, active, p)
        .relative()
        .child(Icon::new(L::ChevronDown).size(icon::XS).text_color(p.text_secondary))
        .child(canvas(move |rect, _, _| bounds.set(rect), |_, _, _, _| ()).absolute().top_0().left_0().size_full())
        .on_click(move |_, window, cx| {
            let pos = bar_menu_pos(anchor.get(), windows_theme);
            fluent_menu::show(Menu { quick: Vec::new(), items: items.clone() }, pos, window, cx);
        })
}
