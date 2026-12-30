//! Host-shell color tokens. Dictionary-provided HTML/CSS is never overridden
//! by these values; they only paint the Win32 shell (top bar, borders, menus).

/// COLORREF is 0x00BBGGRR. These helpers keep the tokens.toml hex values
/// readable while producing the layout Win32 GDI expects.
fn colorref(hex: &str) -> u32 {
    let s = hex.trim_start_matches('#');
    let r = u8::from_str_radix(&s[0..2], 16).unwrap_or(0) as u32;
    let g = u8::from_str_radix(&s[2..4], 16).unwrap_or(0) as u32;
    let b = u8::from_str_radix(&s[4..6], 16).unwrap_or(0) as u32;
    r | (g << 8) | (b << 16)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Theme {
    Light,
    Dark,
    HighContrast,
}

#[derive(Debug, Clone, Copy)]
pub struct ColorTokens {
    pub surface: u32,
    pub card: u32,
    pub text: u32,
    pub text_secondary: u32,
    /// 0.09 in light mode, 0.11 in dark mode.
    pub border_alpha: f32,
}

impl Theme {
    pub fn tokens(self) -> ColorTokens {
        match self {
            Theme::Light => ColorTokens {
                surface: colorref("#F3F3F3"),
                card: colorref("#FFFFFF"),
                text: colorref("#1A1A1A"),
                text_secondary: colorref("#5C5C5C"),
                border_alpha: 0.09,
            },
            Theme::Dark => ColorTokens {
                surface: colorref("#202020"),
                card: colorref("#2B2B2B"),
                text: colorref("#F3F3F3"),
                text_secondary: colorref("#A6A6A6"),
                border_alpha: 0.11,
            },
            // High contrast must use system colors; the app replaces these
            // tokens via GetSysColor when SPI_GETHIGHCONTRAST reports on.
            Theme::HighContrast => ColorTokens {
                surface: 0,
                card: 0,
                text: 0,
                text_secondary: 0,
                border_alpha: 1.0,
            },
        }
    }

    }

pub fn system_uses_dark() -> bool {
    use windows_sys::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
    let subkey: Vec<u16> = "Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"
        .encode_utf16().chain(std::iter::once(0)).collect();
    let value: Vec<u16> = "AppsUseLightTheme"
        .encode_utf16().chain(std::iter::once(0)).collect();
    let mut data: u32 = 1;
    let mut size = std::mem::size_of::<u32>() as u32;
    let rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_DWORD,
            std::ptr::null_mut(),
            &mut data as *mut u32 as *mut std::ffi::c_void,
            &mut size,
        )
    };
    rc == 0 && data == 0
}

impl Theme {
    /// Resolve the persisted Android-style mode (`system`/`light`/`dark`).
    pub fn from_mode(mode: &str) -> Self {
        match mode.trim().to_ascii_lowercase().as_str() {
            "light" => Theme::Light,
            "dark" => Theme::Dark,
            _ => if system_uses_dark() { Theme::Dark } else { Theme::Light },
        }
    }

    pub fn is_dark(self) -> bool {
        matches!(self, Theme::Dark)
    }
}
