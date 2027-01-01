//! The right-hand Details pane. The listing supplies the first paint, and a cancellable worker adds filesystem facts.

use std::path::{Path, PathBuf};
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};

use gpui::*;
use rf_core::{Entry, EntryKind, entry::attrs as attr, format};
use rf_ui::{FluentBuilder as _, Icon, IconName as L, h_flex, tokens::icon, v_flex};

use crate::fluent_menu::{self, Item, Menu, MenuIcon};
use crate::icons::{self, Category};
use crate::image_cache::ImageCache;
use crate::t;
use crate::theme::{self, Palette};

pub(super) struct Target {
    pub path: PathBuf,
    pub entry: Entry,
    pub local: bool,
    pub item_count: Option<usize>,
    pub volume: Option<(String, String, u64)>,
}

impl Target {
    pub fn folder(path: PathBuf, name: String, count: usize, local: bool) -> Self {
        let real_name = path.file_name().map(|name| name.to_string_lossy()).unwrap_or_else(|| path.to_string_lossy());
        let mut entry = Entry::new(&real_name, EntryKind::Dir, 0, 0, 0, attr::DIRECTORY);
        entry.label = Some(name.into());
        Self { path, entry, local, item_count: Some(count), volume: None }
    }

    fn same_item(&self, other: &Self) -> bool {
        self.path == other.path && self.local == other.local
            && self.item_count.is_some() == other.item_count.is_some()
            && self.entry.kind == other.entry.kind && self.entry.size == other.entry.size
            && self.entry.modified_ms == other.entry.modified_ms && self.entry.created_ms == other.entry.created_ms
            && self.entry.attrs == other.entry.attrs
    }
}

#[derive(Default)]
struct Facts {
    size: Option<u64>,
    created: i64,
    modified: i64,
    accessed: i64,
    attrs: u32,
    type_name: Option<String>,
    contents: Option<(usize, usize)>,
    extra: Vec<(&'static str, String)>,
}

fn read_facts(path: &Path, entry: &Entry, cancelled: &AtomicBool) -> Option<Facts> {
    if cancelled.load(Ordering::Relaxed) {
        return None;
    }
    let meta = std::fs::metadata(path).ok()?;
    let millis = |time: std::io::Result<std::time::SystemTime>| {
        time.ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_millis() as i64)
    };
    #[cfg(windows)]
    let attrs = {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes()
    };
    #[cfg(not(windows))]
    let attrs = u32::from(meta.permissions().readonly()) * attr::READONLY
        | if entry.name.starts_with('.') { attr::HIDDEN } else { 0 };
    let mut facts = Facts {
        size: meta.is_file().then(|| meta.len()),
        created: millis(meta.created()),
        modified: millis(meta.modified()),
        accessed: millis(meta.accessed()),
        attrs,
        ..Facts::default()
    };
    if cancelled.load(Ordering::Relaxed) || entry.is_cloud_placeholder()
        || attrs & (attr::OFFLINE | attr::RECALL_ON_OPEN | attr::RECALL_ON_DATA_ACCESS) != 0
    {
        return Some(facts);
    }
    if meta.is_dir() {
        if let Ok(iter) = std::fs::read_dir(path) {
            let (mut items, mut folders) = (0, 0);
            for item in iter {
                if cancelled.load(Ordering::Relaxed) {
                    return None;
                }
                let Ok(item) = item else { continue };
                items += 1;
                if item.file_type().is_ok_and(|kind| kind.is_dir()) {
                    folders += 1;
                }
            }
            facts.contents = Some((items, folders));
        }
        return Some(facts);
    }
    if !meta.is_file() {
        return Some(facts);
    }
    let category = icons::category(entry);
    #[cfg(windows)]
    {
        facts.type_name = rf_win::fileinfo::type_name(path);
        if !cancelled.load(Ordering::Relaxed)
            && matches!(category, Category::Image | Category::Audio | Category::Video | Category::Document | Category::Spreadsheet | Category::Pdf)
        {
            facts.extra = rf_win::props::media_props(path);
        }
    }
    if cancelled.load(Ordering::Relaxed) {
        return None;
    }
    if category == Category::Image
        && !facts.extra.iter().any(|(label, _)| *label == "Boyutlar")
        && let Ok((w, h)) = image::image_dimensions(path)
    {
        facts.extra.push(("Boyutlar", format!("{w} × {h}")));
    }
    if matches!(category, Category::Audio | Category::Video)
        && !facts.extra.iter().any(|(label, _)| *label == "Süre")
        && let Some(seconds) = rf_core::media_duration::duration_100ns(path).and_then(format::duration_secs_from_100ns)
    {
        facts.extra.push(("Süre", format::duration(seconds)));
    }
    Some(facts)
}

