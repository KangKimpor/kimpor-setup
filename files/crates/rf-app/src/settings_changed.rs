//! The Changed view and the search's filter chips (notes/settings-redesign/design.md 4.6 and 3.7, step M29).
//!
//! "Changed" lists every setting that differs from its default, grouped by page in the left list's order, each with its value now,
//! its default and a reset of that one row: the Overview's "Settings changed from their defaults" opens it, and a page's own
//! "Changed N" chip opens it for that page alone. The other chips narrow the search's results (or, with an empty box, list every
//! setting) to the new, the experimental and the ones that ask for administrator rights. Private and bookkeeping fields never
//! count: the list is `settings_reset::changed_all`, the reset-all's own list.

// Kept for legacy changed-view tests; Settings no longer shows filter chips or the Changed view.
#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::HashSet;

use gpui::{AnyElement, BoxShadow, FontWeight, InteractiveElement as _, IntoElement, ParentElement, StatefulInteractiveElement as _, Styled, div, point, px, rgba};
use rf_ui::tokens::typography;
use rf_ui::{FluentBuilder as _, h_flex, v_flex};

use crate::settings::{self, Settings};
use crate::settings_nav::Sub;
use crate::t;
use crate::theme::Palette;

/// A filter chip of the search (design 3.7, M29).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Filter {
    /// The settings that differ from their defaults.
    Changed,
    /// The settings the last update added or renamed (`settings_overview::NEW_IN`).
    New,
    /// The experimental ones: an experimental page's, or a row marked so.
    Experimental,
    /// The ones that ask Windows for administrator rights ([`NEEDS_ADMIN`]).
    Admin,
}

impl Filter {
    pub(crate) const ALL: [Filter; 4] = [Filter::Changed, Filter::New, Filter::Experimental, Filter::Admin];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Filter::Changed => t!("Değiştirilenler"),
            Filter::New => t!("Yeni"),
            Filter::Experimental => t!("Deneysel"),
            Filter::Admin => t!("Yönetici izni isteyenler"),
        }
    }

    /// The heading of the list a chip shows with an empty search box.
    pub(crate) fn heading(self) -> &'static str {
        match self {
            Filter::Changed => t!("Varsayılandan farklı ayarlar"),
            Filter::New => t!("Bu sürümde yeni"),
            Filter::Experimental => t!("Deneysel ayarlar"),
            Filter::Admin => t!("Yönetici izni isteyen ayarlar"),
        }
    }

    /// The view's title: the heading, and the page's name for one page's Changed view.
    pub(crate) fn heading_on(self, page: Option<Sub>) -> String {
        match page {
            Some(sub) => format!("{} · {}", self.heading(), crate::i18n::t(crate::settings_nav::info(sub).shown_name())),
            None => self.heading().to_string(),
        }
    }

    /// Whether the chip is offered: "New" only while the last update added something (a chip that always finds nothing is a
    /// question nobody can answer).
    pub(crate) fn offered(self) -> bool {
        self != Filter::New || !crate::settings_overview::NEW_IN.is_empty()
    }
}

/// The titles (Turkish sources) of the settings that ask Windows for administrator rights (design 1.11 Permissions: the one switch
/// for them, and USB force stop, which needs it).
pub(crate) const NEEDS_ADMIN: &[&str] = &["Yönetici izni gereken özellikler", "USB sürücüyü zorla durdurma ya da yeniden bağlama kısayolu"];

/// One row of the Changed view.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Changed {
    pub sub: Sub,
    /// The row's title as shown; `None` for a field no row names (it is counted under its page instead).
    pub title: Option<String>,
    /// The fields the row's reset puts back: one, or a merged choice's switches together (`dock_page::merged_row_of`).
    pub fields: Vec<&'static str>,
    /// Its value now and its default in words, where a short word says them.
    pub now: Option<String>,
    pub default: Option<String>,
}

/// Every setting that differs from its default, one row per row of a page, in the left list's order of pages.
pub(crate) fn changed(s: &Settings) -> Vec<Changed> {
    let d = Settings::default();
    let mut seen: HashSet<&str> = HashSet::new();
    let mut out: Vec<Changed> = Vec::new();
    for f in crate::settings_reset::changed_all(s) {
        let (key, fields) = crate::dock_page::merged_row_of(f).unwrap_or((f, vec![f]));
        if !seen.insert(key) {
            continue;
        }
        let Some((sub, title)) = crate::settings_view::row_of_id(key).or_else(|| crate::settings_reset::sub_of_field(key).map(|sub| (sub, None))) else {
            continue;
        };
        out.push(Changed { sub, title, fields, now: crate::settings_spec::value_words(key, s), default: crate::settings_spec::value_words(key, &d) });
    }
    let order = |sub: Sub| crate::settings_nav::SUBS.iter().position(|i| i.sub == sub).unwrap_or(usize::MAX);
    out.sort_by_key(|c| order(c.sub));
    out
}

