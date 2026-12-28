//! Self-drawn top bar: flat card background, 1px separator, and a compact
//! search box. No blur, no per-window custom shadow (DWM supplies the shadow
//! together with the rounded corners).
//!
//! Icon glyphs are placeholders for the first skeleton pass; the hit-test
//! geometry in `window::action_from_point` is the functional contract.

use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::*;

use crate::Theme;
use crate::dpi::scale_size;

pub(crate) fn paint(hdc: HDC, width: i32, dpi: u32, theme: Theme) {
    let tokens = theme.tokens();
    let height = scale_size((920, 46), dpi).1;
    let rect = RECT { left: 0, top: 0, right: width, bottom: height };
    unsafe {
        let brush = CreateSolidBrush(tokens.card);
        if !brush.is_null() {
            FillRect(hdc, &rect, brush);
            DeleteObject(brush);
        }
        // 1px separator instead of a drop shadow.
        let pen = CreatePen(0, 1, tokens.text_secondary);
        if !pen.is_null() {
            let old = SelectObject(hdc, pen);
            MoveToEx(hdc, 0, height - 1, std::ptr::null_mut());
            LineTo(hdc, width, height - 1);
            SelectObject(hdc, old);
            DeleteObject(pen);
        }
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
