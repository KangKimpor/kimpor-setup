//! The start-up programs, when rustyfiles is the Windows shell. Explorer starts at every sign-in what the user has set to start with
//! Windows (the Run keys, RunOnce, the Startup folders), skipping what Task Manager's Startup tab switched off. With rustyfiles as
//! the shell nobody did: enabled programs never started (graphics driver helpers among them, issue 812), and what did start, started
//! itself through a task or a service of its own (issue 1285: "some apps I disabled open, some enabled ones don't").
//!
//! The list, the plan and the run are `rf_win::startup` (see docs/shell-startup.md). This file only decides WHEN: once per sign-in,
//! in a host the guard started as the Windows shell, after its windows exist, on a thread of its own. Three locks keep it from
//! starting anything twice: the guard's variable (a dock the file manager started, or one started by hand beside Explorer, never
//! runs it), `ShellModeToken::detect` (no Explorer runs in this session: Explorer would have started them itself), and the
//! sign-in marker (a host the guard restarts after a crash does not start the list again).
//!
//! The decisions and results go to `shell-startup.log` in the app's data folder, with the programs' names (the user's own log);
//! rustyfiles.log gets only the counts.

use std::io::Write as _;

use rf_win::startup::{self, FileSessionMarker, RegistryRunOnce, SessionMarker as _, ShellLauncher, ShellModeToken, StartupEntry, ThreadPacer};

/// The log of the last run, in the app's data folder.
pub const LOG_FILE: &str = "shell-startup.log";
/// Argument passed by `rf-shellguard` when falling back to Explorer with a half-done start-up list.
/// Finishes the remaining entries from the session file and exits without opening any window, Dock, or tray icon.
pub const FINISH_ARG: &str = "--finish-startup";

/// Completes a partial start-up run synchronously and returns. Used only with [`FINISH_ARG`].
pub fn finish_startup_only() {
    let Some(dir) = crate::settings::local_data_dir() else { return };
    let keep = crate::settings::app_dir().unwrap_or_else(|| dir.clone());
    let Some(mut marker) = FileSessionMarker::for_this_sign_in(&keep) else { return };
    let Some(token) = ShellModeToken::for_partial_session(&marker) else {
        log::info!("shell: {FINISH_ARG} found no partial start-up session for this sign-in");
        return;
    };
    let entries = startup::list();
    let plan = startup::plan::shell_plan(&entries, startup::session_options(), rf_win::desktop::wallhost::is_running());
    let mut launcher = Trail { inner: ShellLauncher::new(&token), dir: &dir };
    let mut store = RegistryRunOnce::new(&token);
    let mut pacer = ThreadPacer::new(None, None);
    if let Some(report) = startup::run_session(&entries, &plan, &mut launcher, &mut store, &mut pacer, &mut marker) {
        let lines = report.log_lines(&entries);
        write_log(&dir, &lines.join("\r\n"));
        log::info!("shell: {FINISH_ARG}: {} launched, {} failed", report.launched(), report.failed());
    }
}

fn write_log(dir: &std::path::Path, text: &str) {
    if let Err(e) = std::fs::File::create(dir.join(LOG_FILE)).and_then(|mut f| f.write_all(text.as_bytes())) {
        log::warn!("shell: {LOG_FILE} could not be written: {e}");
    }
}

fn add_to_log(dir: &std::path::Path, line: &str) {
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(LOG_FILE)) {
        let _ = writeln!(f, "{line}");
    }
}

/// Logs each launch immediately before calling the inner launcher, so a hung entry is visible in `shell-startup.log` (upstream 3b57a72).
struct Trail<'a, L> {
    inner: L,
    dir: &'a std::path::Path,
}

impl<L: startup::Launcher> startup::Launcher for Trail<'_, L> {
    fn already_running(&mut self, entry: &StartupEntry) -> bool {
        self.inner.already_running(entry)
    }

    fn launch(&mut self, req: &startup::run::LaunchRequest) -> Result<startup::run::LaunchOutcome, startup::run::LaunchError> {
        let e = req.entry;
        add_to_log(self.dir, &format!("starting {} #{}: {}", e.source.label(), e.ordinal, startup::plan::clean(&e.name)));
        self.inner.launch(req)
    }
}

