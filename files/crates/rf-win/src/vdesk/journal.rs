//! Thin re-export of `rf_shellguard::vdesk_journal` so the shell host and guard share ONE
//! implementation of `vdesk.json` (format, strict load, quarantine, atomic `sync_all` write, and recovery).

pub use rf_shellguard::vdesk_journal::{
    FILE_NAME, HiddenEntry, IdentityCheck, Journal, JournalError, LATE_HIDE_DELAY, LiveIdentity, MARKER_PROP, MAX_BYTES,
    QueuedRecovery, RECOVER_BUDGET, Recovered, RecoveryOps, SavedDesktop, VERSION, check_identity, finish_shows,
    load_hidden, matches, new_marker, parse_hidden, path_in, plan_show, quarantine, queue_pass, queue_shows, recover,
    save_hidden, wait_pass,
};

pub fn saved_of(d: &super::model::Desktop) -> SavedDesktop {
    SavedDesktop { id: d.id, name: d.name.clone() }
}

pub fn desktop_of(d: SavedDesktop) -> super::model::Desktop {
    super::model::Desktop { id: d.id, name: d.name }
}
