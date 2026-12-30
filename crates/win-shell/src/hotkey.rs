//! Passive `WH_KEYBOARD_LL` observer for the configurable global hotkeys.
//!
//! Defaults match the desktop requirements:
//! * quick lookup: double Ctrl+C (the same gesture as before);
//! * main lookup window: Ctrl+Alt+Q.
//!
//! The hook never blocks or replays keys. Matches are posted to the host
//! window so clipboard access and window switching happen on the UI thread.

use std::collections::HashSet;
use std::ptr;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::window::SharedHwnd;
use crate::{Error, Result};

pub(crate) const NM_QUICK_HOTKEY: u32 = 0x8000 + 1;
pub(crate) const NM_MAIN_HOTKEY: u32 = 0x8000 + 10;
pub(crate) const NM_OCR_HOTKEY: u32 = 0x8000 + 12;

const WM_KEYDOWN_MSG: usize = 0x0100;
const WM_KEYUP_MSG: usize = 0x0101;
const WM_SYSKEYDOWN_MSG: usize = 0x0104;
const WM_SYSKEYUP_MSG: usize = 0x0105;

const VK_CONTROL: u32 = 0x11;
const VK_LCONTROL: u32 = 0xA2;
const VK_RCONTROL: u32 = 0xA3;
const VK_MENU: u32 = 0x12;
const VK_LMENU: u32 = 0xA4;
const VK_RMENU: u32 = 0xA5;
const VK_SHIFT: u32 = 0x10;
const VK_LSHIFT: u32 = 0xA0;
const VK_RSHIFT: u32 = 0xA1;
const VK_LWIN: u32 = 0x5B;
const VK_RWIN: u32 = 0x5C;
const VK_C: u32 = 0x43;

static DOUBLE_CLICK_WINDOW_MS: AtomicU32 = AtomicU32::new(500);

/// Apply the user setting for the double Ctrl+C window (milliseconds).
pub fn set_double_click_window_ms(ms: u32) {
    DOUBLE_CLICK_WINDOW_MS.store(ms.clamp(100, 2000), Ordering::Relaxed);
}

pub(crate) fn double_click_window_ms() -> u32 {
    DOUBLE_CLICK_WINDOW_MS.load(Ordering::Relaxed)
}

#[derive(Clone, Debug)]
pub(crate) enum HotkeySpec {
    DoubleCtrlC,
    Combo { ctrl: bool, alt: bool, shift: bool, win: bool, vk: u32 },
}

#[derive(Clone, Debug)]
struct HookState {
    host: SharedHwnd,
    quick: HotkeySpec,
    main: HotkeySpec,
    ocr: HotkeySpec,
    keys_down: HashSet<u32>,
    first_ctrl_c_at: Option<u32>,
}

static STATE: OnceLock<Mutex<HookState>> = OnceLock::new();

pub(crate) struct KeyboardHook {
    handle: HHOOK,
}

