//! The simplified five-page Settings layout (General, Appearance, Files, Shortcuts, About).
//!
//! Reuses the existing controls, setters, pickers and dialogs from `settings_view` and
//! `settings_cards` so nothing writes a setting in a second way. Every other setting keeps
//! its stored value, default and behaviour in `rf-settings` without a UI row here.

use gpui::{AnyElement, App, InteractiveElement as _, IntoElement as _, ParentElement, StatefulInteractiveElement as _, Styled, div, px};
use rf_ui::tokens::icon;
use rf_ui::{Icon, IconName as L, h_flex, v_flex};

use crate::i18n::{Lang, tx};
use crate::settings::{self, AnimPref, ClickPref, DeletePref, DockLook, Settings, StartupPref};
use crate::settings_nav::Sub;
use crate::settings_view::{
    REPO_URL, SETTINGS_ROW_RADIUS, about_build_date, about_hero, about_info_row, about_licenses_row, accent_card, button, card, dropdown, hidden_commands_card, launch_window_control, link_row, open_url, section, shell, shortcut_card, sub, sw, switch, update_card,
};
use crate::t;
use crate::theme::Palette;

/// Shows the combined startup switch as ON whenever either Windows startup or background mode is on,
/// so a mixed state takes one click to turn everything off.
fn start_and_bg_is_on(starts_with_windows: bool, run_in_background: bool) -> bool {
    starts_with_windows || run_in_background
}

/// Only update `run_in_background` after the Start with Windows registry update succeeds.
fn should_update_run_in_background(registry_succeeded: bool) -> bool {
    registry_succeeded
}

/// Only offer "Open specific pages" when pages are already stored (or already selected), since this layout has no page editor.
fn startup_choices(startup: StartupPref, has_pages: bool) -> Vec<(StartupPref, String)> {
    let mut choices = vec![
        (StartupPref::Continue, t!("Kaldığınız yerden devam edin").into()),
        (StartupPref::NewTab, t!("Yeni sekme aç").into()),
    ];
    if has_pages || startup == StartupPref::Pages {
        choices.push((StartupPref::Pages, t!("Belirli sayfaları aç").into()));
    }
    choices
}

/// Builds the rows for one of the five visible pages, or the hidden menu-reachable `Sub::ContextMenu` page.
pub(crate) fn page(sub: Sub, p: &Palette, s: &Settings, cx: &mut App) -> Vec<AnyElement> {
    match sub {
        Sub::WindowsExplorer => general(p, s),
        Sub::AppearanceTheme => appearance(p, s),
        Sub::FilesView => files(p, s),
        Sub::Shortcuts => vec![shortcut_card(p, cx)],
        Sub::About => about(p, cx),
        Sub::ContextMenu => vec![hidden_commands_card(p, s)],
        _ => general(p, s),
    }
}

