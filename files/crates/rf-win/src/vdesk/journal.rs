//! Thin re-export of `rf_shellguard::vdesk_journal` so the shell host and guard share one
//! window-mark recovery implementation.

pub use rf_shellguard::vdesk_journal::{
    LATE_HIDE_DELAY, MARKER_PROP, MarkedWindow, QueuedRecovery, RECOVER_BUDGET, Recovered, RecoveryOps,
    finish_shows, finish_shows_with, list_marked, queue_shows, queue_shows_with, recover,
};
