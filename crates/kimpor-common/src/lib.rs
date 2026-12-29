//! What the explorer, the shell, the guard and the dock agree on. Keep it small: a change here
//! touches every program.

pub mod file_manager;

use std::path::{Path, PathBuf};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, RegisterWindowMessageW, SendMessageTimeoutW, SMTO_ABORTIFHUNG};

/// The file manager lives inside the dock's program; this first argument selects it.
pub const EXPLORER_ARG: &str = "--explorer";
/// The argument that asks the dock to show its settings menu, starting it if need be.
pub const SETTINGS_ARG: &str = "--settings";
pub const SHELL_EXE: &str = "kimpor-shell.exe";
pub const GUARD_EXE: &str = "kimpor-guard.exe";
pub const DOCK_EXE: &str = "kimpors-dock.exe";

/// Window class of the running shell's message window.
pub const SHELL_WINDOW_CLASS: PCWSTR = w!("KimporShellHost");
/// Registered window message: `shell.ini` changed, read it again.
pub const SETTINGS_CHANGED: PCWSTR = w!("KimporShellSettingsChanged");

/// Which taskbar the Kimpor shell shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Taskbar {
    /// The shell's own Windows 11 style taskbar.
    #[default]
    Windows11,
    /// Kimpor's Dock.
    Kimpor,
}

impl Taskbar {
    fn name(self) -> &'static str {
        match self {
            Taskbar::Windows11 => "windows11",
            Taskbar::Kimpor => "kimpor",
        }
    }
}

/// `%APPDATA%\KimporsDock`, or `KIMPOR_CONFIG_DIR` (tests and previews).
pub fn config_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("KIMPOR_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return dir.into();
    }
    PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default()).join("KimporsDock")
}

/// An explicit style applies to both programs. With no choice, each uses its original style.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Style {
    MacGlass,
    Windows11,
}

impl Style {
    pub fn name(self) -> &'static str {
        match self {
            Self::MacGlass => "macos-glass",
            Self::Windows11 => "windows11",
        }
    }

    pub fn from_config(config: &str) -> Option<Self> {
        let choice = config.lines().filter_map(|line| {
            let (key, value) = line.split_once('=')?;
            (key.trim() == "style").then_some(value.trim())
        }).last();
        match choice {
            Some("macos-glass") => Some(Self::MacGlass),
            Some("windows11") => Some(Self::Windows11),
            _ => None,
        }
    }
}

pub fn read_style(dir: &Path) -> Option<Style> {
    Style::from_config(&std::fs::read_to_string(dir.join("config.ini")).ok()?)
}

fn shell_ini(dir: &Path) -> PathBuf {
    dir.join("shell.ini")
}

/// The chosen taskbar. Missing or unreadable means Windows 11.
pub fn read_taskbar(dir: &Path) -> Taskbar {
    let text = std::fs::read_to_string(shell_ini(dir)).unwrap_or_default();
    match text.lines().find_map(|l| l.trim().strip_prefix("taskbar=")) {
        Some("kimpor") => Taskbar::Kimpor,
        _ => Taskbar::Windows11,
    }
}

/// Stores the choice and keeps every other line of `shell.ini`.
pub fn write_taskbar(dir: &Path, taskbar: Taskbar) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let old = std::fs::read_to_string(shell_ini(dir)).unwrap_or_default();
    let mut text: String = old
        .lines()
        .filter(|l| !l.trim().starts_with("taskbar="))
        .map(|l| format!("{l}\n"))
        .collect();
    text.push_str(&format!("taskbar={}\n", taskbar.name()));
    std::fs::write(shell_ini(dir), text)
}

/// The program of that name in the same folder as the running one, if it is there.
pub fn sibling(exe: &str) -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.with_file_name(exe)).filter(|p| p.is_file())
}

/// Whether launching or pinning `path` means the file manager: the dock's own program. The dock
/// never pins itself, so its path anywhere in a list of apps stands for Kimpor's Explorer.
pub fn is_explorer(path: &str) -> bool {
    Path::new(path).file_name().is_some_and(|n| n.eq_ignore_ascii_case(DOCK_EXE))
}

