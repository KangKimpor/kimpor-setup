//! Explorer settings and pinned Quick access folders stored in `kimpor_common::config_dir()`.

use crate::model::{RightPane, ViewMode};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct ExplorerConfig {
    pub show_hidden: bool,
    pub show_extensions: bool,
    pub default_view: ViewMode,
    pub nav_width: f32,
    pub right_pane: RightPane,
    pub right_pane_width: f32,
    pub pinned_folders: Vec<PathBuf>,
}

impl Default for ExplorerConfig {
    fn default() -> Self {
        Self {
            show_hidden: false,
            show_extensions: true,
            default_view: ViewMode::Details,
            nav_width: 224.0,
            right_pane: RightPane::None,
            right_pane_width: 300.0,
            pinned_folders: default_pins(),
        }
    }
}

fn default_pins() -> Vec<PathBuf> {
    let kf = crate::fs_enum::KnownFolders::resolve();
    [kf.desktop, kf.downloads, kf.documents, kf.pictures]
        .into_iter()
        .flatten()
        .filter(|p| p.is_dir())
        .collect()
}

impl ExplorerConfig {
    pub fn load() -> Self {
        let dir = kimpor_common::config_dir();
        Self::load_from(&dir)
    }

    pub fn load_from(dir: &Path) -> Self {
        let mut cfg = Self::default();
        if let Ok(text) = std::fs::read_to_string(dir.join("explorer.ini")) {
            for line in text.lines() {
                let Some((k, v)) = line.split_once('=') else { continue };
                match k.trim() {
                    "show_hidden" => cfg.show_hidden = v.trim() == "1" || v.trim() == "true",
                    "show_extensions" => cfg.show_extensions = v.trim() == "1" || v.trim() == "true",
                    "default_view" => cfg.default_view = ViewMode::from_config(v),
                    "nav_width" => {
                        if let Ok(w) = v.trim().parse::<f32>() {
                            cfg.nav_width = w.clamp(140.0, 420.0);
                        }
                    }
                    "right_pane" => {
                        cfg.right_pane = match v.trim() {
                            "preview" => RightPane::Preview,
                            "details" => RightPane::Details,
                            _ => RightPane::None,
                        };
                    }
                    "right_pane_width" => {
                        if let Ok(w) = v.trim().parse::<f32>() {
                            cfg.right_pane_width = w.clamp(200.0, 520.0);
                        }
                    }
                    _ => {}
                }
            }
        }
        let pins_path = dir.join("explorer_pins.txt");
        if let Ok(text) = std::fs::read_to_string(pins_path) {
            cfg.pinned_folders = text
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(PathBuf::from)
                .collect();
        }
        cfg
    }

    pub fn save(&self) {
        let dir = kimpor_common::config_dir();
        let _ = self.save_to(&dir);
    }

    pub fn save_to(&self, dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let pane = match self.right_pane {
            RightPane::None => "none",
            RightPane::Preview => "preview",
            RightPane::Details => "details",
        };
        let ini = format!(
            "show_hidden={}\nshow_extensions={}\ndefault_view={}\nnav_width={:.0}\nright_pane={}\nright_pane_width={:.0}\n",
            if self.show_hidden { 1 } else { 0 },
            if self.show_extensions { 1 } else { 0 },
            self.default_view.config_name(),
            self.nav_width,
            pane,
            self.right_pane_width,
        );
        std::fs::write(dir.join("explorer.ini"), ini)?;
        let pins: String = self
            .pinned_folders
            .iter()
            .map(|p| format!("{}\n", p.to_string_lossy()))
            .collect();
        std::fs::write(dir.join("explorer_pins.txt"), pins)?;
        Ok(())
    }

    pub fn is_pinned(&self, path: &Path) -> bool {
        let target = path.to_string_lossy().to_ascii_lowercase();
        self.pinned_folders
            .iter()
            .any(|p| p.to_string_lossy().to_ascii_lowercase() == target)
    }

    pub fn toggle_pin(&mut self, path: PathBuf) -> bool {
        let target = path.to_string_lossy().to_ascii_lowercase();
        if let Some(pos) = self
            .pinned_folders
            .iter()
            .position(|p| p.to_string_lossy().to_ascii_lowercase() == target)
        {
            self.pinned_folders.remove(pos);
            false
        } else {
            self.pinned_folders.push(path);
            true
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_and_pins_round_trip_in_temp() {
        let dir = std::env::temp_dir().join(format!("kimpor-cfg-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut cfg = ExplorerConfig::default();
        cfg.show_hidden = true;
        cfg.show_extensions = false;
        cfg.default_view = ViewMode::LargeIcons;
        cfg.nav_width = 260.0;
        cfg.right_pane = RightPane::Preview;
        cfg.pinned_folders = vec![PathBuf::from(r"C:\Temp\ឯកសារ")];
        cfg.save_to(&dir).unwrap();

        let loaded = ExplorerConfig::load_from(&dir);
        assert!(loaded.show_hidden);
        assert!(!loaded.show_extensions);
        assert_eq!(loaded.default_view, ViewMode::LargeIcons);
        assert_eq!(loaded.nav_width, 260.0);
        assert_eq!(loaded.right_pane, RightPane::Preview);
        assert_eq!(loaded.pinned_folders, vec![PathBuf::from(r"C:\Temp\ឯកសារ")]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