fn general(p: &Palette, s: &Settings) -> Vec<AnyElement> {
    let mut out = Vec::new();

    // Windows
    out.push(section(p, "Windows"));

    let dfm_on = crate::DEFAULT_FM.load(std::sync::atomic::Ordering::Relaxed);
    let dfm_switch = switch("dfm", p, dfm_on, move |window, cx| {
        let done = crate::settings_risky::default_fm(if dfm_on { crate::settings_risky::Fm::Off } else { crate::settings_risky::Fm::On });
        crate::settings_risky::refresh_after(done, cx);
        if !dfm_on {
            crate::settings_risky::ask_default_fm(false, window, cx);
        }
        window.refresh();
    });
    out.push(card(
        p,
        L::FolderOpen,
        tx("Varsayılan dosya yöneticisi", "Default file manager"),
        Some(tx("Klasörler, Win+E ve Dosya Gezgini Kimpor's Files'ta açılır.", "Opens folders, Win+E and File Explorer in Kimpor's Files.")),
        dfm_switch,
    ));

    // Only shown when this build brings the Open/Save dialog DLL (embedded, or beside the executable).
    let has_dll = crate::dialog_dll_available();
    if has_dll {
        let dialogs_on = crate::FILE_DIALOGS.load(std::sync::atomic::Ordering::Relaxed);
        let dialogs_desc = if rf_win::smart_app_control::is_on() {
            Some(tx(
                "Akıllı Uygulama Denetimi açıkken tarayıcı indirmeleri engellenebilir.",
                "Smart App Control is on; browser downloads may be blocked until signed.",
            ))
        } else {
            Some(tx(
                "Diğer programların dosya açma ve kaydetme pencereleri.",
                "Use Kimpor's Files in other programs' file dialogs.",
            ))
        };
        let dialogs_switch = switch("dlg", p, dialogs_on, move |window, cx| {
            let on = !dialogs_on;
            let title = tx("Aç ve Kaydet pencerelerinde Files'ı kullan", "Use Files in Open and Save windows");
            window
                .spawn(cx, async move |cx| {
                    let result = cx
                        .background_executor()
                        .spawn(async move { crate::set_file_dialogs(on).map_err(|e| format!("{e:#}")) })
                        .await;
                    let _ = cx.update(|window, cx| {
                        if let Err(err) = result {
                            log::warn!("file dialogs: {err}");
                            crate::prompt::notice(title, err, window, cx);
                        }
                        cx.refresh_windows();
                    });
                })
                .detach();
        });
        out.push(card(
            p,
            L::FolderOpen,
            tx("Aç ve Kaydet pencerelerinde Files'ı kullan", "Use Files in Open and Save windows"),
            dialogs_desc,
            dialogs_switch,
        ));
    }

    if !s.dialog_windows_apps.is_empty() {
        let rows: Vec<AnyElement> = s
            .dialog_windows_apps
            .iter()
            .enumerate()
            .map(|(i, app)| {
                let key = app.clone();
                sub(
                    p,
                    app.trim_end_matches(".exe"),
                    Some(t!("Bu programda Windows'un Aç / Kaydet penceresi açılır.")),
                    button(("dlg-windows", i), p, t!("Kaldır"), move |_, cx| {
                        let key = key.clone();
                        crate::settings::update(cx, move |s| s.dialog_windows_apps.retain(|a| *a != key));
                    }),
                )
            })
            .collect();
        out.push(
            shell(p)
                .child(
                    v_flex()
                        .child(
                            h_flex()
                                .min_h(px(40.))
                                .px(px(16.))
                                .pt(px(10.))
                                .pb(px(4.))
                                .gap(px(10.))
                                .items_center()
                                .child(Icon::new(L::AppWindow).size(icon::MD).text_color(p.text_secondary))
                                .child(div().text_size(px(13.)).text_color(p.text).child(t!("Windows'un Aç / Kaydet penceresini alan programlar"))),
                        )
                        .children(rows),
                )
                .into_any_element(),
        );
    }

    // One switch driving both start-with-Windows and `run_in_background`; shown ON when either is on so one click turns both off.
    let start_on = rf_win::dialogs::starts_with_windows();
    let combined_on = start_and_bg_is_on(start_on, s.run_in_background);
    let start_and_bg_switch = switch("start-and-bg", p, combined_on, move |window, cx| {
        let next = !combined_on;
        let reg_result = std::env::current_exe()
            .map(|e| rf_win::package::launch_path(&e))
            .map_err(anyhow::Error::from)
            .and_then(|exe| rf_win::dialogs::set_start_with_windows(&exe, next).map_err(anyhow::Error::from));
        match reg_result {
            Ok(()) if should_update_run_in_background(true) => {
                settings::update(cx, |s| s.run_in_background = next);
            }
            Ok(()) => {}
            Err(e) => {
                log::warn!("start with Windows: {e:#}");
                crate::prompt::notice(
                    tx("Windows ile başlat", "Start with Windows"),
                    format!("{}\n\n{e:#}", tx("Ayar değiştirilemedi.", "The setting could not be changed.")),
                    window,
                    cx,
                );
            }
        }
        window.refresh();
    });
    out.push(card(
        p,
        L::Power,
        tx("Windows ile başlat ve arka planda çalış", "Start with Windows and keep running"),
        Some(tx("Yeni pencereler ve klasörler daha hızlı açılır.", "Keeps Kimpor's Files ready so folders open quickly.")),
        start_and_bg_switch,
    ));

    #[cfg(all(windows, kimpor_dock_embedded))]
    let replaced = crate::shell_guard::Status::now();
    #[cfg(all(windows, kimpor_dock_embedded))]
    out.push(card(
        p,
        L::PanelBottom,
        t!("Kimpor's Dock"),
        Some(if replaced.running {
            tx("Windows Gezgini çalışmadığı sürece açık kalır.", "Stays on while Windows Explorer is not running.")
        } else {
            t!("Dock'u şimdi açar ve Kimpor's Files açıldığında başlatır.")
        }),
        // (the only bar of a session without Explorer)
        if replaced.running { switch("kimpor-dock", p, true, |_, _| {}) } else { sw("kimpor-dock", p, s.kimpor_dock_enabled, |s, v| s.kimpor_dock_enabled = v) },
    ));

    #[cfg(all(windows, kimpor_dock_embedded))]
    if crate::shell_guard::path().is_some() {
        let toggle = switch("replace-explorer", p, replaced.on, crate::shell_guard::toggle);
        let (line, control) = if replaced.waits_for_sign_out() {
            let line = if replaced.on {
                tx("Bir sonraki oturum açışınızda başlar.", "Starts the next time you sign in.")
            } else {
                tx("Windows Gezgini bir sonraki oturum açışınızda geri gelir.", "Windows Explorer comes back the next time you sign in.")
            };
            let sign_out = button("replace-explorer-sign-out", p, tx("Oturumu kapat", "Sign out now"), |_, cx| crate::shell_guard::sign_out(cx));
            (line, h_flex().gap(px(10.)).items_center().child(sign_out).child(toggle).into_any_element())
        } else {
            (tx("Masaüstü, görev çubuğu ve Başlat da Kimpor's Files'tan gelir.", "Kimpor's Files also provides the desktop, the taskbar and Start."), toggle)
        };
        out.push(card(p, L::Monitor, tx("Windows Gezgini'nin yerini al", "Replace Windows Explorer"), Some(line), control));
    }

    // Opening
    out.push(section(p, t!("Açma")));
    out.push(card(
        p,
        L::ExternalLink,
        t!("Başka programlardan açılan klasörler şurada açılsın"),
        None,
        launch_window_control(p, s),
    ));
    out.push(card(
        p,
        L::Power,
        t!("rustyfiles açılınca"),
        None,
        dropdown(
            "startup",
            p,
            s.startup,
            startup_choices(s.startup, !s.startup_pages.is_empty()),
            |s, v| s.startup = v,
        ),
    ));

    // Language
    out.push(section(p, t!("Dil")));
    out.push(card(
        p,
        L::Languages,
        t!("Dil"),
        None,
        dropdown(
            "lang",
            p,
            s.language,
            std::iter::once((Lang::System, t!("Sistem ayarını kullan").to_string()))
                .chain(Lang::all().into_iter().map(|l| {
                    let label = if l.is_rtl() {
                        format!("{} (beta)", l.native_name())
                    } else {
                        l.native_name().to_string()
                    };
                    (l, label)
                }))
                .collect(),
            |s, v| s.language = v,
        ),
    ));

    out
}

