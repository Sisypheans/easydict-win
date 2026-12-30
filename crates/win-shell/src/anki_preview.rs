//! Modal Anki preview dialog (port of Android `AnkiAddDialog`): shows the
//! Word and Phonetic fields before creating the note, allows editing both,
//! and returns the edited values on confirm.

use std::ptr;
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::i18n::strings;
use crate::window::{SharedHwnd, wide};
use crate::Result;

const CLASS: &str = "EasyDictWinAnkiPreview";
const ID_WORD: u16 = 100;
const ID_PHONETIC: u16 = 101;
const ID_CONFIRM: u16 = 1;
const ID_CANCEL: u16 = 2;
const WM_SETFONT: u32 = 0x0030;
const DEFAULT_GUI_FONT: i32 = 17;
const ES_AUTOHSCROLL_U: u32 = 0x0080;
const BS_DEFPUSHBUTTON_U: u32 = 0x0001;

static DPI: OnceLock<u32> = OnceLock::new();

fn s(v: i32) -> i32 {
    crate::dpi::scale_size((v, 0), *DPI.get().unwrap_or(&96)).0
}

#[derive(Debug, Clone)]
pub struct AnkiPreview {
    pub word: String,
    pub phonetic: String,
}

struct Control {
    hwnd: SharedHwnd,
    id: u16,
}

struct State {
    word: SharedHwnd,
    phonetic: SharedHwnd,
    done: bool,
    confirmed: bool,
    result: Option<AnkiPreview>,
}

fn with_state<R>(hwnd: HWND, f: impl FnOnce(&mut State) -> R) -> Option<R> {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, -21) as *mut State };
    if ptr.is_null() { return None; }
    Some(f(unsafe { &mut *ptr }))
}

fn text_of(hwnd: HWND) -> String {
    if hwnd.is_null() { return String::new(); }
    let len = unsafe { GetWindowTextLengthW(hwnd) }.max(0) as usize;
    let mut buf = vec![0u16; len + 2];
    let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    if n <= 0 { return String::new(); }
    String::from_utf16_lossy(&buf[..n as usize])
}

fn register_class(instance: HINSTANCE) -> Result<()> {
    let class = wide(CLASS);
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: 0,
        lpfnWndProc: Some(wndproc),
        cbClsExtra: 0, cbWndExtra: 0, hInstance: instance,
        hIcon: crate::icon::app_icon(),
        hCursor: unsafe { LoadCursorW(ptr::null_mut(), IDC_ARROW) },
        hbrBackground: (COLOR_BTNFACE as usize + 1) as HBRUSH,
        lpszMenuName: ptr::null(),
        lpszClassName: class.as_ptr(),
        hIconSm: crate::icon::app_icon(),
    };
    if unsafe { RegisterClassExW(&wc) } == 0 && unsafe { GetLastError() } != 1410 {
        return Err(crate::Error::Win32("RegisterClassExW(anki_preview) failed"));
    }
    Ok(())
}

fn center(parent: HWND, hwnd: HWND) {
    let mut rect: RECT = unsafe { std::mem::zeroed() };
    if unsafe { GetWindowRect(hwnd, &mut rect) } == 0 { return; }
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    let (x, y) = if !parent.is_null() && unsafe { GetWindowRect(parent, &mut rect) } != 0 {
        (rect.left + (rect.right - rect.left - width) / 2, rect.top + (rect.bottom - rect.top - height) / 2)
    } else {
        let w = unsafe { GetSystemMetrics(SM_CXSCREEN) };
        let h = unsafe { GetSystemMetrics(SM_CYSCREEN) };
        ((w - width) / 2, (h - height) / 2)
    };
    unsafe { SetWindowPos(hwnd, ptr::null_mut(), x.max(0), y.max(0), 0, 0, SWP_NOSIZE | SWP_NOZORDER) };
}

macro_rules! add {
    ($out:expr, $parent:expr, $instance:expr, $font:expr, $class:expr, $text:expr, $style:expr, $id:expr, $x:expr, $y:expr, $w:expr, $h:expr) => {{
        let text = wide($text);
        let cls = wide($class);
        let h = unsafe {
            CreateWindowExW(0, cls.as_ptr(), text.as_ptr(), $style,
                s($x), s($y), s($w), s($h),
                $parent, $id as isize as HMENU, $instance, ptr::null())
        };
        if !h.is_null() {
            unsafe { SendMessageW(h, WM_SETFONT, $font as usize, 1) };
            $out.push(Control { hwnd: SharedHwnd(h), id: $id });
        }
    }};
}

