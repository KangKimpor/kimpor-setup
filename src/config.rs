//! Settings: a small `key=value` file in %APPDATA%\KimporsDock.

use kimpor_common::Style;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    /// Icon size in dips.
    pub icon: f32,
    pub style: Option<Style>,
    /// Peak magnification, 1 = off.
    pub magnify: f32,
    pub autohide: bool,
    /// Apps get the whole display; the dock and bar step aside and return at the screen edges.
    pub fullscreen: bool,
    /// White glass icons on see-through tiles instead of full colour.
    pub clear_icons: bool,
    /// Hide the Windows taskbar and take over Win+A and the volume keys.
    pub replace: bool,
    /// Keep our windows visible to screenshots and screen sharing. Glass then uses still frames.
    pub in_captures: bool,
    /// Show notification icons in the bar.
    pub tray: bool,
    pub pins: Vec<String>,
    /// Control Center tiles the user removed.
    pub hidden: Vec<String>,
    /// Taskbar state to put back on exit; present only while we have it hidden.
    pub taskbar: Option<u32>,
    pub first_run: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            icon: 48.0,
            style: None,
            magnify: 1.5,
            autohide: false,
            fullscreen: true,
            clear_icons: false,
            replace: true,
            in_captures: false,
            tray: true,
            pins: vec![],
            hidden: vec!["cast".into(), "settings".into(), "lock".into()],
            taskbar: None,
            first_run: true,
        }
    }
}

fn path() -> PathBuf {
    kimpor_common::config_dir().join("config.ini")
}

impl Config {
    pub fn load() -> Self {
        std::fs::read_to_string(path()).map(|s| Self::parse(&s)).unwrap_or_default()
    }

    pub fn save(&self) {
        let _ = self.try_save();
    }

    pub fn try_save(&self) -> std::io::Result<()> {
        let p = path();
        std::fs::create_dir_all(p.parent().unwrap())?;
        // Write-then-rename: a crash mid-write must not lose the pins.
        let tmp = p.with_extension("tmp");
        std::fs::write(&tmp, self.format())?;
        std::fs::rename(tmp, p)
    }

    pub fn glass(&self) -> bool {
        self.style != Some(Style::Windows11)
    }

    pub fn magnification(&self) -> f32 {
        if self.glass() { self.magnify } else { 1.0 }
    }

    pub fn glass_icons(&self) -> bool {
        self.glass() && self.clear_icons
    }

    fn parse(s: &str) -> Self {
        let mut c = Self { first_run: false, style: Style::from_config(s), hidden: vec![], ..Self::default() };
        for line in s.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim();
            let on = v == "1";
            match k.trim() {
                "icon" => c.icon = v.parse().ok().filter(|x: &f32| x.is_finite()).unwrap_or(c.icon).clamp(28.0, 80.0),
                "magnify" => c.magnify = v.parse().ok().filter(|x: &f32| x.is_finite()).unwrap_or(c.magnify).clamp(1.0, 2.2),
                "autohide" => c.autohide = on,
                "fullscreen" => c.fullscreen = on,
                "clear_icons" => c.clear_icons = on,
                "replace" => c.replace = on,
                "in_captures" => c.in_captures = on,
                "tray" => c.tray = on,
                "pin" => c.pins.push(v.into()),
                "hidden" => c.hidden.push(v.into()),
                "taskbar" => c.taskbar = v.parse().ok(),
                _ => {}
            }
        }
        c
    }

    fn format(&self) -> String {
        let b = |x: bool| x as u8;
        let mut s = format!(
            "icon={}\nmagnify={}\nautohide={}\nfullscreen={}\nclear_icons={}\nreplace={}\nin_captures={}\ntray={}\n",
            self.icon, self.magnify, b(self.autohide), b(self.fullscreen), b(self.clear_icons), b(self.replace), b(self.in_captures), b(self.tray)
        );
        if let Some(style) = self.style {
            s += &format!("style={}\n", style.name());
        }
        if let Some(t) = self.taskbar {
            s += &format!("taskbar={t}\n");
        }
        for h in &self.hidden {
            s += &format!("hidden={h}\n");
        }
        for p in &self.pins {
            s += &format!("pin={p}\n");
        }
        s
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let c = Config { icon: 52.0, autohide: true, fullscreen: false, clear_icons: true, replace: false, taskbar: Some(2), pins: vec!["C:\\a b=c.lnk".into()], first_run: false, ..Default::default() };
        assert_eq!(Config::parse(&c.format()), c);
        for style in [Style::MacGlass, Style::Windows11] {
            let c = Config { style: Some(style), ..c.clone() };
            assert_eq!(Config::parse(&c.format()), c);
        }
    }

    #[test]
    fn clamps_bad_values() {
        let c = Config::parse("icon=9999\nmagnify=NaN\nnonsense\n=\n");
        assert_eq!((c.icon, c.magnify), (80.0, 1.5));
        assert!(c.fullscreen, "settings from before it existed get it too");
    }
}
