//! Explorer's Quick Access pins, in their shell order.

use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::UI::Shell::PropertiesSystem::PSGetPropertyKeyFromName;
use windows::Win32::UI::Shell::{
    BHID_EnumItems, IEnumShellItems, IShellItem, IShellItem2, SHCreateItemFromParsingName,
    SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH,
};
use windows::core::{Interface, w};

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

const RECYCLE_BIN_CLSID: &str = "::{645ff040-5081-101b-9f08-00aa002f954e}";

/// Reads Explorer's pinned entries (folders and pinned Recycle Bin) in their exact shell order.
/// Uses the namespace property `System.Home.IsPinned` so it never queries context menus or touches
/// cloud/network targets.
pub fn pinned_entries() -> anyhow::Result<Vec<QuickAccessPin>> {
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

fn is_home_pinned(item: &IShellItem, key: &PROPERTYKEY) -> bool {
    unsafe {
        let Ok(item2) = item.cast::<IShellItem2>() else { return false };
        item2.GetBool(key).map(|b| b.as_bool()).unwrap_or(false)
    }
}

fn is_namespace_folder(item: &IShellItem, sfgao_key: Option<&PROPERTYKEY>) -> bool {
    use windows::Win32::System::SystemServices::SFGAO_FOLDER;
    if let Some(key) = sfgao_key {
        if let Ok(item2) = item.cast::<IShellItem2>() {
            if let Ok(flags) = unsafe { item2.GetUInt32(key) } {
                return (flags & SFGAO_FOLDER.0) != 0;
            }
        }
    }
    true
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

fn read_pins() -> windows::core::Result<Vec<QuickAccessPin>> {
    let mut pinned_key = PROPERTYKEY::default();
    unsafe { PSGetPropertyKeyFromName(w!("System.Home.IsPinned"), &mut pinned_key)? };
    let mut sfgao_key = PROPERTYKEY::default();
    let sfgao_key = unsafe { PSGetPropertyKeyFromName(w!("System.SFGAOFlags"), &mut sfgao_key) }.ok().map(|_| sfgao_key);
    let root: IShellItem = unsafe {
        SHCreateItemFromParsingName(w!("shell:::{679f85cb-0220-4080-b29b-5540cc05aab6}"), None)
            .or_else(|_| SHCreateItemFromParsingName(w!("::{679f85cb-0220-4080-b29b-5540cc05aab6}"), None))?
    };
    let items: IEnumShellItems = unsafe { root.BindToHandler(None, &BHID_EnumItems)? };
    let mut pins = Vec::new();
    loop {
        let mut batch: [Option<IShellItem>; 16] = Default::default();
        let mut count = 0;
        unsafe { items.Next(&mut batch, Some(&mut count))? };
        let end = count < batch.len() as u32;
        for item in batch.into_iter().flatten() {
            if !is_home_pinned(&item, &pinned_key) {
                continue;
            }
            if is_recycle_bin(&item) {
                pins.push(QuickAccessPin::RecycleBin);
            } else if is_namespace_folder(&item, sfgao_key.as_ref()) {
                if let Some(path) = folder_path(&item) {
                    pins.push(QuickAccessPin::Folder(path));
                }
            }
        }
        if end {
            return Ok(pins);
        }
    }
}
