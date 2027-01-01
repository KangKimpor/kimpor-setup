//! "Replace Windows Explorer": the guard that Windows starts at sign-in in Explorer's place, and the switch for it. The guard comes in this
//! executable; what it does is in rf-shellguard, the registry value in `rf_win::shell_switch`.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use gpui::{App, Window};

use crate::i18n::tx;
use crate::prompt::{self, Kind};

/// Where the guard is, unpacked at the first question. `None`: this build came without one, and the switch is not offered.
pub(crate) fn path() -> Option<&'static Path> {
    static PATH: LazyLock<Option<PathBuf>> = LazyLock::new(|| {
        #[cfg(kimpor_guard_embedded)]
        {
            crate::bundled::unpack(include_bytes!(env!("KIMPOR_GUARD_BINARY")), "Shell", rf_win::shell_switch::GUARD_FILE)
                .inspect_err(|e| log::warn!("shell guard: {e:#}"))
                .ok()
        }
        #[cfg(not(kimpor_guard_embedded))]
        None
    });
    PATH.as_deref()
}

/// What the switch says now and what the running session is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Status {
    pub on: bool,
    /// Explorer is not running as this session's shell: Files is.
    pub running: bool,
}

impl Status {
    pub(crate) fn now() -> Status {
        Status { on: rf_win::shell_switch::is_on(), running: crate::dock::control::shell_session_owns_the_dock() }
    }

    /// The switch and the session differ until the user signs out.
    pub(crate) fn waits_for_sign_out(self) -> bool {
        self.on != self.running
    }
}

fn title() -> &'static str {
    tx("Windows Gezgini'nin yerini al", "Replace Windows Explorer")
}

fn turn_on() -> Result<(), String> {
    let guard = path().ok_or("this build has no shell guard")?;
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let dir = crate::settings::app_dir().ok_or("there is no settings folder")?;
    rf_win::shell_switch::turn_on(guard, &me, &dir)
}

fn turn_off() -> Result<(), String> {
    let dir = crate::settings::app_dir().ok_or("there is no settings folder")?;
    rf_win::shell_switch::turn_off(&dir)?;
    // the user's own bare-desktop colour back in the registry (see rf-win's `desktop_colour`)
    rf_win::desktop_colour::give_back(&dir);
    Ok(())
}

/// The switch was clicked. On asks first; both take effect at the next sign-in, which is offered here instead of being left to guess.
pub(crate) fn toggle(window: &mut Window, cx: &mut App) {
    let on = !rf_win::shell_switch::is_on();
    let text = if on {
        let mut text = tx(
            "Bir sonraki oturum açışınızda masaüstü, görev çubuğu ve Başlat Kimpor's Files'tan gelir; Windows Gezgini başlamaz. Bir sorun olursa Gezgin kendiliğinden geri gelir. Ctrl+Alt+Shift+E onu istediğiniz an geri getirir.",
            "From your next sign-in, Kimpor's Files provides the desktop, the taskbar and Start, and Windows Explorer does not run. If something goes wrong, Explorer comes back by itself. Ctrl+Alt+Shift+E brings it back at any time.",
        )
        .to_string();
        if !rf_win::shell_switch::has_shell_app_runtime() {
            text.push_str("\n\n");
            text.push_str(tx(
                "Bu Windows sürümünde Mağaza uygulamaları ve Ayarlar, Gezgin olmadan açılmayabilir.",
                "On this version of Windows, Store apps and Settings may not open without Explorer.",
            ));
        }
        text
    } else {
        tx("Windows Gezgini bir sonraki oturum açışınızda geri gelir.", "Windows Explorer comes back at your next sign-in.").to_string()
    };
    let choices = vec![
        (tx("Oturumu şimdi kapat", "Sign out now").into(), Kind::Primary),
        (tx("Sonra", "Later").into(), Kind::Normal),
        (tx("İptal", "Cancel").into(), Kind::Normal),
    ];
    let answer = prompt::pick_rich(title(), text, None, choices, window, cx);
    window
        .spawn(cx, async move |cx| {
            let Ok(choice @ 0..=1) = answer.await else { return };
            let done = cx.background_executor().spawn(async move { if on { turn_on() } else { turn_off() } }).await;
            let _ = cx.update(|window, cx| {
                match done {
                    Ok(()) => {
                        if on {
                            // the session has no other bar
                            crate::settings::update(cx, |s| s.kimpor_dock_enabled = true);
                        }
                        // (a sign-out with nothing to change would only cost the user their open work)
                        if choice == 0 && Status::now().waits_for_sign_out() {
                            sign_out(cx);
                        }
                    }
                    Err(e) => prompt::notice(title(), format!("{}\n\n{e}", tx("Ayar değiştirilemedi.", "The setting could not be changed.")), window, cx),
                }
                cx.refresh_windows();
            });
        })
        .detach();
}

pub(crate) fn sign_out(cx: &mut App) {
    cx.background_executor()
        .spawn(async {
            if let Err(e) = rf_win::dock::power::perform(rf_win::dock::power::Action::SignOut) {
                log::warn!("sign out: {e:#}");
            }
        })
        .detach();
}

/// At the start of Files: a switch that is on follows this program to its new guard, and a way back to Explorer that the user did not ask
/// for is explained once.
pub(crate) fn at_start(cx: &mut App) {
    if crate::background::side_process() {
        return;
    }
    cx.spawn(async move |cx| {
        let failed = cx
            .background_executor()
            .spawn(async {
                let dir = crate::settings::app_dir()?;
                let failed = rf_win::shell_switch::take_failure(&dir);
                if failed.is_none() && rf_win::shell_switch::is_on() {
                    follow(&dir);
                }
                failed
            })
            .await;
        let Some(why) = failed else { return };
        log::warn!("shell: Explorer came back by itself: {why}");
        // (a start in the background has no window yet)
        loop {
            let told = cx.update(|cx| {
                let window = cx.active_window().or_else(|| cx.windows().into_iter().next())?;
                let text = tx(
                    "Kimpor's Files, Windows Gezgini'nin yerini alamadı, bu yüzden Gezgin geri geldi ve ayar kapatıldı. Genel ayarlardan yeniden açabilirsiniz.",
                    "Kimpor's Files could not take the place of Windows Explorer, so Explorer came back and the setting was turned off. You can turn it on again in General settings.",
                );
                window.update(cx, |_, window, cx| prompt::notice(title(), text.to_string(), window, cx)).ok()
            });
            if told.is_some() {
                return;
            }
            cx.background_executor().timer(std::time::Duration::from_secs(2)).await;
        }
    })
    .detach();
}

/// The `Shell` value names the guard of this version, and the guard this program. Another copy of Files that still exists keeps the place.
fn follow(dir: &Path) {
    let (Some(guard), Ok(me)) = (path(), std::env::current_exe()) else { return };
    let host = rf_win::shell_switch::host(dir);
    let mine = host.as_ref().is_some_and(|h| h.as_os_str().eq_ignore_ascii_case(me.as_os_str()));
    if !mine && host.is_some_and(|h| h.is_file()) {
        return;
    }
    if mine && rf_win::shell_switch::current().is_some_and(|v| v == rf_win::shell_switch::value_for(guard)) {
        return;
    }
    match turn_on() {
        Ok(()) => log::info!("shell: the switch follows this version"),
        Err(e) => log::warn!("shell: the switch stays with the earlier guard: {e}"),
    }
}
