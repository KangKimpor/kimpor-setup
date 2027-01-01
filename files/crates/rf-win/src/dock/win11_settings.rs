//! Read-only reader for Windows 11's own taskbar settings (`Settings > Personalisation > Taskbar`).
//!
//! Never writes to the registry. Watches the three keys on a background thread with `RegNotifyChangeKeyValue`
//! so changes made in Windows Settings take effect immediately.

use std::sync::{Mutex, Once, OnceLock};

use windows_registry::CURRENT_USER;

/// How the taskbar search control is configured (`SearchboxTaskbarMode`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SearchBoxMode {
    Hidden,
    IconOnly,
    Box,
    IconAndLabel,
}

/// Windows High Contrast state (`SPI_GETHIGHCONTRAST` + system colours in `0xRRGGBB`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct HighContrast {
    pub enabled: bool,
    pub bg: u32,
    pub text: u32,
    pub highlight: u32,
}

/// Converts a Win32 `COLORREF` (`0x00BBGGRR`) into `0xRRGGBB`.
pub const fn colorref_to_rgb(colorref: u32) -> u32 {
    let r = colorref & 0xFF;
    let g = (colorref >> 8) & 0xFF;
    let b = (colorref >> 16) & 0xFF;
    (r << 16) | (g << 8) | b
}

/// Pure parser for `HIGHCONTRASTW.dwFlags` and `COLOR_WINDOW` / `COLOR_WINDOWTEXT` / `COLOR_HIGHLIGHT`.
pub const fn parse_high_contrast(flags: u32, bg_colorref: u32, fg_colorref: u32, hi_colorref: u32) -> HighContrast {
    const HCF_HIGHCONTRASTON: u32 = 0x0000_0001;
    let enabled = (flags & HCF_HIGHCONTRASTON) != 0;
    HighContrast {
        enabled,
        bg: colorref_to_rgb(bg_colorref),
        text: colorref_to_rgb(fg_colorref),
        highlight: colorref_to_rgb(hi_colorref),
    }
}

/// Reads Windows' High Contrast mode and system colours (read-only).
pub fn read_high_contrast() -> HighContrast {
    use windows::Win32::Graphics::Gdi::{COLOR_HIGHLIGHT, COLOR_WINDOW, COLOR_WINDOWTEXT, GetSysColor};
    use windows::Win32::UI::Accessibility::{HIGHCONTRASTW, HCF_HIGHCONTRASTON};
    use windows::Win32::UI::WindowsAndMessaging::{SPI_GETHIGHCONTRAST, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW};
    let mut hc = HIGHCONTRASTW { cbSize: std::mem::size_of::<HIGHCONTRASTW>() as u32, ..Default::default() };
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            hc.cbSize,
            Some((&mut hc as *mut HIGHCONTRASTW).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .is_ok();
    let flags = if ok { hc.dwFlags.0 & HCF_HIGHCONTRASTON.0 } else { 0 };
    let bg = unsafe { GetSysColor(COLOR_WINDOW) };
    let fg = unsafe { GetSysColor(COLOR_WINDOWTEXT) };
    let hi = unsafe { GetSysColor(COLOR_HIGHLIGHT) };
    parse_high_contrast(flags, bg, fg, hi)
}

/// Snapshot of Windows 11's own taskbar settings (read-only).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Win11TaskbarSettings {
    /// `HKCU\Software\Microsoft\Windows\CurrentVersion\Search` -> `SearchboxTaskbarMode` (0 hidden, 1 icon, 2 box, 3 icon+label).
    pub search_mode: SearchBoxMode,
    /// `Explorer\Advanced` -> `ShowTaskViewButton` (default true).
    pub show_task_view: bool,
    /// `Explorer\Advanced` -> `TaskbarAl` (0 left, 1 or missing centre).
    pub align_center: bool,
    /// `Explorer\Advanced` -> `ShowSecondsInSystemClock` (default false).
    pub show_seconds: bool,
    /// `Explorer\Advanced` -> `TaskbarGlomLevel` (0 always combine, 1 when full, 2 never combine).
    pub glom_level: u32,
    /// `Explorer\Advanced` -> `TaskbarSd` (Show desktop strip at far corner, default true).
    pub show_desktop: bool,
    /// `Explorer\Advanced` -> `TaskbarBadges` (default true).
    pub badges: bool,
    /// `Explorer\Advanced` -> `TaskbarFlashing` (default true).
    pub flashing: bool,
    /// `Explorer\Advanced` -> `ShowNotificationIcon` (the bell beside the clock: 1 shown, missing hidden, as on build 26300).
    pub bell: bool,
    /// `Themes\Personalize` -> `SystemUsesLightTheme` (0 dark, else light).
    pub dark: bool,
    /// `Themes\Personalize` -> `EnableTransparency` (0 off, else on).
    pub transparency: bool,
    /// `Themes\Personalize` -> `ColorPrevalence` (1 accent colour on taskbar, else off).
    pub accent_on_taskbar: bool,
    /// `Explorer\Advanced\TaskbarDeveloperSettings` -> `TaskbarEndTask` (1 shows "End task" in taskbar app menu).
    pub end_task: bool,
    /// Windows High Contrast state and system colours (`SPI_GETHIGHCONTRAST`).
    pub high_contrast: HighContrast,
}

