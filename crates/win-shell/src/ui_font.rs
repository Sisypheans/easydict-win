//! Shared GDI font creation for shell chrome. Windows 11 typography guidance
//! uses Segoe UI with 14 px body text and recommends using the exact icon font
//! point sizes so PUA glyphs stay crisp.

use windows_sys::Win32::Graphics::Gdi::*;

use crate::window::wide;

/// Create a Segoe UI font with a negative pixel height (em height in pixels).
pub(crate) fn segoe_ui(_hdc: HDC, dpi: u32, px: i32, semibold: bool) -> HFONT {
    let height = crate::dpi::scale_size((920, px), dpi).1.max(8);
    let mut lf: LOGFONTW = unsafe { std::mem::zeroed() };
    lf.lfHeight = -height;
    lf.lfWeight = if semibold { 600 } else { 400 };
    lf.lfCharSet = DEFAULT_CHARSET;
    lf.lfOutPrecision = OUT_DEFAULT_PRECIS;
    lf.lfClipPrecision = CLIP_DEFAULT_PRECIS;
    lf.lfQuality = CLEARTYPE_QUALITY;
    lf.lfPitchAndFamily = DEFAULT_PITCH | FF_SWISS;
    let face = wide("Segoe UI");
    for (dst, src) in lf.lfFaceName.iter_mut().zip(face.iter()) {
        *dst = *src;
    }
    unsafe { CreateFontIndirectW(&lf) }
}
