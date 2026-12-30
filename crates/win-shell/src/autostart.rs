//! Per-user autostart via the standard Windows Run registry key.
//!
//! `HKCU\Software\Microsoft\Windows\CurrentVersion\Run` is the conventional
//! no-admin mechanism used by desktop tray apps. The value stores the quoted
//! absolute executable path so spaces in the install directory work, and is
//! rewritten on every launch while enabled so moving the executable updates
//! the startup target.

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS};
use windows_sys::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_SET_VALUE, REG_SZ,
};

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = "EasyDict";

fn wide(text: &str) -> Vec<u16> {
    OsStr::new(text).encode_wide().chain(std::iter::once(0)).collect()
}

fn open_run_key() -> Result<HKEY, String> {
    let subkey = wide(RUN_KEY);
    let mut key: HKEY = std::ptr::null_mut();
    let rc = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            std::ptr::null(),
            0,
            KEY_SET_VALUE,
            std::ptr::null(),
            &mut key,
            std::ptr::null_mut(),
        )
    };
    if rc != ERROR_SUCCESS {
        return Err(format!("RegCreateKeyExW(Run) failed: {rc}"));
    }
    Ok(key)
}

/// Enable or disable launch at sign-in for the current user.
///
/// When enabled, the Run value is set to this executable (quoted). When
/// disabled, only our own named value is removed; other startup entries are
/// never touched.
pub fn sync_autostart(enabled: bool) -> Result<(), String> {
    if enabled {
        let exe = std::env::current_exe()
            .map_err(|e| format!("current_exe failed: {e}"))?;
        let mut path = exe.to_string_lossy().into_owned();
        if let Some(stripped) = path.strip_prefix(r"\\?\") {
            path = stripped.to_string();
        }
        let command = format!("\"{}\"", path);
        let data = wide(&command);
        let name = wide(VALUE_NAME);
        let key = open_run_key()?;
        let rc = unsafe {
            RegSetValueExW(
                key,
                name.as_ptr(),
                0,
                REG_SZ,
                data.as_ptr() as *const u8,
                (data.len() * std::mem::size_of::<u16>()) as u32,
            )
        };
        unsafe { RegCloseKey(key) };
        if rc != ERROR_SUCCESS {
            return Err(format!("RegSetValueExW(EasyDict) failed: {rc}"));
        }
        return Ok(());
    }

    let subkey = wide(RUN_KEY);
    let mut key: HKEY = std::ptr::null_mut();
    let rc = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            KEY_SET_VALUE,
            &mut key,
        )
    };
    if rc == ERROR_FILE_NOT_FOUND {
        return Ok(());
    }
    if rc != ERROR_SUCCESS {
        return Err(format!("RegOpenKeyExW(Run) failed: {rc}"));
    }
    let name = wide(VALUE_NAME);
    let del_rc = unsafe { RegDeleteValueW(key, name.as_ptr()) };
    unsafe { RegCloseKey(key) };
    if del_rc != ERROR_SUCCESS && del_rc != ERROR_FILE_NOT_FOUND {
        return Err(format!("RegDeleteValueW(EasyDict) failed: {del_rc}"));
    }
    Ok(())
}