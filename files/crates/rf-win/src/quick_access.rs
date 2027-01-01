//! Explorer's Quick Access pins, in their shell order.

use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows::Win32::UI::Shell::{
    BHID_EnumItems, BHID_SFUIObject, CMF_NORMAL, GCS_VERBA, IContextMenu, IEnumShellItems, IShellItem,
    SHCreateItemFromParsingName, SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, DestroyMenu};
use windows::core::{PSTR, w};

struct ComGuard(bool);

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// Reads the pinned filesystem folders, including Windows' own default pins, without checking
/// whether their destinations are online. Runs on its own bounded STA thread so an offline pin
/// querying context menus can never stall the shared shell STA thread.
/// One entry pinned in Explorer's Quick Access (`shell:::{679f85cb-0220-4080-b29b-5540cc05aab6}`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QuickAccessPin {
    Folder(PathBuf),
    RecycleBin,
}

const RECYCLE_BIN_CLSID: &str = "::{645ff040-5081-101b-9f08-00aa002f954e}";

/// Reads Explorer's pinned entries (folders and pinned Recycle Bin) in their exact shell order.
pub fn pinned_entries() -> anyhow::Result<Vec<QuickAccessPin>> {
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("rf-quick-access".into())
        .spawn(move || {
            let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
            let _guard = ComGuard(hr.is_ok());
            let _ = tx.send(read_pins());
        })?;
    rx.recv_timeout(Duration::from_secs(15))
        .map_err(|_| anyhow::anyhow!("Explorer Quick Access did not respond"))?
        .map_err(Into::into)
}

/// Reads the pinned filesystem folders, including Windows' own default pins, without checking
/// whether their destinations are online. Runs on its own bounded STA thread so an offline pin
/// querying context menus can never stall the shared shell STA thread.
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

fn read_pins() -> windows::core::Result<Vec<QuickAccessPin>> {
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
            if !can_unpin(&item) {
                continue;
            }
            if let Some(path) = folder_path(&item) {
                pins.push(QuickAccessPin::Folder(path));
            } else if is_recycle_bin(&item) {
                pins.push(QuickAccessPin::RecycleBin);
            }
        }
        if end {
            return Ok(pins);
        }
    }
}

fn folder_path(item: &IShellItem) -> Option<PathBuf> {
    use windows::Win32::System::SystemServices::SFGAO_FOLDER;
    unsafe {
        if !item.GetAttributes(SFGAO_FOLDER).ok()?.contains(SFGAO_FOLDER) {
            return None;
        }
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

/// The namespace also lists frequently used folders. Only pinned items offer its canonical
/// Unpin verb. Ask the Quick Access item itself so its parent supplies the context menu.
fn can_unpin(item: &IShellItem) -> bool {
    unsafe {
        let Ok(menu): windows::core::Result<IContextMenu> = item.BindToHandler(None, &BHID_SFUIObject) else { return false };
        let Ok(popup) = CreatePopupMenu() else { return false };
        let result = menu.QueryContextMenu(popup, 0, 1, 0x7fff, CMF_NORMAL);
        let pinned = result.is_ok() && (0..(result.0 as usize & 0xffff)).any(|id| {
            let mut verb = [0u8; 64];
            menu.GetCommandString(id, GCS_VERBA, None, PSTR(verb.as_mut_ptr()), verb.len() as u32).is_ok()
                && verb.split(|b| *b == 0).next().is_some_and(|v| v.eq_ignore_ascii_case(b"unpinfromhome"))
        });
        let _ = DestroyMenu(popup);
        pinned
    }
}
