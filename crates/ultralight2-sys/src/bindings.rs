//! Hand-written subset of the Ultralight 2.0 C ABI types and enum values.
//!
//! Every declaration here was checked against the unpacked 2.0.0-beta.3 SDK
//! headers in `sdk/include/Ultralight/CAPI/` and `sdk/include/AppCore/CAPI.h`.
//! Functions are resolved at runtime by `libloading` (see `lib.rs`); this file
//! deliberately declares no `extern` block so there is exactly one source of
//! truth for signatures.

#![allow(non_camel_case_types, dead_code)]

use std::ffi::{c_int, c_uint, c_void};

pub type ULConfig = *mut c_void;
pub type ULRenderer = *mut c_void;
pub type ULView = *mut c_void;
pub type ULViewConfig = *mut c_void;
pub type ULSession = *mut c_void;
pub type ULString = *mut c_void;
pub type ULBuffer = *mut c_void;
pub type ULSurface = *mut c_void;
pub type ULBitmapSurface = *mut c_void;
pub type ULBitmap = *mut c_void;
pub type ULMouseEvent = *mut c_void;
pub type ULKeyEvent = *mut c_void;
pub type ULScrollEvent = *mut c_void;

/// `ULChangeURLCallback` / `ULBeginLoadingCallback` /
/// `ULUserDataDestroyCallback` from CAPI_View.h.
pub type ULChangeURLCallback = unsafe extern "C" fn(*mut c_void, ULView, ULString);
pub type ULBeginLoadingCallback =
    unsafe extern "C" fn(*mut c_void, ULView, u64, bool, ULString);
pub type ULJSAPI = *mut c_void;
pub type ULJSContext = *mut c_void;
pub type ULJSValue = *mut c_void;
/// `ULJSFunctionCallback` from CAPI_JSValue.h.
pub type ULJSFunctionCallback = unsafe extern "C" fn(
    *mut c_void,
    ULJSContext,
    ULJSValue,
    *const ULJSValue,
    usize,
    *mut ULJSValue,
) -> ULJSValue;
pub type ULUserDataDestroyCallback = unsafe extern "C" fn(*mut c_void);

/// `ULIntRect` from CAPI_Defines.h.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ULIntRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl ULIntRect {
    pub fn is_empty(&self) -> bool {
        self.right <= self.left || self.bottom <= self.top
    }
}

/// `ULBitmapFormatInfo` from CAPI_Bitmap.h.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct ULBitmapFormatInfo {
    pub block_width: u32,
    pub block_height: u32,
    pub block_bytes: u32,
}

/// Callback signatures from CAPI_FileSystem.h. C++ `bool` is one byte, which
/// matches Rust's `bool` ABI here. None of these carry user data, so the
/// implementation dispatches through a process-global table.
pub type ULFileExists = unsafe extern "C" fn(url: ULString) -> bool;
pub type ULGetFileMimeType = unsafe extern "C" fn(url: ULString) -> ULString;
pub type ULGetFileCharset = unsafe extern "C" fn(url: ULString) -> ULString;
pub type ULOpenFile = unsafe extern "C" fn(url: ULString) -> ULBuffer;
pub type ULBufferDestroy = unsafe extern "C" fn(user_data: *mut c_void, data: *mut c_void);

/// `ULFileSystem` from CAPI_FileSystem.h; passed by value to
/// `ulPlatformSetFileSystem()`, which copies the struct.
#[repr(C)]
#[derive(Copy, Clone)]
pub struct ULFileSystem {
    pub file_exists: ULFileExists,
    pub get_file_mime_type: ULGetFileMimeType,
    pub get_file_charset: ULGetFileCharset,
    pub open_file: ULOpenFile,
}

/// Callback signatures from CAPI_Surface.h (`ULSurfaceDefinition`).
/// `scroll` is left as `None` (NULL): like AppCore's DIBSurface, the library
/// then shifts the locked buffer itself and reports the whole rect dirty.
pub type ULSurfaceCreate = unsafe extern "C" fn(c_uint, c_uint) -> *mut c_void;
pub type ULSurfaceDestroy = unsafe extern "C" fn(*mut c_void);
pub type ULSurfaceGetUint = unsafe extern "C" fn(*mut c_void) -> c_uint;
pub type ULSurfaceGetSize = unsafe extern "C" fn(*mut c_void) -> usize;
pub type ULSurfaceLockPixels = unsafe extern "C" fn(*mut c_void) -> *mut c_void;
pub type ULSurfaceUnlockPixels = unsafe extern "C" fn(*mut c_void);
pub type ULSurfaceResize = unsafe extern "C" fn(*mut c_void, c_uint, c_uint);
pub type ULSurfaceScroll =
    unsafe extern "C" fn(*mut c_void, ULIntRect, c_int, c_int) -> bool;

/// `ULSurfaceDefinition` from CAPI_Surface.h; passed by value to
/// `ulPlatformSetSurfaceDefinition()` before `ulCreateRenderer()`.
#[repr(C)]
#[derive(Copy, Clone)]
pub struct ULSurfaceDefinition {
    pub create: ULSurfaceCreate,
    pub destroy: ULSurfaceDestroy,
    pub get_width: ULSurfaceGetUint,
    pub get_height: ULSurfaceGetUint,
    pub get_row_bytes: ULSurfaceGetUint,
    pub get_size: ULSurfaceGetSize,
    pub lock_pixels: ULSurfaceLockPixels,
    pub unlock_pixels: ULSurfaceUnlockPixels,
    pub resize: ULSurfaceResize,
    pub scroll: Option<ULSurfaceScroll>,
}

// CAPI_Defines.h: ULMouseEventType
pub const UL_MOUSE_EVENT_MOVED: u32 = 0;
pub const UL_MOUSE_EVENT_DOWN: u32 = 1;
pub const UL_MOUSE_EVENT_UP: u32 = 2;

// CAPI_Defines.h: ULMouseButton
pub const UL_MOUSE_BUTTON_NONE: u32 = 0;
pub const UL_MOUSE_BUTTON_LEFT: u32 = 1;
pub const UL_MOUSE_BUTTON_MIDDLE: u32 = 2;
pub const UL_MOUSE_BUTTON_RIGHT: u32 = 3;

// CAPI_Defines.h: ULScrollEventType
pub const UL_SCROLL_BY_PIXEL: u32 = 0;
pub const UL_SCROLL_BY_PAGE: u32 = 1;

// CAPI_Defines.h: ULKeyEventType
pub const UL_KEY_EVENT_KEY_DOWN: u32 = 0;
pub const UL_KEY_EVENT_KEY_UP: u32 = 1;
pub const UL_KEY_EVENT_RAW_KEY_DOWN: u32 = 2;
pub const UL_KEY_EVENT_CHAR: u32 = 3;

// CAPI_Defines.h: ULBitmapFormat (the default BitmapSurface uses index 1)
pub const UL_BITMAP_FORMAT_A8_UNORM: u32 = 0;
pub const UL_BITMAP_FORMAT_BGRA8_UNORM_SRGB: u32 = 1;
