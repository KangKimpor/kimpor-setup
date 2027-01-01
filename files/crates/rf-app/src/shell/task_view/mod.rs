//! Task View entry point. While Explorer owns the shell, presses Win+Tab for Windows' own Task View.
//! Without Explorer, returns `false` until the host's own Task View replaces this stub.

use rf_win::shellhost::ShellMode;

/// Opens or closes Task View. Returns `true` when Windows' own Task View was triggered.
pub fn toggle(_cx: &mut gpui::App) -> bool {
    if crate::shell::mode() == Some(ShellMode::Shell) {
        return false;
    }
    rf_win::dock::triggers::task_view()
}
