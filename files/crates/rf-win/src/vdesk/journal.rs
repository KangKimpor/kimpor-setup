//! Thin re-export of `rf_shellguard::vdesk_journal` so the shell host and guard share ONE
//! implementation of `vdesk.json` (format, atomic write with `sync_all`, and recovery).

pub use rf_shellguard::vdesk_journal::{
    FILE_NAME, HiddenEntry, Journal, LATE_HIDE_DELAY, LiveIdentity, MARKER_PROP, MAX_BYTES, RECOVER_BUDGET, Recovered,
    SavedDesktop, VERSION, load_hidden, matches, new_marker, parse_hidden, path_in, plan_show, recover, save_hidden,
};

pub fn saved_of(d: &super::model::Desktop) -> SavedDesktop {
    SavedDesktop { id: d.id, name: d.name.clone() }
}

pub fn desktop_of(d: SavedDesktop) -> super::model::Desktop {
    super::model::Desktop { id: d.id, name: d.name }
}
