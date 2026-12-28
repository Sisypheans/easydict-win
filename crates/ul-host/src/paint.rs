//! CPU Surface -> GDI painting.
//!
//! First pass uses the default BitmapSurface with incremental dirty-rectangle
//! blits via `StretchDIBits`; no custom `ulPlatformSetSurfaceDefinition` yet.
//! If scrolling becomes CPU-bound on the target machine, this module can be
//! replaced locally with a Windows DIB implementation without touching the
//! rest of the app.

use crate::UlHost;

/// Paint the current CPU surface into the popup's HDC.
pub fn paint(_host: &mut UlHost, _hdc: windows_sys::Win32::Graphics::Gdi::HDC) {
    // TODO(next pass): ulViewGetSurface -> ulBitmapSurfaceGetBitmap,
    // read dirty bounds, StretchDIBits the changed rectangle, clear bounds.
}
