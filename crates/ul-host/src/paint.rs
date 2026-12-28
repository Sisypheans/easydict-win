//! CPU Surface -> GDI painting.
//!
//! Uses the default BitmapSurface with incremental dirty-rectangle blits via
//! `StretchDIBits`; no custom `ulPlatformSetSurfaceDefinition`. Ultralight's
//! default bitmap is BGRA8 (sRGB, premultiplied alpha), which matches a 32bpp
//! top-down `BI_RGB` DIB: GDI ignores the alpha byte on our opaque popup.

use windows_sys::Win32::Graphics::Gdi::{
    BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, SRCCOPY, StretchDIBits, HDC,
};

use ultralight2_sys::UL_BITMAP_FORMAT_BGRA8_UNORM_SRGB;

use crate::UlHost;

/// Paint the current CPU surface into the popup's HDC.
pub fn paint(host: &mut UlHost, hdc: HDC) {
    if hdc.is_null() { return; }
    let sdk = host.sdk();
    let surface = unsafe { (sdk.ul_view_get_surface)(host.view()) };
    if surface.is_null() { return; }
    let bitmap = unsafe { (sdk.ul_bitmap_surface_get_bitmap)(surface) };
    if bitmap.is_null() { return; }

    let dirty = unsafe { (sdk.ul_surface_get_dirty_bounds)(surface) };
    if dirty.is_empty() { return; }
    let format = unsafe { (sdk.ul_bitmap_get_format)(bitmap) };
    let width = unsafe { (sdk.ul_bitmap_get_width)(bitmap) } as i32;
    let height = unsafe { (sdk.ul_bitmap_get_height)(bitmap) } as i32;
    if format != UL_BITMAP_FORMAT_BGRA8_UNORM_SRGB || width <= 0 || height <= 0 {
        tracing::warn!(format, "unsupported bitmap format, skipping paint");
        unsafe { (sdk.ul_surface_clear_dirty_bounds)(surface) };
        return;
    }
    // Clip the dirty rect to the bitmap in case of a resize race.
    let left = dirty.left.max(0);
    let top = dirty.top.max(0);
    let right = dirty.right.min(width);
    let bottom = dirty.bottom.min(height);
    if right <= left || bottom <= top {
        unsafe { (sdk.ul_surface_clear_dirty_bounds)(surface) };
        return;
    }

    let pixels = unsafe { (sdk.ul_bitmap_lock_pixels)(bitmap) };
    if pixels.is_null() {
        unsafe { (sdk.ul_surface_clear_dirty_bounds)(surface) };
        return;
    }

    let mut info: BITMAPINFO = unsafe { std::mem::zeroed() };
    info.bmiHeader = BITMAPINFOHEADER {
        biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: width,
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
    let offset = host.config().viewport_top;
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
        tracing::debug!("StretchDIBits returned 0 for dirty rect {:?}", dirty);
    }
    unsafe {
        (sdk.ul_bitmap_unlock_pixels)(bitmap);
        (sdk.ul_surface_clear_dirty_bounds)(surface);
    }
}
