//! ULFileSystem: the only platform callback table implemented by this app.
//!
//! `ulEnablePlatformFontLoader()` / `ulEnableDefaultLogger()` from AppCore
//! replace ULFontLoader / ULLogger. The four callbacks below are invoked
//! concurrently by the renderer, file-loading and worker threads (see
//! CAPI_FileSystem.h "Threading"), so dispatch goes through one global state
//! guarded by an `RwLock`, and every trampoline catches panics before they can
//! cross the C ABI.
//!
//! Two backing stores, in this order:
//! 1. the virtual `file:///` namespace served by `ResourceBacking` (MDD
//!    resources and generated CSS/JS from the entry renderer);
//! 2. the SDK's own `resources/` directory (ICU data, certificates), which
//!    `ulConfigSetResourcePathPrefix()` asks us for by relative path.

use std::ffi::{c_char, c_void};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock, RwLock};
use ultralight2_sys::{Sdk, ULBuffer, ULFileSystem, ULString};

/// Backing store for virtual `file:///` requests.
pub trait ResourceBacking: Send + Sync {
    fn exists(&self, path: &str) -> bool;
    fn read(&self, path: &str) -> Option<Vec<u8>>;
}

/// A no-op backing used until the dictionary manager is ready.
struct EmptyBacking;
impl ResourceBacking for EmptyBacking {
    fn exists(&self, _path: &str) -> bool { false }
    fn read(&self, _path: &str) -> Option<Vec<u8>> { None }
}

struct FsState {
    sdk: Arc<Sdk>,
    backing: Arc<dyn ResourceBacking>,
    sdk_root: PathBuf,
}

static FILE_SYSTEM: OnceLock<RwLock<FsState>> = OnceLock::new();

/// Install the platform handlers. Called once, before `ulCreateRenderer`.
pub(crate) fn install(sdk: Arc<Sdk>, sdk_root: PathBuf, log_path: PathBuf) -> crate::Result<()> {
    let fs = ULFileSystem {
        file_exists: file_exists,
        get_file_mime_type: get_file_mime_type,
        get_file_charset: get_file_charset,
        open_file: open_file,
    };
    // The handlers are process-global and copied by value; installing twice
    // would replace a table the library may still be using, so only the first
    // UlHost installs and later ones just refresh the resource backing.
    if FILE_SYSTEM.get().is_none() {
        // SAFETY: the callback table is copied by the library; the function
        // pointers are 'static code addresses and outlive every Renderer.
        unsafe { (sdk.ul_platform_set_file_system)(fs) };
        // AppCore's default FontLoader and Logger are the only two other
        // platform handlers we need; ulCreateApp() is never called.
        unsafe {
            (sdk.ul_enable_platform_font_loader)();
            // 2.0 takes a writable ULString path for the log file.
            if let Some(parent) = log_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let path = make_string(&sdk, &log_path.to_string_lossy());
            (sdk.ul_enable_default_logger)(path);
            (sdk.ul_destroy_string)(path);
        }
    }
    let state = RwLock::new(FsState { sdk, backing: Arc::new(EmptyBacking), sdk_root });
    if FILE_SYSTEM.set(state).is_err() {
        // The global trampolines are bound to the first Sdk's function
        // pointers. A second Renderer would risk calling into a freed library,
        // so the app keeps exactly one UlHost for the process lifetime.
        return Err(crate::Error::State("ULFileSystem already installed"));
    }
    Ok(())
}

/// Replace the virtual resource store (e.g. after dictionaries are imported).
pub fn set_resource_backing(backing: Arc<dyn ResourceBacking>) {
    if let Some(lock) = FILE_SYSTEM.get() {
        if let Ok(mut st) = lock.write() {
            st.backing = backing;
        }
    }
}

fn with_state<R>(f: impl FnOnce(&FsState) -> R) -> Option<R> {
    let lock = FILE_SYSTEM.get()?;
    let st = lock.read().ok()?;
    Some(f(&st))
}

/// Read a ULString as UTF-8 lossy text. The pointer is only valid for the
/// duration of the callback, so we never retain it.
fn read_string(st: &FsState, s: ULString) -> String {
    if s.is_null() { return String::new(); }
    unsafe {
        let ptr = (st.sdk.ul_string_get_data)(s);
        let len = (st.sdk.ul_string_get_length)(s);
        if ptr.is_null() || len == 0 { return String::new(); }
        let bytes = std::slice::from_raw_parts(ptr as *const u8, len);
        String::from_utf8_lossy(bytes).into_owned()
    }
}

fn make_string(sdk: &Sdk, text: &str) -> ULString {
    unsafe { (sdk.ul_create_string_utf8)(text.as_ptr() as *const c_char, text.len()) }
}

