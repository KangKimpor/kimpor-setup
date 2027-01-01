//! The Windows 11 look of the Dock: its measures and colours, and the one question the other files ask, [`win11`].
//!
//! While it is on, the look is fixed here. The saved `dock_*` settings of the floating islands are neither read for it nor changed by it
//! (docs/superpowers/specs/2027-01-01-two-looks-and-no-explorer-design.md).

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use crate::settings::{DockLook, Settings};

static WIN11: AtomicBool = AtomicBool::new(false);

/// Whether this Dock is drawn as Windows 11's taskbar.
pub(crate) fn win11() -> bool {
    WIN11.load(Relaxed)
}

/// Called by the Dock's process when it starts and when it reads the settings again.
pub(crate) fn follow(s: &Settings) {
    WIN11.store(s.kimpor_dock_look == DockLook::Windows11, Relaxed);
}
