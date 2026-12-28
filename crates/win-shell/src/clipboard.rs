//! Clipboard reading for the double Ctrl+C path.
//!
//! Only CF_UNICODETEXT is accepted: images, files and empty clipboards are
//! ignored. `GetClipboardSequenceNumber` is used by the hotkey state machine
//! to confirm that a real copy happened between the two key presses.

use std::ptr;

use windows_sys::Win32::System::DataExchange::*;
use windows_sys::Win32::System::Memory::*;

const CF_UNICODETEXT: u32 = 13;
const CF_HDROP: u32 = 15;
const MAX_ATTEMPTS: usize = 5;

pub(crate) fn sequence_number() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

/// Returns None when the clipboard is locked by another process, is empty,
/// or holds no Unicode text. Never panics: called from the UI thread.
pub(crate) fn read_unicode_text() -> Option<String> {
    for _ in 0..MAX_ATTEMPTS {
        if unsafe { OpenClipboard(ptr::null_mut()) } == 0 {
            // Another process holds the clipboard. Yield and retry; do not
            // sleep with a timer inside the message loop.
            std::thread::yield_now();
            continue;
        }
        let text = unsafe { read_locked() };
        unsafe { CloseClipboard() };
        return text.filter(|s| !s.trim().is_empty());
    }
    None
}

unsafe fn read_locked() -> Option<String> {
    let handle = unsafe { GetClipboardData(CF_UNICODETEXT) };
    if handle.is_null() {
        return None;
    }
    let size = unsafe { GlobalSize(handle) } as usize;
    if size < 2 {
        return None;
    }
    let ptr = unsafe { GlobalLock(handle) } as *const u16;
    if ptr.is_null() {
        return None;
    }
    let words = unsafe { std::slice::from_raw_parts(ptr, size / std::mem::size_of::<u16>()) };
    let end = words.iter().position(|&c| c == 0).unwrap_or(words.len());
    let text = String::from_utf16_lossy(&words[..end]);
    unsafe { GlobalUnlock(handle) };
    Some(text)
}

/// True when the clipboard currently holds a file list (CF_HDROP).
/// Called on the UI thread only, before reading Unicode text.
pub(crate) fn is_file_copy() -> bool {
    unsafe { IsClipboardFormatAvailable(CF_HDROP) != 0 }
}
