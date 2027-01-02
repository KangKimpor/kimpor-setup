//! Carries out the state machine's actions through the `Sys` traits and feeds the results back as
//! events. This is the only loop of the guard; everything it decides comes from `machine::step`.

use std::collections::VecDeque;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::Path;
use std::time::Duration;

use crate::machine::{Action, Event, Facts, Outcome, Phase, Reason, State, step};
use crate::statefile::ShellStateFile;
use crate::sys::{HostLaunch, Sys, Wait};

const SHELL_PENDING: &str = "shell-pending.txt";

/// Restores the executable only when Files left a backup for this unconfirmed shell update.
fn rollback_shell_update(dir: &Path, exe: &Path) -> io::Result<Option<String>> {
    let update = dir.join("Update");
    let pending = update.join(SHELL_PENDING);
    let version = match fs::read_to_string(&pending) {
        Ok(version) => version,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let old = exe.with_extension("old.exe");
    if !old.try_exists()? {
        return Ok(None);
    }
    let bad = exe.with_extension("bad.exe");
    let restore = || {
        if exe.try_exists()? {
            fs::rename(exe, &bad)?;
        }
        if let Err(e) = fs::rename(&old, exe) {
            // Keep an executable at the address used by shortcuts if the backup cannot be moved.
            let _ = fs::rename(&bad, exe);
            return Err(e);
        }
        Ok(())
    };
    let mut restored = restore();
    for _ in 0..4 {
        if restored.is_ok() {
            break;
        }
        // Windows can still hold the image briefly after the host has exited.
        std::thread::sleep(Duration::from_millis(100));
        restored = restore();
    }
    restored?;
    let _ = fs::remove_file(&bad);
    // The pending file already holds the failed version. Move it so recording the failure and clearing pending happen together.
    fs::rename(pending, update.join("failed.txt"))?;
    Ok(Some(version))
}

pub struct RunConfig {
    pub launch: HostLaunch,
    /// `--panic` on the command line.
    pub panic: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct RunReport {
    pub outcome: Option<Outcome>,
    pub exit_code: i32,
}

/// Builds the machine's facts from what was read. Pure, so `--dry-run` shares it.
/// `value_present`: whether the Shell value is set (`None`: could not be read).
#[allow(clippy::too_many_arguments)]
pub fn make_facts(
    file: &ShellStateFile,
    build: Option<String>,
    safe_mode: bool,
    panic: bool,
    panic_delegated: bool,
    another_guard: bool,
    value_present: Option<bool>,
    explorer_is_shell: bool,
) -> Facts {
    Facts {
        safe_mode,
        explorer_is_shell,
        panic,
        panic_delegated,
        another_guard,
        // A state file we could not read may have hidden a pending restore: restoring twice is harmless.
        pending_restore: file.pending_restore() || file.is_corrupt(),
        // The first run, an unknown build and a changed build all get the self-test.
        build_changed: !(build.is_some() && file.last_known_good_build().map(str::to_owned) == build),
        // A recorded failure to clear the value only matters while the value is still there.
        unresolved: file.unresolved().filter(|_| value_present != Some(false)),
        crashes: file.crashes(),
        build,
    }
}

/// What the guard knows before its first event.
pub fn gather_facts(sys: &mut Sys, cfg: &RunConfig, file: &ShellStateFile) -> Facts {
    let build = sys.session.build();
    let panic_delegated = cfg.panic && sys.session.signal_running_guard_panic();
    // --panic never yields to another guard (if the running guard is hung, --panic must fall back itself).
    let another_guard = !cfg.panic && !sys.session.claim_guard_instance();
    let value_present = sys.registry.read_shell_value().ok().map(|v| v.is_some());
    let safe_mode = sys.session.safe_mode();
    // --panic wants Explorer whatever is running, and a duplicate guard exits immediately without probing.
    let explorer_is_shell = !cfg.panic && !another_guard && sys.procs.explorer_owns_shell_window();
    make_facts(file, build, safe_mode, cfg.panic, panic_delegated, another_guard, value_present, explorer_is_shell)
}

struct Runner<'s, 'a> {
    sys: &'s mut Sys<'a>,
    cfg: &'s RunConfig,
    /// The state file was unreadable when the guard started, so a restore is assumed pending until one has run.
    start_corrupt: bool,
    /// A host is not known to have ended: one from before this guard that nobody looked at yet, or one that would not go. The windows it
    /// has hidden are its own business while this is true.
    host_still_alive: bool,
    /// Explorer's start was prepared (`Processes::hand_over_startup`): the guard may try that start twice.
    startup_handed_over: bool,
    exit_code: i32,
    log: &'s mut dyn FnMut(&str),
}

impl Runner<'_, '_> {
    /// Read-modify-write of the state file. The host writes to the same file while it runs (work areas it changed,
    /// the pending-restore flag), so the guard never writes back a copy it read earlier: it reads the file again
    /// here, changes only its own keys and writes. `change` returns whether there is anything to write.
    fn update(&mut self, change: impl FnOnce(&mut ShellStateFile) -> bool) -> bool {
        let mut file = self.sys.store.load();
        if !change(&mut file) {
            return true;
        }
        match self.sys.store.save(&file) {
            Ok(()) => true,
            Err(e) => {
                (self.log)(&format!("state file not written: {e}"));
                false
            }
        }
    }

    /// The host is gone (or was ended): its process id must not stay in the file for a later `--panic` to act on.
    fn forget_host(&mut self) {
        self.update(|f| {
            let had = f.host_pid().is_some() || f.host_start().is_some();
            f.set_host_pid(None);
            f.set_host_start(None);
            had
        });
    }

    /// H1: confirm any recorded previous host is dead before starting another host.
    fn ensure_old_host_ended(&mut self) -> bool {
        let f = self.sys.store.load();
        let Some(pid) = f.host_pid() else {
            self.host_still_alive = false;
            return true;
        };
        let start = f.host_start();
        match self.sys.procs.confirm_host_ended(pid, start, &self.cfg.launch.exe) {
            crate::sys::HostEnd::NotRunning | crate::sys::HostEnd::Ended => {
                self.host_still_alive = false;
                self.forget_host();
                true
            }
            crate::sys::HostEnd::StillAlive => {
                self.host_still_alive = true;
                (self.log)(&format!("vdesk: recorded host pid {pid} may still be alive"));
                false
            }
        }
    }

    /// Asks for every window a dead host left hidden, without waiting, so that `StartExplorer` is never delayed.
    fn queue_hidden_windows(&mut self) {
        if !self.host_still_alive {
            self.sys.hidden.queue(self.log);
        }
    }

    fn finish_hidden_windows(&mut self) {
        if !self.host_still_alive {
            self.sys.hidden.finish(self.log);
        }
    }

    /// Performs one action and returns the event that reports it.
    fn exec(&mut self, action: &Action, phase: &Phase) -> Option<Event> {
        (self.log)(&format!("action: {}", action.describe()));
        let kind = action.kind();
        let ok = match action {
            Action::ClaimIdentity => self.sys.session.create_shell_ready_event().map_err(|e| (self.log)(&format!("ShellReadyEvent: {e}"))).is_ok(),
            Action::StartHost => {
                // H1: never start a second host while the first may still live!
                if !self.ensure_old_host_ended() {
                    return Some(Event::HostSpawnFailed);
                }
                self.queue_hidden_windows();
                self.finish_hidden_windows();
                return Some(match self.sys.procs.spawn_host(&self.cfg.launch) {
                    Ok(crate::sys::Spawned { pid, start }) => {
                        self.host_still_alive = false;
                        // So that `--panic` (and Rule 7) can identify and end this exact host later.
                        self.update(|f| {
                            f.set_host_pid(Some(pid));
                            f.set_host_start(start);
                            true
                        });
                        Event::HostStarted { pid }
                    }
                    Err(e) => {
                        (self.log)(&format!("the host did not start: {e}"));
                        Event::HostSpawnFailed
                    }
                });
            }
            Action::SignalShellReady => match self.sys.session.signal_shell_ready() {
                Ok(()) => {
                    if let Some(dir) = &self.cfg.launch.state_dir
                        && let Err(e) = fs::remove_file(dir.join("Update").join(SHELL_PENDING))
                        && e.kind() != ErrorKind::NotFound
                    {
                        (self.log)(&format!("could not confirm the shell update: {e}"));
                    }
                    true
                }
                Err(e) => {
                    (self.log)(&format!("ShellReadyEvent: {e}"));
                    false
                }
            },
            Action::ReleaseIdentity => {
                self.sys.session.release_identity();
                true
            }
            Action::ClearShellValue => match self.sys.registry.take_shell_value_back(self.sys.store.load().previous_shell()) {
                Ok(was_there) => {
                    (self.log)(if was_there { "our Shell value is taken back" } else { "there was no Shell value of ours" });
                    true
                }
                Err(e) => {
                    (self.log)(&format!("the Shell value could not be taken back: {e}"));
                    false
                }
            },
            Action::KillHost => {
                let ended = self.sys.procs.kill_host();
                if !ended && self.sys.store.load().host_pid().is_none() {
                    self.host_still_alive = true;
                    (self.log)("the host could not be confirmed ended");
                } else {
                    let _ = self.ensure_old_host_ended();
                }
                true
            }
            Action::RestoreWorkAreas => {
                // Rule 8: queue all shows now (without waiting), so StartExplorer is never held up.
                self.queue_hidden_windows();
                // Read fresh: the rectangles are the host's, written after this guard started.
                let saved = self.sys.store.load().original_work_areas();
                let r = self.sys.workarea.restore(&saved);
                if let Err(e) = &r {
                    (self.log)(&format!("work areas not restored: {e}"));
                } else {
                    let assume_pending = self.start_corrupt;
                    self.update(|f| {
                        let pending = f.pending_restore() || assume_pending;
                        if pending {
                            f.set_pending_restore(false);
                        }
                        pending
                    });
                }
                r.is_ok()
            }
            Action::ShowTaskbar => match self.sys.taskbar.show_windows_taskbar() {
                Ok(_) => true,
                Err(e) => {
                    (self.log)(&format!("taskbar not shown: {e}"));
                    false
                }
            },
            Action::ProbeExplorer => {
                // The fall-back has already tried to end the host. Restore its backup before Explorer or startup programs can use it.
                if !self.host_still_alive
                    && matches!(phase, Phase::Fallback(fb) if matches!(fb.reason(), Reason::CrashLoop | Reason::SelfTestFailed))
                    && let Some(dir) = &self.cfg.launch.state_dir
                {
                    let exe = &self.cfg.launch.exe;
                    match rollback_shell_update(dir, exe) {
                        Ok(Some(version)) => (self.log)(&format!("rolled back shell update {} at {}", version.trim(), exe.display())),
                        Ok(None) => {}
                        Err(e) => (self.log)(&format!("shell update rollback at {} did not complete: {e}", exe.display())),
                    }
                }
                self.sys.procs.explorer_shell_up(0)
            }
            Action::StartExplorer => {
                if !std::mem::replace(&mut self.startup_handed_over, true) {
                    match self.sys.procs.hand_over_startup(&self.cfg.launch) {
                        Ok(Some(line)) => (self.log)(&format!("action: {line}")),
                        Ok(None) => {}
                        Err(e) => (self.log)(&format!("the rest of the start-up programs could not be started: {e}")),
                    }
                }
                let started = match self.sys.procs.start_explorer() {
                    Ok(()) => true,
                    Err(e) => {
                        (self.log)(&format!("explorer.exe did not start: {e}"));
                        false
                    }
                };
                // The windows are already asked for; waiting for them comes after Explorer, and never before its second try.
                if started {
                    self.finish_hidden_windows();
                }
                started
            }
            Action::WaitExplorerUp { ms } => self.sys.procs.explorer_shell_up(*ms),
            Action::SelfTest => self.sys.procs.host_self_test(&self.cfg.launch),
            Action::WriteState(p) => self.update(|f| {
                f.apply(p);
                true
            }),
            Action::ShowMessage(m) => {
                self.sys.ui.message(*m);
                true
            }
            Action::Exit { code } => {
                self.exit_code = *code;
                return None;
            }
        };
        Some(Event::Done { kind, ok })
    }
}

/// Runs the guard until the state machine is done. Returns how it ended.
pub fn run_guard(sys: &mut Sys, cfg: &RunConfig, log: &mut dyn FnMut(&str)) -> RunReport {
    let file = sys.store.load();
    (log)(&format!("state file: {:?}", file.status));
    let facts = gather_facts(sys, cfg, &file);
    (log)(&format!("facts: {facts:?}"));
    if !cfg.panic && !facts.another_guard && let Err(e) = sys.hotkey.arm() {
        // Not fatal: --panic remains.
        (log)(&format!("the escape chord could not be armed: {e}"));
    }

    // --panic that found no guard to hand the job to: a host that outlived its guard is ended by pid AND start time (H2).
    if cfg.panic && !facts.panic_delegated && let (Some(pid), Some(start)) = (file.host_pid(), file.host_start()) {
        sys.procs.adopt_host(pid, Some(start), &cfg.launch.exe);
    }
    let mut r = Runner {
        sys,
        cfg,
        start_corrupt: file.is_corrupt(),
        host_still_alive: file.host_pid().is_some(),
        startup_handed_over: false,
        exit_code: 0,
        log,
    };
    let mut state = State::new();
    let mut queue: VecDeque<Event> = VecDeque::from([Event::Boot(facts)]);
    loop {
        while let Some(ev) = queue.pop_front() {
            let now = r.sys.clock.now_ms();
            (r.log)(&format!("event: {}", short(&ev)));
            let (next, actions) = step(state, ev, now);
            state = next;
            for a in &actions {
                if let Some(e) = r.exec(a, &state.phase) {
                    queue.push_back(e);
                }
            }
            if state.is_done() {
                // (a host that took longer to end than it was waited for: its windows are nobody's now)
                // Only after a fall-back: every other end leaves what is running as it is (a second guard, above all).
                if matches!(state.outcome(), Some(Outcome::FellBack(_))) && r.host_still_alive && r.sys.store.load().host_pid().is_some() && r.ensure_old_host_ended() {
                    r.queue_hidden_windows();
                }
                r.finish_hidden_windows();
                return RunReport { outcome: state.outcome(), exit_code: r.exit_code };
            }
        }
        let now = r.sys.clock.now_ms();
        let extra = r.sys.hotkey.waitable();
        let ev = match r.sys.procs.wait(extra, state.next_wake_ms(now)) {
            Wait::HostExited { pid, code } => {
                r.forget_host();
                // A host that ends while Windows signs the user out or shuts down has not crashed and has not been asked to
                // leave: it was told to close. Whatever its exit code, the guard leaves everything as it is.
                if r.sys.session.session_ending() { Event::SessionEnding } else { Event::HostExited { pid, code } }
            }
            Wait::HostReady => Event::HostReady,
            // The wake of the escape event: the press is still there for `take_pressed` (the event is manual-reset, so the
            // wait did not use it up). Not pressed: the wake was the session ending, or nothing, and the loop goes on.
            Wait::Extra => {
                if r.sys.session.session_ending() {
                    Event::SessionEnding
                } else if r.sys.hotkey.take_pressed() {
                    Event::EscapePressed
                } else {
                    continue;
                }
            }
            Wait::Timeout => Event::Tick { host_hung: matches!(state.phase, Phase::Running { .. }) && r.sys.procs.host_hung() },
        };
        queue.push_back(ev);
    }
}

fn short(ev: &Event) -> String {
    match ev {
        Event::Boot(_) => "Boot".into(),
        Event::Done { kind, ok } => format!("Done({kind:?}, {ok})"),
        other => format!("{other:?}"),
    }
}
