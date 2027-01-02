use super::*;
use crate::ctx_menu::BarMenu;
use crate::fluent_menu::{Item, Menu, MenuIcon};

const VIEWS: [(&str, L, ViewMode, GridStyle); 4] = [
    ("Izgara", L::Grid2x2, ViewMode::Grid, GridStyle::Tiles),
    ("Ayrıntılar", L::List, ViewMode::Details, GridStyle::Tiles),
    ("Sütunlar", L::Columns3, ViewMode::Columns, GridStyle::Tiles),
    ("Fotoğraflar", L::Monitor, ViewMode::Grid, GridStyle::Photos),
];

fn menu_action(label: &'static str, glyph: L, action: impl Action + Clone, enabled: bool) -> Item {
    Item::action(label, MenuIcon::Lucide(glyph), move |window, cx| window.dispatch_action(Box::new(action.clone()), cx))
        .enabled(enabled)
}

fn capsule(p: &Palette) -> Stateful<Div> {
    h_flex().id("capsule").h(px(32.)).flex_shrink_0().rounded_full().bg(p.finder_control()).occlude()
}

fn button(id: impl Into<ElementId>, glyph: L, name: &'static str, enabled: bool, p: &Palette) -> Stateful<Div> {
    let (strong, pressed) = (p.finder_control_strong(), p.finder_control_pressed());
    div().id(id).role(Role::Button).aria_label(name).aria_disabled(!enabled)
        .flex().items_center().justify_center().flex_shrink_0()
        .h(px(28.)).w(px(32.)).rounded_full()
        .text_color(if enabled { p.text_secondary } else { p.text_tertiary })
        .when(enabled, |d| d.cursor_pointer().hover(move |style| style.bg(strong).text_color(p.text)).active(move |style| style.bg(pressed).text_color(p.text)))
        .tooltip(move |_, cx| rf_ui::tooltip::label(name, cx))
        .child(Icon::new(glyph).size(icon::SM))
}

fn round_button(id: impl Into<ElementId>, glyph: L, name: &'static str, p: &Palette) -> Stateful<Div> {
    let (strong, pressed) = (p.finder_control_strong(), p.finder_control_pressed());
    div().id(id).role(Role::Button).aria_label(name)
        .flex().items_center().justify_center().flex_shrink_0()
        .size(px(32.)).rounded_full()
        .bg(p.finder_control())
        .text_color(p.text_secondary)
        .cursor_pointer()
        .hover(move |style| style.bg(strong).text_color(p.text))
        .active(move |style| style.bg(pressed))
        .tooltip(move |_, cx| rf_ui::tooltip::label(name, cx))
        .occlude()
        .child(Icon::new(glyph).size(icon::SM))
}

