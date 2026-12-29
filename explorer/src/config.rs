//! Explorer settings stored in `kimpor_common::config_dir()`. Quick access pins are Windows' own.

use crate::model::{RightPane, ViewMode};
use std::path::Path;

#[derive(Clone, Debug)]
pub struct ExplorerConfig {
    pub show_hidden: bool,
    pub show_extensions: bool,
    pub default_view: ViewMode,
    pub nav_width: f32,
    pub right_pane: RightPane,
    pub right_pane_width: f32,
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
        }
    }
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
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_round_trips_in_temp() {
        let dir = std::env::temp_dir().join(format!("kimpor-cfg-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut cfg = ExplorerConfig::default();
        cfg.show_hidden = true;
        cfg.show_extensions = false;
        cfg.default_view = ViewMode::LargeIcons;
        cfg.nav_width = 260.0;
        cfg.right_pane = RightPane::Preview;
        cfg.save_to(&dir).unwrap();

        let loaded = ExplorerConfig::load_from(&dir);
        assert!(loaded.show_hidden);
        assert!(!loaded.show_extensions);
        assert_eq!(loaded.default_view, ViewMode::LargeIcons);
        assert_eq!(loaded.nav_width, 260.0);
        assert_eq!(loaded.right_pane, RightPane::Preview);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
