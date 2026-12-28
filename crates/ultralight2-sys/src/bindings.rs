//! Minimal hand-written subset of the Ultralight 2.0 C API.
//!
//! Verified against the official 2.0 Doxygen header source pages (Config,
//! Platform, Renderer, View, Surface, FileSystem, Buffer). This file is
//! checked in so ordinary builds do not need libclang. Once the 2.0.0-beta.3
//! SDK archive is unpacked, `cargo xtask gen-bindings` replaces it with a
//! full bindgen output; the FFI surface below must then be re-checked.

#![allow(non_camel_case_types, dead_code)]

use std::ffi::{c_char, c_double, c_uint, c_void};

pub type ULConfig = *mut c_void;
pub type ULRenderer = *mut c_void;
pub type ULView = *mut c_void;
pub type ULViewConfig = *mut c_void;
pub type ULString = *mut c_void;
pub type ULBuffer = *mut c_void;
pub type ULSurface = *mut c_void;
pub type ULBitmap = *mut c_void;
pub type ULFileSystem = ULFileSystemCallbacks;

#[repr(C)]
#[derive(Copy, Clone)]
pub struct ULIntRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// Callback signatures follow `<Ultralight/CAPI_FileSystem.h>`.
/// None of them carry user data; dispatch must go through a global table.
pub type ULFileExists = unsafe extern "C" fn(url: ULString) -> bool;
pub type ULGetFileMimeType = unsafe extern "C" fn(url: ULString) -> ULString;
pub type ULGetFileCharset = unsafe extern "C" fn(url: ULString) -> ULString;
pub type ULOpenFile = unsafe extern "C" fn(url: ULString) -> ULBuffer;
pub type ULBufferDestroy = unsafe extern "C" fn(user_data: *mut c_void, data: *mut c_void);

#[repr(C)]
pub struct ULFileSystemCallbacks {
    pub file_exists: ULFileExists,
    pub get_file_mime_type: ULGetFileMimeType,
    pub get_file_charset: ULGetFileCharset,
    pub open_file: ULOpenFile,
}

// Config: set only before ulCreateRenderer().
unsafe extern "C" {
    pub fn ulCreateConfig() -> ULConfig;
    pub fn ulDestroyConfig(config: ULConfig);
    pub fn ulConfigSetMemoryCacheSize(config: ULConfig, size: c_uint);
    pub fn ulConfigSetMinLargeHeapSize(config: ULConfig, size: c_uint);
    pub fn ulConfigSetOverrideRAMSize(config: ULConfig, size: c_uint);
    pub fn ulConfigSetNumRendererThreads(config: ULConfig, count: c_uint);
    pub fn ulConfigSetRecycleDelay(config: ULConfig, seconds: c_double);
    pub fn ulConfigSetPageCacheSize(config: ULConfig, size: c_uint);
    pub fn ulConfigSetMaxHeapSize(config: ULConfig, size: c_uint);
    pub fn ulConfigSetIdleGCEnabled(config: ULConfig, enabled: bool);
}

// Platform: FileSystem is Required when ulCreateRenderer() is used.
unsafe extern "C" {
    pub fn ulPlatformSetFileSystem(fs: ULFileSystem);
    pub fn ulEnablePlatformFontLoader();
    pub fn ulEnableDefaultLogger();
}

// Renderer and View lifecycle.
unsafe extern "C" {
    pub fn ulCreateRenderer(config: ULConfig) -> ULRenderer;
    pub fn ulDestroyRenderer(renderer: ULRenderer);
    pub fn ulUpdate(renderer: ULRenderer);
    pub fn ulRender(renderer: ULRenderer);
    pub fn ulRefreshDisplay(renderer: ULRenderer, display_id: c_uint);
    pub fn ulCreateView(renderer: ULRenderer, width: c_uint, height: c_uint, config: ULViewConfig) -> ULView;
    pub fn ulDestroyView(view: ULView);
    pub fn ulCreateViewConfig() -> ULViewConfig;
    pub fn ulDestroyViewConfig(config: ULViewConfig);
    pub fn ulViewConfigSetIsAccelerated(config: ULViewConfig, accelerated: bool);
    pub fn ulViewConfigSetInitialDeviceScale(config: ULViewConfig, scale: c_double);
    pub fn ulViewLoadHTML(view: ULView, html: ULString);
    pub fn ulViewLoadURL(view: ULView, url: ULString);
    pub fn ulViewResize(view: ULView, width: c_uint, height: c_uint);
    pub fn ulViewResizeWithScale(view: ULView, width: c_uint, height: c_uint, scale: c_double);
    pub fn ulViewSetDeviceScale(view: ULView, scale: c_double);
    pub fn ulViewFireMouseEvent(view: ULView, event: *mut c_void);
    pub fn ulViewFireKeyEvent(view: ULView, event: *mut c_void);
    pub fn ulViewGetSurface(view: ULView) -> ULSurface;
    pub fn ulViewSetMaxRenderFps(view: ULView, fps: c_uint);
}

// CPU Surface: default BitmapSurface plus dirty-rectangle incremental paint.
unsafe extern "C" {
    pub fn ulBitmapSurfaceGetBitmap(surface: ULSurface) -> ULBitmap;
    pub fn ulSurfaceGetDirtyBounds(surface: ULSurface) -> ULIntRect;
    pub fn ulSurfaceClearDirtyBounds(surface: ULSurface);
    pub fn ulBitmapGetWidth(bitmap: ULBitmap) -> c_uint;
    pub fn ulBitmapGetHeight(bitmap: ULBitmap) -> c_uint;
    pub fn ulBitmapGetPixels(bitmap: ULBitmap) -> *mut c_void;
    pub fn ulBitmapGetRowBytes(bitmap: ULBitmap) -> c_uint;
}

// Strings and zero-copy buffers.
unsafe extern "C" {
    pub fn ulCreateStringUTF8(str_: *const c_char, len: usize) -> ULString;
    pub fn ulDestroyString(str_: ULString);
    pub fn ulCreateBuffer(
        data: *mut c_void,
        size: usize,
        user_data: *mut c_void,
        destruction_callback: Option<ULBufferDestroy>,
    ) -> ULBuffer;
    pub fn ulDestroyBuffer(buffer: ULBuffer);
}

// Memory diagnostics (2.0 only).
unsafe extern "C" {
    pub fn ulPurgeMemory();
    pub fn ulGetMemoryUsage() -> usize;
    pub fn ulRendererCollectNow(renderer: ULRenderer);
}
