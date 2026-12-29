//! Windows' own Quick access pins, so Kimpor's Explorer and File Explorer show one list.

use crate::address::parse_address;
use crate::fs_enum::KnownFolders;
use crate::model::{Location, NavItem};
use std::path::PathBuf;
use windows::core::{Interface, Result, HSTRING, PCSTR, PWSTR};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::SystemServices::{SFGAO_FOLDER, SFGAO_STREAM};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::UI::Shell::PropertiesSystem::PSGetPropertyKeyFromName;
use windows::Win32::UI::Shell::{
    BHID_EnumItems, BHID_SFUIObject, IContextMenu, IEnumShellItems, IShellItem, IShellItem2,
    SHCreateItemFromParsingName, CMF_NORMAL, CMINVOKECOMMANDINFO, SIGDN,
    SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_NORMALDISPLAY,
};
use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, DestroyMenu, SW_SHOWNORMAL};

const RECYCLE_BIN: &str = "::{645FF040-5081-101B-9F08-00AA002F954E}";
const THIS_PC: &str = "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";
const NETWORK: &str = "::{F02C1A0D-BE21-4350-88B0-7367FC96EF3C}";
const HOME: &str = "::{F874310E-B6B7-47DC-BC84-B9E6B38F5903}";
/// The folder File Explorer's own Quick access list comes from.
const QUICK_ACCESS: &str = "shell:::{679F85CB-0220-4080-B29B-5540CC05AAB6}";

/// One pinned folder, as Windows lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pin {
    pub name: String,
    /// The shell's parsing name: a path, or `::{CLSID}` for a virtual folder.
    pub path: String,
}

impl Pin {
    pub fn location(&self) -> Location {
        if self.path.starts_with("::") {
            parse_address(&self.path, None)
        } else {
            Location::Path(PathBuf::from(&self.path))
        }
    }

    /// The folder on disk, when there is one: what files can be dropped into.
    pub fn folder(&self) -> Option<PathBuf> {
        match self.location() {
            Location::Path(folder) => Some(folder),
            _ => None,
        }
    }
}

/// The usual folders, shown until Windows' list has been read (or if it cannot be).
pub fn stand_in(known: &KnownFolders) -> Vec<Pin> {
    [
        ("Desktop", &known.desktop),
        ("Downloads", &known.downloads),
        ("Documents", &known.documents),
        ("Pictures", &known.pictures),
        ("Music", &known.music),
        ("Videos", &known.videos),
    ]
    .into_iter()
    .filter_map(|(name, folder)| Some(Pin { name: name.into(), path: folder.as_ref()?.to_string_lossy().into_owned() }))
    .collect()
}

/// The pin that leads to `loc`, if there is one.
pub fn find<'a>(pins: &'a [Pin], loc: &Location) -> Option<&'a Pin> {
    let wanted = key(&parsing_name(loc)?);
    pins.iter().find(|pin| key(&pin.path) == wanted)
}

/// Paths differ in case and trailing separators without naming another folder.
fn key(parsing_name: &str) -> String {
    parsing_name.trim_end_matches('\\').to_lowercase()
}

/// What Windows calls the folder at `loc`, for the locations Quick access can hold.
pub fn parsing_name(loc: &Location) -> Option<String> {
    match loc {
        Location::Path(folder) => Some(folder.to_string_lossy().into_owned()),
        Location::RecycleBin => Some(RECYCLE_BIN.into()),
        Location::Shell { parsing_name, .. } => Some(parsing_name.clone()),
        Location::Home | Location::ThisPc | Location::Network => None,
    }
}