thread_local! {
    /// [`changed`] at a change count (`settings::changes`): every page draws its Changed chip, and the list needs two serialisations
    /// of all the settings, which a draw with nothing changed since must not pay again (review of M26, finding 4).
    static CHANGED: RefCell<Option<(u64, Vec<Changed>)>> = const { RefCell::new(None) };
}

/// [`changed`] for these settings, worked out again only when they changed since.
pub(crate) fn changed_now(s: &Settings) -> Vec<Changed> {
    let n = settings::changes();
    CHANGED.with(|c| {
        let mut c = c.borrow_mut();
        if c.as_ref().is_none_or(|(at, _)| *at != n) {
            *c = Some((n, changed(s)));
        }
        c.as_ref().map(|(_, v)| v.clone()).unwrap_or_default()
    })
}

/// `s` with `fields` back at their defaults: through the Dock's own setter where the row is the Dock's (its style keeps the backdrop
/// it needs), else by the default's value as the file would hold it.
pub(crate) fn reset_row(s: &Settings, fields: &[&'static str]) -> Option<Settings> {
    if let Some(back) = fields.first().and_then(|f| crate::dock_page::reset_field(s, f)) {
        return Some(back);
    }
    let mut table = toml::Table::try_from(s).ok()?;
    let defaults = toml::Table::try_from(Settings::default()).ok()?;
    for f in fields {
        match defaults.get(*f) {
            Some(v) => {
                table.insert(f.to_string(), v.clone());
            }
            None => {
                table.remove(*f);
            }
        }
    }
    Settings::parse_lenient_pub(&toml::to_string(&table).ok()?).ok()
}

/// The pages and titles a chip keeps among the settings found (`None`: the chip keeps by a mark of the row, not by a list).
pub(crate) fn titled(filter: Filter, s: &Settings, page: Option<Sub>) -> Option<HashSet<(Sub, String)>> {
    match filter {
        Filter::Changed => Some(changed_now(s).into_iter().filter(|c| page.is_none_or(|p| p == c.sub)).filter_map(|c| Some((c.sub, c.title?))).collect()),
        Filter::New => Some(crate::settings_overview::NEW_IN.iter().filter_map(|(f, _)| crate::settings_view::row_of_id(f)).filter_map(|(sub, t)| Some((sub, t?))).collect()),
        Filter::Experimental | Filter::Admin => None,
    }
}

/// Whether a chip keeps a setting found on `sub` with this title. `experimental`: the row or its page is marked so; `titled`: what
/// [`titled`] gave for the chip.
pub(crate) fn keeps(filter: Filter, sub: Sub, title: &str, experimental: bool, titled: Option<&HashSet<(Sub, String)>>) -> bool {
    match filter {
        Filter::Changed | Filter::New => titled.is_some_and(|t| t.contains(&(sub, title.to_string()))),
        Filter::Experimental => experimental || title.contains(&format!("({})", t!("deneysel"))),
        Filter::Admin => sub == Sub::Admin || NEEDS_ADMIN.iter().any(|x| crate::i18n::t(x) == title),
    }
}

/// The filter segmented control: "All" first, then Changed, [New if offered], Experimental, Needs admin.
pub(crate) fn chips(p: &Palette, active: Option<Filter>, page: Option<Sub>) -> AnyElement {
    let seg_bg = p.finder_segment();
    let hover_text = p.text;
    let seg_shadow = (!p.dark).then(|| {
        vec![BoxShadow {
            color: rgba(0x0000002e).into(),
            offset: point(px(0.), px(1.)),
            blur_radius: px(2.),
            spread_radius: px(0.),
            inset: false,
        }]
    });
    let mut items: Vec<(Option<Filter>, &'static str)> = vec![(None, t!("Tümü"))];
    for f in Filter::ALL.into_iter().filter(|f| f.offered()) {
        items.push((Some(f), f.label()));
    }
    h_flex()
        .w_full()
        .justify_center()
        .child(
            h_flex()
                .flex_wrap()
                .justify_center()
                .bg(p.finder_track())
                .rounded(px(8.))
                .p(px(2.))
                .gap(px(2.))
                .children(items.into_iter().enumerate().map(|(i, (f, label))| {
                    let on = active == f;
                    div()
                        .id(("set-filter", i))
                        .h(px(24.))
                        .px(px(14.))
                        .flex()
                        .items_center()
                        .rounded(px(6.))
                        .text_size(px(12.5))
                        .whitespace_nowrap()
                        .cursor_pointer()
                        .when(on, |d| {
                            d.bg(seg_bg)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text)
                                .when_some(seg_shadow.clone(), |d, sh| d.shadow(sh))
                        })
                        .when(!on, |d| {
                            d.text_color(p.text_secondary)
                                .hover(move |s| s.text_color(hover_text))
                        })
                        .child(label)
                        .on_click(move |_, window, cx| {
                            crate::settings_view::set_filter(f, f.and(page), cx);
                            window.refresh();
                        })
                })),
        )
        .into_any_element()
}

/// Text of the footer link on a settings page: singular for 1, plural for more.
pub(crate) fn changed_count_text(n: usize) -> String {
    if n == 1 {
        t!("Bu sayfada 1 ayar değiştirildi").to_string()
    } else {
        t!("Bu sayfada {n} ayar değiştirildi").replace("{n}", &n.to_string())
    }
}

/// Footer link at the left of "Reset Page…" when at least one setting on `sub` differs from its default (spec B6).
pub(crate) fn page_footer_link(p: &Palette, s: &Settings, sub: Sub) -> Option<AnyElement> {
    let n = changed_now(s).iter().filter(|c| c.sub == sub).count();
    if n == 0 {
        return None;
    }
    let link_color = crate::settings_view::settings_count_color(p);
    Some(
        div()
            .id("set-page-changed")
            .text_size(px(12.))
            .text_color(link_color)
            .cursor_pointer()
            .hover(|s| s.underline())
            .child(changed_count_text(n))
            .on_click(move |_, window, cx| {
                crate::settings_view::set_filter(Some(Filter::Changed), Some(sub), cx);
                window.refresh();
            })
            .into_any_element(),
    )
}

/// The Changed view (design 4.6): the rows that differ, grouped by page, each with its value now and its default, a reset, and a
/// way to its page. `page`: only that page's (its "Changed N" chip). A field no row names is counted under its page.
pub(crate) fn view(p: &Palette, s: &Settings, page: Option<Sub>) -> Vec<AnyElement> {
    let rows: Vec<Changed> = changed_now(s).into_iter().filter(|c| page.is_none_or(|x| x == c.sub)).collect();
    if rows.is_empty() {
        return vec![typography::BODY.apply(div()).pt_4().px_1().text_color(p.text_secondary).child(t!("Varsayılanından farklı bir ayar yok.")).into_any_element()];
    }
    let mut out: Vec<AnyElement> = Vec::new();
    let mut i = 0;
    let mut subs: Vec<Sub> = rows.iter().map(|c| c.sub).collect();
    subs.dedup();
    for (gi, sub) in subs.into_iter().enumerate() {
        out.push(typography::CAPTION.apply(div()).pt_2().px_1().text_color(p.text_secondary).child(crate::settings_view::path_text(sub)).into_any_element());
        let here: Vec<&Changed> = rows.iter().filter(|c| c.sub == sub).collect();
        let unnamed = here.iter().filter(|c| c.title.is_none()).count();
        for c in here.into_iter().filter(|c| c.title.is_some()) {
            let title = c.title.clone().unwrap_or_default();
            let line = match (&c.now, &c.default) {
                (Some(now), Some(d)) => format!("{now} → {d}"),
                (_, Some(d)) => format!("{} {d}", t!("varsayılan:")),
                _ => String::new(),
            };
            let fields = c.fields.clone();
            let reset = crate::settings_view::button(("set-changed-reset", i), p, t!("Varsayılana döndür"), move |window, cx| {
                let was = crate::settings_risky::win_key_on(cx);
                if let Some(back) = reset_row(cx.global::<Settings>(), &fields) {
                    settings::update(cx, move |s| *s = back);
                }
                // (the Windows key's default is on: a reset that brings it back asks as its switch does, design 4.9)
                crate::settings_risky::ask_if_win_key_turned_on(was, window, cx);
                window.refresh();
            });
            out.push(
                crate::settings_view::shell(p)
                    .child(
                        h_flex()
                            .min_h(px(44.))
                            .px(px(16.))
                            .py(px(10.))
                            .gap_3()
                            .items_center()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap(px(2.))
                                    .child(div().text_size(px(13.)).text_color(p.text).whitespace_normal().child(title.clone()))
                                    .when(!line.is_empty(), |d| d.child(div().text_size(px(11.)).whitespace_normal().text_color(p.text_secondary).child(line))),
                            )
                            .child(reset)
                            .child(crate::settings_overview::go_button(p, ("set-changed-go", i), sub, Some(title))),
                    )
                    .into_any_element(),
            );
            i += 1;
        }
        if unnamed > 0 {
            out.push(
                div()
                    .id(("set-changed-more", gi))
                    .px_1()
                    .py_1()
                    .cursor_pointer()
                    .text_xs()
                    .text_color(p.text_secondary)
                    .hover(|s| s.text_color(p.text))
                    .on_click(move |_, window, cx| {
                        crate::settings_view::open_place(crate::settings_nav::Place::sub(sub), cx);
                        window.refresh();
                    })
                    .child(t!("Bu sayfada {n} değişiklik daha").replace("{n}", &unnamed.to_string()))
                    .into_any_element(),
            );
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{Filter, changed, keeps, reset_row};
    use crate::settings::Settings;
    use crate::settings_nav::Sub;

    /// Design 4.6: each changed row once (a merged choice is one row), on its home page, and its reset puts it back and nothing else.
    #[test]
    fn the_changed_view_lists_each_changed_row_once_and_its_reset_puts_it_back() {
        assert!(changed(&Settings::default()).is_empty(), "nothing differs from the defaults");
        let s = Settings { show_hidden: true, dock_enabled: true, dock_apps_left: true, dock_left_centre: true, shell_own_switcher: false, ..Default::default() };
        let rows = changed(&s);
        // (the taskbar layout's two switches are one row)
        let layout: Vec<_> = rows.iter().filter(|c| c.fields.contains(&"dock_apps_left") || c.fields.contains(&"dock_left_centre")).collect();
        assert_eq!(layout.len(), 1, "{rows:?}");
        for c in &rows {
            assert_eq!(Some(c.sub), crate::settings_reset::sub_of_field(c.fields[0]), "{c:?} is not listed on its home");
        }
        let switcher = rows.iter().find(|c| c.fields == ["shell_own_switcher"]).expect("the switcher's row");
        assert!(switcher.title.is_some() && switcher.now.is_some() && switcher.default.is_some(), "{switcher:?}");
        let mut now = s.clone();
        for c in &rows {
            now = reset_row(&now, &c.fields).unwrap();
        }
        assert!(changed(&now).is_empty(), "{:?}", changed(&now));
        // one reset touches its row alone
        let back = reset_row(&s, &["show_hidden"]).unwrap();
        assert!(!back.show_hidden && back.dock_enabled && !back.shell_own_switcher);
        // private and bookkeeping fields never count
        let private = Settings { settings_page: "dock/dock".into(), whats_new_seen: "1.0.0".into(), ..Default::default() };
        assert!(changed(&private).is_empty());
    }

    #[test]
    fn the_chips_keep_what_they_name() {
        let set: std::collections::HashSet<(Sub, String)> = [(Sub::DockAltTab, "x".to_string())].into_iter().collect();
        assert!(keeps(Filter::Changed, Sub::DockAltTab, "x", false, Some(&set)));
        assert!(!keeps(Filter::Changed, Sub::DockGeneral, "x", false, Some(&set)));
        assert!(!keeps(Filter::New, Sub::DockAltTab, "y", false, Some(&set)));
        assert!(keeps(Filter::Experimental, Sub::Tabs, "any", true, None));
        assert!(keeps(Filter::Admin, Sub::Admin, "any", false, None));
        assert!(!keeps(Filter::Admin, Sub::Tabs, "any", false, None));
        // ("New" is offered only while the table holds something)
        assert_eq!(Filter::New.offered(), !crate::settings_overview::NEW_IN.is_empty());
    }

    #[test]
    fn changed_footer_link_handles_singular_and_plural() {
        assert_eq!(super::changed_count_text(1), crate::t!("Bu sayfada 1 ayar değiştirildi"));
        assert_eq!(super::changed_count_text(3), crate::t!("Bu sayfada {n} ayar değiştirildi").replace("{n}", "3"));
    }
}