/// Open the preview dialog. `Ok(None)` means cancelled.
pub fn show_anki_preview(
    parent: HWND,
    word: &str,
    phonetic: &str,
) -> Result<Option<AnkiPreview>> {
    let _ = DPI.set(crate::dpi::for_window(parent));
    let instance = unsafe { GetModuleHandleW(ptr::null()) };
    register_class(instance)?;
    let t = strings();
    let title = wide(t.anki_add_title);
    let class = wide(CLASS);
    let hwnd = unsafe {
        CreateWindowExW(
            0, class.as_ptr(), title.as_ptr(),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
            CW_USEDEFAULT, CW_USEDEFAULT, s(460), s(250),
            parent, ptr::null_mut(), instance, ptr::null(),
        )
    };
    if hwnd.is_null() { return Err(crate::Error::Win32("CreateWindowExW(anki_preview) failed")); }
    center(parent, hwnd);
    let font = unsafe { GetStockObject(DEFAULT_GUI_FONT) };
    let child = WS_CHILD | WS_VISIBLE | WS_TABSTOP;
    let edit = WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_BORDER | ES_AUTOHSCROLL_U;
    let mut controls = Vec::new();
    add!(controls, hwnd, instance, font, "STATIC", t.anki_field_word, WS_CHILD | WS_VISIBLE, 0, 20, 18, 400, 20);
    add!(controls, hwnd, instance, font, "EDIT", word, edit, ID_WORD, 20, 42, 420, 26);
    add!(controls, hwnd, instance, font, "STATIC", t.anki_field_phonetic, WS_CHILD | WS_VISIBLE, 0, 20, 80, 400, 20);
    add!(controls, hwnd, instance, font, "EDIT", phonetic, edit, ID_PHONETIC, 20, 104, 420, 26);
    add!(controls, hwnd, instance, font, "BUTTON", t.anki_add_confirm,
        child | BS_DEFPUSHBUTTON_U, ID_CONFIRM, 248, 164, 90, 30);
    add!(controls, hwnd, instance, font, "BUTTON", t.btn_cancel,
        child, ID_CANCEL, 350, 164, 90, 30);
    let state = Box::into_raw(Box::new(State {
        word: SharedHwnd(controls.iter().find(|c| c.id == ID_WORD).map(|c| c.hwnd.0).unwrap_or(ptr::null_mut())),
        phonetic: SharedHwnd(controls.iter().find(|c| c.id == ID_PHONETIC).map(|c| c.hwnd.0).unwrap_or(ptr::null_mut())),
        done: false,
        confirmed: false,
        result: None,
    }));
    unsafe { SetWindowLongPtrW(hwnd, -21, state as isize) };
    unsafe {
        EnableWindow(parent, 0);
        ShowWindow(hwnd, SW_SHOW);
    }
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    loop {
        let ret = unsafe { GetMessageW(&mut msg, ptr::null_mut(), 0, 0) };
        if ret <= 0 { break; }
        unsafe {
            if IsDialogMessageW(hwnd, &mut msg) == 0 {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if with_state(hwnd, |st| st.done).unwrap_or(true) { break; }
    }
    let owned = unsafe {
        let p = GetWindowLongPtrW(hwnd, -21) as *mut State;
        if !p.is_null() {
            SetWindowLongPtrW(hwnd, -21, 0);
            Some(Box::from_raw(p))
        } else { None }
    };
    let result = owned.as_ref().and_then(|s| if s.confirmed { s.result.clone() } else { None });
    unsafe {
        DestroyWindow(hwnd);
        EnableWindow(parent, 1);
        SetForegroundWindow(parent);
    }
    Ok(result)
}

fn confirm(hwnd: HWND) {
    let values = with_state(hwnd, |st| {
        (text_of(st.word.0).trim().to_string(), text_of(st.phonetic.0).trim().to_string())
    });
    let Some((word, phonetic)) = values else { return; };
    if word.is_empty() { return; }
    with_state(hwnd, |st| {
        st.result = Some(AnkiPreview { word, phonetic });
        st.confirmed = true;
        st.done = true;
    });
    unsafe { PostMessageW(hwnd, WM_NULL, 0, 0) };
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match std::panic::catch_unwind(|| unsafe { dispatch(hwnd, msg, wparam, lparam) }) {
        Ok(result) => result,
        Err(payload) => { crate::log_panic("anki_preview_wndproc", payload); 0 }
    }
}

unsafe fn dispatch(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_COMMAND => {
                let id = (wparam & 0xFFFF) as u16;
                match id {
                    1 => confirm(hwnd),
                    2 => {
                        with_state(hwnd, |st| {
                            st.confirmed = false;
                            st.done = true;
                        });
                        PostMessageW(hwnd, WM_NULL, 0, 0);
                    }
                    _ => {}
                }
                0
            }
            WM_CLOSE => {
                with_state(hwnd, |st| {
                    st.confirmed = false;
                    st.done = true;
                });
                PostMessageW(hwnd, WM_NULL, 0, 0);
                0
            }
            WM_NCDESTROY => {
                let p = GetWindowLongPtrW(hwnd, -21) as *mut State;
                if !p.is_null() {
                    SetWindowLongPtrW(hwnd, -21, 0);
                    drop(Box::from_raw(p));
                }
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}