/// The sidebar, top to bottom. `loaded` says the pins are Windows' list rather than a stand-in.
pub fn nav_items(pins: &[Pin], loaded: bool, drives: &[(String, PathBuf, char)], this_pc_expanded: bool) -> Vec<NavItem> {
    let row = |label: &str, location: Location, icon_glyph: char, icon: Option<String>| NavItem {
        label: label.into(),
        location,
        icon_glyph,
        indent: 0,
        expandable: false,
        expanded: false,
        is_separator: false,
        is_pinned: false,
        icon,
        opens_dock_settings: false,
    };
    let line = || NavItem { is_separator: true, ..row("", Location::Home, ' ', None) };

    let mut items = vec![row("Home", Location::Home, '\u{E80F}', Some(HOME.into())), line()];
    for pin in pins {
        let location = pin.location();
        let glyph = if location == Location::RecycleBin { '\u{E74D}' } else { '\u{E8B7}' };
        items.push(NavItem { is_pinned: loaded, ..row(&pin.name, location, glyph, Some(pin.path.clone())) });
    }
    items.push(line());
    items.push(NavItem {
        expandable: true,
        expanded: this_pc_expanded,
        ..row("This PC", Location::ThisPc, '\u{E7F4}', Some(THIS_PC.into()))
    });
    if this_pc_expanded {
        for (name, root, glyph) in drives {
            let icon = Some(root.to_string_lossy().into_owned());
            items.push(NavItem { indent: 1, ..row(name, Location::Path(root.clone()), *glyph, icon) });
        }
    }
    items.push(row("Network", Location::Network, '\u{E968}', Some(NETWORK.into())));
    if find(pins, &Location::RecycleBin).is_none() {
        items.push(row("Recycle Bin", Location::RecycleBin, '\u{E74D}', Some(RECYCLE_BIN.into())));
    }
    items.push(line());
    items.push(NavItem { opens_dock_settings: true, ..row("Dock settings", Location::Home, '\u{E713}', None) });
    items
}

/// Windows' pinned folders, in its order. The caller's thread must have COM.
pub fn read() -> Result<Vec<Pin>> {
    Ok(pinned_items()?.into_iter().map(|(pin, _)| pin).collect())
}

/// Pins or unpins a folder in Quick access, as File Explorer's own menu would.
pub fn set(parsing_name: &str, pinned: bool) -> Result<()> {
    let wanted = key(parsing_name);
    let current = pinned_items()?.into_iter().find(|(pin, _)| key(&pin.path) == wanted);
    match (current, pinned) {
        // Unpinning has to go through the entry in Quick access itself.
        (Some((_, entry)), false) => invoke(&entry, b"unpinfromhome\0"),
        (None, true) => {
            let folder: IShellItem = unsafe { SHCreateItemFromParsingName(&HSTRING::from(parsing_name), None)? };
            invoke(&folder, b"pintohome\0")
        }
        _ => Ok(()),
    }
}

/// Quick access also lists frequent folders and recent files; only the pinned folders are kept.
fn pinned_items() -> Result<Vec<(Pin, IShellItem)>> {
    unsafe {
        let mut is_pinned = PROPERTYKEY::default();
        PSGetPropertyKeyFromName(&HSTRING::from("System.Home.IsPinned"), &mut is_pinned)?;
        let home: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(QUICK_ACCESS), None)?;
        let entries: IEnumShellItems = home.BindToHandler(None, &BHID_EnumItems)?;
        let mut pins = Vec::new();
        loop {
            let mut next = [None];
            let mut fetched = 0;
            entries.Next(&mut next, Some(&mut fetched))?;
            let Some(item) = next[0].take().filter(|_| fetched == 1) else { break };
            let pinned = item.cast::<IShellItem2>().and_then(|i| i.GetBool(&is_pinned)).is_ok_and(|b| b.as_bool());
            // A zip is a "folder" to the shell too; its stream bit gives it away.
            let kind = item.GetAttributes(SFGAO_FOLDER | SFGAO_STREAM)?;
            if !pinned || kind.0 & SFGAO_FOLDER.0 == 0 || kind.0 & SFGAO_STREAM.0 != 0 {
                continue;
            }
            let pin = Pin { name: display_name(&item, SIGDN_NORMALDISPLAY)?, path: display_name(&item, SIGDN_DESKTOPABSOLUTEPARSING)? };
            pins.push((pin, item));
        }
        Ok(pins)
    }
}

unsafe fn display_name(item: &IShellItem, form: SIGDN) -> Result<String> {
    let text: PWSTR = item.GetDisplayName(form)?;
    let name = String::from_utf16_lossy(text.as_wide());
    CoTaskMemFree(Some(text.0 as *const _));
    Ok(name)
}

