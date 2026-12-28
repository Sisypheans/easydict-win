//! Windows DIBSurface, ported from AppCore's `src/win/DIBSurface.cpp` and
//! `DIBSurfaceFactory` (AppWin.cpp).
//!
//! Ultralight renders CPU Views directly into the 32bpp top-down GDI DIB we
//! own, so `paint.rs` needs only a single `BitBlt` from the DIB's memory DC
//! instead of locking Ultralight's internal bitmap and converting it with
//! `StretchDIBits` on every scroll frame.
//!
//! The C API copies `ULSurfaceDefinition` by value, so the trampolines must be
//! 'static. `ulPlatformSetSurfaceDefinition()` is installed once before
//! `ulCreateRenderer()`. We host exactly one View, so the single active
//! surface pointer is tracked in an `AtomicPtr` (the C API has no
//! `ulSurfaceGetUserData` to recover our `user_data` from a `ULSurface`).
//!
//! `scroll` is intentionally NULL: as documented in CAPI_Surface.h, Ultralight
//! then shifts the locked buffer itself and adds the whole moved rect to dirty
//! bounds, which is also what AppCore's DIBSurface does.

use std::ffi::c_void;
use std::ptr;
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::Once;

use ultralight2_sys::{Sdk, ULSurfaceDefinition};
use windows_sys::Win32::Graphics::Gdi::{
    BITMAPINFO, BITMAPINFOHEADER, BI_RGB, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, HDC, HGDIOBJ, HBITMAP, ReleaseDC,
    SelectObject,
};

struct DibSurface {
    dc: HDC,
    bitmap: HBITMAP,
    old_bitmap: HGDIOBJ,
    bits: *mut c_void,
    width: u32,
    height: u32,
}

// SAFETY: the pointer lives in a process-global AtomicPtr and is only
// dereferenced inside these callbacks and on the UI thread via `active_dc()`.
// GDI handles are process-wide; only the UI thread uses `dc` for BitBlt.
unsafe impl Send for DibSurface {}
unsafe impl Sync for DibSurface {}

impl DibSurface {
    fn new(width: u32, height: u32) -> Self {
        let screen_dc = unsafe { GetDC(ptr::null_mut()) };
        let dc = unsafe { CreateCompatibleDC(screen_dc) };
        if !screen_dc.is_null() {
            unsafe { ReleaseDC(ptr::null_mut(), screen_dc) };
        }
        let mut surface = Self {
            dc,
            bitmap: ptr::null_mut(),
            old_bitmap: ptr::null_mut(),
            bits: ptr::null_mut(),
            width: 0,
            height: 0,
        };
        surface.create_bitmap(width, height);
        surface
    }

    fn create_bitmap(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 { return; }
        if !self.bitmap.is_null() {
            unsafe {
                if !self.old_bitmap.is_null() {
                    SelectObject(self.dc, self.old_bitmap);
                }
                DeleteObject(self.bitmap);
            }
            self.bitmap = ptr::null_mut();
            self.old_bitmap = ptr::null_mut();
        }
        let mut info: BITMAPINFO = unsafe { std::mem::zeroed() };
        info.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            // Negative height = top-down DIB, matching Ultralight's BGRA8 rows.
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            biSizeImage: width * height * 4,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        };
        let mut bits: *mut c_void = ptr::null_mut();
        let bitmap = unsafe {
            CreateDIBSection(self.dc, &info, DIB_RGB_COLORS, &mut bits, ptr::null_mut(), 0)
        };
        if bitmap.is_null() {
            tracing::error!(width, height, "CreateDIBSection failed");
            return;
        }
        self.old_bitmap = unsafe { SelectObject(self.dc, bitmap) };
        self.bitmap = bitmap;
        self.bits = bits;
        self.width = width;
        self.height = height;
    }
}

impl Drop for DibSurface {
    fn drop(&mut self) {
        unsafe {
            if !self.old_bitmap.is_null() {
                SelectObject(self.dc, self.old_bitmap);
            }
            if !self.bitmap.is_null() {
                DeleteObject(self.bitmap);
            }
            if !self.dc.is_null() {
                DeleteDC(self.dc);
            }
        }
    }
}

