//! Self-drawn top bar: flat card background, 1px separator, history
//! back/forward buttons, dictionary-source capsule, compact search box and
//! the right-hand action strip. No blur, no per-window custom shadow (DWM
//! supplies the shadow together with the rounded corners).

use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::*;

use crate::Theme;
use crate::dpi::scale_size;
use crate::i18n::strings;

pub(crate) fn paint(hdc: HDC, width: i32, dpi: u32, theme: Theme) {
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
        let label = crate::window::wide(t.topbar_dict);
        TextOutW(hdc, capsule.left + scale_size((10, 10), dpi).0, capsule.top + scale_size((6, 6), dpi).1, label.as_ptr(), label.len() as i32 - 1);

        // Right-hand action labels (icons replace these in a later pass).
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
            let text = crate::window::wide(label);
            TextOutW(hdc, width - icon * 6 + icon * i as i32 + 4, height / 3, text.as_ptr(), text.len() as i32 - 1);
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

unsafe fn draw_text(hdc: HDC, text: &str, x: i32, height: i32) {
    let wide = crate::window::wide(text);
    unsafe {
        TextOutW(hdc, x + 12, height / 3, wide.as_ptr(), wide.len() as i32 - 1);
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