/// Starts the run on a thread of its own. Call only in a host the guard started as the Windows shell (`shellhost::ready::VAR` is set).
/// `ready` is sent on when the host's windows exist: ordinary programs wait for that and for the settle time, so that a program
/// that starts in the tray finds the shell there (the plan's `WaitShellReady`, issue 2952).
pub fn run_once_per_sign_in(ready: Option<std::sync::mpsc::Receiver<()>>) {
    let spawned = std::thread::Builder::new().name("start-up programs".into()).spawn(move || {
        let token = match ShellModeToken::detect() {
            Ok(t) => t,
            Err(why) => {
                log::warn!("shell: the start-up programs are not started by rustyfiles: {why:?}");
                if let Some(dir) = crate::settings::local_data_dir() {
                    write_log(&dir, &format!("not started by rustyfiles: {why:?}"));
                }
                return;
            }
        };
        let Some(dir) = crate::settings::local_data_dir() else {
            log::warn!("shell: the start-up programs were not started: no data folder to remember this sign-in in");
            return;
        };
        // The memory of the sign-in lives with the settings, not in the install folder: installing over rustyfiles with its Setup
        // empties %LOCALAPPDATA%\rustyfiles, and the next host started every start-up program again (the user, 2026-12-25, after a
        // local package). A memory left there by an older version is carried over once.
        let keep = crate::settings::app_dir().unwrap_or_else(|| dir.clone());
        let file = FileSessionMarker::FILE_NAME;
        if !keep.join(file).exists() && dir.join(file).exists() {
            let _ = std::fs::create_dir_all(&keep);
            let _ = std::fs::copy(dir.join(file), keep.join(file));
        }
        // (without a memory of the sign-in a host the guard restarts would start everything a second time: better none)
        let Some(mut marker) = FileSessionMarker::for_this_sign_in(&keep) else {
            log::warn!("shell: the start-up programs were not started: this sign-in could not be told apart from the next one");
            return;
        };
        // (the old memory counts itself as long as the new place cannot be written: a copy that failed started everything again)
        let mut older = (keep != dir).then(|| FileSessionMarker::for_this_sign_in(&dir)).flatten();
        if !marker.already_ran() && older.as_ref().is_some_and(|o| o.already_ran()) {
            log::warn!("shell: the start-up programs ran already in this sign-in, by the memory in {}", dir.display());
            marker.mark_ran();
            return;
        }
        let ran = marker.already_ran();
        if !ran {
            write_log(&dir, "begun: reading the list\r\n");
        }
        let entries = startup::list();
        let plan = startup::plan::shell_plan(&entries, startup::session_options(), rf_win::desktop::wallhost::is_running());
        let mut launcher = Trail { inner: ShellLauncher::new(&token), dir: &dir };
        let mut store = RegistryRunOnce::new(&token);
        // (the host sends on `ready` once its windows exist; until then, and for the limit, the shell counts as not ready)
        let mut pacer = ThreadPacer::new(ready, None);
        if !ran {
            add_to_log(&dir, &format!("{} listed. The result of each replaces these lines at the end.", entries.len()));
        }
        match startup::run_session(&entries, &plan, &mut launcher, &mut store, &mut pacer, &mut marker) {
            None => log::info!("shell: the start-up programs ran already in this sign-in"),
            Some(report) => {
                log::info!(
                    "shell: start-up programs: {} listed, {} started, {} failed{} (details in {LOG_FILE})",
                    entries.len(),
                    report.launched(),
                    report.failed(),
                    if report.stopped_early { ", stopped early" } else { "" }
                );
                let mut lines = report.log_lines(&entries);
                let runonceex = startup::system::pending_runonceex();
                if startup::system::runonceex_has_work(&runonceex) {
                    lines.push(format!("HKLM RunOnceEx: {} pending subkey(s) (requires elevation via rundll32 iernonce.dll,RunOnceExProcess)", runonceex.len()));
                }
                let store_enabled = startup::store_tasks::list_store_startup_tasks().into_iter().filter(|t| t.state.is_enabled()).count();
                if store_enabled > 0 {
                    lines.push(format!("Store startup tasks: {store_enabled} enabled (Windows exposes no public API to invoke windows.startupTask without Explorer)"));
                }
                write_log(&dir, &lines.join("\r\n"));
                if !marker.already_ran() {
                    log::warn!("shell: {} could not be written in {}", FileSessionMarker::FILE_NAME, keep.display());
                    if let Some(older) = &mut older {
                        older.mark_ran();
                    }
                }
            }
        }
    });
    if let Err(e) = spawned {
        log::warn!("shell: the start-up programs' thread did not start: {e}");
    }
}
