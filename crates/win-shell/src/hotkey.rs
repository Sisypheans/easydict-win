//! Passive `WH_KEYBOARD_LL` observer for double Ctrl+C.
//!
//! The hook never blocks or replays keys: the first Ctrl+C reaches the
//! foreground application unchanged. A second Ctrl+C within 500 ms posts a
//! message to the host window, which then reads the clipboard on the UI thread.

use std::ptr;
use std::sync::{Mutex, OnceLock};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::{Error, Result, WM_APP_DOUBLE_COPY};
use crate::clipboard::sequence_number;

const VK_CONTROL: u32 = 0x11;
const VK_LCONTROL: u32 = 0xA2;
const VK_RCONTROL: u32 = 0xA3;
const VK_C: u32 = 0x43;
const WM_KEYDOWN_MSG: usize = 0x0100;
const WM_KEYUP_MSG: usize = 0x0101;
const WM_SYSKEYDOWN_MSG: usize = 0x0104;
const WM_SYSKEYUP_MSG: usize = 0x0105;
const DOUBLE_CLICK_WINDOW_MS: u32 = 500;

struct HookState {
    host: HWND,
    ctrl_down: bool,
    first_at: Option<u32>,
    first_seq: u32,
}

static STATE: OnceLock<Mutex<HookState>> = OnceLock::new();

pub(crate) struct KeyboardHook {
    handle: HHOOK,
}

impl KeyboardHook {
    pub(crate) fn install(host: HWND) -> Result<Self> {
        STATE.get_or_init(|| {
            Mutex::new(HookState {
                host,
                ctrl_down: false,
                first_at: None,
                first_seq: sequence_number(),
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
        if code >= 0 && !lparam.is_null() {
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
            st.first_seq = sequence_number();
        }
        Some(first) => {
            let elapsed = now.wrapping_sub(first);
            if elapsed > DOUBLE_CLICK_WINDOW_MS {
                // Timeout: treat this as a fresh first press.
                st.first_at = Some(now);
                st.first_seq = sequence_number();
                return;
            }
            let copied = sequence_number() != st.first_seq;
            st.first_at = None;
            if copied {
                // No clipboard work inside the hook; the UI thread does it.
                unsafe { PostMessageW(st.host, WM_APP_DOUBLE_COPY, 0, 0) };
            }
        }
    }
}
