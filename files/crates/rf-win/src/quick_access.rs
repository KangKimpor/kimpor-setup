//! Explorer's Quick Access pins, in their shell order.

use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::UI::Shell::PropertiesSystem::PSGetPropertyKeyFromName;
use windows::Win32::UI::Shell::{
    BHID_EnumItems, BHID_SFUIObject, CMF_NORMAL, GCS_VERBA, IContextMenu, IEnumShellItems, IShellItem, IShellItem2,
    SHCreateItemFromParsingName, SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, DestroyMenu};
use windows::core::{Interface, PSTR, w};

struct ComGuard(bool);

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// One entry pinned in Explorer's Quick Access (`shell:::{679f85cb-0220-4080-b29b-5540cc05aab6}`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuickAccessPin {
    Folder(PathBuf),
    RecycleBin,
}

/// Result of reading Explorer's Quick Access pins. `complete` is `false` when at least one item's
/// pinned or folder status could not be determined by either property lookup or shell fallback.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuickAccessRead {
    pub entries: Vec<QuickAccessPin>,
    pub complete: bool,
}

const RECYCLE_BIN_CLSID: &str = "::{645ff040-5081-101b-9f08-00aa002f954e}";

/// Reads Explorer's pinned entries (folders and pinned Recycle Bin) in their exact shell order,
/// reporting whether every item's state could be determined cleanly.
pub fn pinned_entries_checked() -> anyhow::Result<QuickAccessRead> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("rf-quick-access".into())
        .spawn(move || {
            let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
            let _guard = ComGuard(hr.is_ok());
            let _ = tx.send(read_pins());
        })?;
    rx.recv_timeout(Duration::from_secs(5))
        .map_err(|_| anyhow::anyhow!("Explorer Quick Access did not respond"))?
        .map_err(Into::into)
}

/// Reads Explorer's pinned entries (folders and pinned Recycle Bin) in their exact shell order.
/// Uses the namespace property `System.Home.IsPinned` so it never queries context menus or touches
/// cloud/network targets when properties are available.
pub fn pinned_entries() -> anyhow::Result<Vec<QuickAccessPin>> {
    Ok(pinned_entries_checked()?.entries)
}

/// Reads the pinned filesystem folders, including Windows' own default pins, without checking
/// whether their destinations are online. Runs on its own bounded STA thread so an offline pin
/// can never stall the shared shell STA thread.
pub fn pinned_folders() -> anyhow::Result<Vec<PathBuf>> {
    Ok(pinned_entries()?
        .into_iter()
        .filter_map(|p| match p {
            QuickAccessPin::Folder(path) => Some(path),
            QuickAccessPin::RecycleBin => None,
        })
        .collect())
}

fn is_recycle_bin(item: &IShellItem) -> bool {
    unsafe {
        let Ok(raw) = item.GetDisplayName(SIGDN_DESKTOPABSOLUTEPARSING) else { return false };
        if raw.is_null() {
            return false;
        }
        let s = std::ffi::OsString::from_wide(raw.as_wide()).to_string_lossy().into_owned();
        CoTaskMemFree(Some(raw.0.cast()));
        s.eq_ignore_ascii_case(RECYCLE_BIN_CLSID)
    }
}

fn resolve_bool_state(prop: Option<bool>, fallback: impl FnOnce() -> Option<bool>) -> Option<bool> {
    prop.or_else(fallback)
}

fn is_home_pinned(item: &IShellItem, key: Option<&PROPERTYKEY>) -> Option<bool> {
    let key = key?;
    unsafe {
        let item2 = item.cast::<IShellItem2>().ok()?;
        item2.GetBool(key).ok().map(|b| b.as_bool())
    }
}

fn is_namespace_folder(item: &IShellItem, sfgao_key: Option<&PROPERTYKEY>) -> Option<bool> {
    use windows::Win32::System::SystemServices::SFGAO_FOLDER;
    if let Some(key) = sfgao_key {
        if let Ok(item2) = item.cast::<IShellItem2>() {
            if let Ok(flags) = unsafe { item2.GetUInt32(key) } {
                return Some((flags & SFGAO_FOLDER.0) != 0);
            }
        }
    }
    None
}

