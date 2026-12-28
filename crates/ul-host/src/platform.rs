//! ULFileSystem: the only platform callback table implemented by this app.
//!
//! `ulEnablePlatformFontLoader()` from AppCore replaces ULFontLoader (the
//! custom loader path has a known upstream bug). The four callbacks below
//! are invoked concurrently by renderer, file-loading and worker threads,
//! so dispatch goes through a single global `OnceLock` + `Mutex` table.
//!
//! Contract (see `<Ultralight/CAPI_FileSystem.h>`):
//! - `file_exists`: normalise the URL, then ask the resource provider.
//! - `get_file_mime_type`: unknown must return "application/unknown".
//! - `get_file_charset`: return "utf-8".
//! - `open_file`: mmap the bytes and wrap them with `ulCreateBuffer()`
//!   so the destructor callback unmaps them; keep 16-byte alignment.
//!
//! TODO(next pass): implement trampolines with catch_unwind, path
//! normalisation (backslashes, file:/// + C:/, leading slash, `..`),
//! and the SDK `resources/` prefix passthrough for ICU data and certs.

use std::sync::{Arc, Mutex, OnceLock};

/// Backing store for virtual `file:///` requests (MDD resources).
pub trait ResourceBacking: Send + Sync {
    fn exists(&self, path: &str) -> bool;
    fn read(&self, path: &str) -> Option<Vec<u8>>;
}

static FILE_SYSTEM: OnceLock<Mutex<Arc<dyn ResourceBacking>>> = OnceLock::new();

pub fn set_resource_backing(backing: Arc<dyn ResourceBacking>) {
    let _ = FILE_SYSTEM.set(Mutex::new(backing));
}

pub(crate) fn resource_backing() -> Option<Arc<dyn ResourceBacking>> {
    FILE_SYSTEM.get().and_then(|m| m.lock().ok()).map(|g| Arc::clone(&g))
}
