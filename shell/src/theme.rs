//! System Light / Dark theme and Windows 11 color palette for Direct2D rendering.

use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Dwm::{
    DwmGetColorizationColor, DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DWMWCP_ROUND, DWM_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::System::Registry::*;

const PERSONALIZE_KEY: PCWSTR =
    w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");

pub const fn rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

/// Windows 11 palette derived from system Light/Dark preference and DWM accent color.
#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub is_dark: bool,
    pub taskbar_bg: D2D1_COLOR_F,
    pub taskbar_border: D2D1_COLOR_F,
    pub surface_bg: D2D1_COLOR_F,
    pub surface_footer: D2D1_COLOR_F,
    pub surface_border: D2D1_COLOR_F,
    pub item_hover: D2D1_COLOR_F,
    pub item_active: D2D1_COLOR_F,
    pub search_bg: D2D1_COLOR_F,
    pub search_border: D2D1_COLOR_F,
    pub text_primary: D2D1_COLOR_F,
    pub text_secondary: D2D1_COLOR_F,
    pub text_muted: D2D1_COLOR_F,
    pub accent: D2D1_COLOR_F,
    pub indicator_inactive: D2D1_COLOR_F,
    pub selection_fill: D2D1_COLOR_F,
    pub selection_border: D2D1_COLOR_F,
    pub close_hover: D2D1_COLOR_F,
}

impl Theme {
    pub fn from_system() -> Self {
        let dark = system_uses_dark_theme();
        let accent = read_accent_color(dark);
        Self::build(dark, accent)
    }

    pub fn build(is_dark: bool, accent: D2D1_COLOR_F) -> Self {
        if is_dark {
            Self {
                is_dark: true,
                taskbar_bg: rgba(32, 32, 32, 0.96),
                taskbar_border: rgba(255, 255, 255, 0.08),
                surface_bg: rgba(36, 36, 36, 0.98),
                surface_footer: rgba(28, 28, 28, 0.98),
                surface_border: rgba(255, 255, 255, 0.09),
                item_hover: rgba(255, 255, 255, 0.07),
                item_active: rgba(255, 255, 255, 0.11),
                search_bg: rgba(24, 24, 24, 1.0),
                search_border: rgba(255, 255, 255, 0.14),
                text_primary: rgba(255, 255, 255, 1.0),
                text_secondary: rgba(210, 210, 210, 1.0),
                text_muted: rgba(155, 155, 155, 1.0),
                accent,
                indicator_inactive: rgba(154, 154, 154, 1.0),
                selection_fill: rgba(96, 205, 255, 0.24),
                selection_border: rgba(96, 205, 255, 0.72),
                close_hover: rgba(196, 43, 28, 0.92),
            }
        } else {
            Self {
                is_dark: false,
                taskbar_bg: rgba(243, 243, 243, 0.96),
                taskbar_border: rgba(0, 0, 0, 0.08),
                surface_bg: rgba(247, 247, 247, 0.98),
                surface_footer: rgba(238, 238, 238, 0.98),
                surface_border: rgba(0, 0, 0, 0.09),
                item_hover: rgba(0, 0, 0, 0.05),
                item_active: rgba(255, 255, 255, 0.85),
                search_bg: rgba(255, 255, 255, 1.0),
                search_border: rgba(0, 0, 0, 0.12),
                text_primary: rgba(24, 24, 24, 1.0),
                text_secondary: rgba(92, 92, 92, 1.0),
                text_muted: rgba(128, 128, 128, 1.0),
                accent,
                indicator_inactive: rgba(122, 122, 122, 1.0),
                selection_fill: rgba(0, 103, 192, 0.20),
                selection_border: rgba(0, 103, 192, 0.68),
                close_hover: rgba(196, 43, 28, 0.92),
            }
        }
    }
}

pub fn system_uses_dark_theme() -> bool {
    if let Some(v) = read_hkcu_dword(PERSONALIZE_KEY, w!("SystemUsesLightTheme")) {
        return v == 0;
    }
    if let Some(v) = read_hkcu_dword(PERSONALIZE_KEY, w!("AppsUseLightTheme")) {
        return v == 0;
    }
    true
}

fn read_accent_color(dark: bool) -> D2D1_COLOR_F {
    let mut argb = 0u32;
    let mut opaque = BOOL(0);
    if unsafe { DwmGetColorizationColor(&mut argb, &mut opaque) }.is_ok() {
        let r = ((argb >> 16) & 0xFF) as u8;
        let g = ((argb >> 8) & 0xFF) as u8;
        let b = (argb & 0xFF) as u8;
        // Ensure legible accent brightness on dark surfaces.
        if dark {
            let luma = 0.2126 * r as f32 + 0.7152 * g as f32 + 0.0722 * b as f32;
            if luma < 90.0 {
                return rgba(96, 205, 255, 1.0);
            }
        }
        return rgba(r, g, b, 1.0);
    }
    if dark {
        rgba(96, 205, 255, 1.0)
    } else {
        rgba(0, 103, 192, 1.0)
    }
}

pub fn read_hkcu_dword(subkey: PCWSTR, value: PCWSTR) -> Option<u32> {
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, subkey, Some(0), KEY_QUERY_VALUE, &mut key)
            != windows::Win32::Foundation::ERROR_SUCCESS
        {
            return None;
        }
        let mut data = 0u32;
        let mut size = std::mem::size_of::<u32>() as u32;
        let mut kind = REG_VALUE_TYPE::default();
        let ok = RegQueryValueExW(
            key,
            value,
            None,
            Some(&mut kind),
            Some((&mut data as *mut u32).cast()),
            Some(&mut size),
        ) == windows::Win32::Foundation::ERROR_SUCCESS
            && kind == REG_DWORD;
        let _ = RegCloseKey(key);
        ok.then_some(data)
    }
}

pub fn apply_dwm_style(hwnd: HWND, is_dark: bool, rounded: bool) {
    unsafe {
        let dark = BOOL::from(is_dark);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark as *const BOOL).cast(),
            std::mem::size_of::<BOOL>() as u32,
        );
        let pref: DWM_WINDOW_CORNER_PREFERENCE = if rounded {
            DWMWCP_ROUND
        } else {
            DWMWCP_DONOTROUND
        };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&pref as *const DWM_WINDOW_CORNER_PREFERENCE).cast(),
            std::mem::size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );
    }
}
