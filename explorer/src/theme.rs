//! Windows 11 Light & Dark theme palette, system accent color, and DWM Mica/corner helpers.

use kimpor_common::{config_dir, read_style, Style};
use windows::core::{BOOL, HSTRING, PCWSTR};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmGetColorizationColor, DwmSetWindowAttribute,
    DWMWA_SYSTEMBACKDROP_TYPE, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND, DWM_WINDOW_CORNER_PREFERENCE,
};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::UI::Controls::MARGINS;

#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub dark: bool,
    pub style: Option<Style>,
    /// When Mica is active, titlebar clears to transparent; otherwise uses `mica_fallback`.
    pub mica_fallback: D2D1_COLOR_F,
    pub tab_active_bg: D2D1_COLOR_F,
    pub tab_hover_bg: D2D1_COLOR_F,
    pub nav_bar_bg: D2D1_COLOR_F,
    pub command_bar_bg: D2D1_COLOR_F,
    pub nav_pane_bg: D2D1_COLOR_F,
    pub content_bg: D2D1_COLOR_F,
    pub status_bar_bg: D2D1_COLOR_F,
    pub card_bg: D2D1_COLOR_F,
    pub card_hover_bg: D2D1_COLOR_F,
    pub input_bg: D2D1_COLOR_F,
    pub input_border: D2D1_COLOR_F,
    pub menu_bg: D2D1_COLOR_F,
    pub border: D2D1_COLOR_F,
    pub border_subtle: D2D1_COLOR_F,
    pub text_primary: D2D1_COLOR_F,
    pub text_secondary: D2D1_COLOR_F,
    pub text_disabled: D2D1_COLOR_F,
    pub item_hover: D2D1_COLOR_F,
    pub item_selected: D2D1_COLOR_F,
    pub item_selected_hover: D2D1_COLOR_F,
    pub accent: D2D1_COLOR_F,
    pub accent_soft: D2D1_COLOR_F,
    pub accent_border: D2D1_COLOR_F,
    pub danger: D2D1_COLOR_F,
    pub close_hover: D2D1_COLOR_F,
    pub drive_bar_track: D2D1_COLOR_F,
    pub scrollbar_thumb: D2D1_COLOR_F,
    pub scrollbar_thumb_hover: D2D1_COLOR_F,
}

const fn rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a,
    }
}

const fn rgb(r: u8, g: u8, b: u8) -> D2D1_COLOR_F {
    rgba(r, g, b, 1.0)
}

