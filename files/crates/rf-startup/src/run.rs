//! Carrying out a plan, over traits. `run_all` itself touches nothing: starting a program, deleting a RunOnce value and waiting are
//! three small traits, and the tests below use fakes for all of them. The real implementations are in `system.rs`; they are
//! compiled and have never been run (nothing in this increment starts a start-up program or deletes a value).
//!
//! Two promises the run keeps:
//!
//! * A RunOnce value that is deleted before its command starts is never lost to a stop request in between: a stop is looked for
//!   between steps, but not between the two halves of a pair (delete + launch, or launch + delete-after). The pair is finished, then
//!   the run stops.
//! * A sign-in is run once. [`run_session`] asks a [`SessionMarker`] first and sets it after a run that was not stopped, so that a
//!   host the guard restarts mid-session does not start the whole list again. (A run that was stopped or that died half way is not
//!   marked: the next run starts what is not running by then, which the "already running" check makes safe.)

use std::cell::RefCell;
use std::collections::HashSet;

use super::model::{Source, SourceKind, StartupEntry};
use super::plan::{DeleteWhen, Plan, SkipReason, Step, clean};

/// What the launcher is asked to start.
pub struct LaunchRequest<'a> {
    pub entry: &'a StartupEntry,
    /// Wait for the process to end, at most this long.
    pub wait_exit_ms: Option<u32>,
    /// Asked while waiting for the process to end: the host wants the run to stop. The wait ends at once.
    pub stop: &'a dyn Fn() -> bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchOutcome {
    /// Started (not waited for).
    Started,
    /// Started and ended, with this exit code.
    Exited(u32),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchError {
    Failed(String),
    /// It started, but did not end in the time asked for.
    TimedOut,
    /// It started, and the wait for its end was given up because the host asked the run to stop.
    Interrupted,
}

pub trait Launcher {
    fn launch(&mut self, req: &LaunchRequest) -> Result<LaunchOutcome, LaunchError>;

    /// Whether a process of this entry's program runs NOW (the list was read some time ago). Asked just before a launch the plan
    /// marked `recheck_running`. The default knows nothing.
    fn already_running(&mut self, _entry: &StartupEntry) -> bool {
        false
    }
}

/// Deletes RunOnce values. The only write in this module's family, and it is behind this trait.
pub trait RunOnceStore {
    fn delete(&mut self, source: Source, name: &str) -> Result<(), String>;
    /// Deletes the RunOnce value only if it still holds `expected_command` (for finishing a `!` delete after a restart).
    /// Returns `Ok(true)` if deleted, `Ok(false)` if already gone or changed.
    fn delete_if_matches(&mut self, source: Source, name: &str, _expected_command: &str) -> Result<bool, String> {
        self.delete(source, name).map(|()| true)
    }
}