impl KeyboardHook {
    pub(crate) fn install(host: HWND) -> Result<Self> {
        let defaults = (parse_hotkey("Ctrl+Ctrl+C"), parse_hotkey("Ctrl+Alt+Q"), parse_hotkey("Ctrl+Shift+Q"));
        STATE.get_or_init(|| {
            Mutex::new(HookState {
                host: SharedHwnd(host),
                quick: defaults.0.unwrap_or(HotkeySpec::DoubleCtrlC),
                main: defaults.1.unwrap_or(HotkeySpec::Combo {
                    ctrl: true, alt: true, shift: false, win: false, vk: b'Q' as u32,
                }),
                ocr: defaults.2.unwrap_or(HotkeySpec::Combo {
                    ctrl: true, alt: false, shift: true, win: false, vk: b'Q' as u32,
                }),
                keys_down: HashSet::new(),
                first_ctrl_c_at: None,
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

/// Update both global hotkeys. Invalid strings keep the previous binding so a
/// partially typed value can never disable hotkeys silently.
pub fn set_hotkeys(quick: &str, main: &str, ocr: &str) {
    let Some(mutex) = STATE.get() else { return; };
    let Ok(mut st) = mutex.lock() else { return; };
    if let Some(spec) = parse_hotkey(quick) {
        st.quick = spec;
    } else {
        tracing::warn!(quick, "invalid quick hotkey; keeping previous binding");
    }
    if let Some(spec) = parse_hotkey(main) {
        st.main = spec;
    } else {
        tracing::warn!(main, "invalid main hotkey; keeping previous binding");
    }
    if let Some(spec) = parse_hotkey(ocr) {
        st.ocr = spec;
    } else {
        tracing::warn!(ocr, "invalid OCR hotkey; keeping previous binding");
    }
    st.first_ctrl_c_at = None;
    st.keys_down.clear();
}

pub fn hotkey_is_valid(spec: &str) -> bool {
    parse_hotkey(spec).is_some()
}

/// Canonical display string for a captured chord.
pub fn hotkey_from_key(vk: u32, ctrl: bool, alt: bool, shift: bool, win: bool) -> Option<String> {
    let key = key_name(vk)?;
    let mut parts = Vec::new();
    if ctrl { parts.push("Ctrl".to_string()); }
    if alt { parts.push("Alt".to_string()); }
    if shift { parts.push("Shift".to_string()); }
    if win { parts.push("Win".to_string()); }
    if parts.is_empty() { return None; }
    parts.push(key);
    Some(parts.join("+"))
}

pub fn is_modifier_vk(vk: u32) -> bool {
    matches!(
        vk,
        VK_CONTROL | VK_LCONTROL | VK_RCONTROL | VK_MENU | VK_LMENU | VK_RMENU
            | VK_SHIFT | VK_LSHIFT | VK_RSHIFT | VK_LWIN | VK_RWIN
    )
}

pub(crate) fn parse_hotkey(spec: &str) -> Option<HotkeySpec> {
    let raw = spec.trim();
    if raw.is_empty() { return None; }
    let compact: String = raw.chars().filter(|c| !c.is_whitespace()).collect();
    let lower = compact.to_ascii_lowercase();
    if lower == "ctrl+ctrl+c" || lower == "double-ctrl+c" || lower == "doublectrl+c" {
        return Some(HotkeySpec::DoubleCtrlC);
    }
    let parts: Vec<&str> = compact.split('+').filter(|s| !s.is_empty()).collect();
    if parts.len() < 2 { return None; }
    let mut ctrl = false;
    let mut alt = false;
    let mut shift = false;
    let mut win = false;
    for token in &parts[..parts.len() - 1] {
        match token.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => ctrl = true,
            "alt" | "menu" => alt = true,
            "shift" => shift = true,
            "win" | "super" | "meta" => win = true,
            _ => return None,
        }
    }
    if !(ctrl || alt || shift || win) { return None; }
    let vk = parse_key(parts[parts.len() - 1])?;
    Some(HotkeySpec::Combo { ctrl, alt, shift, win, vk })
}

fn parse_key(token: &str) -> Option<u32> {
    let upper = token.to_ascii_uppercase();
    if upper.len() == 1 {
        let c = upper.as_bytes()[0] as char;
        if c.is_ascii_alphanumeric() {
            return Some(c as u32);
        }
    }
    if let Some(num) = upper.strip_prefix('F').and_then(|s| s.parse::<u32>().ok()) {
        if (1..=24).contains(&num) {
            return Some(0x70 + (num - 1));
        }
    }
    let vk = match upper.as_str() {
        "SPACE" => 0x20,
        "TAB" => 0x09,
        "ENTER" | "RETURN" => 0x0D,
        "ESC" | "ESCAPE" => 0x1B,
        "BACKSPACE" | "BACK" => 0x08,
        "INSERT" | "INS" => 0x2D,
        "DELETE" | "DEL" => 0x2E,
        "HOME" => 0x24,
        "END" => 0x23,
        "PAGEUP" | "PGUP" => 0x21,
        "PAGEDOWN" | "PGDN" => 0x22,
        "UP" => 0x26,
        "DOWN" => 0x28,
        "LEFT" => 0x25,
        "RIGHT" => 0x27,
        "`" | "~" => 0xC0,
        "-" => 0xBD,
        "=" => 0xBB,
        "[" => 0xDB,
        "]" => 0xDD,
        "\\" => 0xDC,
        ";" => 0xBA,
        "'" => 0xDE,
        "," => 0xBC,
        "." => 0xBE,
        "/" => 0xBF,
        _ => return None,
    };
    Some(vk)
}

fn key_name(vk: u32) -> Option<String> {
    if (b'A' as u32..=b'Z' as u32).contains(&vk) || (b'0' as u32..=b'9' as u32).contains(&vk) {
        return Some((vk as u8 as char).to_string());
    }
    if (0x70..=0x87).contains(&vk) {
        return Some(format!("F{}", vk - 0x70 + 1));
    }
    let name = match vk {
        0x20 => "Space", 0x09 => "Tab", 0x0D => "Enter", 0x1B => "Esc",
        0x08 => "Backspace", 0x2D => "Insert", 0x2E => "Delete",
        0x24 => "Home", 0x23 => "End", 0x21 => "PageUp", 0x22 => "PageDown",
        0x26 => "Up", 0x28 => "Down", 0x25 => "Left", 0x27 => "Right",
        0xC0 => "`", 0xBD => "-", 0xBB => "=", 0xDB => "[", 0xDD => "]",
        0xDC => "\\", 0xBA => ";", 0xDE => "'", 0xBC => ",", 0xBE => ".",
        0xBF => "/",
        _ => return None,
    };
    Some(name.to_string())
}

fn any_down(keys: &HashSet<u32>, generic: u32, left: u32, right: u32) -> bool {
    keys.contains(&generic) || keys.contains(&left) || keys.contains(&right)
}

fn mods_down(keys: &HashSet<u32>) -> (bool, bool, bool, bool) {
    (
        any_down(keys, VK_CONTROL, VK_LCONTROL, VK_RCONTROL),
        any_down(keys, VK_MENU, VK_LMENU, VK_RMENU),
        any_down(keys, VK_SHIFT, VK_LSHIFT, VK_RSHIFT),
        keys.contains(&VK_LWIN) || keys.contains(&VK_RWIN),
    )
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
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
    if !down && !up { return; }
    let Ok(guard) = STATE.get().and_then(|m| m.lock().ok()).ok_or(()) else { return; };
    let mut st = guard;
    let vk = kb.vkCode;
    if up {
        st.keys_down.remove(&vk);
        return;
    }
    // Windows autorepeat: down without an intervening up.
    if !st.keys_down.insert(vk) {
        return;
    }
    if is_modifier_vk(vk) {
        return;
    }
    let (ctrl, alt, shift, win) = mods_down(&st.keys_down);
    let host = st.host.0;
    if host.is_null() { return; }

    // Double Ctrl+C quick gesture (kept separate from chord matching).
    if vk == VK_C && ctrl && !alt && !shift && !win {
        if matches!(st.quick, HotkeySpec::DoubleCtrlC) {
            let now = kb.time;
            match st.first_ctrl_c_at {
                None => st.first_ctrl_c_at = Some(now),
                Some(first) => {
                    let elapsed = now.wrapping_sub(first);
                    if elapsed > DOUBLE_CLICK_WINDOW_MS.load(Ordering::Relaxed) {
                        st.first_ctrl_c_at = Some(now);
                    } else {
                        st.first_ctrl_c_at = None;
                        unsafe { PostMessageW(host, NM_QUICK_HOTKEY, 0, 0) };
                    }
                }
            }
        }
    }

    if matches_combo(&st.quick, vk, ctrl, alt, shift, win) {
        unsafe { PostMessageW(host, NM_QUICK_HOTKEY, 0, 0) };
    }
    if matches_combo(&st.main, vk, ctrl, alt, shift, win) {
        unsafe { PostMessageW(host, NM_MAIN_HOTKEY, 0, 0) };
    }
    if matches_combo(&st.ocr, vk, ctrl, alt, shift, win) {
        unsafe { PostMessageW(host, NM_OCR_HOTKEY, 0, 0) };
    }
}

fn matches_combo(
    spec: &HotkeySpec, vk: u32, ctrl: bool, alt: bool, shift: bool, win: bool,
) -> bool {
    match spec {
        HotkeySpec::DoubleCtrlC => false,
        HotkeySpec::Combo { ctrl: c, alt: a, shift: s, win: w, vk: key } => {
            vk == *key && ctrl == *c && alt == *a && shift == *s && win == *w
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_defaults_and_copies() {
        assert!(matches!(parse_hotkey("Ctrl+Ctrl+C"), Some(HotkeySpec::DoubleCtrlC)));
        assert!(matches!(
            parse_hotkey("ctrl+alt+q"),
            Some(HotkeySpec::Combo { ctrl: true, alt: true, shift: false, win: false, vk: 0x51 })
        ));
        assert_eq!(hotkey_from_key(0x51, true, true, false, false).as_deref(), Some("Ctrl+Alt+Q"));
        assert!(parse_hotkey("Ctrl").is_none());
    }
}
