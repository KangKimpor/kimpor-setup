//! Windows light / dark mode.

use crate::reg;
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize";

pub fn is_dark() -> bool {
    reg::dword(KEY, "AppsUseLightTheme") == Some(0)
}

pub fn set_dark(dark: bool) {
    let light = !dark as u32;
    reg::set_dword(KEY, "AppsUseLightTheme", light);
    reg::set_dword(KEY, "SystemUsesLightTheme", light);
    for topic in [w!("ImmersiveColorSet"), w!("WindowsThemeElement")] {
        unsafe {
            SendMessageTimeoutW(HWND_BROADCAST, WM_SETTINGCHANGE, WPARAM(0), LPARAM(topic.0 as isize), SMTO_ABORTIFHUNG | SMTO_NOTIMEOUTIFNOTHUNG, 60, None);
        }
    }
}
