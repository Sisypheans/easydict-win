//! CPU DIBSurface -> GDI painting, following AppCore's `WindowWin::DrawSurface`.
//!
//! `dib_surface.rs` installs a `ULSurfaceDefinition` backed by a 32bpp
//! top-down `CreateDIBSection`, so Ultralight paints directly into GDI-owned
//! memory. Presenting a frame is a single `BitBlt` from that memory DC.
//!
//! Flicker-free rules applied here (see Catch22 "Flicker-free Drawing" and
//! Microsoft's "Flicker-Free Displays Using an Off-Screen DC"):
//! * WM_PAINT only *presents* the already rendered DIB; layout/rasterization
//!   runs in the timer tick, never inside the paint handler.
//! * The blit covers the entire GDI paint clip rectangle intersected with the
//!   viewport. Blitting only Ultralight's dirty bounds after Windows clipped
//!   the HDC (e.g. a sidebar-only invalidation) lost pixels and cleared the
//!   dirty flag, which showed up as continuous flicker on hover/scroll.
//! * The dirty flag is cleared only when the copied rectangle actually covers
//!   it, and a non-viewport clip (sidebar/top bar repaint) leaves it intact.

use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    BitBlt, GetClipBox, SRCCOPY, HDC, NULLREGION,
};

use crate::UlHost;

/// Present the rendered CPU surface clipped to the current GDI paint region.
pub fn paint(host: &mut UlHost, hdc: HDC) {
    paint_impl(host, hdc);
}

/// Compatibility entry point: presenting the full view is now handled by the
/// clip-box path in `paint`, which stays inside `BeginPaint`'s clip region.
pub fn paint_full(host: &mut UlHost, hdc: HDC, _hwnd: HWND) {
    paint_impl(host, hdc);
}

fn paint_impl(host: &mut UlHost, hdc: HDC) {
    if hdc.is_null() { return; }
    let mut clip: RECT = unsafe { std::mem::zeroed() };
    if unsafe { GetClipBox(hdc, &mut clip) } == NULLREGION as i32 { return; }
    let sdk = host.sdk();
    let view = host.view();
    if view.is_null() { return; }
    let surface = unsafe { (sdk.ul_view_get_surface)(view) };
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
        return;
    }

    let top = host.config().viewport_top;
    let left = host.config().viewport_left;
    let v_left = left;
    let v_top = top;
    let v_right = left + width;
    let v_bottom = top + height;
    let dst_left = clip.left.max(v_left);
    let dst_top = clip.top.max(v_top);
    let dst_right = clip.right.min(v_right);
    let dst_bottom = clip.bottom.min(v_bottom);
    if dst_right <= dst_left || dst_bottom <= dst_top {
        // Sidebar/top-bar-only repaint: keep Ultralight's dirty bounds so the
        // next timer tick invalidates the viewport.
        return;
    }
    let src_x = dst_left - v_left;
    let src_y = dst_top - v_top;
    let copy_w = dst_right - dst_left;
    let copy_h = dst_bottom - dst_top;
    let ret = unsafe {
        BitBlt(hdc, dst_left, dst_top, copy_w, copy_h, src_dc, src_x, src_y, SRCCOPY)
    };
    if ret == 0 {
        tracing::debug!(dst_left, dst_top, copy_w, copy_h, "BitBlt returned 0");
        return;
    }
    // Only acknowledge the dirty rectangle when it lies fully inside the
    // pixels we just presented; otherwise leave it for the next tick.
    if let Some((dl, dt, dr, db)) = host.dirty_bounds() {
        if src_x <= dl && src_y <= dt && src_x + copy_w >= dr && src_y + copy_h >= db {
            unsafe { (sdk.ul_surface_clear_dirty_bounds)(surface) };
        }
    }
}