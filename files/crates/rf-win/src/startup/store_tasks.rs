//! Read-only discovery of Microsoft Store (packaged) apps' start-up tasks.
//!
//! State lives under `HKCU\Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\SystemAppData\<package family>\<task id>`
//! as a `State` DWORD (observed values matching WinRT `StartupTaskState`):
//! 0 = Disabled, 1 = DisabledByUser, 2 = Enabled, 3 = DisabledByPolicy, 4 = EnabledByPolicy.
//!
//! Limitation: Windows has no documented public API for a replacement shell to invoke a packaged app's `windows.startupTask`
//! activation contract (Explorer uses the internal WinRT class `StartupTaskInternal`). This module reads and reports the state
//! honestly so logs and diagnostics show what Store start-up tasks exist and whether they are enabled.

use windows_registry::CURRENT_USER;

pub const SYSTEM_APP_DATA: &str = r"Software\Classes\Local Settings\Software\Microsoft\Windows\CurrentVersion\AppModel\SystemAppData";

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum StoreTaskState {
    Disabled,
    DisabledByUser,
    Enabled,
    DisabledByPolicy,
    EnabledByPolicy,
    Unknown(u32),
}

impl StoreTaskState {
    pub fn from_dword(v: u32) -> Self {
        match v {
            0 => Self::Disabled,
            1 => Self::DisabledByUser,
            2 => Self::Enabled,
            3 => Self::DisabledByPolicy,
            4 => Self::EnabledByPolicy,
            other => Self::Unknown(other),
        }
    }

    pub fn is_enabled(self) -> bool {
        matches!(self, Self::Enabled | Self::EnabledByPolicy)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoreStartupTask {
    pub package_family: String,
    pub task_id: String,
    pub state: StoreTaskState,
}

/// Parses `<StartupTask TaskId="..." Enabled="...">` elements from an `AppxManifest.xml` document.
pub fn parse_manifest_startup_tasks(xml: &str) -> Vec<(String, bool)> {
    let Ok(doc) = roxmltree::Document::parse(xml) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for node in doc.descendants().filter(|n| n.is_element() && n.tag_name().name() == "StartupTask") {
        if let Some(id) = node.attribute("TaskId").map(str::trim).filter(|s| !s.is_empty()) {
            let enabled = node.attribute("Enabled").is_some_and(|v| v.eq_ignore_ascii_case("true"));
            out.push((id.to_string(), enabled));
        }
    }
    out
}

/// Read-only scan of `AppModel\SystemAppData\<package family>\<task id>` entries that have a `State` DWORD.
pub fn list_store_startup_tasks() -> Vec<StoreStartupTask> {
    let mut out = Vec::new();
    let Ok(root) = CURRENT_USER.open(SYSTEM_APP_DATA) else { return out };
    let Ok(families) = root.keys() else { return out };
    for family in families {
        let Ok(fam_key) = root.open(&family) else { continue };
        let Ok(subkeys) = fam_key.keys() else { continue };
        for task in subkeys {
            let Ok(tk) = fam_key.open(&task) else { continue };
            if let Ok(state) = tk.get_u32("State") {
                out.push(StoreStartupTask {
                    package_family: family.clone(),
                    task_id: task,
                    state: StoreTaskState::from_dword(state),
                });
            }
        }
    }
    out.sort_by(|a, b| (&a.package_family, &a.task_id).cmp(&(&b.package_family, &b.task_id)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn state_dword_maps_known_values() {
        assert!(!StoreTaskState::from_dword(0).is_enabled());
        assert!(!StoreTaskState::from_dword(1).is_enabled());
        assert!(StoreTaskState::from_dword(2).is_enabled());
        assert!(!StoreTaskState::from_dword(3).is_enabled());
        assert!(StoreTaskState::from_dword(4).is_enabled());
        assert_eq!(StoreTaskState::from_dword(9), StoreTaskState::Unknown(9));
    }

    #[test]
    fn parses_uap5_startup_tasks_from_manifest() {
        let xml = r#"
        <Package xmlns:uap5="http://schemas.microsoft.com/appx/manifest/uap/windows10/5">
          <Applications>
            <Application Id="App">
              <Extensions>
                <uap5:Extension Category="windows.startupTask" Executable="app.exe">
                  <uap5:StartupTask TaskId="MyStartup" Enabled="true" />
                </uap5:Extension>
                <uap5:Extension Category="windows.startupTask" Executable="bg.exe">
                  <uap5:StartupTask TaskId="BgTask" Enabled="false" />
                </uap5:Extension>
              </Extensions>
            </Application>
          </Applications>
        </Package>"#;
        assert_eq!(parse_manifest_startup_tasks(xml), vec![("MyStartup".into(), true), ("BgTask".into(), false)]);
    }
}