impl Default for Win11TaskbarSettings {
    fn default() -> Self {
        Self {
            search_mode: SearchBoxMode::Box,
            show_task_view: true,
            align_center: true,
            show_seconds: false,
            glom_level: 0,
            show_desktop: true,
            badges: true,
            flashing: true,
            bell: false,
            dark: false,
            transparency: true,
            accent_on_taskbar: false,
            end_task: false,
            high_contrast: HighContrast::default(),
        }
    }
}

/// Pure parser from raw optional DWORD values read from the registry.
pub fn parse(
    search_mode: Option<u32>,
    show_task_view: Option<u32>,
    taskbar_al: Option<u32>,
    show_seconds: Option<u32>,
    glom_level: Option<u32>,
    show_desktop: Option<u32>,
    badges: Option<u32>,
    flashing: Option<u32>,
    system_light_theme: Option<u32>,
    enable_transparency: Option<u32>,
    color_prevalence: Option<u32>,
    end_task: Option<u32>,
) -> Win11TaskbarSettings {
    Win11TaskbarSettings {
        search_mode: match search_mode {
            Some(0) => SearchBoxMode::Hidden,
            Some(1) => SearchBoxMode::IconOnly,
            Some(3) => SearchBoxMode::IconAndLabel,
            _ => SearchBoxMode::Box,
        },
        show_task_view: show_task_view != Some(0),
        align_center: taskbar_al != Some(0),
        show_seconds: show_seconds == Some(1),
        glom_level: glom_level.unwrap_or(0).min(2),
        show_desktop: show_desktop != Some(0),
        badges: badges != Some(0),
        flashing: flashing != Some(0),
        bell: false,
        dark: crate::accent::dark_from_value(system_light_theme),
        transparency: crate::accent::transparency_from_value(enable_transparency),
        accent_on_taskbar: color_prevalence == Some(1),
        end_task: end_task == Some(1),
        high_contrast: HighContrast::default(),
    }
}

fn read_u32(subkey: &str, name: &str) -> Option<u32> {
    CURRENT_USER.open(subkey).ok()?.get_u32(name).ok()
}

const KEY_SEARCH: &str = r"Software\Microsoft\Windows\CurrentVersion\Search";
const KEY_ADVANCED: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced";
const KEY_PERSONALIZE: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
const KEY_DEV_SETTINGS: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced\TaskbarDeveloperSettings";

/// Reads all Windows 11 taskbar settings directly from HKCU (read-only) plus High Contrast state.
pub fn read_live() -> Win11TaskbarSettings {
    let mut s = parse(
        read_u32(KEY_SEARCH, "SearchboxTaskbarMode"),
        read_u32(KEY_ADVANCED, "ShowTaskViewButton"),
        read_u32(KEY_ADVANCED, "TaskbarAl"),
        read_u32(KEY_ADVANCED, "ShowSecondsInSystemClock"),
        read_u32(KEY_ADVANCED, "TaskbarGlomLevel"),
        read_u32(KEY_ADVANCED, "TaskbarSd"),
        read_u32(KEY_ADVANCED, "TaskbarBadges"),
        read_u32(KEY_ADVANCED, "TaskbarFlashing"),
        read_u32(KEY_PERSONALIZE, "SystemUsesLightTheme"),
        read_u32(KEY_PERSONALIZE, "EnableTransparency"),
        read_u32(KEY_PERSONALIZE, "ColorPrevalence"),
        read_u32(KEY_DEV_SETTINGS, "TaskbarEndTask"),
    );
    s.bell = read_u32(KEY_ADVANCED, "ShowNotificationIcon") == Some(1);
    s.high_contrast = read_high_contrast();
    s
}

fn cache() -> &'static Mutex<Win11TaskbarSettings> {
    static CACHE: OnceLock<Mutex<Win11TaskbarSettings>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(read_live()))
}

/// Returns the cached snapshot of Windows 11's taskbar settings (cheap lock, zero registry I/O on frame paint).
pub fn current() -> Win11TaskbarSettings {
    *cache().lock().unwrap_or_else(|p| p.into_inner())
}

/// Forces an immediate read-only refresh from the registry. Returns `true` if any value changed.
pub fn refresh() -> bool {
    let next = read_live();
    let mut guard = cache().lock().unwrap_or_else(|p| p.into_inner());
    let changed = *guard != next;
    *guard = next;
    changed
}

/// Starts a single background watcher thread using `RegNotifyChangeKeyValue` on the three taskbar settings keys.
/// Invokes `on_change` whenever any key changes and the parsed snapshot differs.
pub fn watch(on_change: impl Fn(Win11TaskbarSettings) + Send + Sync + 'static) {
    static STARTED: Once = Once::new();
    let cb = std::sync::Arc::new(on_change);
    STARTED.call_once(move || {
        std::thread::Builder::new()
            .name("rf-win11-taskbar-watch".into())
            .spawn(move || watch_loop(cb))
            .ok();
    });
}