/// Returns true ONLY if `location` is a filesystem path, drive, or a virtual folder Kimpor's
/// Explorer shows. Control Panel, Printers, devices and the like stay in Windows.
pub fn is_supported_location(location: &str) -> bool {
    const SUPPORTED: [&str; 3] = [
        "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}", // This PC
        "::{645FF040-5081-101B-9F08-00AA002F954E}", // Recycle Bin
        "::{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}", // Network
    ];
    let s = location.trim();
    if s.starts_with("::{") {
        return SUPPORTED.iter().any(|c| s.eq_ignore_ascii_case(c));
    }
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("shell:") {
        return !lower.contains("controlpanel") && !lower.contains("printers");
    }
    Path::new(s).is_absolute()
}

/// Whether the file manager should pass `target` on to Windows: a virtual folder it does not show.
/// As the folder handler it is asked for those too.
pub fn belongs_to_windows(target: &str) -> bool {
    let s = target.trim().trim_matches('"');
    let is_virtual = s.starts_with("::{") || s.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("shell:"));
    is_virtual && !is_supported_location(s)
}

/// Whether the Kimpor shell is running.
pub fn shell_running() -> bool {
    unsafe { FindWindowW(SHELL_WINDOW_CLASS, PCWSTR::null()) }.is_ok()
}

/// Tells a running shell that the settings changed and waits for it to act. True only when the
/// shell answers 1, which it does once the chosen taskbar is up. False when no shell is running,
/// it hangs, or it could not switch: the caller keeps what it has on screen.
pub fn notify_shell() -> bool {
    unsafe {
        let Ok(window) = FindWindowW(SHELL_WINDOW_CLASS, PCWSTR::null()) else { return false };
        let message = RegisterWindowMessageW(SETTINGS_CHANGED);
        let mut answer = 0usize;
        // Not SMTO_BLOCK: the shell may send to the caller's windows while it switches.
        SendMessageTimeoutW(window, message, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 5000, Some(&mut answer)).0 != 0
            && answer == 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kimpor-common-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn explicit_styles_round_trip_and_old_configs_keep_the_default() {
        let dir = temp("style");
        assert_eq!(read_style(&dir), None);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.ini");
        for style in [Style::MacGlass, Style::Windows11] {
            std::fs::write(&path, format!("replace=0\nstyle = {}\npin=C:\\App.exe\n", style.name())).unwrap();
            assert_eq!(read_style(&dir), Some(style));
        }
        std::fs::write(path, "style=unknown\n").unwrap();
        assert_eq!(read_style(&dir), None);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn taskbar_defaults_to_windows11_and_round_trips() {
        let dir = temp("round");
        assert_eq!(read_taskbar(&dir), Taskbar::Windows11);
        write_taskbar(&dir, Taskbar::Kimpor).unwrap();
        assert_eq!(read_taskbar(&dir), Taskbar::Kimpor);
        write_taskbar(&dir, Taskbar::Windows11).unwrap();
        assert_eq!(read_taskbar(&dir), Taskbar::Windows11);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_unsupported_virtual_folders_belong_to_windows() {
        assert!(belongs_to_windows("::{26EE0668-A00A-44D7-9371-BEB064C98683}"));
        assert!(belongs_to_windows(r"::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\\?\usb#phone"));
        assert!(belongs_to_windows("shell:ControlPanelFolder"));
        assert!(!belongs_to_windows("::{20d04fe0-3aea-1069-a2d8-08002b30309d}"));
        assert!(!belongs_to_windows("shell:Downloads"));
        assert!(!belongs_to_windows(r"C:\Users"));
        assert!(!belongs_to_windows("Downloads"));
        assert!(!belongs_to_windows("C:\""));
    }

    #[test]
    fn writing_the_taskbar_keeps_other_lines() {
        let dir = temp("keep");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("shell.ini"), "other=1\ntaskbar=windows11\n").unwrap();
        write_taskbar(&dir, Taskbar::Kimpor).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("shell.ini")).unwrap(), "other=1\ntaskbar=kimpor\n");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