fn fallback_is_folder(item: &IShellItem) -> Option<bool> {
    use windows::Win32::System::SystemServices::SFGAO_FOLDER;
    unsafe { item.GetAttributes(SFGAO_FOLDER).ok().map(|a| a.contains(SFGAO_FOLDER)) }
}

/// Fallback when `System.Home.IsPinned` is unavailable: ask the Quick Access item's context menu
/// for the canonical `unpinfromhome` verb (runs only on the bounded `rf-quick-access` STA worker).
fn fallback_can_unpin(item: &IShellItem) -> Option<bool> {
    unsafe {
        let menu: IContextMenu = item.BindToHandler(None, &BHID_SFUIObject).ok()?;
        let popup = CreatePopupMenu().ok()?;
        let result = menu.QueryContextMenu(popup, 0, 1, 0x7fff, CMF_NORMAL);
        let pinned = result.is_ok().then(|| {
            (0..(result.0 as usize & 0xffff)).any(|id| {
                let mut verb = [0u8; 64];
                menu.GetCommandString(id, GCS_VERBA, None, PSTR(verb.as_mut_ptr()), verb.len() as u32).is_ok()
                    && verb.split(|b| *b == 0).next().is_some_and(|v| v.eq_ignore_ascii_case(b"unpinfromhome"))
            })
        });
        let _ = DestroyMenu(popup);
        pinned
    }
}

fn folder_path(item: &IShellItem) -> Option<PathBuf> {
    unsafe {
        let raw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        if raw.is_null() {
            return None;
        }
        let path = std::ffi::OsString::from_wide(raw.as_wide());
        CoTaskMemFree(Some(raw.0.cast()));
        let path = PathBuf::from(path);
        path.is_absolute().then_some(path)
    }
}

fn read_pins() -> windows::core::Result<QuickAccessRead> {
    let mut pinned_key = PROPERTYKEY::default();
    let pinned_key = unsafe { PSGetPropertyKeyFromName(w!("System.Home.IsPinned"), &mut pinned_key) }.ok().map(|_| pinned_key);
    let mut sfgao_key = PROPERTYKEY::default();
    let sfgao_key = unsafe { PSGetPropertyKeyFromName(w!("System.SFGAOFlags"), &mut sfgao_key) }.ok().map(|_| sfgao_key);
    let root: IShellItem = unsafe {
        SHCreateItemFromParsingName(w!("shell:::{679f85cb-0220-4080-b29b-5540cc05aab6}"), None)
            .or_else(|_| SHCreateItemFromParsingName(w!("::{679f85cb-0220-4080-b29b-5540cc05aab6}"), None))?
    };
    let items: IEnumShellItems = unsafe { root.BindToHandler(None, &BHID_EnumItems)? };
    let mut pins = Vec::new();
    let mut complete = true;
    loop {
        let mut batch: [Option<IShellItem>; 16] = Default::default();
        let mut count = 0;
        unsafe { items.Next(&mut batch, Some(&mut count))? };
        let end = count < batch.len() as u32;
        for item in batch.into_iter().flatten() {
            match resolve_bool_state(is_home_pinned(&item, pinned_key.as_ref()), || fallback_can_unpin(&item)) {
                Some(true) => {}
                Some(false) => continue,
                None => {
                    complete = false;
                    continue;
                }
            }
            if is_recycle_bin(&item) {
                pins.push(QuickAccessPin::RecycleBin);
            } else {
                match resolve_bool_state(is_namespace_folder(&item, sfgao_key.as_ref()), || fallback_is_folder(&item)) {
                    Some(true) => {
                        if let Some(path) = folder_path(&item) {
                            pins.push(QuickAccessPin::Folder(path));
                        }
                    }
                    Some(false) => {}
                    None => {
                        complete = false;
                    }
                }
            }
        }
        if end {
            return Ok(QuickAccessRead { entries: pins, complete });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::resolve_bool_state;

    #[test]
    fn unknown_property_falls_back_while_known_false_does_not() {
        let mut called = false;
        assert_eq!(resolve_bool_state(Some(false), || { called = true; Some(true) }), Some(false));
        assert!(!called, "known false must not invoke fallback");
        assert_eq!(resolve_bool_state(None, || { called = true; Some(true) }), Some(true));
        assert!(called, "unknown property must invoke fallback");
        assert_eq!(resolve_bool_state(None, || None), None, "both failing reports incomplete");
    }
}