/// Normalise a `file:///` URL into a relative virtual path.
///
/// Handles `file:///`, `file://`, Windows drive letters, backslashes, leading
/// slashes, `.`/`..`, URL percent escapes for the common cases, and strips
/// query/fragment. No path is allowed to escape the virtual root.
pub(crate) fn normalise(url: &str) -> String {
    let mut s = url.trim().replace('\\', "/");
    if let Some(rest) = s.strip_prefix("file:///").or_else(|| s.strip_prefix("file://")) {
        s = rest.to_string();
    }
    // Case-insensitive schemes (Ultralight passes file URLs verbatim).
    let lower = s.to_ascii_lowercase();
    for prefix in ["file:///", "file://"] {
        if lower.starts_with(prefix) {
            s = s[prefix.len()..].to_string();
            break;
        }
    }
    if let Some(pos) = s.find(['?', '#']) { s.truncate(pos); }
    // "C:/foo" and "/C:/foo" both become "C:/foo".
    while s.starts_with('/') { s.remove(0); }
    let mut out: Vec<&str> = Vec::new();
    for part in s.split('/') {
        match part {
            "" | "." => {}
            ".." => { out.pop(); }
            p => out.push(p),
        }
    }
    let joined = out.join("/");
    // Minimal percent-decoding: enough for dictionary resource names.
    percent_decode(&joined)
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

fn mime_for(path: &str) -> &'static str {
    let ext = path.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    match ext.as_str() {
        "html" | "htm" | "xhtml" => "text/html",
        "css" => "text/css",
        "js" | "mjs" => "application/javascript",
        "json" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" | "oga" => "audio/ogg",
        "spx" => "audio/ogg",
        "mp4" => "video/mp4",
        "txt" => "text/plain",
        "xml" => "application/xml",
        _ => "application/unknown",
    }
}

fn load_bytes(st: &FsState, path: &str) -> Option<Vec<u8>> {
    if let Some(bytes) = st.backing.read(path) { return Some(bytes); }
    // SDK resources are addressed relative to the SDK root; never allow an
    // absolute path or a parent escape from disk reads.
    if path.starts_with("..") || path.contains('\0') { return None; }
    let candidate = st.sdk_root.join(path);
    // canonicalize both sides so "resources/../../secret" cannot escape.
    let canon = candidate.canonicalize().ok()?;
    let root = st.sdk_root.canonicalize().ok()?;
    if !canon.starts_with(&root) { return None; }
    std::fs::read(canon).ok()
}

unsafe extern "C" fn file_exists(url: ULString) -> bool {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_state(|st| {
            let path = normalise(&read_string(st, url));
            if path.is_empty() { return false; }
            st.backing.exists(&path) || load_bytes(st, &path).is_some()
        }).unwrap_or(false)
    })).unwrap_or(false)
}

unsafe extern "C" fn get_file_mime_type(url: ULString) -> ULString {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_state(|st| {
            let path = normalise(&read_string(st, url));
            make_string(st.sdk.as_ref(), mime_for(&path))
        }).unwrap_or(std::ptr::null_mut())
    })).unwrap_or(std::ptr::null_mut())
}

unsafe extern "C" fn get_file_charset(_url: ULString) -> ULString {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_state(|st| make_string(st.sdk.as_ref(), "utf-8")).unwrap_or(std::ptr::null_mut())
    })).unwrap_or(std::ptr::null_mut())
}

unsafe extern "C" fn open_file(url: ULString) -> ULBuffer {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        with_state(|st| {
            let path = normalise(&read_string(st, url));
            let bytes = load_bytes(st, &path)?;
            // ulCreateBufferFromCopy takes ownership of a copy, so no Rust
            // allocation can outlive this callback or be freed by the SDK.
            let ptr = if bytes.is_empty() { [0u8; 1].as_ptr() } else { bytes.as_ptr() };
            let buf = unsafe {
                (st.sdk.ul_create_buffer_from_copy)(ptr as *const c_void, bytes.len())
            };
            if buf.is_null() { None } else { Some(buf) }
        }).unwrap_or(None)
    })).unwrap_or(None).unwrap_or(std::ptr::null_mut())
}

#[cfg(test)]
mod tests {
    use super::normalise;
    #[test]
    fn path_normalisation() {
        assert_eq!(normalise("file:///C:/dict/a.css"), "C:/dict/a.css");
        assert_eq!(normalise("/resources/icu.dat?v=2"), "resources/icu.dat");
        assert_eq!(normalise("file://\\css\\..\\images\\a%20b.png"), "images/a b.png");
        assert_eq!(normalise("../../etc/passwd"), "etc/passwd");
    }
}
