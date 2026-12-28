//! CPU DIBSurface -> GDI painting, following AppCore's `WindowWin::DrawSurface`.
//!
//! `dib_surface.rs` installs a `ULSurfaceDefinition` backed by a 32bpp
//! top-down `CreateDIBSection`, so Ultralight paints directly into GDI-owned
//! memory. Presenting a frame is a single `BitBlt` from that memory DC (no
//! `ulBitmapLockPixels` + `StretchDIBits` conversion on every scroll frame).
//!
//! `paint_full()` uses `GetDC` instead of `BeginPaint`'s HDC because during a
//! resize `BeginPaint` is clipped to the newly exposed strip; a full blit
//! through it would leave old content (ghosting) everywhere else.

use std::ptr;

use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    BitBlt, CreateSolidBrush, DeleteObject, FillRect, GetDC, ReleaseDC, SRCCOPY, HDC,
};

use crate::UlHost;

/// Paint the current CPU surface's dirty rectangle into the popup's HDC.
pub fn paint(host: &mut UlHost, hdc: HDC) { paint_impl(host, hdc, ptr::null_mut(), false); }

/// Repaint the whole surface (used after a resize, DPI change or a fresh
/// show). Incremental blits rely on the previous frame still being on screen;
/// after the client rect changed those pixels are stale and must be cleared.
pub fn paint_full(host: &mut UlHost, hdc: HDC, hwnd: HWND) {
    paint_impl(host, hdc, hwnd, true);
}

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
    let Some(src_dc) = crate::dib_surface::active_dc() else {
        tracing::warn!("dib surface unavailable, skipping paint");
        return;
    };
    let width = unsafe { (sdk.ul_surface_get_width)(surface) } as i32;
    let height = unsafe { (sdk.ul_surface_get_height)(surface) } as i32;
    let row_bytes = unsafe { (sdk.ul_surface_get_row_bytes)(surface) } as i32;
    if width <= 0 || height <= 0 || row_bytes < width * 4 {
        tracing::warn!(width, height, row_bytes, "unsupported surface geometry, skipping paint");
        unsafe { (sdk.ul_surface_clear_dirty_bounds)(surface) };
        return;
    }

    let (mut left, mut top, mut right, mut bottom) = if full {
        (0, 0, width, height)
    } else {
        let dirty = unsafe { (sdk.ul_surface_get_dirty_bounds)(surface) };
        if dirty.is_empty() { return; }
        (dirty.left.max(0), dirty.top.max(0), dirty.right.min(width), dirty.bottom.min(height))
    };
    left = left.max(0);
    top = top.max(0);
    right = right.min(width);
    bottom = bottom.min(height);
    if right <= left || bottom <= top {
        unsafe { (sdk.ul_surface_clear_dirty_bounds)(surface) };
        return;
    }

    let offset = host.config().viewport_top;
    if full {
        // Clear only the page viewport below the native top bar. The top bar
        // is painted separately by the shell and must never be wiped by a
        // page repaint (that flashed the bar while scrolling/resizing).
        let bg = RECT { left: 0, top: offset, right: width, bottom: offset + height };
        let brush = unsafe { CreateSolidBrush(0x00FF_FFFF) };
        if !brush.is_null() {
            unsafe { FillRect(hdc, &bg, brush); DeleteObject(brush) };
        }
    }

    let ret = unsafe {
        BitBlt(
            hdc,
            left,
            offset + top,
            right - left,
            bottom - top,
            src_dc,
            left,
            top,
            SRCCOPY,
        )
    };
    if ret == 0 {
        tracing::debug!(left, top, right, bottom, full, "BitBlt returned 0");
    }
    unsafe { (sdk.ul_surface_clear_dirty_bounds)(surface) };
}
