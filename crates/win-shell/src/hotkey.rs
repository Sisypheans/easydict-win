//! Passive `WH_KEYBOARD_LL` observer for double Ctrl+C.
//!
//! The hook never blocks or replays keys: the first Ctrl+C reaches the
//! foreground application unchanged. A second Ctrl+C within 500 ms posts a
//! message to the host window, which then reads the clipboard on the UI thread.

use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::window::SharedHwnd;
use crate::{Error, Result, WM_APP_DOUBLE_COPY};

const VK_CONTROL: u32 = 0x11;
const VK_LCONTROL: u32 = 0xA2;
const VK_RCONTROL: u32 = 0xA3;
const VK_C: u32 = 0x43;
const WM_KEYDOWN_MSG: usize = 0x0100;
const WM_KEYUP_MSG: usize = 0x0101;
const WM_SYSKEYDOWN_MSG: usize = 0x0104;
const WM_SYSKEYUP_MSG: usize = 0x0105;
static DOUBLE_CLICK_WINDOW_MS: AtomicU32 = AtomicU32::new(500);

/// Apply the user setting for the double Ctrl+C window (milliseconds).
pub fn set_double_click_window_ms(ms: u32) {
    DOUBLE_CLICK_WINDOW_MS.store(ms.clamp(100, 2000), Ordering::Relaxed);
}

struct HookState {
    host: SharedHwnd,
    ctrl_down: bool,
    first_at: Option<u32>,
}

static STATE: OnceLock<Mutex<HookState>> = OnceLock::new();

pub(crate) struct KeyboardHook {
    handle: HHOOK,
}

impl KeyboardHook {
    pub(crate) fn install(host: HWND) -> Result<Self> {
        STATE.get_or_init(|| {
            Mutex::new(HookState {
                host: SharedHwnd(host),
                ctrl_down: false,
                first_at: None,
            })
        });
        let instance = unsafe { GetModuleHandleW(ptr::null()) };
        let handle = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(hook_proc), instance, 0) };
        if handle.is_null() {
            return Err(Error::Win32("SetWindowsHookExW(WH_KEYBOARD_LL) failed"));
        }
        Ok(Self { handle })
    }
}

impl Drop for KeyboardHook {
    fn drop(&mut self) {
        unsafe { UnhookWindowsHookEx(self.handle) };
    }
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    // A panic must never unwind out of a Win32 callback.
    let _ = std::panic::catch_unwind(|| {
        if code >= 0 && lparam != 0 {
            on_key(wparam, unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) });
        }
    });
    unsafe { CallNextHookEx(ptr::null_mut(), code, wparam, lparam) }
}

fn on_key(wparam: WPARAM, kb: &KBDLLHOOKSTRUCT) {
    let down = wparam == WM_KEYDOWN_MSG || wparam == WM_SYSKEYDOWN_MSG;
    let up = wparam == WM_KEYUP_MSG || wparam == WM_SYSKEYUP_MSG;

    let Ok(guard) = STATE
        .get()
        .expect("hook state initialized before hook install")
        .lock()
    else {
        return;
    };
    let mut st = guard;
    if matches!(kb.vkCode, VK_CONTROL | VK_LCONTROL | VK_RCONTROL) {
        if down {
            st.ctrl_down = true;
        } else if up {
            st.ctrl_down = false;
        }
        return;
    }
    if !down || kb.vkCode != VK_C || !st.ctrl_down {
        return;
    }

    let now = kb.time;
    match st.first_at {
        None => {
            st.first_at = Some(now);
        }
        Some(first) => {
            let elapsed = now.wrapping_sub(first);
            if elapsed > DOUBLE_CLICK_WINDOW_MS.load(Ordering::Relaxed) {
                // Timeout: treat this as a fresh first press.
                st.first_at = Some(now);
                return;
            }
            st.first_at = None;
            // Always post, even when the clipboard sequence number did not
            // change: an unchanged text clipboard is still valid for lookup.
            // The UI thread decides whether this was a file copy, which
            // belongs to other software sharing this hotkey.
            unsafe { PostMessageW(st.host.0, WM_APP_DOUBLE_COPY, 0, 0) };
        }
    }
}
