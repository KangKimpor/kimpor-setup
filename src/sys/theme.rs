//! Windows light / dark mode.

use crate::reg;
use windows::core::w;
use windows::Win32::Foundation::*;
use windows::Win32::UI::WindowsAndMessaging::*;

const KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize";

pub fn is_dark() -> bool {
    reg::dword(KEY, "AppsUseLightTheme") == Some(0)
}

pub fn accent(dark: bool) -> crate::gfx::Color {
    use windows::Win32::Graphics::Dwm::DwmGetColorizationColor;
    let (mut argb, mut opaque) = (0u32, windows::core::BOOL(0));
    if unsafe { DwmGetColorizationColor(&mut argb, &mut opaque) }.is_ok() && argb & 0x00ff_ffff != 0 {
        let channel = |shift: u32| {
            let value = ((argb >> shift) & 255) as f32 / 255.0;
            if dark { value * 0.65 + 0.35 } else { value }
        };
        return [channel(16), channel(8), channel(0), 1.0];
    }
    if dark { [0.38, 0.80, 1.0, 1.0] } else { [0.0, 0.40, 0.75, 1.0] }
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