/// Time and the shell's readiness.
pub trait Pacer {
    fn wait(&mut self, ms: u32);
    /// Waits until the shell is ready, at most `limit_ms`; `false` when the limit ran out.
    fn wait_shell_ready(&mut self, limit_ms: u32) -> bool;
    /// The host is shutting down: stop starting things.
    fn stop_requested(&mut self) -> bool {
        false
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    Skipped(SkipReason),
    Launched,
    /// Launched and waited for; the exit code.
    LaunchedAndEnded(u32),
    LaunchFailed(String),
    LaunchTimedOut,
    /// The wait for a launched command was given up on a stop request; its RunOnce value stays.
    LaunchInterrupted,
    /// A RunOnce value that had to go first could not be deleted, so the command was NOT started (it would run at every sign-in).
    NotLaunchedDeleteFailed,
    Deleted(DeleteWhen),
    DeleteFailed(DeleteWhen, String),
    /// The wait for the shell: whether it was ready or the limit ran out.
    ShellReady(bool),
    /// The step named an entry that is not in the list.
    BadIndex,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Record {
    /// Index into the list; `None` for the steps that name no entry.
    pub entry: Option<usize>,
    pub outcome: Outcome,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct RunReport {
    pub records: Vec<Record>,
    /// `stop_requested` ended the run before the last step.
    pub stopped_early: bool,
}

impl RunReport {
    pub fn launched(&self) -> usize {
        self.records.iter().filter(|r| matches!(r.outcome, Outcome::Launched | Outcome::LaunchedAndEnded(_))).count()
    }
    pub fn failed(&self) -> usize {
        self.records.iter().filter(|r| matches!(r.outcome, Outcome::LaunchFailed(_) | Outcome::LaunchTimedOut | Outcome::NotLaunchedDeleteFailed)).count()
    }

    /// One line per record, for the start-up log (`shell-startup.log`): source, decision, result. The entry's name is in the line:
    /// this is the user's own log, not a report.
    pub fn log_lines(&self, entries: &[StartupEntry]) -> Vec<String> {
        self.records
            .iter()
            .map(|r| {
                let who = r.entry.and_then(|i| entries.get(i)).map(|e| format!("{} #{} {}", e.source.label(), e.ordinal, clean(&e.name))).unwrap_or_else(|| "-".into());
                let what = match &r.outcome {
                    Outcome::Skipped(reason) => format!("skipped: {}", reason.short()),
                    Outcome::Launched => "launched".into(),
                    Outcome::LaunchedAndEnded(code) => format!("launched, ended with {code}"),
                    Outcome::LaunchFailed(why) => format!("launch failed: {why}"),
                    Outcome::LaunchTimedOut => "launched, did not end in time".into(),
                    Outcome::LaunchInterrupted => "launched, the wait for its end was stopped".into(),
                    Outcome::NotLaunchedDeleteFailed => "not launched: its RunOnce value could not be deleted".into(),
                    Outcome::Deleted(DeleteWhen::BeforeLaunch) => "RunOnce value deleted before launch".into(),
                    Outcome::Deleted(DeleteWhen::AfterRun) => "RunOnce value deleted after the run".into(),
                    Outcome::DeleteFailed(_, why) => format!("RunOnce value not deleted: {why}"),
                    Outcome::ShellReady(true) => "shell ready".into(),
                    Outcome::ShellReady(false) => "shell not ready in time, going on".into(),
                    Outcome::BadIndex => "step names an entry that is not in the list".into(),
                };
                format!("{who}: {what}")
            })
            .collect()
    }
}

fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// Lossless, single-line per-entry key (source + exact name + exact command) so a host restart neither skips unstarted entries
/// nor confuses two entries with similar names or different commands.
pub fn entry_session_key(entry: &StartupEntry) -> String {
    format!(
        "{}:{}:{}",
        encode_hex(entry.source.label().as_bytes()),
        encode_hex(entry.name.as_bytes()),
        encode_hex(entry.command.as_bytes()),
    )
}

/// Progress of one start-up entry within the current sign-in session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntryState {
    /// Recorded immediately before launch (or before deleting a `RunOnce` without `!`).
    /// Only entries with `deleted_before_launch: true` may be recovered from their saved command if absent from the registry.
    AboutToStart {
        deleted_before_launch: bool,
        command: Option<String>,
        source: Option<Source>,
        name: Option<String>,
        program: Option<String>,
        args: Option<String>,
        found: bool,
    },
    /// Launch returned (success or definite failure). Skipped on restart.
    Started,
    /// A `RunOnce` with `!` ran to completion; a restart must finish deleting it if the value still holds `command`.
    EndedPendingDelete { command: String },
}

/// Says whether this sign-in (and each individual entry) has been started already.
/// The real one keeps its answer outside the host process (see `system.rs`).
pub trait SessionMarker {
    fn already_ran(&self) -> bool;
    fn mark_ran(&mut self);
    /// The persisted state of this specific entry in this sign-in session, if any.
    fn entry_state(&self, _key: &str) -> Option<EntryState> {
        None
    }
    /// Persist this specific entry's state before advancing. Failures must be logged and kept in memory, never halting start-up.
    fn set_entry_state(&mut self, _key: &str, _state: EntryState) {}
    /// Entries whose `RunOnce` value was deleted before launch (loaded at start) and whose launch never completed before a restart.
    fn pending_deleted_runonce(&self) -> Vec<(String, EntryState)> {
        Vec::new()
    }
    /// True when any `RunOnce` with `!` still owes a deletion. No `DONE` may be written or honoured while one is open.
    fn has_pending_delete(&self) -> bool {
        false
    }
}

/// `run_all` for a host: nothing at all when this sign-in already finished the list (`None`) and no deletion is open, otherwise
/// finishes any `RunOnce` entries deleted before a crash, runs every entry not yet `Started` in `marker` (recording `AboutToStart`
/// before launch and `Started` after, or `EndedPendingDelete` for `!` RunOnce), and marks the whole session done only when not
/// stopped early and no pending deletion remains.
pub fn run_session(
    entries: &[StartupEntry],
    plan: &Plan,
    launcher: &mut dyn Launcher,
    store: &mut dyn RunOnceStore,
    pacer: &mut dyn Pacer,
    marker: &mut dyn SessionMarker,
) -> Option<RunReport> {
    if marker.already_ran() && !marker.has_pending_delete() {
        return None;
    }
    // Snapshot what was loaded before this run writes anything, so fresh records are never mistaken for crash recovery.
    let loaded_pending = marker.pending_deleted_runonce();
    let mut report = run_with_marker(entries, plan, launcher, store, pacer, Some(marker));
    // Recover RunOnce entries whose registry value was deleted before a previous crash and therefore no longer appear in `entries`.
    if !report.stopped_early {
        let present: HashSet<String> = entries.iter().map(entry_session_key).collect();
        for (key, state) in loaded_pending {
            if present.contains(&key) {
                continue;
            }
            if let EntryState::AboutToStart {
                deleted_before_launch: true,
                command: Some(cmd),
                source: Some(source),
                name: Some(name),
                program,
                args,
                found,
            } = state
            {
                let recovered = StartupEntry {
                    source,
                    ordinal: 0,
                    name,
                    command: cmd.clone(),
                    expanded: cmd,
                    program: program.unwrap_or_default(),
                    args: args.unwrap_or_default(),
                    working_dir: String::new(),
                    show: None,
                    file_path: None,
                    runonce: Some(super::model::RunOnceFlags { delete_after: false, run_in_safe_mode: false }),
                    shortcut: super::model::ShortcutState::NotShortcut,
                    run_as_admin: false,
                    approval: super::model::Approval::NotApplicable,
                    presence: if found { super::model::Presence::Found } else { super::model::Presence::Missing },
                    running: super::model::Running::NotChecked,
                };
                if pacer.stop_requested() {
                    report.stopped_early = true;
                    break;
                }
                // Check whether the recovered job is already running before launching it again.
                if launcher.already_running(&recovered) {
                    marker.set_entry_state(&key, EntryState::Started);
                    report.records.push(Record { entry: None, outcome: Outcome::Skipped(SkipReason::AlreadyRunning) });
                    continue;
                }
                let pacer_ref = RefCell::new(&mut *pacer);
                let stop = || pacer_ref.borrow_mut().stop_requested();
                let outcome = match launcher.launch(&LaunchRequest { entry: &recovered, wait_exit_ms: None, stop: &stop }) {
                    Ok(LaunchOutcome::Started) => Outcome::Launched,
                    Ok(LaunchOutcome::Exited(c)) => Outcome::LaunchedAndEnded(c),
                    Err(LaunchError::TimedOut) => Outcome::LaunchTimedOut,
                    Err(LaunchError::Interrupted) => Outcome::LaunchInterrupted,
                    Err(LaunchError::Failed(why)) => Outcome::LaunchFailed(why),
                };
                marker.set_entry_state(&key, EntryState::Started);
                report.records.push(Record { entry: None, outcome });
            }
        }
    }
    let delete_failed = report.records.iter().any(|r| matches!(r.outcome, Outcome::DeleteFailed(DeleteWhen::AfterRun, _)));
    if !report.stopped_early && !delete_failed && !marker.has_pending_delete() {
        marker.mark_ran();
    }
    Some(report)
}

/// Carries out `plan` over `entries`. A host that may be restarted by the guard uses [`run_session`] instead.
pub fn run_all(entries: &[StartupEntry], plan: &Plan, launcher: &mut dyn Launcher, store: &mut dyn RunOnceStore, pacer: &mut dyn Pacer) -> RunReport {
    run_with_marker(entries, plan, launcher, store, pacer, None)
}

fn run_with_marker(
    entries: &[StartupEntry],
    plan: &Plan,
    launcher: &mut dyn Launcher,
    store: &mut dyn RunOnceStore,
    pacer: &mut dyn Pacer,
    mut marker: Option<&mut dyn SessionMarker>,
) -> RunReport {
    let mut report = RunReport::default();
    // entries whose launch may not happen because their value could not be deleted first
    let mut blocked: HashSet<usize> = HashSet::new();
    // entries skipped because they were already marked started in an earlier run of this sign-in session
    let mut already_started: HashSet<usize> = HashSet::new();
    // entries that were started, waited for, and ended: only those may have a "delete after" done
    let mut ended: HashSet<usize> = HashSet::new();
    // keys written by THIS run, kept separate from records loaded at start so fresh writes are never mistaken for crash recovery
    let mut written_this_run: HashSet<String> = HashSet::new();
    // RunOnce entries deleted during this very run: always launched, never skipped because another copy runs already
    let mut deleted_this_run: HashSet<usize> = HashSet::new();
    let pacer = RefCell::new(pacer);
    let mut push = |entry: Option<usize>, outcome: Outcome| report.records.push(Record { entry, outcome });
    let mut stopped = false;
    // The step that follows is the second half of a pair (the delete of a RunOnce value just done and the launch it was done for, or
    // the launch that ended and the delete after it): a stop request waits until the pair is complete.
    let mut owed = false;
    for step in &plan.steps {
        if !owed && pacer.borrow_mut().stop_requested() {
            stopped = true;
            break;
        }
        owed = false;
        match *step {
            Step::WaitShellReady { limit_ms } => {
                let ready = pacer.borrow_mut().wait_shell_ready(limit_ms);
                push(None, Outcome::ShellReady(ready));
            }
            Step::Wait { ms } => pacer.borrow_mut().wait(ms),
            Step::Skip { entry, reason } => push(Some(entry), Outcome::Skipped(reason)),
            Step::DeleteRunOnce { entry, when } => {
                let Some(e) = entries.get(entry) else {
                    push(Some(entry), Outcome::BadIndex);
                    continue;
                };
                if already_started.contains(&entry) {
                    continue;
                }
                let key = entry_session_key(e);
                let prev = if written_this_run.contains(&key) {
                    None
                } else {
                    marker.as_ref().and_then(|m| m.entry_state(&key))
                };
                if when == DeleteWhen::BeforeLaunch {
                    if matches!(prev, Some(EntryState::Started)) {
                        already_started.insert(entry);
                        continue;
                    }
                    // Save the original command BEFORE deleting the RunOnce value so a crash between delete and launch still starts it.
                    if prev.is_none()
                        && let Some(m) = marker.as_deref_mut()
                    {
                        m.set_entry_state(
                            &key,
                            EntryState::AboutToStart {
                                deleted_before_launch: true,
                                command: Some(e.command.clone()),
                                source: Some(e.source),
                                name: Some(e.name.clone()),
                                program: Some(e.program.clone()),
                                args: Some(e.args.clone()),
                                found: e.presence != super::model::Presence::Missing,
                            },
                        );
                        written_this_run.insert(key.clone());
                    }
                    match store.delete(e.source, &e.name) {
                        Ok(()) => {
                            deleted_this_run.insert(entry);
                            push(Some(entry), Outcome::Deleted(when));
                            owed = true;
                        }
                        Err(why) => {
                            // A failed delete before launch always blocks the launch, including for recovered records.
                            blocked.insert(entry);
                            if let Some(m) = marker.as_deref_mut() {
                                m.set_entry_state(&key, EntryState::Started);
                                written_this_run.insert(key);
                            }
                            push(Some(entry), Outcome::DeleteFailed(when, why));
                        }
                    }
                } else {
                    // DeleteWhen::AfterRun (`!`): only after it ran to its end in this run or in a prior run of the same sign-in.
                    let pending_from_restart = matches!(prev, Some(EntryState::EndedPendingDelete { .. }));
                    if !ended.contains(&entry) && !pending_from_restart {
                        continue;
                    }
                    let expected = match prev {
                        Some(EntryState::EndedPendingDelete { command }) => command,
                        _ => e.command.clone(),
                    };
                    let res = if pending_from_restart {
                        store.delete_if_matches(e.source, &e.name, &expected)
                    } else {
                        store.delete(e.source, &e.name).map(|()| true)
                    };
                    match res {
                        Ok(true) => {
                            if let Some(m) = marker.as_deref_mut() {
                                m.set_entry_state(&key, EntryState::Started);
                                written_this_run.insert(key);
                            }
                            push(Some(entry), Outcome::Deleted(when));
                        }
                        Ok(false) => {
                            // Value was already deleted or replaced with a different command: stop trying to delete it.
                            if let Some(m) = marker.as_deref_mut() {
                                m.set_entry_state(&key, EntryState::Started);
                                written_this_run.insert(key);
                            }
                        }
                        Err(why) => {
                            push(Some(entry), Outcome::DeleteFailed(when, why));
                        }
                    }
                }
            }
            Step::Launch { entry, wait_exit_ms, recheck_running, .. } => {
                let Some(e) = entries.get(entry) else {
                    push(Some(entry), Outcome::BadIndex);
                    continue;
                };
                if already_started.contains(&entry) {
                    push(Some(entry), Outcome::Skipped(SkipReason::AlreadyStartedInSession));
                    continue;
                }
                if blocked.contains(&entry) {
                    push(Some(entry), Outcome::NotLaunchedDeleteFailed);
                    continue;
                }
                let key = entry_session_key(e);
                let prev = if written_this_run.contains(&key) {
                    None
                } else {
                    marker.as_ref().and_then(|m| m.entry_state(&key))
                };
                match prev {
                    Some(EntryState::Started) => {
                        already_started.insert(entry);
                        push(Some(entry), Outcome::Skipped(SkipReason::AlreadyStartedInSession));
                        continue;
                    }
                    Some(EntryState::EndedPendingDelete { .. }) => {
                        // Ran to completion before a restart; let the following DeleteRunOnce(AfterRun) finish deleting it.
                        continue;
                    }
                    Some(EntryState::AboutToStart { .. }) => {
                        // Interrupted before launch returned: relaunch unless it is already running now. (A RunOnce value that was
                        // still there to be deleted in this run was never launched: another copy that runs is not its own.)
                        if !deleted_this_run.contains(&entry) && launcher.already_running(e) {
                            if let Some(m) = marker.as_deref_mut() {
                                m.set_entry_state(&key, EntryState::Started);
                                written_this_run.insert(key);
                            }
                            push(Some(entry), Outcome::Skipped(SkipReason::AlreadyRunning));
                            continue;
                        }
                    }
                    None => {
                        // A RunOnce job deleted in this very run is always launched, even if another copy is running.
                        if !deleted_this_run.contains(&entry) && recheck_running && launcher.already_running(e) {
                            push(Some(entry), Outcome::Skipped(SkipReason::AlreadyRunning));
                            continue;
                        }
                        if !deleted_this_run.contains(&entry)
                            && let Some(m) = marker.as_deref_mut()
                        {
                            let is_runonce = e.source.kind() == SourceKind::RunOnce;
                            m.set_entry_state(
                                &key,
                                EntryState::AboutToStart {
                                    deleted_before_launch: false,
                                    command: is_runonce.then(|| e.command.clone()),
                                    source: is_runonce.then_some(e.source),
                                    name: is_runonce.then(|| e.name.clone()),
                                    program: is_runonce.then(|| e.program.clone()),
                                    args: is_runonce.then(|| e.args.clone()),
                                    found: e.presence != super::model::Presence::Missing,
                                },
                            );
                            written_this_run.insert(key.clone());
                        }
                    }
                }
                let stop = || pacer.borrow_mut().stop_requested();
                match launcher.launch(&LaunchRequest { entry: e, wait_exit_ms, stop: &stop }) {
                    Ok(LaunchOutcome::Started) => {
                        if let Some(m) = marker.as_deref_mut() {
                            m.set_entry_state(&key, EntryState::Started);
                            written_this_run.insert(key);
                        }
                        push(Some(entry), Outcome::Launched);
                    }
                    Ok(LaunchOutcome::Exited(code)) => {
                        ended.insert(entry);
                        owed = true;
                        if let Some(m) = marker.as_deref_mut() {
                            let state = if e.runonce.is_some_and(|f| f.delete_after) {
                                EntryState::EndedPendingDelete { command: e.command.clone() }
                            } else {
                                EntryState::Started
                            };
                            m.set_entry_state(&key, state);
                            written_this_run.insert(key);
                        }
                        push(Some(entry), Outcome::LaunchedAndEnded(code));
                    }
                    Err(LaunchError::TimedOut) => {
                        if let Some(m) = marker.as_deref_mut() {
                            m.set_entry_state(&key, EntryState::Started);
                            written_this_run.insert(key);
                        }
                        push(Some(entry), Outcome::LaunchTimedOut);
                    }
                    Err(LaunchError::Interrupted) => {
                        if let Some(m) = marker.as_deref_mut() {
                            m.set_entry_state(&key, EntryState::Started);
                            written_this_run.insert(key);
                        }
                        push(Some(entry), Outcome::LaunchInterrupted);
                    }
                    Err(LaunchError::Failed(why)) => {
                        // Definite failure: record Started so it is not tried again in the same sign-in.
                        if let Some(m) = marker.as_deref_mut() {
                            m.set_entry_state(&key, EntryState::Started);
                            written_this_run.insert(key);
                        }
                        push(Some(entry), Outcome::LaunchFailed(why));
                    }
                }
            }
        }
    }
    report.stopped_early = stopped;
    report
}

#[cfg(test)]
mod tests {
    use super::super::model::{Presence, Running};
    use super::super::plan::{PlanOptions, build, test_entry};
    use super::*;
    use Source::*;

    #[derive(Default)]
    struct FakeLauncher {
        started: Vec<String>,
        fail: HashSet<String>,
        time_out: HashSet<String>,
        exits: bool,
        asked_to_wait: Vec<(String, Option<u32>)>,
        /// Names that "run now" when asked just before the launch.
        running_now: HashSet<String>,
        /// Names whose wait is cut short by a stop request (the launcher polls `req.stop`).
        waits_until_stopped: HashSet<String>,
        rechecked: Vec<String>,
    }

    impl Launcher for FakeLauncher {
        fn already_running(&mut self, entry: &StartupEntry) -> bool {
            self.rechecked.push(entry.name.clone());
            self.running_now.contains(&entry.name)
        }
        fn launch(&mut self, req: &LaunchRequest) -> Result<LaunchOutcome, LaunchError> {
            self.asked_to_wait.push((req.entry.name.clone(), req.wait_exit_ms));
            if self.fail.contains(&req.entry.name) {
                return Err(LaunchError::Failed("no".into()));
            }
            self.started.push(req.entry.name.clone());
            if self.waits_until_stopped.contains(&req.entry.name) {
                return if (req.stop)() { Err(LaunchError::Interrupted) } else { Err(LaunchError::TimedOut) };
            }
            if self.time_out.contains(&req.entry.name) {
                return Err(LaunchError::TimedOut);
            }
            Ok(if req.wait_exit_ms.is_some() && self.exits { LaunchOutcome::Exited(0) } else { LaunchOutcome::Started })
        }
    }

    #[derive(Default)]
    struct FakeStore {
        deleted: Vec<(Source, String)>,
        refuse: HashSet<String>,
        // what happened in what order, shared with the launcher through the test's own log
    }

    impl RunOnceStore for FakeStore {
        fn delete(&mut self, source: Source, name: &str) -> Result<(), String> {
            if self.refuse.contains(name) {
                return Err("access denied".into());
            }
            self.deleted.push((source, name.to_string()));
            Ok(())
        }
    }

    #[derive(Default)]
    struct FakePacer {
        waits: Vec<u32>,
        ready_asked: Vec<u32>,
        ready: bool,
        stop_after: Option<usize>,
        calls: usize,
    }

    impl Pacer for FakePacer {
        fn wait(&mut self, ms: u32) {
            self.waits.push(ms);
        }
        fn wait_shell_ready(&mut self, limit_ms: u32) -> bool {
            self.ready_asked.push(limit_ms);
            self.ready
        }
        fn stop_requested(&mut self) -> bool {
            self.calls += 1;
            self.stop_after.is_some_and(|n| self.calls > n)
        }
    }

    fn list() -> Vec<StartupEntry> {
        vec![
            test_entry(RunMachine, 1, "a", r"C:\a.exe", ""),
            test_entry(RunUser, 1, "off", r"C:\off.exe", ""),
            test_entry(RunUser, 2, "b", r"C:\b.exe", ""),
            test_entry(RunOnceUser, 1, "once", r"C:\once.exe", ""),
            test_entry(RunOnceUser, 2, "!after", r"C:\after.exe", ""),
        ]
    }

    #[test]
    fn a_run_starts_the_entries_in_order_waits_where_the_plan_says_and_deletes_runonce_values() {
        let mut l = list();
        l[1].approval = super::super::model::Approval::Disabled { since: None };
        let plan = build(&l, &PlanOptions::default());
        let (mut launcher, mut store, mut pacer) = (FakeLauncher { exits: true, ..Default::default() }, FakeStore::default(), FakePacer { ready: true, ..Default::default() });
        let report = run_all(&l, &plan, &mut launcher, &mut store, &mut pacer);
        assert_eq!(launcher.started, vec!["a", "b", "once", "!after"]);
        assert_eq!(store.deleted, vec![(RunOnceUser, "once".to_string()), (RunOnceUser, "!after".to_string())], "the stored names, prefixes and all");
        assert_eq!(pacer.ready_asked, vec![30_000]);
        assert_eq!(pacer.waits, vec![2_000, 500, 500, 500]);
        assert_eq!(launcher.asked_to_wait.iter().find(|(n, _)| n == "!after").unwrap().1, Some(60_000));
        assert_eq!(launcher.asked_to_wait.iter().find(|(n, _)| n == "a").unwrap().1, None);
        assert_eq!(report.launched(), 4);
        assert_eq!(report.failed(), 0);
        assert!(!report.stopped_early);
        assert!(report.records.iter().any(|r| r.entry == Some(1) && r.outcome == Outcome::Skipped(SkipReason::Disabled)));
    }

    #[test]
    fn the_order_of_delete_and_launch_is_the_plans() {
        // one log for all three fakes
        use std::cell::RefCell;
        use std::rc::Rc;
        let log: Rc<RefCell<Vec<String>>> = Rc::default();
        struct L(Rc<RefCell<Vec<String>>>);
        struct S(Rc<RefCell<Vec<String>>>);
        impl Launcher for L {
            fn launch(&mut self, req: &LaunchRequest) -> Result<LaunchOutcome, LaunchError> {
                self.0.borrow_mut().push(format!("launch {}", req.entry.name));
                Ok(if req.wait_exit_ms.is_some() { LaunchOutcome::Exited(3) } else { LaunchOutcome::Started })
            }
        }
        impl RunOnceStore for S {
            fn delete(&mut self, _: Source, name: &str) -> Result<(), String> {
                self.0.borrow_mut().push(format!("delete {name}"));
                Ok(())
            }
        }
        let l = vec![test_entry(RunOnceUser, 1, "once", r"C:\o.exe", ""), test_entry(RunOnceUser, 2, "!late", r"C:\l.exe", "")];
        let plan = build(&l, &PlanOptions::default());
        run_all(&l, &plan, &mut L(log.clone()), &mut S(log.clone()), &mut FakePacer { ready: true, ..Default::default() });
        assert_eq!(*log.borrow(), vec!["delete once", "launch once", "launch !late", "delete !late"]);
    }

    #[test]
    fn a_runonce_value_that_cannot_be_deleted_first_is_not_started() {
        let l = vec![test_entry(RunOnceUser, 1, "once", r"C:\o.exe", ""), test_entry(RunUser, 1, "b", r"C:\b.exe", "")];
        let plan = build(&l, &PlanOptions::default());
        let mut store = FakeStore { refuse: ["once".to_string()].into(), ..Default::default() };
        let mut launcher = FakeLauncher::default();
        let report = run_all(&l, &plan, &mut launcher, &mut store, &mut FakePacer { ready: true, ..Default::default() });
        assert_eq!(launcher.started, vec!["b"]);
        assert!(report.records.iter().any(|r| r.entry == Some(0) && r.outcome == Outcome::NotLaunchedDeleteFailed));
        assert!(report.records.iter().any(|r| matches!(r.outcome, Outcome::DeleteFailed(DeleteWhen::BeforeLaunch, _))));
        assert_eq!(report.failed(), 1);
    }

    #[test]
    fn a_delete_after_is_done_only_when_the_command_ran_to_its_end() {
        let l = vec![test_entry(RunOnceUser, 1, "!timeout", r"C:\t.exe", ""), test_entry(RunOnceUser, 2, "!fail", r"C:\f.exe", ""), test_entry(RunOnceUser, 3, "!ok", r"C:\k.exe", "")];
        let plan = build(&l, &PlanOptions::default());
        let mut launcher = FakeLauncher { exits: true, time_out: ["!timeout".to_string()].into(), fail: ["!fail".to_string()].into(), ..Default::default() };
        let mut store = FakeStore::default();
        let report = run_all(&l, &plan, &mut launcher, &mut store, &mut FakePacer { ready: true, ..Default::default() });
        assert_eq!(store.deleted, vec![(RunOnceUser, "!ok".to_string())], "the others stay for the next sign-in");
        assert!(report.records.iter().any(|r| r.outcome == Outcome::LaunchTimedOut));
        assert!(report.records.iter().any(|r| matches!(r.outcome, Outcome::LaunchFailed(_))));
        assert_eq!(report.failed(), 2);
    }

    #[test]
    fn a_launch_that_fails_does_not_stop_the_run() {
        let l = vec![test_entry(RunUser, 1, "a", r"C:\a.exe", ""), test_entry(RunUser, 2, "b", r"C:\b.exe", "")];
        let plan = build(&l, &PlanOptions::default());
        let mut launcher = FakeLauncher { fail: ["a".to_string()].into(), ..Default::default() };
        let report = run_all(&l, &plan, &mut launcher, &mut FakeStore::default(), &mut FakePacer { ready: true, ..Default::default() });
        assert_eq!(launcher.started, vec!["b"]);
        assert_eq!((report.launched(), report.failed()), (1, 1));
    }

    #[test]
    fn a_shell_that_is_not_ready_in_time_is_logged_and_the_run_goes_on() {
        let l = vec![test_entry(RunUser, 1, "a", r"C:\a.exe", "")];
        let plan = build(&l, &PlanOptions::default());
        let mut launcher = FakeLauncher::default();
        let report = run_all(&l, &plan, &mut launcher, &mut FakeStore::default(), &mut FakePacer { ready: false, ..Default::default() });
        assert_eq!(launcher.started, vec!["a"]);
        assert!(report.records.iter().any(|r| r.outcome == Outcome::ShellReady(false)));
        let lines = report.log_lines(&l);
        assert!(lines.iter().any(|x| x == "-: shell not ready in time, going on"), "{lines:?}");
        assert!(lines.iter().any(|x| x == "HKCU Run #1 a: launched"), "{lines:?}");
    }

    #[test]
    fn a_stop_request_ends_the_run_between_steps() {
        let l = vec![test_entry(RunUser, 1, "a", r"C:\a.exe", ""), test_entry(RunUser, 2, "b", r"C:\b.exe", ""), test_entry(RunUser, 3, "c", r"C:\c.exe", "")];
        let plan = build(&l, &PlanOptions::default());
        // the steps: wait for the shell, settle, a, wait, b, wait, c: stop after the fourth
        let mut pacer = FakePacer { ready: true, stop_after: Some(4), ..Default::default() };
        let mut launcher = FakeLauncher::default();
        let report = run_all(&l, &plan, &mut launcher, &mut FakeStore::default(), &mut pacer);
        assert_eq!(launcher.started, vec!["a"]);
        assert!(report.stopped_early);
    }

    #[test]
    fn a_stop_request_between_the_delete_of_a_runonce_value_and_its_launch_does_not_lose_the_job() {
        // the steps: wait for the shell, settle, delete, launch. The fake pacer says stop from its fourth question on, which is the
        // one asked just before the launch.
        let l = vec![test_entry(RunOnceUser, 1, "once", r"C:\o.exe", "")];
        let plan = build(&l, &PlanOptions::default());
        let mut pacer = FakePacer { ready: true, stop_after: Some(3), ..Default::default() };
        let (mut launcher, mut store) = (FakeLauncher::default(), FakeStore::default());
        run_all(&l, &plan, &mut launcher, &mut store, &mut pacer);
        assert_eq!(store.deleted, vec![(RunOnceUser, "once".to_string())]);
        assert_eq!(launcher.started, vec!["once"], "a value that was deleted is started: it will not be there at the next sign-in");
    }

    #[test]
    fn a_stop_request_between_a_launch_that_ended_and_its_delete_after_still_deletes() {
        // wait for the shell, settle, launch, delete-after: stop from the fourth question on, which is the one before the delete
        let l = vec![test_entry(RunOnceUser, 1, "!job", r"C:\j.exe", "")];
        let plan = build(&l, &PlanOptions::default());
        let mut pacer = FakePacer { ready: true, stop_after: Some(3), ..Default::default() };
        let (mut launcher, mut store) = (FakeLauncher { exits: true, ..Default::default() }, FakeStore::default());
        run_all(&l, &plan, &mut launcher, &mut store, &mut pacer);
        assert_eq!(launcher.started, vec!["!job"]);
        assert_eq!(store.deleted, vec![(RunOnceUser, "!job".to_string())], "the job ran to its end, so its value goes");
    }

    #[test]
    fn a_stop_request_after_a_pair_ends_the_run() {
        let l = vec![test_entry(RunOnceUser, 1, "once", r"C:\o.exe", ""), test_entry(RunUser, 1, "b", r"C:\b.exe", "")];
        let plan = build(&l, &PlanOptions::default());
        // steps: wait shell, settle, delete, launch once, (wait 500), launch b ... stop from the fourth question on
        let mut pacer = FakePacer { ready: true, stop_after: Some(3), ..Default::default() };
        let mut launcher = FakeLauncher::default();
        let report = run_all(&l, &plan, &mut launcher, &mut FakeStore::default(), &mut pacer);
        assert_eq!(launcher.started, vec!["once"], "the pair is finished, nothing after it starts");
        assert!(report.stopped_early);
    }

    #[test]
    fn a_wait_for_a_bang_job_ends_when_the_host_asks_to_stop_and_the_value_stays() {
        let l = vec![test_entry(RunOnceUser, 1, "!hung", r"C:\h.exe", ""), test_entry(RunOnceUser, 2, "!hung2", r"C:\h2.exe", "")];
        let plan = build(&l, &PlanOptions::default());
        // steps: wait shell, settle, launch hung (asks stop while waiting: the 4th question), ...
        let mut pacer = FakePacer { ready: true, stop_after: Some(3), ..Default::default() };
        let mut launcher = FakeLauncher { waits_until_stopped: ["!hung".to_string(), "!hung2".to_string()].into(), ..Default::default() };
        let mut store = FakeStore::default();
        let report = run_all(&l, &plan, &mut launcher, &mut store, &mut pacer);
        assert!(report.records.iter().any(|r| r.outcome == Outcome::LaunchInterrupted));
        assert!(store.deleted.is_empty(), "a job that did not end keeps its value");
        assert_eq!(launcher.started, vec!["!hung"], "and the next job does not start");
        assert!(report.stopped_early);
        assert_eq!(report.failed(), 0, "a stop is not a failure");
        assert!(report.log_lines(&l).iter().any(|x| x.ends_with("launched, the wait for its end was stopped")));
    }

    #[test]
    fn an_entry_that_runs_by_the_time_its_turn_comes_is_skipped_and_one_that_was_known_to_run_is_not_asked_about() {
        let l = vec![test_entry(RunUser, 1, "late", r"C:\late.exe", ""), test_entry(RunUser, 2, "calm", r"C:\calm.exe", ""), test_entry(RunOnceUser, 1, "job", r"C:\job.exe", "")];
        let plan = build(&l, &PlanOptions::default());
        let mut launcher = FakeLauncher { running_now: ["late".to_string(), "job".to_string()].into(), ..Default::default() };
        let report = run_all(&l, &plan, &mut launcher, &mut FakeStore::default(), &mut FakePacer { ready: true, ..Default::default() });
        assert_eq!(launcher.rechecked, vec!["late", "calm"], "a RunOnce job is not a program that should stay up: not asked");
        assert!(report.records.iter().any(|r| r.entry == Some(0) && r.outcome == Outcome::Skipped(SkipReason::AlreadyRunning)));
        assert_eq!(launcher.started, vec!["calm", "job"]);
        // with skip_running off, nothing is asked
        let plan = build(&l, &PlanOptions { skip_running: false, ..Default::default() });
        let mut launcher = FakeLauncher { running_now: ["late".to_string()].into(), ..Default::default() };
        run_all(&l, &plan, &mut launcher, &mut FakeStore::default(), &mut FakePacer { ready: true, ..Default::default() });
        assert!(launcher.rechecked.is_empty());
        assert_eq!(launcher.started.len(), 3);
    }

    #[derive(Default)]
    struct FakeMarker {
        ran: bool,
        marks: usize,
    }

    impl SessionMarker for FakeMarker {
        fn already_ran(&self) -> bool {
            self.ran
        }
        fn mark_ran(&mut self) {
            self.ran = true;
            self.marks += 1;
        }
    }

    #[test]
    fn a_second_run_in_the_same_sign_in_starts_nothing() {
        let l = vec![test_entry(RunUser, 1, "a", r"C:\a.exe", ""), test_entry(RunOnceUser, 1, "once", r"C:\o.exe", "")];
        let plan = build(&l, &PlanOptions::default());
        let mut marker = FakeMarker::default();
        let mut launcher = FakeLauncher::default();
        let mut store = FakeStore::default();
        let first = run_session(&l, &plan, &mut launcher, &mut store, &mut FakePacer { ready: true, ..Default::default() }, &mut marker);
        assert_eq!(first.unwrap().launched(), 2);
        assert_eq!(marker.marks, 1);
        // the host crashed and was restarted: the program the user closed is NOT started again
        let again = run_session(&l, &plan, &mut launcher, &mut store, &mut FakePacer { ready: true, ..Default::default() }, &mut marker);
        assert!(again.is_none());
        assert_eq!(launcher.started, vec!["a", "once"]);
        assert_eq!(store.deleted.len(), 1, "and nothing is deleted a second time");
    }

    #[test]
    fn a_run_that_was_stopped_is_not_marked_as_done() {
        let l = vec![test_entry(RunUser, 1, "a", r"C:\a.exe", ""), test_entry(RunUser, 2, "b", r"C:\b.exe", "")];
        let plan = build(&l, &PlanOptions::default());
        let mut marker = FakeMarker::default();
        let mut launcher = FakeLauncher::default();
        let stopped = run_session(&l, &plan, &mut launcher, &mut FakeStore::default(), &mut FakePacer { ready: true, stop_after: Some(3), ..Default::default() }, &mut marker);
        assert!(stopped.unwrap().stopped_early);
        assert!(!marker.ran);
        // the next run starts the rest; the first entry, now running, is left alone by the plan's own check
        let mut again = l.clone();
        again[0].running = Running::Yes;
        let plan = build(&again, &PlanOptions::default());
        let mut launcher = FakeLauncher::default();
        let report = run_session(&again, &plan, &mut launcher, &mut FakeStore::default(), &mut FakePacer { ready: true, ..Default::default() }, &mut marker).unwrap();
        assert_eq!(launcher.started, vec!["b"]);
        assert!(!report.stopped_early && marker.ran);
    }

    #[test]
    fn a_host_restart_mid_run_neither_skips_nor_repeats_any_entry() {
        use std::collections::HashMap;
        #[derive(Default)]
        struct EntryMarker {
            done: bool,
            states: HashMap<String, EntryState>,
        }
        impl SessionMarker for EntryMarker {
            fn already_ran(&self) -> bool { self.done }
            fn mark_ran(&mut self) { self.done = true; }
            fn entry_state(&self, key: &str) -> Option<EntryState> { self.states.get(key).cloned() }
            fn set_entry_state(&mut self, key: &str, state: EntryState) {
                self.states.insert(key.to_string(), state);
            }
            fn pending_deleted_runonce(&self) -> Vec<(String, EntryState)> {
                self.states
                    .iter()
                    .filter(|(_, s)| matches!(s, EntryState::AboutToStart { deleted_before_launch: true, command: Some(_), .. }))
                    .map(|(k, s)| (k.clone(), s.clone()))
                    .collect()
            }
            fn has_pending_delete(&self) -> bool {
                self.states.values().any(|s| matches!(s, EntryState::EndedPendingDelete { .. }))
            }
        }
        let l = vec![
            test_entry(RunUser, 1, "first", r"C:\a.exe", ""),
            test_entry(RunUser, 2, "second", r"C:\b.exe", ""),
            test_entry(RunOnceUser, 1, "once", r"C:\c.exe", ""),
        ];
        let plan = build(&l, &PlanOptions::default());
        let mut marker = EntryMarker::default();
        let mut launcher = FakeLauncher::default();
        let mut store = FakeStore::default();
        // Run 1 stops after `first` finishes.
        let r1 = run_session(&l, &plan, &mut launcher, &mut store, &mut FakePacer { ready: true, stop_after: Some(3), ..Default::default() }, &mut marker).unwrap();
        assert!(r1.stopped_early && !marker.done);
        assert_eq!(launcher.started, vec!["first"]);
        assert_eq!(marker.entry_state(&entry_session_key(&l[0])), Some(EntryState::Started));
        assert_eq!(marker.entry_state(&entry_session_key(&l[1])), None);
        // Run 2 (after restart) skips `first`, launches `second` and `once`, and marks session done.
        let mut launcher2 = FakeLauncher::default();
        let r2 = run_session(&l, &plan, &mut launcher2, &mut store, &mut FakePacer { ready: true, ..Default::default() }, &mut marker).unwrap();
        assert!(!r2.stopped_early && marker.done);
        assert_eq!(launcher2.started, vec!["second", "once"]);
        assert!(r2.records.iter().any(|r| r.entry == Some(0) && r.outcome == Outcome::Skipped(SkipReason::AlreadyStartedInSession)));

        // S1: RunOnce deleted in this very run is ALWAYS launched even when another copy of the program is running.
        let mut m_s1 = EntryMarker::default();
        let s1_once = vec![test_entry(RunOnceUser, 1, "once", r"C:\c.exe", "")];
        let mut l_s1 = FakeLauncher { running_now: ["once".into()].into(), ..Default::default() };
        let mut st_s1 = FakeStore::default();
        let r_s1 = run_session(&s1_once, &build(&s1_once, &PlanOptions::default()), &mut l_s1, &mut st_s1, &mut FakePacer { ready: true, ..Default::default() }, &mut m_s1).unwrap();
        assert_eq!(st_s1.deleted, vec![(RunOnceUser, "once".into())]);
        assert_eq!(l_s1.started, vec!["once"], "a RunOnce deleted in this run must not be skipped as already running");
        assert!(r_s1.records.iter().any(|r| r.outcome == Outcome::Launched));

        // Border test: crash while `AboutToStart` — relaunched if not running, skipped if running.
        let mut m_about = EntryMarker::default();
        m_about.set_entry_state(&entry_session_key(&l[0]), EntryState::AboutToStart { deleted_before_launch: false, command: None, source: None, name: None, program: None, args: None, found: true });
        let mut l_not_running = FakeLauncher::default();
        let _ = run_session(&l[..1], &build(&l[..1], &PlanOptions::default()), &mut l_not_running, &mut FakeStore::default(), &mut FakePacer { ready: true, ..Default::default() }, &mut m_about).unwrap();
        assert_eq!(l_not_running.started, vec!["first"], "AboutToStart must relaunch when not running");
        assert_eq!(m_about.entry_state(&entry_session_key(&l[0])), Some(EntryState::Started));

        let mut m_about_run = EntryMarker::default();
        m_about_run.set_entry_state(&entry_session_key(&l[0]), EntryState::AboutToStart { deleted_before_launch: false, command: None, source: None, name: None, program: None, args: None, found: true });
        let mut l_running = FakeLauncher { running_now: ["first".into()].into(), ..Default::default() };
        let r_skip = run_session(&l[..1], &build(&l[..1], &PlanOptions::default()), &mut l_running, &mut FakeStore::default(), &mut FakePacer { ready: true, ..Default::default() }, &mut m_about_run).unwrap();
        assert!(l_running.started.is_empty(), "AboutToStart must skip when already running");
        assert!(r_skip.records.iter().any(|r| r.outcome == Outcome::Skipped(SkipReason::AlreadyRunning)));
        assert_eq!(m_about_run.entry_state(&entry_session_key(&l[0])), Some(EntryState::Started));

        // A crash between the record and the deletion: the value is still there, so the job never ran; another copy running is not it.
        let mut m_once = EntryMarker::default();
        m_once.set_entry_state(&entry_session_key(&s1_once[0]), EntryState::AboutToStart { deleted_before_launch: true, command: Some(s1_once[0].command.clone()), source: Some(RunOnceUser), name: Some("once".into()), program: None, args: None, found: true });
        let mut l_once = FakeLauncher { running_now: ["once".into()].into(), ..Default::default() };
        let _ = run_session(&s1_once, &build(&s1_once, &PlanOptions::default()), &mut l_once, &mut FakeStore::default(), &mut FakePacer { ready: true, ..Default::default() }, &mut m_once).unwrap();
        assert_eq!(l_once.started, vec!["once"], "a RunOnce whose value was still there must be launched");

        // Border test: definite failure records `Started` and is not retried on restart.
        let mut m_fail = EntryMarker::default();
        let mut l_fail = FakeLauncher { fail: ["first".into()].into(), ..Default::default() };
        let _ = run_session(&l[..1], &build(&l[..1], &PlanOptions::default()), &mut l_fail, &mut FakeStore::default(), &mut FakePacer { ready: true, ..Default::default() }, &mut m_fail).unwrap();
        assert_eq!(m_fail.entry_state(&entry_session_key(&l[0])), Some(EntryState::Started));
        m_fail.done = false;
        let mut l_retry = FakeLauncher::default();
        let _ = run_session(&l[..1], &build(&l[..1], &PlanOptions::default()), &mut l_retry, &mut FakeStore::default(), &mut FakePacer { ready: true, ..Default::default() }, &mut m_fail).unwrap();
        assert!(l_retry.started.is_empty(), "definite failure must not be retried");

        // S2 case 1: RunOnce without `!` (`deleted_before_launch: true`) deleted before crash is recovered when not running.
        let mut m_once = EntryMarker::default();
        let once_entry = test_entry(RunOnceUser, 1, "gone", r"C:\gone.exe", "");
        let once_key = entry_session_key(&once_entry);
        m_once.set_entry_state(
            &once_key,
            EntryState::AboutToStart {
                deleted_before_launch: true,
                command: Some(once_entry.command.clone()),
                source: Some(once_entry.source),
                name: Some(once_entry.name.clone()),
                program: Some(once_entry.program.clone()),
                args: Some(once_entry.args.clone()),
                found: true,
            },
        );
        let mut l_rec = FakeLauncher::default();
        let _ = run_session(&[], &build(&[], &PlanOptions::default()), &mut l_rec, &mut FakeStore::default(), &mut FakePacer { ready: true, ..Default::default() }, &mut m_once).unwrap();
        assert_eq!(l_rec.started, vec!["gone"], "deleted RunOnce must be recovered from session marker");
        assert_eq!(l_rec.rechecked, vec!["gone"], "recovered RunOnce must check already_running");
        assert_eq!(m_once.entry_state(&once_key), Some(EntryState::Started));

        // S2 case 2: recovered RunOnce is skipped when already running (with Presence::Found preserved).
        let mut m_once_run = EntryMarker::default();
        m_once_run.set_entry_state(
            &once_key,
            EntryState::AboutToStart {
                deleted_before_launch: true,
                command: Some(once_entry.command.clone()),
                source: Some(once_entry.source),
                name: Some(once_entry.name.clone()),
                program: Some(once_entry.program.clone()),
                args: Some(once_entry.args.clone()),
                found: true,
            },
        );
        let mut l_rec_run = FakeLauncher { running_now: ["gone".into()].into(), ..Default::default() };
        let r_rec_run = run_session(&[], &build(&[], &PlanOptions::default()), &mut l_rec_run, &mut FakeStore::default(), &mut FakePacer { ready: true, ..Default::default() }, &mut m_once_run).unwrap();
        assert!(l_rec_run.started.is_empty(), "recovered RunOnce must not launch when already running");
        assert!(r_rec_run.records.iter().any(|r| r.outcome == Outcome::Skipped(SkipReason::AlreadyRunning)));
        assert_eq!(m_once_run.entry_state(&once_key), Some(EntryState::Started));

        // S2 case 3: `!` RunOnce (`deleted_before_launch: false`) absent from registry is NOT launched from saved command.
        let mut m_bang_gone = EntryMarker::default();
        let bang_gone = test_entry(RunOnceUser, 1, "!gone", r"C:\bgone.exe", "");
        let bang_gone_key = entry_session_key(&bang_gone);
        m_bang_gone.set_entry_state(
            &bang_gone_key,
            EntryState::AboutToStart {
                deleted_before_launch: false,
                command: Some(bang_gone.command.clone()),
                source: Some(bang_gone.source),
                name: Some(bang_gone.name.clone()),
                program: Some(bang_gone.program.clone()),
                args: Some(bang_gone.args.clone()),
                found: true,
            },
        );
        let mut l_bang_gone = FakeLauncher::default();
        let _ = run_session(&[], &build(&[], &PlanOptions::default()), &mut l_bang_gone, &mut FakeStore::default(), &mut FakePacer { ready: true, ..Default::default() }, &mut m_bang_gone).unwrap();
        assert!(l_bang_gone.started.is_empty(), "bang job absent from registry must never launch from saved command");

        // S2 case 4: failed delete before launch blocks the launch for a recovered record too.
        let mut m_del_fail = EntryMarker::default();
        let rec_entry = test_entry(RunOnceUser, 1, "stillthere", r"C:\st.exe", "");
        let rec_key = entry_session_key(&rec_entry);
        m_del_fail.set_entry_state(
            &rec_key,
            EntryState::AboutToStart {
                deleted_before_launch: true,
                command: Some(rec_entry.command.clone()),
                source: Some(rec_entry.source),
                name: Some(rec_entry.name.clone()),
                program: Some(rec_entry.program.clone()),
                args: Some(rec_entry.args.clone()),
                found: true,
            },
        );
        let mut st_refuse = FakeStore { refuse: ["stillthere".into()].into(), ..Default::default() };
        let mut l_refuse = FakeLauncher::default();
        let r_refuse = run_session(&[rec_entry.clone()], &build(&[rec_entry], &PlanOptions::default()), &mut l_refuse, &mut st_refuse, &mut FakePacer { ready: true, ..Default::default() }, &mut m_del_fail).unwrap();
        assert!(l_refuse.started.is_empty(), "failed delete before launch must block recovered record too");
        assert!(r_refuse.records.iter().any(|r| r.outcome == Outcome::NotLaunchedDeleteFailed));
        assert_eq!(m_del_fail.entry_state(&rec_key), Some(EntryState::Started));

        // S3: RunOnce with `!` recorded `EndedPendingDelete` finishes deleting on restart even if `done` was set,
        // and does not mark `done` if delete fails.
        struct MatchStore {
            current: String,
            deleted: Vec<String>,
            fail: bool,
        }
        impl RunOnceStore for MatchStore {
            fn delete(&mut self, _: Source, name: &str) -> Result<(), String> {
                if self.fail { return Err("denied".into()); }
                self.deleted.push(name.to_string());
                Ok(())
            }
            fn delete_if_matches(&mut self, _: Source, name: &str, expected: &str) -> Result<bool, String> {
                if self.fail { return Err("denied".into()); }
                if self.current == expected {
                    self.deleted.push(name.to_string());
                    Ok(true)
                } else {
                    Ok(false)
                }
            }
        }
        let bang = test_entry(RunOnceUser, 1, "!job", r"C:\job.exe", "");
        let bang_key = entry_session_key(&bang);
        let mut m_bang = EntryMarker { done: true, ..Default::default() };
        m_bang.set_entry_state(&bang_key, EntryState::EndedPendingDelete { command: bang.command.clone() });
        let mut s_match = MatchStore { current: bang.command.clone(), deleted: vec![], fail: false };
        let mut l_bang = FakeLauncher::default();
        let _ = run_session(&[bang.clone()], &build(&[bang.clone()], &PlanOptions::default()), &mut l_bang, &mut s_match, &mut FakePacer { ready: true, ..Default::default() }, &mut m_bang).unwrap();
        assert!(l_bang.started.is_empty(), "EndedPendingDelete must not relaunch");
        assert_eq!(s_match.deleted, vec!["!job"]);
        assert_eq!(m_bang.entry_state(&bang_key), Some(EntryState::Started));

        let mut m_bang_fail = EntryMarker::default();
        m_bang_fail.set_entry_state(&bang_key, EntryState::EndedPendingDelete { command: bang.command.clone() });
        let mut s_fail = MatchStore { current: bang.command.clone(), deleted: vec![], fail: true };
        let _ = run_session(&[bang.clone()], &build(&[bang.clone()], &PlanOptions::default()), &mut FakeLauncher::default(), &mut s_fail, &mut FakePacer { ready: true, ..Default::default() }, &mut m_bang_fail).unwrap();
        assert!(!m_bang_fail.done, "must not mark session DONE while pending delete failed");

        let mut m_diff = EntryMarker::default();
        m_diff.set_entry_state(&bang_key, EntryState::EndedPendingDelete { command: r"C:\old.exe".into() });
        let mut s_diff = MatchStore { current: bang.command.clone(), deleted: vec![], fail: false };
        let mut l_diff = FakeLauncher::default();
        let _ = run_session(&[bang.clone()], &build(&[bang], &PlanOptions::default()), &mut l_diff, &mut s_diff, &mut FakePacer { ready: true, ..Default::default() }, &mut m_diff).unwrap();
        assert!(s_diff.deleted.is_empty(), "changed command must not be deleted");
        assert_eq!(m_diff.entry_state(&bang_key), Some(EntryState::Started));

        // Lossless entry key distinguishes entries that differ only in command or control characters.
        let mut e1 = test_entry(RunUser, 1, "a:b", r"C:\x.exe", "");
        e1.command = "one".into();
        let mut e2 = test_entry(RunUser, 1, "a:b", r"C:\x.exe", "");
        e2.command = "two".into();
        assert_ne!(entry_session_key(&e1), entry_session_key(&e2));
        assert!(!entry_session_key(&e1).contains('\n'));
    }

    #[test]
    fn log_lines_hold_one_line_per_record_whatever_a_value_name_holds() {
        let l = vec![test_entry(RunUser, 1, "bad\nname\u{7}", r"C:\a.exe", "")];
        let plan = build(&l, &PlanOptions::default());
        let report = run_all(&l, &plan, &mut FakeLauncher::default(), &mut FakeStore::default(), &mut FakePacer { ready: true, ..Default::default() });
        let lines = report.log_lines(&l);
        assert!(lines.iter().all(|x| !x.contains(['\n', '\u{7}', '\0'])), "{lines:?}");
        assert!(lines.iter().any(|x| x == "HKCU Run #1 bad?name?: launched"), "{lines:?}");
    }

    #[test]
    fn a_plan_with_an_index_outside_the_list_is_survived() {
        let plan = Plan {
            steps: vec![
                Step::Launch { entry: 7, critical: false, wait_exit_ms: None, recheck_running: false },
                Step::DeleteRunOnce { entry: 7, when: DeleteWhen::BeforeLaunch },
                Step::Skip { entry: 7, reason: SkipReason::Disabled },
            ],
        };
        let report = run_all(&[], &plan, &mut FakeLauncher::default(), &mut FakeStore::default(), &mut FakePacer::default());
        assert_eq!(report.records.iter().filter(|r| r.outcome == Outcome::BadIndex).count(), 2);
        assert!(report.log_lines(&[]).iter().all(|l| l.starts_with("-: ")));
    }

    #[test]
    fn nothing_that_is_skipped_reaches_the_launcher_or_the_store() {
        let mut l = list();
        for e in &mut l {
            e.presence = Presence::Missing;
            e.running = Running::Yes;
        }
        let plan = build(&l, &PlanOptions::default());
        let (mut launcher, mut store) = (FakeLauncher::default(), FakeStore::default());
        let report = run_all(&l, &plan, &mut launcher, &mut store, &mut FakePacer::default());
        assert!(launcher.started.is_empty() && launcher.asked_to_wait.is_empty());
        assert!(store.deleted.is_empty());
        assert_eq!(report.launched(), 0);
    }
}
