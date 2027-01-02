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
        let folder = self.search_folder(cx);
        let can_scope_to_folder = folder.is_some();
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
        let date = options(&search, SearchDate::ALL, search.date, date_label, StructuredSearch::toggle_date, apply.clone());
        let kind = options(&search, SearchKind::ALL, search.kind, kind_label, StructuredSearch::toggle_kind, apply.clone());
        let size = options(&search, SearchSize::ALL, search.size, size_label, StructuredSearch::toggle_size, apply.clone());

        if !windows_theme {
            let folder_name = folder.as_deref().and_then(folder_display_name);
            let scope_items = finder_scopes(can_scope_to_folder);
            let mut bar = h_flex()
                .id("search-options")
                .role(Role::Group)
                .aria_label(t!("Ara:"))
                .flex_shrink_0()
                .h(px(36.))
                .px(px(20.))
                .gap(px(4.))
                .items_center()
                .overflow_hidden()
                .border_t_1()
                .border_b_1()
                .border_color(p.finder_edge())
                .text_xs()
                .child(div().flex_shrink_0().mr(px(4.)).text_color(p.text_secondary).child(t!("Ara:")));
            for (i, value) in scope_items.into_iter().enumerate() {
                let on = scope == value;
                let label = finder_scope_label(value, folder_name.as_deref());
                let mut next = search.clone();
                next.scope = value;
                let apply = apply.clone();
                bar = bar.child(finder_scope_button(("search-scope-item", i), label, on, value == SearchScope::CurrentFolder, p)
                    .on_click(move |_, window, cx| apply(next.clone(), window, cx)));
            }
            let clear = search.has_filters().then(|| {
                let mut next = search.clone();
                next.clear_filters();
                let label = t!("Temizle");
                finder_clear_button("search-clear-filters", label, p)
                    .on_click(move |_, window, cx| apply(next.clone(), window, cx))
            });
            return Some(
                bar.child(div().flex_1().min_w(px(6.)))
                    .child(finder_menu_button("search-date", t!("Tarih"), (search.date != SearchDate::Any).then(|| date_label(search.date)), date, p))
                    .child(finder_menu_button("search-kind", crate::i18n::tx("Tür", "Kind"), (search.kind != SearchKind::Any).then(|| kind_label(search.kind)), kind, p))
                    .child(finder_menu_button("search-size", t!("Boyut"), (search.size != SearchSize::Any).then(|| size_label(search.size)), size, p))
                    .children(clear)
                    .into_any_element(),
            );
        }

        let scopes = SearchScope::ALL.into_iter().map(|value| {
            let mut next = search.clone();
            next.scope = value;
            let apply = apply.clone();
            Item::action(value.label(), MenuIcon::None, move |window, cx| apply(next.clone(), window, cx))
                .checked(scope == value)
                .enabled(can_scope_to_folder || value == SearchScope::ThisPc)
        }).collect();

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

fn folder_display_name(path: &std::path::Path) -> Option<String> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).filter(|n| !n.is_empty());
    name.or_else(|| {
        let s = path.to_string_lossy().trim_end_matches(['\\', '/']).to_string();
        (!s.is_empty()).then_some(s)
    })
}

/// Scopes shown in the Finder search bar: always "This PC", plus the current folder and "Subfolders" when inside a folder.
pub(crate) fn finder_scopes(has_folder: bool) -> Vec<SearchScope> {
    if has_folder {
        vec![SearchScope::ThisPc, SearchScope::CurrentFolder, SearchScope::Subfolders]
    } else {
        vec![SearchScope::ThisPc]
    }
}

/// Text of a scope button in the Finder search bar ("This PC", the folder's name in quotes, or "Subfolders").
pub(crate) fn finder_scope_label(scope: SearchScope, folder_name: Option<&str>) -> String {
    match scope {
        SearchScope::ThisPc => t!("Bu bilgisayar").to_string(),
        SearchScope::CurrentFolder => match folder_name.filter(|n| !n.is_empty()) {
            Some(name) => format!("\u{201C}{name}\u{201D}"),
            None => t!("Bu klasör").to_string(),
        },
        SearchScope::Subfolders => t!("Alt klasörler").to_string(),
    }
}

/// Text of a filter pull-down in the Finder search bar: just its name when unset, or `"Name: Value"` when set.
pub(crate) fn finder_filter_label(name: &str, value: Option<&str>) -> String {
    match value {
        Some(v) if !v.is_empty() => format!("{name}: {v}"),
        _ => name.to_string(),
    }
}

fn light_segment_shadow(p: &Palette) -> Option<Vec<BoxShadow>> {
    (!p.dark).then(|| {
        vec![BoxShadow {
            color: rgba(0x0000002e).into(),
            offset: point(px(0.), px(1.)),
            blur_radius: px(2.),
            spread_radius: px(0.),
            inset: false,
        }]
    })
}