fn appearance(p: &Palette, s: &Settings) -> Vec<AnyElement> {
    vec![
        card(
            p,
            L::SunMoon,
            t!("Tema"),
            None,
            crate::settings_cards::theme_choices(p, s.theme, |s, v| s.theme = v),
        ),
        card(
            p,
            L::AppWindow,
            t!("Files görünümü"),
            None,
            crate::settings_cards::files_looks(p, s.windows_file_explorer_theme, |s, v| s.windows_file_explorer_theme = v),
        ),
        #[cfg(all(windows, kimpor_dock_embedded))]
        card(
            p,
            L::PanelBottom,
            t!("Dock görünümü"),
            None,
            crate::settings_cards::dock_looks(p, s.kimpor_dock_look == DockLook::Windows11, |s, v| {
                s.kimpor_dock_look = if v { DockLook::Windows11 } else { DockLook::MacOs }
            }),
        ),
        accent_card(p, s),
        card(
            p,
            L::CaseSensitive,
            t!("Yazı boyutu"),
            None,
            dropdown(
                "text-size",
                p,
                u32::from(s.text_percent),
                vec![
                    (87, t!("Çok küçük").into()),
                    (93, t!("Küçük").into()),
                    (100, t!("Normal").into()),
                    (112, t!("Büyük").into()),
                    (125, t!("Çok büyük").into()),
                ],
                |s, v| s.text_percent = v as u16,
            ),
        ),
        card(
            p,
            L::Activity,
            t!("Animasyonlar"),
            None,
            dropdown(
                "animations",
                p,
                s.animations,
                vec![
                    (AnimPref::System, t!("Windows ayarına uy").into()),
                    (AnimPref::On, t!("Açık").into()),
                    (AnimPref::Off, t!("Kapalı").into()),
                ],
                |s, v| s.animations = v,
            ),
        ),
    ]
}

fn files(p: &Palette, s: &Settings) -> Vec<AnyElement> {
    vec![
        card(
            p,
            L::EyeOff,
            t!("Gizli öğeleri göster"),
            Some("Ctrl+H"),
            sw("hidden", p, s.show_hidden, |s, v| s.show_hidden = v),
        ),
        card(
            p,
            L::FileType,
            tx("Dosya adı uzantılarını göster", "Show file name extensions"),
            None,
            sw("extensions", p, s.show_extensions, |s, v| s.show_extensions = v),
        ),
        card(
            p,
            L::MousePointerClick,
            t!("Öğeleri tek tıklamayla aç"),
            None,
            dropdown(
                "single-click",
                p,
                s.single_click,
                vec![
                    (ClickPref::Never, t!("Asla").into()),
                    (ClickPref::Home, t!("Yalnızca ana sayfa").into()),
                    (ClickPref::Folders, t!("Yalnızca klasörler").into()),
                    (ClickPref::Always, t!("Her zaman").into()),
                ],
                |s, v| s.single_click = v,
            ),
        ),
        card(
            p,
            L::Trash,
            t!("Silmeden önce sor"),
            None,
            dropdown(
                "confirm-del",
                p,
                s.confirm_delete,
                vec![
                    (DeletePref::Always, t!("Her zaman").into()),
                    (DeletePref::PermanentOnly, t!("Yalnızca kalıcı silmede").into()),
                    (DeletePref::Never, t!("Asla").into()),
                ],
                |s, v| s.confirm_delete = v,
            ),
        ),
        card(
            p,
            L::FolderTree,
            tx("Kenar çubuğunda klasör ağacı", "Folder tree in the sidebar"),
            None,
            sw("sb-tree", p, s.sidebar_tree, |s, v| s.sidebar_tree = v),
        ),
        card(
            p,
            L::PanelRight,
            t!("Önizleme paneli"),
            Some("Alt+P"),
            sw("preview", p, s.preview_open, |s, v| {
                s.preview_open = v;
                if v {
                    s.details_pane_open = false;
                }
            }),
        ),
    ]
}