fn invoke(item: &IShellItem, verb: &'static [u8]) -> Result<()> {
    unsafe {
        let menu: IContextMenu = item.BindToHandler(None, &BHID_SFUIObject)?;
        let popup = CreatePopupMenu()?;
        // The shell only knows its verbs once the menu has been filled.
        let done = menu.QueryContextMenu(popup, 0, 1, 0x7FFF, CMF_NORMAL).ok().and_then(|()| {
            menu.InvokeCommand(&CMINVOKECOMMANDINFO {
                cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32,
                lpVerb: PCSTR(verb.as_ptr()),
                nShow: SW_SHOWNORMAL.0,
                ..Default::default()
            })
        });
        let _ = DestroyMenu(popup);
        done
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pin(name: &str, path: &str) -> Pin {
        Pin { name: name.into(), path: path.into() }
    }

    fn labels(items: &[NavItem]) -> Vec<&str> {
        items.iter().map(|i| if i.is_separator { "-" } else { i.label.as_str() }).collect()
    }

    #[test]
    fn a_pin_opens_its_folder_or_its_windows_view() {
        assert_eq!(pin("Google Drive (G:)", r"G:\").location(), Location::Path(PathBuf::from(r"G:\")));
        assert_eq!(pin("Recycle Bin", RECYCLE_BIN).location(), Location::RecycleBin);
        assert_eq!(pin("Recycle Bin", RECYCLE_BIN).folder(), None);
        assert_eq!(pin("Books", r"D:\Books").folder(), Some(PathBuf::from(r"D:\Books")));
    }

    #[test]
    fn a_pin_is_found_however_the_path_is_written() {
        let pins = [pin("Books", r"D:\Books"), pin("Recycle Bin", RECYCLE_BIN)];
        assert_eq!(find(&pins, &Location::Path(r"d:\books\".into())), Some(&pins[0]));
        assert_eq!(find(&pins, &Location::RecycleBin), Some(&pins[1]));
        assert_eq!(find(&pins, &Location::Path(r"D:\Book".into())), None);
        assert_eq!(find(&pins, &Location::Home), None);
    }

    #[test]
    fn the_sidebar_lists_the_pins_in_windows_order() {
        let pins = [pin("Desktop", r"C:\Users\a\Desktop"), pin("Recycle Bin", RECYCLE_BIN), pin("GitHub", r"C:\GitHub")];
        let drives = [("Local Disk (C:)".to_string(), PathBuf::from(r"C:\"), 'd')];
        let items = nav_items(&pins, true, &drives, true);
        assert_eq!(
            labels(&items),
            ["Home", "-", "Desktop", "Recycle Bin", "GitHub", "-", "This PC", "Local Disk (C:)", "Network", "-", "Dock settings"]
        );
        assert!(items[2..5].iter().all(|i| i.is_pinned && i.icon.is_some()));
        assert!(!items[6].is_pinned);
        assert!(items.last().unwrap().opens_dock_settings);
    }

    #[test]
    fn the_recycle_bin_stays_reachable_when_it_is_not_pinned() {
        let items = nav_items(&[pin("GitHub", r"C:\GitHub")], true, &[], false);
        assert_eq!(labels(&items), ["Home", "-", "GitHub", "-", "This PC", "Network", "Recycle Bin", "-", "Dock settings"]);
    }

    fn com() {
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        }
    }

    #[test]
    #[ignore = "reads this account's Quick access"]
    fn live_read_lists_windows_pins() {
        com();
        for pin in read().unwrap() {
            println!("{} | {} | {:?}", pin.name, pin.path, pin.location());
        }
    }

    #[test]
    #[ignore = "pins and unpins a temporary folder in this account's Quick access"]
    fn live_pin_and_unpin_leaves_the_list_as_it_was() {
        com();
        let folder = std::env::temp_dir().join(format!("kimpor-pin-check-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let name = folder.to_string_lossy().into_owned();
        let before = read().unwrap();
        set(&name, true).unwrap();
        std::thread::sleep(std::time::Duration::from_secs(2));
        let pinned = read().unwrap();
        set(&name, false).unwrap();
        std::thread::sleep(std::time::Duration::from_secs(2));
        let after = read().unwrap();
        let _ = std::fs::remove_dir_all(&folder);
        assert!(find(&pinned, &Location::Path(folder.clone())).is_some(), "not pinned: {pinned:?}");
        assert_eq!(after, before);
    }

    #[test]
    fn stand_in_folders_carry_no_pin_mark() {
        let items = nav_items(&[pin("Desktop", r"C:\Users\a\Desktop")], false, &[], false);
        assert!(!items[2].is_pinned);
    }
}