fn watch_loop(on_change: std::sync::Arc<impl Fn(Win11TaskbarSettings) + Send + Sync + 'static>) {
    use windows::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_NOTIFY, REG_NOTIFY_CHANGE_LAST_SET, RegCloseKey, RegNotifyChangeKeyValue,
        RegOpenKeyExW,
    };
    use windows::Win32::System::Threading::{CreateEventW, WaitForMultipleObjects, INFINITE};
    use windows::core::w;

    let keys = [
        w!(r"Software\Microsoft\Windows\CurrentVersion\Search"),
        w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced"),
        w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
        w!(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced\TaskbarDeveloperSettings"),
    ];
    let mut hkeys = [HKEY::default(); 4];
    let mut events = Vec::with_capacity(4);
    let mut pairs = Vec::with_capacity(4);

    for (i, path) in keys.iter().enumerate() {
        let ok = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, *path, Some(0), KEY_NOTIFY, &mut hkeys[i]) }.is_ok();
        if !ok {
            continue;
        }
        if let Ok(ev) = unsafe { CreateEventW(None, false, false, None) } {
            let reg = unsafe {
                RegNotifyChangeKeyValue(hkeys[i], false, REG_NOTIFY_CHANGE_LAST_SET, Some(ev), true)
            };
            if reg.is_ok() {
                events.push(ev);
                pairs.push((hkeys[i], ev));
            } else {
                unsafe {
                    let _ = CloseHandle(ev);
                    let _ = RegCloseKey(hkeys[i]);
                }
            }
        } else {
            unsafe {
                let _ = RegCloseKey(hkeys[i]);
            }
        }
    }
    if events.is_empty() {
        return;
    }
    loop {
        let res = unsafe { WaitForMultipleObjects(&events, false, INFINITE) };
        let idx = res.0.wrapping_sub(WAIT_OBJECT_0.0) as usize;
        if idx >= pairs.len() {
            break;
        }
        let (hkey, ev) = pairs[idx];
        let _ = unsafe { RegNotifyChangeKeyValue(hkey, false, REG_NOTIFY_CHANGE_LAST_SET, Some(ev), true) };
        if refresh() {
            on_change(current());
        }
    }
    for (hkey, ev) in pairs {
        unsafe {
            let _ = CloseHandle(ev);
            let _ = RegCloseKey(hkey);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_matches_windows_11_defaults_and_overrides() {
        let def = parse(None, None, None, None, None, None, None, None, None, None, None, None);
        assert_eq!(def.search_mode, SearchBoxMode::Box);
        assert!(def.show_task_view);
        assert!(def.align_center);
        assert!(!def.show_seconds);
        assert_eq!(def.glom_level, 0);
        assert!(def.show_desktop);
        assert!(def.badges);
        assert!(def.flashing);
        assert!(!def.dark);
        assert!(def.transparency);
        assert!(!def.accent_on_taskbar);
        assert!(!def.end_task);

        let user_pc = parse(Some(0), Some(1), None, Some(0), None, None, Some(1), Some(1), Some(0), Some(1), Some(0), Some(0));
        assert_eq!(user_pc.search_mode, SearchBoxMode::Hidden);
        assert!(user_pc.show_task_view);
        assert!(user_pc.align_center);
        assert!(!user_pc.show_seconds);
        assert!(user_pc.show_desktop);
        assert!(user_pc.badges);
        assert!(user_pc.flashing);
        assert!(user_pc.dark);
        assert!(user_pc.transparency);
        assert!(!user_pc.accent_on_taskbar);
        assert!(!user_pc.end_task);

        let custom = parse(Some(1), Some(0), Some(0), Some(1), Some(2), Some(0), Some(0), Some(0), Some(1), Some(0), Some(1), Some(1));
        assert_eq!(custom.search_mode, SearchBoxMode::IconOnly);
        assert!(!custom.show_task_view);
        assert!(!custom.align_center);
        assert!(custom.show_seconds);
        assert_eq!(custom.glom_level, 2);
        assert!(!custom.show_desktop);
        assert!(!custom.badges);
        assert!(!custom.flashing);
        assert!(!custom.dark);
        assert!(!custom.transparency);
        assert!(custom.accent_on_taskbar);
        assert!(custom.end_task);
    }

    #[test]
    fn parse_high_contrast_converts_flags_and_colorrefs() {
        let off = parse_high_contrast(0, 0x0010_2030, 0x00AA_BBCC, 0x0001_0203);
        assert!(!off.enabled);
        assert_eq!(off.bg, 0x302010);
        assert_eq!(off.text, 0xCCBBAA);
        assert_eq!(off.highlight, 0x030201);

        let on = parse_high_contrast(1, 0x0000_0000, 0x0000_FFFF, 0x00FF_FF00);
        assert!(on.enabled);
        assert_eq!(on.bg, 0x000000);
        assert_eq!(on.text, 0xFFFF00);
        assert_eq!(on.highlight, 0x00FFFF);
    }

    #[test]
    fn live_settings_are_readable() {
        let _ = read_live();
    }
}