pub fn system_is_dark() -> bool {
    let key = HSTRING::from(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let val = HSTRING::from("AppsUseLightTheme");
    let mut data = 1u32;
    let mut size = size_of::<u32>() as u32;
    unsafe {
        let res = RegGetValueW(
            HKEY_CURRENT_USER,
            &key,
            PCWSTR(val.as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some((&mut data as *mut u32).cast()),
            Some(&mut size),
        );
        if res.is_ok() {
            return data == 0;
        }
    }
    false
}

pub fn system_accent(dark: bool) -> D2D1_COLOR_F {
    unsafe {
        let mut argb = 0u32;
        let mut opaque = BOOL(0);
        if DwmGetColorizationColor(&mut argb, &mut opaque).is_ok() && (argb & 0x00FF_FFFF) != 0 {
            let r = ((argb >> 16) & 0xFF) as f32 / 255.0;
            let g = ((argb >> 8) & 0xFF) as f32 / 255.0;
            let b = (argb & 0xFF) as f32 / 255.0;
            // Lighten slightly in dark mode for Win11 AccentLight2 legibility.
            if dark {
                return D2D1_COLOR_F {
                    r: (r * 0.65 + 0.35).min(1.0),
                    g: (g * 0.65 + 0.35).min(1.0),
                    b: (b * 0.65 + 0.35).min(1.0),
                    a: 1.0,
                };
            }
            return D2D1_COLOR_F { r, g, b, a: 1.0 };
        }
    }
    if dark {
        rgb(96, 205, 255)
    } else {
        rgb(0, 103, 192)
    }
}

impl Theme {
    pub fn current() -> Self {
        let mut theme = Self::for_mode(system_is_dark());
        theme.style = read_style(&config_dir());
        if theme.glass() {
            theme.mica_fallback = if theme.dark { rgb(40, 40, 45) } else { rgb(237, 239, 245) };
            let chrome = if theme.dark { rgba(39, 39, 45, 0.62) } else { rgba(250, 251, 255, 0.66) };
            theme.nav_pane_bg = chrome;
            theme.nav_bar_bg = chrome;
            theme.command_bar_bg = chrome;
            theme.tab_active_bg = if theme.dark { rgba(255, 255, 255, 0.10) } else { rgba(255, 255, 255, 0.80) };
            theme.item_selected = D2D1_COLOR_F { a: if theme.dark { 0.31 } else { 0.20 }, ..theme.accent };
            theme.item_selected_hover = D2D1_COLOR_F { a: if theme.dark { 0.39 } else { 0.26 }, ..theme.accent };
        }
        theme
    }

    pub fn for_mode(dark: bool) -> Self {
        let accent = system_accent(dark);
        if dark {
            Self {
                dark: true,
                style: None,
                mica_fallback: rgb(32, 32, 32),
                tab_active_bg: rgba(44, 44, 44, 0.96),
                tab_hover_bg: rgba(255, 255, 255, 0.06),
                nav_bar_bg: rgba(44, 44, 44, 0.96),
                command_bar_bg: rgba(36, 36, 36, 0.96),
                nav_pane_bg: rgba(32, 32, 32, 0.72),
                content_bg: rgba(25, 25, 25, 0.97),
                status_bar_bg: rgba(32, 32, 32, 0.96),
                card_bg: rgba(255, 255, 255, 0.05),
                card_hover_bg: rgba(255, 255, 255, 0.09),
                input_bg: rgba(255, 255, 255, 0.06),
                input_border: rgba(255, 255, 255, 0.12),
                menu_bg: rgb(44, 44, 44),
                border: rgba(255, 255, 255, 0.09),
                border_subtle: rgba(255, 255, 255, 0.06),
                text_primary: rgba(255, 255, 255, 0.96),
                text_secondary: rgba(255, 255, 255, 0.66),
                text_disabled: rgba(255, 255, 255, 0.36),
                item_hover: rgba(255, 255, 255, 0.06),
                item_selected: rgba(255, 255, 255, 0.12),
                item_selected_hover: rgba(255, 255, 255, 0.16),
                accent,
                accent_soft: D2D1_COLOR_F { a: 0.24, ..accent },
                accent_border: D2D1_COLOR_F { a: 0.75, ..accent },
                danger: rgb(228, 76, 76),
                close_hover: rgb(196, 43, 28),
                drive_bar_track: rgba(255, 255, 255, 0.14),
                scrollbar_thumb: rgba(255, 255, 255, 0.30),
                scrollbar_thumb_hover: rgba(255, 255, 255, 0.50),
            }
        } else {
            Self {
                dark: false,
                style: None,
                mica_fallback: rgb(232, 236, 241),
                tab_active_bg: rgba(247, 249, 252, 0.98),
                tab_hover_bg: rgba(0, 0, 0, 0.045),
                nav_bar_bg: rgba(247, 249, 252, 0.98),
                command_bar_bg: rgba(243, 245, 248, 0.97),
                nav_pane_bg: rgba(243, 245, 249, 0.72),
                content_bg: rgba(255, 255, 255, 0.98),
                status_bar_bg: rgba(243, 245, 248, 0.98),
                card_bg: rgba(0, 0, 0, 0.025),
                card_hover_bg: rgba(0, 0, 0, 0.055),
                input_bg: rgba(255, 255, 255, 0.92),
                input_border: rgba(0, 0, 0, 0.10),
                menu_bg: rgb(249, 249, 249),
                border: rgba(0, 0, 0, 0.08),
                border_subtle: rgba(0, 0, 0, 0.05),
                text_primary: rgba(24, 24, 24, 0.95),
                text_secondary: rgba(24, 24, 24, 0.62),
                text_disabled: rgba(24, 24, 24, 0.36),
                item_hover: rgba(0, 0, 0, 0.04),
                item_selected: rgba(0, 103, 192, 0.12),
                item_selected_hover: rgba(0, 103, 192, 0.18),
                accent,
                accent_soft: D2D1_COLOR_F { a: 0.18, ..accent },
                accent_border: D2D1_COLOR_F { a: 0.72, ..accent },
                danger: rgb(196, 43, 28),
                close_hover: rgb(196, 43, 28),
                drive_bar_track: rgba(0, 0, 0, 0.10),
                scrollbar_thumb: rgba(0, 0, 0, 0.28),
                scrollbar_thumb_hover: rgba(0, 0, 0, 0.48),
            }
        }
    }

    pub fn glass(self) -> bool {
        self.style == Some(Style::MacGlass)
    }

    pub fn row_radius(self) -> f32 {
        if self.glass() { 9.0 } else { 5.0 }
    }

    pub fn input_radius(self) -> f32 {
        if self.glass() { 11.0 } else { 6.0 }
    }

    pub fn nav_row_height(self) -> f32 {
        if self.glass() { 37.0 } else { crate::layout::NAV_ROW_H }
    }

    pub fn nav_inset(self) -> f32 {
        if self.glass() { 11.0 } else { 8.0 }
    }

    pub fn edit_bg_colorref(&self) -> u32 {
        if self.dark {
            0x0033_3333
        } else {
            0x00FF_FFFF
        }
    }

    pub fn edit_fg_colorref(&self) -> u32 {
        if self.dark {
            0x00F5_F5F5
        } else {
            0x001A_1A1A
        }
    }
}

/// Applies the selected system backdrop, rounded corners, and dark/light titlebar mode.
/// Returns `true` if Windows 11 system backdrop succeeded.
pub fn apply_window_backdrop(hwnd: HWND, theme: Theme) -> bool {
    unsafe {
        let dark_flag = BOOL::from(theme.dark);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark_flag as *const BOOL).cast(),
            size_of::<BOOL>() as u32,
        );

        let corner: DWM_WINDOW_CORNER_PREFERENCE = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&corner as *const DWM_WINDOW_CORNER_PREFERENCE).cast(),
            size_of::<DWM_WINDOW_CORNER_PREFERENCE>() as u32,
        );

        let margins = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);

        use windows::Win32::Graphics::Dwm::{DWMSBT_TABBEDWINDOW, DWMSBT_TRANSIENTWINDOW};
        // Desktop Acrylic blurs the glass chrome. Mica Alt supplies the Windows 11 palette.
        let backdrop = if theme.glass() { DWMSBT_TRANSIENTWINDOW } else { DWMSBT_TABBEDWINDOW };
        if DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            (&raw const backdrop).cast(),
            size_of::<u32>() as u32,
        )
        .is_ok()
        {
            return true;
        }
        let mica: u32 = 2;
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_SYSTEMBACKDROP_TYPE,
            (&mica as *const u32).cast(),
            size_of::<u32>() as u32,
        )
        .is_ok()
    }
}
