//! Self-drawn top bar: flat card background, 1px separator, history
//! back/forward buttons, dictionary-source capsule, compact search box and
//! the right-hand action strip drawn with the system Segoe Fluent Icons font.
//! No blur, no per-window custom shadow (DWM supplies the shadow together
//! with the rounded corners).

use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::*;

use crate::Theme;
use crate::dpi::scale_size;
use crate::i18n::strings;
use crate::window::wide;

/// Official Segoe Fluent Icons PUA codepoints (Microsoft Learn):
/// Volume E767, FavoriteStar E734, Pin E718, Settings E713,
/// MinimizeForeground ED6C, ChromeClose E8BB. Segoe MDL2 Assets keeps the
/// same codepoints and is used as the fallback on Windows 10.
const ACTION_GLYPHS: [u16; 6] = [0xE767, 0xE734, 0xE718, 0xE713, 0xED6C, 0xE8BB];
const ICON_FONT: &str = "Segoe Fluent Icons";
const FALLBACK_ICON_FONT: &str = "Segoe MDL2 Assets";

/// COLORREF (0x00BBGGRR) of #E11B22, the active pin colour.
const PIN_ACTIVE: u32 = 0x0022_1BE1;

pub(crate) fn paint(hdc: HDC, width: i32, dpi: u32, theme: Theme, pinned: bool) {
    let tokens = theme.tokens();
    let t = strings();
    let icon = scale_size((40, 40), dpi).0;
    let height = scale_size((920, 46), dpi).1;
    let rect = RECT { left: 0, top: 0, right: width, bottom: height };
    unsafe {
        let brush = CreateSolidBrush(tokens.card);
        if !brush.is_null() {
            FillRect(hdc, &rect, brush);
            DeleteObject(brush);
        }
        SetBkMode(hdc, 1); // TRANSPARENT
        SetTextColor(hdc, tokens.text);

        // History back / forward.
        draw_text(hdc, "<", 0, height);
        draw_text(hdc, ">", icon, height);

        // Dictionary-source capsule: rounded outline plus localized label.
        let capsule = RECT {
            left: icon * 2 + 2,
            top: scale_size((920, 7), dpi).1,
            right: icon * 8 - 2,
            bottom: scale_size((920, 39), dpi).1,
        };
        let pen = CreatePen(0, 1, tokens.text_secondary);
        if !pen.is_null() {
            let old_pen = SelectObject(hdc, pen);
            let r = scale_size((12, 12), dpi).0;
            RoundRect(hdc, capsule.left, capsule.top, capsule.right, capsule.bottom, r, r);
            SelectObject(hdc, old_pen);
            DeleteObject(pen);
        }
        let label = wide(t.topbar_dict);
        TextOutW(
            hdc,
            capsule.left + scale_size((10, 10), dpi).0,
            capsule.top + scale_size((6, 6), dpi).1,
            label.as_ptr(),
            label.len() as i32 - 1,
        );

        // Right-hand strip. Use the official icon font when available and
        // degrade to localized short labels if neither font is present.
        let font = icon_font(hdc, dpi);
        if let Some(font) = font {
            let old = SelectObject(hdc, font);
            let glyph_size = scale_size((20, 20), dpi).0;
            for (i, glyph) in ACTION_GLYPHS.iter().enumerate() {
                let ch = [*glyph];
                let x = width - icon * 6 + icon * i as i32 + (icon - glyph_size) / 2;
                let y = (height - glyph_size) / 2;
                if pinned && i == 2 { SetTextColor(hdc, PIN_ACTIVE); }
                TextOutW(hdc, x, y, ch.as_ptr(), 1);
                if pinned && i == 2 { SetTextColor(hdc, tokens.text); }
            }
            SelectObject(hdc, old);
            DeleteObject(font);
        } else {
            for (i, label) in [
                t.topbar_pronounce,
                t.topbar_favorite,
                t.topbar_pin,
                t.settings,
                "-",
                "x",
            ]
            .iter()
            .enumerate()
            {
                let text = wide(label);
                if pinned && i == 2 { SetTextColor(hdc, PIN_ACTIVE); }
                TextOutW(
                    hdc,
                    width - icon * 6 + icon * i as i32 + 4,
                    height / 3,
                    text.as_ptr(),
                    text.len() as i32 - 1,
                );
                if pinned && i == 2 { SetTextColor(hdc, tokens.text); }
            }
        }

        // 1px separator instead of a drop shadow.
        let sep = CreatePen(0, 1, tokens.text_secondary);
        if !sep.is_null() {
            let old = SelectObject(hdc, sep);
            MoveToEx(hdc, 0, height - 1, std::ptr::null_mut());
            LineTo(hdc, width, height - 1);
            SelectObject(hdc, old);
            DeleteObject(sep);
        }
    }
}

/// Create the icon font and verify GDI actually resolved that face name.
/// Returns None when the font is unavailable so the caller can degrade.
unsafe fn icon_font(hdc: HDC, dpi: u32) -> Option<HFONT> {
    for face in [ICON_FONT, FALLBACK_ICON_FONT] {
        let font = unsafe { create_icon_font(face, dpi) };
        if font.is_null() {
            continue;
        }
        unsafe {
            let old = SelectObject(hdc, font);
            let mut actual = [0u16; 32];
            GetTextFaceW(hdc, actual.len() as i32, actual.as_mut_ptr());
            SelectObject(hdc, old);
            let end = actual.iter().position(|&c| c == 0).unwrap_or(actual.len());
            let resolved = String::from_utf16_lossy(&actual[..end]);
            if resolved.eq_ignore_ascii_case(face) {
                return Some(font);
            }
            DeleteObject(font);
        }
    }
    None
}

unsafe fn create_icon_font(face: &str, dpi: u32) -> HFONT {
    let mut lf: LOGFONTW = unsafe { std::mem::zeroed() };
    lf.lfHeight = -scale_size((20, 20), dpi).0;
    let name = wide(face);
    for (dst, src) in lf.lfFaceName.iter_mut().zip(name.iter()) {
        *dst = *src;
    }
    unsafe { CreateFontIndirectW(&lf) }
}

unsafe fn draw_text(hdc: HDC, text: &str, x: i32, height: i32) {
    let w = wide(text);
    unsafe {
        TextOutW(hdc, x + 12, height / 3, w.as_ptr(), w.len() as i32 - 1);
    }
}

/// Logical bounds of the search box inside the top bar; used to place the
/// IME-capable edit control in a later pass.
pub(crate) fn search_box_rect(width: i32, dpi: u32) -> (i32, i32, i32, i32) {
    let icon = scale_size((40, 40), dpi).0;
    let left = icon * 8;
    let right = width - icon * 6;
    let top = scale_size((920, 8), dpi).1;
    let bottom = scale_size((920, 38), dpi).1;
    (left, top, right, bottom)
}