fn about(p: &Palette, cx: &mut App) -> Vec<AnyElement> {
    let ver = crate::installer::version();
    let commit = env!("RUSTYFILES_COMMIT");
    let date = about_build_date(env!("RUSTYFILES_BUILT"));
    let explorer = crate::settings::windows_file_explorer_theme();
    let hover_bg = if explorer { p.hover } else { p.finder_control() };
    let auto_update = cx.global::<Settings>().auto_update;
    vec![
        about_hero(p, &ver),
        about_info_row(p, t!("Sürüm"), ver),
        about_info_row(p, t!("Yapı"), commit.to_string()),
        about_info_row(p, t!("Tarih"), date),
        div().h(px(0.)).into_any_element(),
        update_card(p),
        card(
            p,
            L::Download,
            tx("Otomatik güncelle", "Update automatically"),
            Some(tx("Yeni sürümler arka planda indirilir ve sonraki açılışta kurulur.", "New versions download in the background and install the next time Files starts.")),
            sw("auto-upd", p, auto_update, |s, v| s.auto_update = v),
        ),
        div().h(px(0.)).into_any_element(),
        link_row(p, "about-open-settings", L::FolderOpen, t!("Kayıt ve ayar klasörünü aç"), None, |_, cx| {
            if let Some(d) = settings::app_dir() {
                crate::open_main_window_in_front(Some(rf_core::history::Location::Path(d)), cx);
            }
        }),
        shell(p)
            .id("gh-repo")
            .rounded(if explorer { crate::theme::explorer_radius() } else { SETTINGS_ROW_RADIUS })
            .cursor_pointer()
            .hover(move |st| st.bg(hover_bg))
            .on_click(|_, _, _| open_url(REPO_URL))
            .child(
                h_flex()
                    .min_h(px(44.))
                    .px(px(16.))
                    .py(px(10.))
                    .gap(px(8.))
                    .items_center()
                    .child(div().text_size(px(13.)).text_color(p.text).child("GitHub"))
                    .child(div().ml_auto().text_size(px(13.)).text_color(p.text_secondary).child("KangKimpor/kimpor-setup"))
                    .child(Icon::new(L::ChevronRight).size(icon::SM).text_color(p.text_secondary)),
            )
            .into_any_element(),
        about_licenses_row(p, cx),
    ]
}

#[cfg(test)]
mod tests {
    use super::{should_update_run_in_background, start_and_bg_is_on, startup_choices};
    use crate::settings::StartupPref;

    #[test]
    fn combined_start_switch_is_on_when_either_part_is_on() {
        assert!(!start_and_bg_is_on(false, false));
        assert!(start_and_bg_is_on(true, false));
        assert!(start_and_bg_is_on(false, true));
        assert!(start_and_bg_is_on(true, true));
        assert!(should_update_run_in_background(true));
        assert!(!should_update_run_in_background(false));
    }

    #[test]
    fn startup_pages_choice_only_appears_when_stored_or_active() {
        let only_two = |c: Vec<(StartupPref, String)>| c.into_iter().map(|(k, _)| k).collect::<Vec<_>>();
        assert_eq!(only_two(startup_choices(StartupPref::Continue, false)), vec![StartupPref::Continue, StartupPref::NewTab]);
        assert_eq!(only_two(startup_choices(StartupPref::NewTab, false)), vec![StartupPref::Continue, StartupPref::NewTab]);
        assert_eq!(
            only_two(startup_choices(StartupPref::Continue, true)),
            vec![StartupPref::Continue, StartupPref::NewTab, StartupPref::Pages]
        );
        assert_eq!(
            only_two(startup_choices(StartupPref::Pages, false)),
            vec![StartupPref::Continue, StartupPref::NewTab, StartupPref::Pages]
        );
    }
}