static ACTIVE: AtomicPtr<DibSurface> = AtomicPtr::new(ptr::null_mut());
static INSTALLED: Once = Once::new();

/// Install the DIB surface definition before `ulCreateRenderer()`.
pub(crate) fn install(sdk: &Sdk) {
    INSTALLED.call_once(|| {
        let def = ULSurfaceDefinition {
            create: surface_create,
            destroy: surface_destroy,
            get_width: surface_get_width,
            get_height: surface_get_height,
            get_row_bytes: surface_get_row_bytes,
            get_size: surface_get_size,
            lock_pixels: surface_lock_pixels,
            unlock_pixels: surface_unlock_pixels,
            resize: surface_resize,
            scroll: None,
        };
        // SAFETY: the table is copied by the library; every trampoline is
        // 'static and catches panics before they can cross the C ABI.
        unsafe { (sdk.ul_platform_set_surface_definition)(def) };
    });
}

/// Memory DC holding the active Ultralight frame, for `BitBlt` in paint.rs.
pub(crate) fn active_dc() -> Option<HDC> {
    let ptr = ACTIVE.load(Ordering::Acquire);
    if ptr.is_null() { return None; }
    let surface = unsafe { &*ptr };
    if surface.dc.is_null() { None } else { Some(surface.dc) }
}

fn with_active<R>(f: impl FnOnce(&DibSurface) -> R, fallback: R) -> R {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let ptr = ACTIVE.load(Ordering::Acquire);
        if ptr.is_null() { return None; }
        Some(f(unsafe { &*ptr }))
    }));
    match result {
        Ok(Some(value)) => value,
        _ => fallback,
    }
}

unsafe extern "C" fn surface_create(width: u32, height: u32) -> *mut c_void {
    let result = std::panic::catch_unwind(|| {
        let surface = DibSurface::new(width, height);
        tracing::info!(width, height, row_bytes = surface.width * 4, "dib surface created");
        let ptr = Box::into_raw(Box::new(surface));
        ACTIVE.store(ptr, Ordering::Release);
        ptr as *mut c_void
    });
    result.unwrap_or(ptr::null_mut())
}

unsafe extern "C" fn surface_destroy(user_data: *mut c_void) {
    let _ = std::panic::catch_unwind(|| {
        if user_data.is_null() { return; }
        let ptr = user_data as *mut DibSurface;
        let _ = ACTIVE.compare_exchange(ptr, ptr::null_mut(), Ordering::AcqRel, Ordering::Acquire);
        drop(unsafe { Box::from_raw(ptr) });
    });
}

unsafe extern "C" fn surface_get_width(_user_data: *mut c_void) -> u32 {
    with_active(|s| s.width, 0)
}

unsafe extern "C" fn surface_get_height(_user_data: *mut c_void) -> u32 {
    with_active(|s| s.height, 0)
}

unsafe extern "C" fn surface_get_row_bytes(_user_data: *mut c_void) -> u32 {
    with_active(|s| s.width * 4, 0)
}

unsafe extern "C" fn surface_get_size(_user_data: *mut c_void) -> usize {
    with_active(|s| (s.width * 4) as usize * s.height as usize, 0)
}

unsafe extern "C" fn surface_lock_pixels(_user_data: *mut c_void) -> *mut c_void {
    with_active(|s| s.bits, ptr::null_mut())
}

unsafe extern "C" fn surface_unlock_pixels(_user_data: *mut c_void) {}

unsafe extern "C" fn surface_resize(_user_data: *mut c_void, width: u32, height: u32) {
    let _ = std::panic::catch_unwind(|| {
        let ptr = ACTIVE.load(Ordering::Acquire);
        if ptr.is_null() { return; }
        let surface = unsafe { &mut *ptr };
        if surface.width != width || surface.height != height {
            surface.create_bitmap(width, height);
            tracing::info!(width, height, "dib surface resized");
        }
    });
}