impl Workspace {
    pub(super) fn render_finder_toolbar(
        &mut self,
        available_width: f32,
        sidebar_visible: bool,
        show_commands: bool,
        p: &Palette,
        window: &Window,
        cx: &mut Context<Self>,
        omnibar: AnyElement,
        breadcrumb: AnyElement,
    ) -> AnyElement {
        let tab = self.active_tab().read(cx);
        let can_back = tab.can_back(cx);
        let can_fwd = tab.can_forward(cx);
        let location = tab.location().clone();
        let layout_now = (tab.view_mode, tab.grid_style);
        let picker_mode = self.picker.as_ref().map(|pk| pk.req.mode);
        let is_picker = picker_mode.is_some();
        let show_new_folder_btn = matches!(picker_mode, Some(rustyfiles_dialog::proto::Mode::Save | rustyfiles_dialog::proto::Mode::Folder));
        let can_new_folder = location.path().is_some() || location.cloud_address().is_some();
        // Without the top tab row (vertical tabs), this toolbar is the window title bar and carries the caption buttons.
        let has_title_bar = self.tabs_vertical;
        let caption_w = if has_title_bar && cfg!(target_os = "windows") && !window.is_fullscreen() {
            if is_picker { 46. } else { 46. * 3. }
        } else {
            0.
        };
        let inner_w = available_width - caption_w;
        let on_settings = matches!(location, Location::Settings);
        let settings_search = on_settings && crate::settings_view::has_search(cx);
        let search_field = self.search_mode && !on_settings;
        let address_field = self.editing_address && !search_field;
        let views_min_w = if show_new_folder_btn {
            if search_field { 740. } else { 580. }
        } else if search_field {
            720.
        } else {
            540.
        };
        let show_views = show_commands && can_sort_or_filter(&location) && inner_w >= views_min_w;

        let nav_dx = Self::nav_shake_dx(window);
        let navigation = capsule(p).id("finder-nav").relative().left(px(nav_dx)).px_0p5()
            .child(button("finder-back", L::ChevronLeft, t!("Geri  (Alt+←)"), can_back, p)
                .on_mouse_down(MouseButton::Right, cx.listener(|this, _, window, cx| this.show_history_menu(true, window, cx)))
                .when(can_back, |d| d.on_click(cx.listener(|this, _, window, cx| this.nav_history(window, cx, |v, cx| v.back(cx)))))
                .when(!can_back, |d| d.on_click(cx.listener(|_, _, _, cx| {
                    if crate::settings::animations() {
                        Self::trigger_nav_shake();
                        cx.notify();
                    }
                }))))
            .child(div().w(px(1.)).h(px(16.)).bg(p.finder_edge()))
            .child(button("finder-forward", L::ChevronRight, t!("İleri  (Alt+→)"), can_fwd, p)
                .on_mouse_down(MouseButton::Right, cx.listener(|this, _, window, cx| this.show_history_menu(false, window, cx)))
                .when(can_fwd, |d| d.on_click(cx.listener(|this, _, window, cx| this.nav_history(window, cx, |v, cx| v.forward(cx)))))
                .when(!can_fwd, |d| d.on_click(cx.listener(|_, _, _, cx| {
                    if crate::settings::animations() {
                        Self::trigger_nav_shake();
                        cx.notify();
                    }
                }))));

        let (address, search) = if address_field { (Some(omnibar), None) }
            else if search_field { (None, Some(omnibar)) }
            else { (None, None) };
        let address_desc = location.path().map(|p| p.display().to_string()).unwrap_or_else(|| crate::i18n::td(&location.title()).to_string());
        let address_track = address.is_none().then(|| {
            h_flex().id("finder-address-bar").role(Role::Group)
                .aria_label(t!("Adres")).aria_description(address_desc)
                .flex_1().min_w_0().h(px(32.)).px(px(6.)).items_center()
                .rounded(px(8.)).bg(p.finder_track()).overflow_hidden()
                .cursor_text().occlude()
                .on_click(cx.listener(|this, _, window, cx| {
                    if !this.editing_address {
                        this.search_mode = false;
                        this.begin_address_edit(window, cx);
                    }
                }))
                .child(breadcrumb)
        });
        let views = show_views.then(|| {
            let (track, seg, hover_bg, strong) = (p.finder_track(), p.finder_segment(), p.finder_hover(), p.finder_control_strong());
            let sel_ix = VIEWS.iter().position(|(_, _, mode, style)| *mode == layout_now.0 && (*mode != ViewMode::Grid || *style == layout_now.1)).unwrap_or(0);
            let animate = crate::settings::animations();
            let now = std::time::Instant::now();
            let win_id = window.window_handle().window_id();
            thread_local! {
                static VIEW_PILL: std::cell::RefCell<std::collections::HashMap<gpui::WindowId, rf_ui::motion::Track>> =
                    std::cell::RefCell::new(std::collections::HashMap::new());
            }
            let (pill_pos, pill_running) = VIEW_PILL.with(|cell| {
                let mut map = cell.borrow_mut();
                let tr = map.entry(win_id).or_insert_with(|| rf_ui::motion::Track::at(sel_ix as f32, rf_ui::tokens::motion::STANDARD));
                let x = tr.aim(sel_ix as f32, now, animate);
                (x, tr.running(now, animate))
            });
            h_flex().id("finder-views").relative().h(px(32.)).flex_shrink_0().rounded_full().bg(track).p(px(2.)).items_center().occlude()
                .child(
                    div()
                        .absolute()
                        .top(px(2.))
                        .left(px(2. + pill_pos * 32.))
                        .h(px(28.))
                        .w(px(32.))
                        .rounded_full()
                        .bg(seg)
                        .when(!p.dark, |d| d.shadow_sm()),
                )
                .when(pill_running, |d| {
                    d.child(
                        canvas(|_, _, _| (), |_, _, window, _| window.request_animation_frame())
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full(),
                    )
                })
                .children(VIEWS.into_iter().enumerate().map(|(ix, (label, glyph, mode, style))| {
                    let selected = mode == layout_now.0 && (mode != ViewMode::Grid || style == layout_now.1);
                    let name = crate::i18n::t(label);
                    div().id(("finder-view", ix)).relative().role(Role::Button).aria_label(name)
                        .aria_toggled(if selected { Toggled::True } else { Toggled::False })
                        .flex().items_center().justify_center().flex_shrink_0()
                        .h(px(28.)).w(px(32.)).rounded_full().cursor_pointer()
                        .text_color(if selected { p.text } else { p.text_secondary })
                        .when(!selected, |d| d.hover(move |s| s.bg(hover_bg).text_color(p.text)).active(move |s| s.bg(strong)))
                        .tooltip(move |_, cx| rf_ui::tooltip::label(name, cx))
                        .child(if mode == ViewMode::Grid && style == GridStyle::Photos {
                            svg().data(include_bytes!("../../assets/finder/gallery-view.svg").as_slice()).size(icon::SM)
                                .text_color(if selected { p.text } else { p.text_secondary }).into_any_element()
                        } else {
                            Icon::new(glyph).size(icon::SM).into_any_element()
                        })
                        .on_click(cx.listener(move |this, _, _, cx| this.with_tab(cx, |view, cx| view.set_layout(mode, style, cx))))
                }))
        });

        let ops_visible = {
            let ops = self.ops.read(cx);
            ops.open || ops.running() > 0 || ops.needs_attention()
        };
        let end_pad = if has_title_bar { px(12.) } else { px(20.) };
        let body = h_flex().id("finder-toolbar").w_full().h_full().min_w_0().gap(px(8.)).pl(px(20.)).pr(end_pad).items_center()
            .when(!sidebar_visible, |d| d.child(div().id("finder-sidebar-control").occlude().child(self.finder_sidebar_toggle(p, cx))))
            .child(navigation)
            .children(address_track)
            .children(address.map(|address| div().id("finder-address").flex_1().min_w_0().occlude().child(address)))
            .children(views)
            .when(show_new_folder_btn, |d| {
                d.child(
                    round_button("finder-new-folder", L::FolderPlus, t!("Yeni klasör  (Ctrl+Shift+N)"), p)
                        .aria_disabled(!can_new_folder)
                        .when(!can_new_folder, |d| d.opacity(0.45).cursor_default())
                        .when(can_new_folder, |d| d.on_click(cx.listener(|_, _, window, cx| window.dispatch_action(Box::new(NewFolder), cx)))),
                )
            })
            .child(round_button("finder-more", L::Ellipsis, t!("Diğer"), p)
                .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
                    let top = if this.tabs_vertical { finder::TOOLBAR } else { finder::TAB_BAR + finder::TOOLBAR };
                    this.finder_more(point(ev.position().x, top - px(2.)), show_views, window, cx);
                })))
            .children(search.map(|search| div().id("finder-search-edit").w(px((inner_w * 0.35).clamp(110., 280.))).min_w_0().occlude().child(search)))
            .when(!search_field && (!on_settings || settings_search), |d| d.child(round_button("finder-search", L::Search, t!("Ara  (Ctrl+F)"), p)
                .on_click(cx.listener(|this, _, window, cx| this.enter_search(window, cx)))))
            .when(ops_visible && !is_picker, |d| d.child(div().id("finder-operations").occlude().child(crate::status_center::render_button(&self.ops, p, cx))));
        if has_title_bar {
            if is_picker {
                p.finder_dialog_title_bar(finder::TOOLBAR, px(46.), body).into_any_element()
            } else {
                p.finder_title_bar(finder::TOOLBAR, px(46.), body).into_any_element()
            }
        } else {
            h_flex().id("finder-toolbar-bar").w_full().flex_shrink_0().h(finder::TOOLBAR)
                .bg(p.content_bg).text_color(p.text).child(body).into_any_element()
        }
    }

    fn finder_more(&mut self, pos: Point<Pixels>, show_views: bool, window: &mut Window, cx: &mut Context<Self>) {
        let view = self.active_tab().clone();
        if let Some(pk) = self.picker.clone() {
            let items = crate::picker::more_menu_items(self, &pk, view, pos, show_views, cx);
            crate::fluent_menu::show(Menu { quick: Vec::new(), items }, pos, window, cx);
            return;
        }
        let tab = view.read(cx);
        let loc = tab.location();
        let bin = matches!(loc, Location::RecycleBin);
        let writable = loc.path().is_some() || loc.cloud_address().is_some();
        let cloud = loc.cloud_address().is_some();
        let shell = matches!(loc, Location::Shell { .. });
        let selected = !tab.selected.is_empty();
        let archives = selected && tab.selected.len() <= 200 && tab.selection_paths().iter().all(|path| rf_archive::is_supported(path));
        let in_archive = loc.path().is_some_and(crate::archive_view::is_browsable_path_by_name);
        let sort = can_sort_or_filter(loc);
        let filter = filter_button_enabled(self.filter_bar, loc);
        let view_menu = |label, glyph, which: fn() -> BarMenu, enabled| {
            let view = view.downgrade();
            Item::action(label, MenuIcon::Lucide(glyph), move |w, cx| {
                let view = view.clone();
                w.defer(cx, move |w, cx| {
                    if let Some(view) = view.upgrade() {
                        view.update(cx, |v, cx| v.show_bar_menu(which(), pos, w, cx));
                    }
                });
            }).enabled(enabled)
        };
        let mut panels: Vec<Item> = Vec::new();
        let mut items = vec![menu_action(t!("Yeni sekme"), L::Plus, NewTab, true).hint("Ctrl+T")];
        if bin {
            let page = view.update(cx, |v, cx| v.bin_view(cx));
            let state = page.read(cx).bar();
            let (restore, delete, empty, group, prefs) = (page.clone(), page.clone(), page.clone(), page.clone(), page);
            items.extend([
                Item::action(t!("Geri yükle"), MenuIcon::Lucide(L::Undo2), move |_, cx| restore.update(cx, |v, cx| v.restore_selected(cx)))
                    .enabled(state.has_sel && !state.busy),
                Item::action(t!("Kalıcı olarak sil"), MenuIcon::Lucide(L::TrashOff), move |w, cx| delete.update(cx, |v, cx| v.delete_selected(w, cx)))
                    .enabled(state.has_sel && !state.busy),
                Item::action(t!("Kutuyu boşalt"), MenuIcon::Lucide(L::Trash), move |w, cx| empty.update(cx, |v, cx| v.empty_bin(w, cx)))
                    .enabled(!state.empty && !state.busy),
                Item::action(t!("Gruplandır"), MenuIcon::Lucide(L::ListTree), move |w, cx| {
                    let group = group.clone();
                    w.defer(cx, move |w, cx| group.update(cx, |v, cx| v.group_menu(pos, w, cx)));
                }),
                Item::action(t!("Geri Dönüşüm Kutusu ayarları"), MenuIcon::Lucide(L::Settings), move |w, cx| prefs.update(cx, |v, cx| v.open_settings(w, cx))),
            ]);
        } else {
            items.extend([
                view_menu(t!("Yeni öğe"), L::CirclePlus, || BarMenu::New, writable),
                menu_action(t!("Yeni klasör"), L::FolderPlus, NewFolder, writable).hint("Ctrl+Shift+N"),
                Item::Separator,
                menu_action(t!("Kes"), L::Scissors, CutItems, selected).hint("Ctrl+X"),
                menu_action(t!("Kopyala"), L::Copy, CopyItems, selected).hint("Ctrl+C"),
                menu_action(t!("Yapıştır"), L::ClipboardPaste, PasteItems, writable || shell).hint("Ctrl+V"),
                menu_action(t!("Yeniden adlandır"), L::Pencil, RenameItem, selected && !shell).hint("F2"),
                menu_action(t!("Sil"), L::Trash, DeleteItems, selected).hint("Del"),
            ]);
            if !cfg!(target_os = "linux") && !cloud {
                let share = view.clone();
                items.push(Item::action(t!("Paylaş"), MenuIcon::Lucide(L::Share2), move |w, cx| share.update(cx, |v, cx| v.share(w, cx))).enabled(selected));
            }
            if selected && !cloud {
                let tags = crate::tags::menu_items(&view.read(cx).selection_paths(), cx);
                if !tags.is_empty() {
                    items.push(Item::sub(t!("Etiketler"), MenuIcon::Lucide(L::Tag), tags));
                }
            }
            let (undo, redo) = crate::undo::next_labels();
            items.extend([
                Item::Separator,
                menu_action(t!("Geri al"), L::Undo2, Undo, undo.is_some()).hint("Ctrl+Z"),
                menu_action(t!("Yinele"), L::Redo2, Redo, redo.is_some()).hint("Ctrl+Y"),
            ]);
            items.push(Item::Separator);
            items.push(view_menu(t!("Sırala ve gruplandır"), L::ArrowDownUp, || BarMenu::Sort, sort));
            let dual = self.tabs[self.active].right.is_some();
            let shelf = self.shelf_open;
            let layout = view.clone();
            let view_menu_item = if show_views {
                Item::action(crate::i18n::tx("Görünüm", "View"), MenuIcon::Lucide(L::LayoutGrid), move |w, cx| {
                    let layout = layout.clone();
                    w.defer(cx, move |w, cx| layout.update(cx, |v, cx| v.show_bar_menu(BarMenu::View { dual, shelf }, pos, w, cx)));
                })
            } else {
                let mut view_items: Vec<Item> = VIEWS.into_iter().map(|(label, glyph, mode, style)| {
                    let layout = layout.clone();
                    let active = layout.read(cx);
                    Item::action(crate::i18n::t(label), MenuIcon::Lucide(glyph), {
                        let layout = layout.clone();
                        move |_, cx| layout.update(cx, |v, cx| v.set_layout(mode, style, cx))
                    }).checked(active.view_mode == mode && (mode != ViewMode::Grid || active.grid_style == style))
                }).collect();
                view_items.push(Item::Separator);
                view_items.push(Item::action(crate::i18n::tx("Görünüm", "View"), MenuIcon::Lucide(L::LayoutGrid), move |w, cx| {
                    let layout = layout.clone();
                    w.defer(cx, move |w, cx| layout.update(cx, |v, cx| v.show_bar_menu(BarMenu::View { dual, shelf }, pos, w, cx)));
                }));
                Item::sub(crate::i18n::tx("Görünüm", "View"), MenuIcon::Lucide(L::LayoutGrid), view_items)
            };
            items.extend([
                view_menu_item,
                menu_action(t!("Filtrele"), L::ListFilter, ToggleFilter, filter).checked(self.filter_bar),
                menu_action(t!("Gizli öğeleri göster"), L::Eye, ToggleHidden, writable).checked(view.read(cx).filter.show_hidden),
                Item::Separator,
            ]);
            panels.extend([
                menu_action(t!("Önizleme paneli"), L::PanelRight, TogglePreview, true).checked(self.preview_open).hint("Alt+P"),
                menu_action(t!("Ayrıntılar bölmesi"), L::Info, ToggleDetailsPane, true).checked(self.details_open).hint("Alt+Shift+P"),
                menu_action(t!("Çift panel"), L::Columns2, ToggleDualPane, true).checked(dual),
                menu_action(t!("Raf"), L::Inbox, ToggleShelf, true).checked(shelf),
            ]);
            let mut tools = Vec::from([
                menu_action(t!("Terminalde aç"), L::Terminal, OpenTerminal, writable && !cloud),
                menu_action(t!("Terminalde yönetici olarak aç"), L::ShieldCheck, OpenTerminalAdmin, writable && !cloud),
                menu_action(t!("Metin düzenleyicide düzenle"), L::FilePen, EditFiles, selected && !cloud),
                view_menu(t!("Sıkıştır"), L::Archive, || BarMenu::Compress, selected && writable && !cloud),
                view_menu(t!("Çıkar"), L::FolderOutput, || BarMenu::Extract, in_archive || archives),
                view_menu(t!("Ferry ile gönder"), L::Send, || BarMenu::Ferry, selected && writable && !cloud && !in_archive),
            ]);
            let extras = &cx.global::<crate::settings::Settings>().toolbar_extra;
            if extras.iter().any(|k| k == "extensions") {
                tools.push(Item::action(t!("Dosya uzantıları"), MenuIcon::Lucide(L::FileType), |_, cx| {
                    crate::settings::update(cx, |s| s.show_extensions = !s.show_extensions);
                }).checked(cx.global::<crate::settings::Settings>().show_extensions));
            }
            if cx.global::<crate::settings::Settings>().folder_sizes_button && writable && !cloud {
                let measure = view.clone();
                tools.push(Item::action(t!("Tüm klasör boyutlarını hesapla"), MenuIcon::Lucide(L::Ruler),
                    move |_, cx| measure.update(cx, |v, cx| v.measure_all_folders(cx))));
            }
            let select = Vec::from([
                menu_action(t!("Tümünü seç"), L::SquareCheck, SelectAll, sort),
                menu_action(t!("Hiçbirini seçme"), L::Square, ClearSelection, selected),
                menu_action(t!("Seçimi tersine çevir"), L::ArrowLeftRight, InvertSelection, sort),
                Item::action(t!("Aynı türdekileri seç"), MenuIcon::Lucide(L::Files), {
                    let view = view.clone();
                    move |_, cx| view.update(cx, |v, cx| v.select_same_type(cx))
                }).enabled(selected),
                Item::action(
                    if view.read(cx).all_groups_folded() { t!("Tüm grupları genişlet") } else { t!("Tüm grupları daralt") },
                    MenuIcon::Lucide(if view.read(cx).all_groups_folded() { L::ChevronsUpDown } else { L::ChevronsDownUp }),
                    {
                        let view = view.clone();
                        move |_, cx| view.update(cx, |v, cx| v.toggle_all_groups(cx))
                    },
                ).enabled(view.read(cx).has_groups()).hint("Ctrl+Shift+G"),
            ]);
            let commands = cx.global::<crate::settings::Settings>().toolbar_commands.clone();
            if !commands.is_empty() {
                tools.push(Item::sub(crate::i18n::tx("Özel komutlar", "Custom commands"), MenuIcon::Lucide(L::Layers),
                    commands.into_iter().map(|command| {
                        let view = view.clone();
                        Item::action(command.menu_label().to_owned(), MenuIcon::Lucide(L::SquareTerminal), move |w, cx| {
                            let v = view.read(cx);
                            crate::quick_commands::run(command.clone(), v.current_dir(), v.selection_paths(), w, cx);
                        })
                    }).collect()));
            }
            items.extend([
                Item::sub(crate::i18n::tx("Seç", "Select"), MenuIcon::Lucide(L::SquareCheck), select),
                Item::sub(crate::i18n::tx("Araçlar", "Tools"), MenuIcon::Lucide(L::Terminal), tools),
                Item::action(t!("Özellikler"), MenuIcon::Lucide(L::Wrench), {
                    let view = view.clone();
                    move |_, cx| view.update(cx, |v, cx| if v.selected.is_empty() { v.folder_properties(cx) } else { v.properties(cx) })
                }).enabled(writable && !cloud),
            ]);
        }
        let ops = self.ops.clone();
        panels.extend([
            menu_action(t!("Kenar çubuğu"), L::PanelLeft, ToggleSidebar, true).checked(self.sidebar_open),
            menu_action(t!("Yer imleri çubuğu"), L::Bookmark, ToggleBookmarksBar, true).checked(cx.global::<crate::settings::Settings>().bookmarks_bar),
        ]);
        let go = Vec::from([
            menu_action(t!("Üst klasör  (Alt+↑)"), L::ArrowUp, GoUp, view.read(cx).location().parent().is_some()),
            menu_action(t!("Yenile  (F5)"), L::RotateCw, Refresh, true),
            menu_action(t!("Adres"), L::FolderOpen, FocusAddress, true).hint("Ctrl+L"),
            menu_action(t!("Sekmeler"), L::Layers, SearchTabs, true).hint("Ctrl+Shift+A"),
            menu_action(t!("Komut paleti  (Ctrl+Shift+P)"), L::SquareChevronRight, ToggleCommandPalette, true),
            Item::action(t!("Durum Merkezi"), MenuIcon::Lucide(L::ListChecks), move |w, cx| {
                let owner = w.window_handle();
                ops.update(cx, |ops, cx| ops.toggle(owner, cx));
            }),
            Item::action(t!("Yeni etiket"), MenuIcon::Lucide(L::Tag), |window, cx| {
                let show = |cx: &mut App| crate::settings::update(cx, |s| s.sidebar_folded.retain(|k| k != "tags"));
                crate::tags::name_dialog(None, show, window, cx);
            }),
        ]);
        items.extend([
            Item::Separator,
            Item::sub(crate::i18n::tx("Paneller", "Panels"), MenuIcon::Lucide(L::PanelLeft), panels),
            Item::sub(crate::i18n::tx("Git", "Go"), MenuIcon::Lucide(L::ArrowRight), go),
            menu_action(t!("Ayarlar"), L::Settings, GoSettings, true).hint("Ctrl+,"),
            Item::action(t!("Çıkış"), MenuIcon::Lucide(L::LogOut), |_, cx| cx.defer(crate::background::quit_all)),
        ]);
        crate::fluent_menu::show(Menu { quick: Vec::new(), items }, pos, window, cx);
    }
}

