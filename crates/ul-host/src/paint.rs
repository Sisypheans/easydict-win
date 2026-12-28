//! CPU Surface -> GDI painting.
//!
//! Uses the default BitmapSurface with incremental dirty-rectangle blits via
//! `StretchDIBits`; no custom `ulPlatformSetSurfaceDefinition`. Ultralight's
//! default bitmap is BGRA8 (sRGB, premultiplied alpha), which matches a 32bpp
//! top-down `BI_RGB` DIB: GDI ignores the alpha byte on our opaque popup.
//!
//! `ulConfigSetBitmapRowAlignment` defaults to 16 (SSE2), so
//! `ulBitmapGetRowBytes()` is generally larger than `width * 4`. GDI derives
//! the row stride from `biWidth * biBitCount` rounded to 4 bytes; describing
//! the DIB with `biWidth = row_bytes / 4` makes GDI's stride exactly equal to
//! Ultralight's row pitch, so source x/y coordinates stay in surface pixels
//! while the trailing padding columns are never drawn.

use std::ptr;
use std::sync::Once;

use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::Graphics::Gdi::{
    BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, SRCCOPY, StretchDIBits, HDC,
    CreateSolidBrush, DeleteObject, FillRect, ReleaseDC, GetDC,
};

use ultralight2_sys::UL_BITMAP_FORMAT_BGRA8_UNORM_SRGB;

use crate::UlHost;

/// Paint the current CPU surface's dirty rectangle into the popup's HDC.
pub fn paint(host: &mut UlHost, hdc: HDC) { paint_impl(host, hdc, ptr::null_mut(), false); }

/// Repaint the whole surface (used after a resize, DPI change or a fresh
/// show). Incremental blits rely on the previous frame still being on screen;
/// after the client rect changed those pixels are stale and must be cleared.
///
/// `hwnd` is needed because `BeginPaint`'s HDC is clipped to the invalid
/// rect: during a resize that is only the newly exposed strip, so a full
/// blit through it would leave old content (ghosting) everywhere else.
/// `GetDC` returns an HDC clipped only to the visible region.
pub fn paint_full(host: &mut UlHost, hdc: HDC, hwnd: HWND) {
    paint_impl(host, hdc, hwnd, true);
}

static GEOMETRY_LOGGED: Once = Once::new();

fn paint_impl(host: &mut UlHost, hdc: HDC, hwnd: HWND, full: bool) {
    // A full repaint must not be clipped to BeginPaint's update region.
    let (target_hdc, unclipped) = if full && !hwnd.is_null() {
        let dc = unsafe { GetDC(hwnd) };
        if !dc.is_null() { (dc, true) } else { (hdc, false) }
    } else {
        (hdc, false)
    };
    if target_hdc.is_null() { return; }
    paint_inner(host, target_hdc, full);
    if unclipped {
        unsafe { ReleaseDC(hwnd, target_hdc) };
    }
}

fn paint_inner(host: &mut UlHost, hdc: HDC, full: bool) {
    if hdc.is_null() { return; }
    let sdk = host.sdk();
    let surface = unsafe { (sdk.ul_view_get_surface)(host.view()) };
    if surface.is_null() { return; }
    let bitmap = unsafe { (sdk.ul_bitmap_surface_get_bitmap)(surface) };
    if bitmap.is_null() { return; }

    let format = unsafe { (sdk.ul_bitmap_get_format)(bitmap) };
    let width = unsafe { (sdk.ul_bitmap_get_width)(bitmap) } as i32;
    let height = unsafe { (sdk.ul_bitmap_get_height)(bitmap) } as i32;
    let row_bytes = unsafe { (sdk.ul_bitmap_get_row_bytes)(bitmap) } as i32;
    let bpp = unsafe { (sdk.ul_bitmap_get_bpp)(bitmap) } as i32;
    if format != UL_BITMAP_FORMAT_BGRA8_UNORM_SRGB || width <= 0 || height <= 0
        || bpp != 4 || row_bytes < width * 4 || row_bytes % 4 != 0
    {
        tracing::warn!(format, width, height, row_bytes, bpp, "unsupported bitmap geometry, skipping paint");
        unsafe { (sdk.ul_surface_clear_dirty_bounds)(surface) };
        return;
    }
    GEOMETRY_LOGGED.call_once(|| {
        tracing::info!(width, height, row_bytes, bpp, "cpu surface geometry");
    });

    // A full repaint replaces the whole viewport, including the area that
    // was exposed by a resize and never covered by a dirty rect.
    let (mut left, mut top, mut right, mut bottom) = if full {
        (0, 0, width, height)
    } else {
        let dirty = unsafe { (sdk.ul_surface_get_dirty_bounds)(surface) };
        if dirty.is_empty() { return; }
        (dirty.left.max(0), dirty.top.max(0), dirty.right.min(width), dirty.bottom.min(height))
    };
    // Clip the dirty rect to the bitmap in case of a resize race.
    left = left.max(0);
    top = top.max(0);
    right = right.min(width);
    bottom = bottom.min(height);
    if right <= left || bottom <= top {
        unsafe { (sdk.ul_surface_clear_dirty_bounds)(surface) };
        return;
    }

    let pixels = unsafe { (sdk.ul_bitmap_lock_pixels)(bitmap) };
    if pixels.is_null() {
        unsafe { (sdk.ul_surface_clear_dirty_bounds)(surface) };
        return;
    }

    let offset = host.config().viewport_top;
    if full {
        // Clear the entire client area so no stale frame survives outside
        // the bitmap (including the top bar before it is repainted).
        let bg = RECT { left: 0, top: 0, right: width, bottom: offset + height };
        let brush = unsafe { CreateSolidBrush(0x00FF_FFFF) };
        if !brush.is_null() {
            unsafe { FillRect(hdc, &bg, brush); DeleteObject(brush) };
        }
    }

    let mut info: BITMAPINFO = unsafe { std::mem::zeroed() };
    info.bmiHeader = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        // Padded width, not the visible width: GDI's 32bpp row stride then
        // equals Ultralight's row_bytes. Source x stays in visible pixels.
        biWidth: row_bytes / 4,
        // Negative height = top-down DIB, so ysrc is measured from the top.
        biHeight: -height,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: windows_sys::Win32::Graphics::Gdi::BI_RGB,
        biSizeImage: 0,
        biXPelsPerMeter: 0,
        biYPelsPerMeter: 0,
        biClrUsed: 0,
        biClrImportant: 0,
    };
    let w = right - left;
    let h = bottom - top;
    let ret = unsafe {
        StretchDIBits(
            hdc,
            left,
            offset + top,
            w,
            h,
            left,
            top,
            w,
            h,
            pixels,
            &info,
            DIB_RGB_COLORS,
            SRCCOPY,
        )
    };
    if ret == 0 {
        tracing::debug!(left, top, right, bottom, full, "StretchDIBits returned 0");
    }
    unsafe {
        (sdk.ul_bitmap_unlock_pixels)(bitmap);
        (sdk.ul_surface_clear_dirty_bounds)(surface);
    }
}