fn finder_scope_button(id: (&'static str, usize), label: String, on: bool, truncate_name: bool, p: &Palette) -> Stateful<Div> {
    let seg_bg = p.finder_segment();
    let hover_bg = p.finder_hover();
    let press_bg = p.finder_control_strong();
    let text = p.text;
    let label_el = div()
        .whitespace_nowrap()
        .when(truncate_name, |d| d.max_w(px(140.)).overflow_hidden().text_ellipsis())
        .child(label.clone());
    h_flex()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .flex_shrink_0()
        .h(px(22.))
        .px(px(9.))
        .items_center()
        .rounded(px(6.))
        .text_xs()
        .cursor_pointer()
        .when(on, |d| {
            d.bg(seg_bg)
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(text)
                .when_some(light_segment_shadow(p), |d, sh| d.shadow(sh))
        })
        .when(!on, |d| {
            d.text_color(p.text_secondary)
                .hover(move |s| s.bg(hover_bg).text_color(text))
        })
        .active(move |s| s.bg(press_bg))
        .child(label_el)
}

fn finder_clear_button(id: &'static str, label: &'static str, p: &Palette) -> Stateful<Div> {
    let hover_bg = p.finder_hover();
    let press_bg = p.finder_control_strong();
    let text = p.text;
    h_flex()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .flex_shrink_0()
        .h(px(22.))
        .px(px(8.))
        .items_center()
        .rounded(px(6.))
        .text_xs()
        .text_color(p.text_secondary)
        .whitespace_nowrap()
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg).text_color(text))
        .active(move |s| s.bg(press_bg))
        .child(label)
}

fn finder_menu_button(id: &'static str, name: &'static str, value: Option<&'static str>, items: Vec<Item>, p: &Palette) -> Stateful<Div> {
    let anchor = Rc::new(Cell::new(Bounds::default()));
    let bounds = anchor.clone();
    let set = value.is_some();
    let label = finder_filter_label(name, value);
    let hover_bg = if set { p.finder_control_strong() } else { p.finder_hover() };
    let press_bg = if set { p.finder_control_pressed() } else { p.finder_control_strong() };
    let text = p.text;
    h_flex()
        .id(id)
        .role(Role::Button)
        .aria_label(label.clone())
        .relative()
        .flex_shrink_0()
        .h(px(22.))
        .px(px(9.))
        .gap(px(4.))
        .items_center()
        .rounded(px(6.))
        .text_xs()
        .whitespace_nowrap()
        .cursor_pointer()
        .when(set, |d| d.bg(p.finder_control()).text_color(text).font_weight(FontWeight::MEDIUM))
        .when(!set, |d| d.text_color(p.text_secondary))
        .hover(move |s| s.bg(hover_bg).text_color(text))
        .active(move |s| s.bg(press_bg))
        .child(label)
        .child(Icon::new(L::ChevronDown).size(px(12.)).text_color(if set { p.text } else { p.text_secondary }))
        .child(canvas(move |rect, _, _| bounds.set(rect), |_, _, _, _| ()).absolute().top_0().left_0().size_full())
        .on_click(move |_, window, cx| {
            let pos = bar_menu_pos(anchor.get(), false);
            fluent_menu::show(Menu { quick: Vec::new(), items: items.clone() }, pos, window, cx);
        })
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
    let (pl, pr) = rf_ui::optical::icon_label_padding(8.0);
    h_flex().id(id).role(Role::Button).aria_label(label.clone())
        .flex_shrink_0().h(px(25.)).pl(px(pl)).pr(px(pr)).gap_1().items_center().rounded(theme::RADIUS)
        .text_xs().text_color(if active { p.accent } else { p.text })
        .border_1().border_color(if active { p.ring() } else { p.border })
        .when(active, |d| d.bg(p.selection)).hover(|style| style.bg(p.hover)).active(|style| style.bg(p.pressed))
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

#[cfg(test)]
mod tests {
    use super::{SearchScope, finder_filter_label, finder_scope_label, finder_scopes};

    #[test]
    fn finder_search_bar_labels_match_spec() {
        assert_eq!(finder_scopes(true), vec![SearchScope::ThisPc, SearchScope::CurrentFolder, SearchScope::Subfolders]);
        assert_eq!(finder_scopes(false), vec![SearchScope::ThisPc]);

        assert_eq!(finder_scope_label(SearchScope::ThisPc, Some("GitHub")), crate::t!("Bu bilgisayar"));
        assert_eq!(finder_scope_label(SearchScope::CurrentFolder, Some("GitHub")), "\u{201C}GitHub\u{201D}");
        assert_eq!(finder_scope_label(SearchScope::Subfolders, Some("GitHub")), crate::t!("Alt klasörler"));

        assert_eq!(finder_filter_label("Kind", None), "Kind");
        assert_eq!(finder_filter_label("Kind", Some("Folder")), "Kind: Folder");
        assert_eq!(finder_filter_label("Date", None), "Date");
        assert_eq!(finder_filter_label("Size", Some("Large")), "Size: Large");
    }
}