pub(super) struct DetailsPane {
    images: Entity<ImageCache>,
    target: Option<Target>,
    facts: Option<Facts>,
    work: Option<(Arc<AtomicBool>, Task<()>)>,
    scroll: ScrollHandle,
}

impl DetailsPane {
    pub fn new(images: Entity<ImageCache>, cx: &mut Context<Self>) -> Self {
        cx.observe(&images, |_, _, cx| cx.notify()).detach();
        Self { images, target: None, facts: None, work: None, scroll: ScrollHandle::new() }
    }

    pub fn set_target(&mut self, target: Option<Target>, cx: &mut Context<Self>) {
        match (&self.target, &target) {
            (Some(old), Some(new)) if old.same_item(new) => {
                let changed = old.item_count != new.item_count || old.volume != new.volume || old.entry.label != new.entry.label;
                self.target = target;
                if changed {
                    cx.notify();
                }
                return;
            }
            (None, None) => return,
            _ => {}
        }
        self.cancel();
        self.facts = None;
        self.target = target;
        self.scroll.set_offset(point(px(0.), px(0.)));
        if let Some(target) = self.target.as_ref().filter(|target| target.local) {
            let (path, entry) = (target.path.clone(), target.entry.clone());
            let cancel = Arc::new(AtomicBool::new(false));
            let stop = cancel.clone();
            let work = cx.background_spawn(async move { read_facts(&path, &entry, &stop) });
            self.work = Some((cancel, cx.spawn(async move |this, cx| {
                let facts = work.await;
                let _ = this.update(cx, |this, cx| {
                    this.facts = facts;
                    this.work = None;
                    cx.notify();
                });
            })));
        }
        cx.notify();
    }

    fn cancel(&mut self) {
        if let Some((cancel, _task)) = self.work.take() {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}

impl Drop for DetailsPane {
    fn drop(&mut self) {
        self.cancel();
    }
}

fn fact(label: &'static str, value: impl Into<SharedString>, p: &Palette) -> Div {
    v_flex().gap_0p5().child(div().text_xs().text_color(p.text_secondary).child(label))
        .child(div().child(value.into()))
}

fn button(id: impl Into<ElementId>, label: &'static str, glyph: L, p: &Palette) -> Stateful<Div> {
    let r = if crate::settings::windows_file_explorer_theme() { theme::explorer_radius() } else { theme::RADIUS_SM };
    h_flex().id(id).role(Role::Button).aria_label(label).gap_1().h(px(25.)).px_2().items_center()
        .rounded(r).border_1().border_color(p.border).text_xs().cursor_pointer()
        .hover(|style| style.bg(p.hover)).active(|style| style.bg(p.pressed))
        .child(Icon::new(glyph).size(icon::XS)).child(label)
}

fn tags(path: &Path, p: &Palette, cx: &App) -> Option<Div> {
    let store = &cx.try_global::<crate::tags::Tags>()?.0;
    let mut chips = h_flex().flex_wrap().gap_1();
    for &id in store.tags_of(path) {
        let Some(tag) = store.def(id) else { continue };
        let name = crate::i18n::td(&tag.name);
        let label = t!("Etiketi kaldır").to_owned() + " " + &name;
        let color = crate::tags::color(tag.color);
        let path = path.to_path_buf();
        chips = chips.child(h_flex().id(("details-tag", id as usize)).role(Role::Button).aria_label(label)
            .h(px(24.)).px_2().gap_1().items_center().rounded(theme::RADIUS_SM).bg(p.selection)
            .cursor_pointer().hover(|style| style.bg(p.hover))
            .child(div().size(px(7.)).rounded_full().bg(color))
            .child(name)
            .child(Icon::new(L::X).size(icon::XS))
            .on_click(move |_, _, cx| {
                crate::tags::update(cx, |store| {
                    if store.has(&path, id) {
                        store.toggle(std::slice::from_ref(&path), id);
                    }
                });
            }));
    }
    let path = path.to_path_buf();
    Some(v_flex().gap_1()
        .child(div().text_xs().text_color(p.text_secondary).child(t!("Etiketler")))
        .child(chips.child(button("details-add-tag", t!("Etiket ekle"), L::Plus, p)
            .on_click(move |ev: &ClickEvent, window, cx| {
                let mut items = crate::tags::menu_items(std::slice::from_ref(&path), cx);
                let path = path.clone();
                items.push(Item::action(t!("Yeni etiket"), MenuIcon::Lucide(L::Plus), move |window, cx| {
                    use crate::prompt::{self, Button, Kind};
                    let path = path.clone();
                    prompt::show(t!("Yeni etiket"), None, Some((String::new(), t!("Etiket adı").into())), vec![
                        Button::new(t!("Kaydet"), Kind::Primary, move |name, _, cx| {
                            let name = name.unwrap_or_default();
                            if name.trim().is_empty() {
                                return Err(t!("Bir ad yazın").to_string());
                            }
                            crate::tags::update(cx, |store| {
                                let colors = &crate::tags::COLORS;
                                let id = store.add(&name, colors[store.defs.len() % colors.len()].1);
                                store.toggle(std::slice::from_ref(&path), id);
                            });
                            Ok(())
                        }),
                        Button::cancel(),
                    ], window, cx);
                }));
                fluent_menu::show(Menu { quick: Vec::new(), items }, ev.position(), window, cx);
            }))))
}

impl Render for DetailsPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = Palette::for_window(window);
        let explorer = cx.global::<crate::settings::Settings>().windows_file_explorer_theme;
        let title = t!("Ayrıntılar");
        let root = v_flex()
            .h_full()
            .w_full()
            .min_h_0()
            .when(explorer, |d| d.bg(p.content_bg))
            .text_color(p.text)
            .when(!explorer, |d| {
                d.child(
                    h_flex().h(px(36.)).flex_shrink_0().px_3().justify_between().items_center().border_b_1().border_color(p.divider)
                        .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(title))
                        .child(div().id("details-close").role(Role::Button).aria_label(t!("Ayrıntılar bölmesini kapat"))
                            .p_1().rounded(theme::RADIUS_SM).cursor_pointer().hover(|style| style.bg(p.hover))
                            .child(Icon::new(L::X).size(icon::SM).text_color(p.text_secondary))
                            .on_click(|_, window, cx| window.dispatch_action(Box::new(crate::actions::ToggleDetailsPane), cx))),
                )
            });
        let Some(target) = &self.target else {
            return root.child(div().p_3().text_sm().text_color(p.text_secondary).child(t!("Ayrıntıları görmek için bir öğe seçin.")));
        };
        let Target { path, entry, local, item_count, volume } = target;
        let facts = self.facts.as_ref();
        // A filesystem path is also a shell parsing name. The cache asks its worker for the
        // picture or large icon, without querying thumbnail providers on the UI thread.
        // (the Finder look: a folder without a picture of its own is the folder of the icon view)
        let plain_folder = !explorer
            && path.parent().is_some_and(|dir| self.images.update(cx, |images, cx| images.plain_finder_folder(dir, entry, cx)));
        let image = (*local && !plain_folder).then(|| self.images.update(cx, |images, cx| {
            images.shell_icon_ui(&path.to_string_lossy(), 128, cx)
        })).flatten();
        let icon_h = if explorer { px(96.) } else { px(108.) };
        let leading = match image {
            Some(image) => img(image).w_full().h(icon_h).object_fit(ObjectFit::Contain).into_any_element(),
            None if plain_folder => icons::finder_folder(96., window.scale_factor()),
            None => Icon::new(icons::icon_for(icons::category(entry))).size(px(64.)).text_color(p.accent).into_any_element(),
        };
        let type_name = facts.and_then(|facts| facts.type_name.clone()).unwrap_or_else(|| icons::type_label(entry));
        let shown_path = rf_core::history::redact_credentials(&path.to_string_lossy());
        let copy = shown_path.clone();
        let path_label = crate::rtl::display_path(&shown_path).replace('/', "/\u{200b}").replace('\\', "\\\u{200b}");
        let size = facts.and_then(|facts| facts.size)
            .or_else(|| (!entry.is_dir() && (entry.size != 0 || entry.modified_ms != 0)).then_some(entry.size));
        let attrs = facts.map_or(entry.attrs, |facts| facts.attrs);
        let timestamps = [
            (t!("Oluşturulma tarihi"), facts.map_or(entry.created_ms, |facts| facts.created)),
            (t!("Değiştirilme tarihi"), facts.map_or(entry.modified_ms, |facts| facts.modified)),
            (t!("Erişim tarihi"), facts.map_or(0, |facts| facts.accessed)),
        ];
        let badge_r = if explorer { theme::explorer_radius() } else { theme::RADIUS_SM };
        let attr_badges = [
            (attr::READONLY, t!("Salt okunur")), (attr::HIDDEN, t!("Gizli")),
            (attr::SYSTEM, t!("Sistem")), (attr::ARCHIVE, t!("Arşiv")),
        ].into_iter().filter(|(mask, _)| attrs & mask != 0).map(move |(_, label)| {
            div().px_2().py_0p5().rounded(badge_r).bg(p.selection).text_xs().child(label)
        });
        let contents = facts.and_then(|facts| facts.contents);
        let mut actions = h_flex().flex_wrap().gap_1();
        if *local {
            let images = self.images.clone();
            let props_path = path.clone();
            actions = actions.child(button("details-properties", t!("Özellikler"), L::Info, &p)
                .tooltip(|_, cx| rf_ui::tooltip::label(t!("Özellikler  (Alt+Enter)"), cx))
                .on_click(move |_, _, cx| crate::properties_view::open(vec![props_path.clone()], images.clone(), cx)));
            #[cfg(windows)]
            if !entry.is_dir() {
                let path = path.clone();
                actions = actions.child(button("details-open-with", t!("Birlikte aç…"), L::ExternalLink, &p)
                    .on_click(move |_, _, _| {
                        let path = path.clone();
                        rf_win::sta::run(move |_| { let _ = rf_win::shell::open_with(&path); });
                    }));
            }
        }
        if explorer {
            let heading = match (entry.is_dir(), item_count) {
                (true, Some(n)) => format!("{} ({})", entry.shown(), crate::i18n::items(*n)),
                _ => entry.shown().to_owned(),
            };
            return root.child(
                v_flex().id("details-content").flex_1().min_h_0().overflow_y_scroll().track_scroll(&self.scroll)
                    .child(
                        div()
                            .w_full()
                            .h(px(221.))
                            .flex_shrink_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .bg(theme::explorer_details_preview_bg(&p))
                            .child(leading),
                    )
                    .child(
                        v_flex().pl(px(21.6)).pr(px(20.8)).pt(px(25.)).pb(px(16.)).gap(px(14.))
                            .child(div().text_size(px(16.4)).font_weight(FontWeight::SEMIBOLD).child(heading))
                            .child(if entry.is_dir() && item_count.is_some() {
                                h_flex()
                                    .py(px(13.)).px(px(12.))
                                    .gap(px(10.4))
                                    .items_center()
                                    .rounded(theme::explorer_radius())
                                    .bg(p.content_bg)
                                    .border_1()
                                    .border_color(if p.dark { rgb(0x333333).into() } else { p.border })
                                    .child(
                                        div()
                                            .size(px(18.))
                                            .flex_shrink_0()
                                            .rounded_full()
                                            .bg(p.text_secondary)
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(11.))
                                            .font_weight(FontWeight::BOLD)
                                            .text_color(p.content_bg)
                                            .child("i"),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .text_size(px(14.))
                                            .line_height(px(20.))
                                            .text_color(p.text)
                                            .child(t!("Daha fazla bilgi almak ve bulut içeriğinizi paylaşmak için tek bir dosya seçin.")),
                                    )
                                    .into_any_element()
                            } else {
                                v_flex()
                                    .p(px(14.))
                                    .gap(px(10.))
                                    .rounded(theme::explorer_radius())
                                    .bg(p.content_bg)
                                    .border_1()
                                    .border_color(p.border)
                                    .text_size(px(12.))
                                    .child(fact(t!("Tür"), type_name, &p))
                                    .children(size.map(|size| fact(t!("Boyut"), format::size(size), &p)))
                                    .children(contents.map(|(items, folders)| {
                                        let summary = t!("{folders} klasör, {files} dosya")
                                            .replace("{folders}", &folders.to_string()).replace("{files}", &(items - folders).to_string());
                                        fact(t!("İçerik"), summary, &p)
                                    }).or_else(|| item_count.map(|n| fact(t!("İçerik"), crate::i18n::items(n), &p))))
                                    .children(volume.as_ref().map(|(name, fs, free)| {
                                        let size = super::free_space_text(*free);
                                        let value = if fs.is_empty() { format!("{name} · {size}") } else { format!("{name} · {fs} · {size}") };
                                        fact(t!("Birim"), value, &p)
                                    }))
                                    .children(timestamps.into_iter().filter(|(_, time)| *time != 0).map(|(label, time)| fact(label, format::datetime_full(time), &p)))
                                    .child(fact(t!("Yol"), path_label, &p))
                                    .when(*local, |d| d.child(h_flex().flex_wrap().gap_1().child(button("details-copy-path", t!("Yolu kopyala"), L::Copy, &p)
                                        .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))))).child(actions))
                                    .into_any_element()
                            })
                            .when(*local && !(entry.is_dir() && item_count.is_some()), |d| d.children(tags(path, &p, cx))),
                    ),
            );
        }
        root.child(v_flex().id("details-content").flex_1().min_h_0().p_3().gap_3().overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(v_flex().gap_1()
                .child(div().h(px(112.)).flex().items_center().justify_center().child(leading))
                .child(div().font_weight(FontWeight::SEMIBOLD).child(entry.shown().to_owned()))
                .child(div().text_xs().text_color(p.text_secondary).child(type_name)))
            .child(v_flex().gap_2().text_sm().border_t_1().border_color(p.divider).pt_2()
                .child(fact(t!("Yol"), path_label, &p))
                .child(h_flex().child(button("details-copy-path", t!("Yolu kopyala"), L::Copy, &p)
                    .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copy.clone())))))
                .children(size.map(|size| fact(t!("Boyut"), format::size(size), &p)))
                .children(contents.map(|(items, folders)| {
                    let summary = t!("{folders} klasör, {files} dosya")
                        .replace("{folders}", &folders.to_string()).replace("{files}", &(items - folders).to_string());
                    fact(t!("İçerik"), summary, &p)
                }).or_else(|| item_count.map(|n| fact(t!("İçerik"), crate::i18n::items(n), &p))))
                .children(volume.as_ref().map(|(name, fs, free)| {
                    let size = super::free_space_text(*free);
                    let value = if fs.is_empty() { format!("{name} · {size}") } else { format!("{name} · {fs} · {size}") };
                    fact(t!("Birim"), value, &p)
                }))
                .children(timestamps.into_iter().filter(|(_, time)| *time != 0).map(|(label, time)| fact(label, format::datetime_full(time), &p)))
                .when(attrs & (attr::READONLY | attr::HIDDEN | attr::SYSTEM | attr::ARCHIVE) != 0, |d| {
                    d.child(v_flex().gap_1().child(div().text_xs().text_color(p.text_secondary).child(t!("Öznitelikler")))
                        .child(h_flex().flex_wrap().gap_1().children(attr_badges)))
                })
                .children(facts.into_iter().flat_map(|facts| &facts.extra)
                    .map(|(label, value)| fact(crate::i18n::t(label), value.clone(), &p))))
            .when(*local, |d| d.child(actions).children(tags(path, &p, cx))))
    }
}
