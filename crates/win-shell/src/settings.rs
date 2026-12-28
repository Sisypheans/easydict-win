//! Native Win32 settings / dictionary-management window.
//!
//! The UI shell keeps its business logic out: the dialog works on a plain
//! value snapshot and returns the operations to apply, so `app` owns SQLite,
//! config files and the dictionary set. It is modal (nested message loop),
//! uses only native controls, and never starts a background thread.

use std::path::PathBuf;
use std::ptr;
use std::sync::{Mutex, OnceLock};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::Dialogs::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::window::{SharedHwnd, wide};
use crate::{DictItemView, Result};

const CLASS: &str = "EasyDictWinSettings";
const ID_LIST: u16 = 100;
const ID_IMPORT: u16 = 101;
const ID_REMOVE: u16 = 102;
const ID_TOGGLE: u16 = 103;
const ID_UP: u16 = 104;
const ID_DOWN: u16 = 105;
const ID_DBLCLICK: u16 = 200;
const ID_ZOOM: u16 = 201;
const ID_IDLE: u16 = 202;
const ID_PROXY: u16 = 203;
const ID_ANKI_ENDPOINT: u16 = 204;
const ID_ANKI_DECK: u16 = 205;
const ID_ANKI_MODEL: u16 = 206;
const ID_VOLUME: u16 = 207;
const ID_WARMUP: u16 = 300;
const ID_ANKI_ENABLED: u16 = 301;
const ID_AUTO_PRONOUNCE: u16 = 302;
const ID_SAVE: u16 = 400;
const ID_CANCEL: u16 = 401;

const LB_ADDSTRING: u32 = 0x0180;
const LB_RESETCONTENT: u32 = 0x0184;
const LB_SETCURSEL: u32 = 0x0186;
const LB_GETCURSEL: u32 = 0x0188;
const BM_GETCHECK: u32 = 0x00F0;
const BM_SETCHECK: u32 = 0x00F1;
const BST_CHECKED: usize = 1;
const WM_SETFONT: u32 = 0x0030;
const DEFAULT_GUI_FONT: i32 = 17;
// windows-sys declares control-style constants as i32 and WS_* as u32.
const BS_GROUPBOX_U: u32 = BS_GROUPBOX as u32;
const BS_AUTOCHECKBOX_U: u32 = BS_AUTOCHECKBOX as u32;
const LBS_NOTIFY_U: u32 = LBS_NOTIFY as u32;
const LBS_HASSTRINGS_U: u32 = LBS_HASSTRINGS as u32;
const ES_AUTOHSCROLL_U: u32 = ES_AUTOHSCROLL as u32;

/// Editable settings exposed by the dialog.
#[derive(Debug, Clone)]
pub struct SettingsValues {
    pub double_click_window_ms: u32,
    pub zoom_percent: u32,
    pub renderer_idle_timeout_seconds: u32,
    pub warm_up_renderer: bool,
    pub proxy: String,
    pub anki_endpoint: String,
    pub anki_deck: String,
    pub anki_model: String,
    pub anki_enabled: bool,
    pub volume_percent: u32,
    pub auto_pronounce: bool,
}

/// One row in the dictionary list, keyed by the SQLite document id.
#[derive(Debug, Clone)]
pub struct DictRow {
    pub id: i64,
    pub name: String,
    pub enabled: bool,
}

#[derive(Debug, Clone)]
pub enum DictionaryOp {
    Import(PathBuf),
    Remove(i64),
    SetEnabled(i64, bool),
    Reorder(Vec<i64>),
}

#[derive(Debug)]
pub struct SettingsResult {
    pub saved: bool,
    pub values: SettingsValues,
    pub operations: Vec<DictionaryOp>,
}

struct Control {
    hwnd: SharedHwnd,
    id: u16,
}

struct State {
    window: SharedHwnd,
    controls: Vec<Control>,
    rows: Vec<DictRow>,
    operations: Vec<DictionaryOp>,
    values: SettingsValues,
    done: bool,
    saved: bool,
}

static STATE: OnceLock<Mutex<Option<State>>> = OnceLock::new();

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    let mut guard = STATE.get_or_init(|| Mutex::new(None)).lock().ok()?;
    Some(f(guard.as_mut()?))
}

fn control(state: &State, id: u16) -> HWND {
    state.controls.iter().find(|c| c.id == id).map(|c| c.hwnd.0).unwrap_or(ptr::null_mut())
}

/// Show the modal settings window and return the user's choices.
pub fn show_settings(parent: HWND, values: SettingsValues, rows: Vec<DictRow>) -> Result<SettingsResult> {
    let instance = unsafe { GetModuleHandleW(ptr::null()) };
    register_class(instance)?;
    let title = wide("EasyDict Settings");
    let class = wide(CLASS);
    let hwnd = unsafe {
        CreateWindowExW(
            0, class.as_ptr(), title.as_ptr(),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
            CW_USEDEFAULT, CW_USEDEFAULT, 660, 560,
            parent, ptr::null_mut(), instance, ptr::null(),
        )
    };
    if hwnd.is_null() { return Err(crate::Error::Win32("CreateWindowExW(settings) failed")); }
    center(parent, hwnd);
    let font = unsafe { GetStockObject(DEFAULT_GUI_FONT) };
    let controls = create_controls(hwnd, instance, font, &values, &rows);
    *STATE.get_or_init(|| Mutex::new(None)).lock().unwrap() = Some(State {
        window: SharedHwnd(hwnd),
        controls,
        rows,
        operations: Vec::new(),
        values,
        done: false,
        saved: false,
    });
    unsafe {
        EnableWindow(parent, 0);
        ShowWindow(hwnd, SW_SHOW);
    }
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    loop {
        let ret = unsafe { GetMessageW(&mut msg, ptr::null_mut(), 0, 0) };
        if ret <= 0 { break; }
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if with_state(|s| s.done).unwrap_or(true) { break; }
    }
    unsafe {
        DestroyWindow(hwnd);
        EnableWindow(parent, 1);
        SetForegroundWindow(parent);
    }
    let state = STATE.get().and_then(|m| m.lock().ok()).and_then(|mut g| g.take()).unwrap_or_else(|| State {
        window: SharedHwnd(ptr::null_mut()),
        controls: Vec::new(),
        rows: Vec::new(),
        operations: Vec::new(),
        values: defaults(),
        done: true,
        saved: false,
    });
    Ok(SettingsResult { saved: state.saved, values: state.values, operations: state.operations })
}

fn defaults() -> SettingsValues {
    SettingsValues {
        double_click_window_ms: 500, zoom_percent: 100, renderer_idle_timeout_seconds: 300,
        warm_up_renderer: true, proxy: String::new(), anki_endpoint: String::new(),
        anki_deck: String::new(), anki_model: String::new(), anki_enabled: false,
        volume_percent: 100, auto_pronounce: true,
    }
}

fn register_class(instance: HINSTANCE) -> Result<()> {
    let class = wide(CLASS);
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        style: 0,
        lpfnWndProc: Some(wndproc),
        cbClsExtra: 0, cbWndExtra: 0, hInstance: instance,
        hIcon: ptr::null_mut(),
        hCursor: unsafe { LoadCursorW(ptr::null_mut(), IDC_ARROW) },
        hbrBackground: (COLOR_BTNFACE as usize + 1) as HBRUSH,
        lpszMenuName: ptr::null(),
        lpszClassName: class.as_ptr(),
        hIconSm: ptr::null_mut(),
    };
    if unsafe { RegisterClassExW(&wc) } == 0 && unsafe { GetLastError() } != 1410 {
        return Err(crate::Error::Win32("RegisterClassExW(settings) failed"));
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
            CreateWindowExW(0, cls.as_ptr(), text.as_ptr(), $style, $x, $y, $w, $h,
                $parent, $id as isize as HMENU, $instance, ptr::null())
        };
        if !h.is_null() {
            unsafe { SendMessageW(h, WM_SETFONT, $font as usize, 1) };
            $out.push(Control { hwnd: SharedHwnd(h), id: $id });
        }
    }};
}

fn create_controls(
    parent: HWND, instance: HINSTANCE, font: HGDIOBJ,
    values: &SettingsValues, rows: &[DictRow],
) -> Vec<Control> {
    let mut out = Vec::new();
    let child = WS_CHILD | WS_VISIBLE | WS_TABSTOP;
    add!(out, parent, instance, font, "BUTTON", "Dictionaries (import is user-driven)",
        WS_CHILD | WS_VISIBLE | BS_GROUPBOX_U, 0, 12, 10, 630, 250);
    add!(out, parent, instance, font, "LISTBOX", "",
        WS_CHILD | WS_VISIBLE | WS_BORDER | WS_VSCROLL | LBS_NOTIFY_U | LBS_HASSTRINGS_U, ID_LIST, 20, 30, 420, 218);
    add!(out, parent, instance, font, "BUTTON", "Import...", child, ID_IMPORT, 450, 30, 180, 28);
    add!(out, parent, instance, font, "BUTTON", "Remove", child, ID_REMOVE, 450, 64, 180, 28);
    add!(out, parent, instance, font, "BUTTON", "Enable / Disable", child, ID_TOGGLE, 450, 98, 180, 28);
    add!(out, parent, instance, font, "BUTTON", "Move up", child, ID_UP, 450, 132, 180, 28);
    add!(out, parent, instance, font, "BUTTON", "Move down", child, ID_DOWN, 450, 166, 180, 28);

    add!(out, parent, instance, font, "BUTTON", "General", WS_CHILD | WS_VISIBLE | BS_GROUPBOX_U, 0, 12, 268, 630, 232);
    label(&mut out, parent, instance, font, "Double Ctrl+C window (ms)", 20, 292, 200, 20);
    edit(&mut out, parent, instance, font, ID_DBLCLICK, &values.double_click_window_ms.to_string(), 225, 288, 90, 24);
    label(&mut out, parent, instance, font, "Zoom (%)", 330, 292, 100, 20);
    edit(&mut out, parent, instance, font, ID_ZOOM, &values.zoom_percent.to_string(), 435, 288, 70, 24);
    label(&mut out, parent, instance, font, "Renderer idle timeout (s)", 515, 292, 130, 20);
    edit(&mut out, parent, instance, font, ID_IDLE, &values.renderer_idle_timeout_seconds.to_string(), 545, 316, 80, 24);

    label(&mut out, parent, instance, font, "HTTP proxy", 20, 326, 100, 20);
    edit(&mut out, parent, instance, font, ID_PROXY, &values.proxy, 130, 322, 375, 24);
    check(&mut out, parent, instance, font, ID_WARMUP, "Warm up renderer", values.warm_up_renderer, 515, 322, 125, 22);
    check(&mut out, parent, instance, font, ID_AUTO_PRONOUNCE, "Auto pronounce", values.auto_pronounce, 515, 348, 125, 22);

    label(&mut out, parent, instance, font, "AnkiConnect endpoint", 20, 360, 160, 20);
    edit(&mut out, parent, instance, font, ID_ANKI_ENDPOINT, &values.anki_endpoint, 185, 356, 255, 24);
    label(&mut out, parent, instance, font, "Deck", 450, 360, 50, 20);
    edit(&mut out, parent, instance, font, ID_ANKI_DECK, &values.anki_deck, 500, 356, 130, 24);
    label(&mut out, parent, instance, font, "Note type", 20, 392, 100, 20);
    edit(&mut out, parent, instance, font, ID_ANKI_MODEL, &values.anki_model, 130, 388, 150, 24);
    check(&mut out, parent, instance, font, ID_ANKI_ENABLED, "Enable Anki", values.anki_enabled, 290, 390, 120, 22);
    label(&mut out, parent, instance, font, "TTS volume (%)", 440, 392, 110, 20);
    edit(&mut out, parent, instance, font, ID_VOLUME, &values.volume_percent.to_string(), 550, 388, 80, 24);

    add!(out, parent, instance, font, "BUTTON", "Save", child, ID_SAVE, 430, 510, 100, 30);
    add!(out, parent, instance, font, "BUTTON", "Cancel", child, ID_CANCEL, 540, 510, 100, 30);

    let list = out.iter().find(|c| c.id == ID_LIST).map(|c| c.hwnd.0).unwrap_or(ptr::null_mut());
    for row in rows { list_add(list, row); }
    out
}

fn label(out: &mut Vec<Control>, parent: HWND, instance: HINSTANCE, font: HGDIOBJ, text: &str, x: i32, y: i32, w: i32, h: i32) {
    // SS_LEFT == 0 (SystemServices feature is not enabled for this crate).
    add!(out, parent, instance, font, "STATIC", text, WS_CHILD | WS_VISIBLE, 0, x, y, w, h);
}
fn edit(out: &mut Vec<Control>, parent: HWND, instance: HINSTANCE, font: HGDIOBJ, id: u16, text: &str, x: i32, y: i32, w: i32, h: i32) {
    add!(out, parent, instance, font, "EDIT", text, WS_CHILD | WS_VISIBLE | WS_BORDER | ES_AUTOHSCROLL_U, id, x, y, w, h);
}
fn check(out: &mut Vec<Control>, parent: HWND, instance: HINSTANCE, font: HGDIOBJ, id: u16, text: &str, checked: bool, x: i32, y: i32, w: i32, h: i32) {
    add!(out, parent, instance, font, "BUTTON", text, WS_CHILD | WS_VISIBLE | BS_AUTOCHECKBOX_U, id, x, y, w, h);
    if checked {
        if let Some(hwnd) = out.iter().find(|c| c.id == id).map(|c| c.hwnd.0) {
            unsafe { SendMessageW(hwnd, BM_SETCHECK, BST_CHECKED, 0) };
        }
    }
}

fn list_label(row: &DictRow) -> String {
    format!("{} {}", if row.enabled { "[x]" } else { "[ ]" }, row.name)
}

fn list_add(list: HWND, row: &DictRow) {
    let text = wide(&list_label(row));
    unsafe { SendMessageW(list, LB_ADDSTRING, 0, text.as_ptr() as isize) };
}

fn refresh_list(state: &State) {
    let list = control(state, ID_LIST);
    let selected = unsafe { SendMessageW(list, LB_GETCURSEL, 0, 0) } as i32;
    unsafe { SendMessageW(list, LB_RESETCONTENT, 0, 0) };
    for row in &state.rows { list_add(list, row); }
    if selected >= 0 && (selected as usize) < state.rows.len() {
        unsafe { SendMessageW(list, LB_SETCURSEL, selected as usize, 0) };
    }
}

fn text_of(state: &State, id: u16) -> String {
    let hwnd = control(state, id);
    let mut buf = [0u16; 512];
    let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) };
    if n <= 0 { return String::new(); }
    String::from_utf16_lossy(&buf[..n as usize])
}

fn number_of(state: &State, id: u16) -> u32 { text_of(state, id).trim().parse().unwrap_or(0) }

fn checked(state: &State, id: u16) -> bool {
    unsafe { SendMessageW(control(state, id), BM_GETCHECK, 0, 0) == BST_CHECKED as isize }
}

fn collect_values(state: &State) -> SettingsValues {
    SettingsValues {
        double_click_window_ms: number_of(state, ID_DBLCLICK).clamp(100, 2000),
        zoom_percent: number_of(state, ID_ZOOM).clamp(50, 200),
        renderer_idle_timeout_seconds: number_of(state, ID_IDLE).clamp(10, 3600),
        warm_up_renderer: checked(state, ID_WARMUP),
        proxy: text_of(state, ID_PROXY),
        anki_endpoint: text_of(state, ID_ANKI_ENDPOINT),
        anki_deck: text_of(state, ID_ANKI_DECK),
        anki_model: text_of(state, ID_ANKI_MODEL),
        anki_enabled: checked(state, ID_ANKI_ENABLED),
        volume_percent: number_of(state, ID_VOLUME).clamp(0, 100),
        auto_pronounce: checked(state, ID_AUTO_PRONOUNCE),
    }
}

/// Open the native file picker for user-imported dictionary files/directories.
fn pick_files(parent: HWND) -> Vec<PathBuf> {
    let mut buffer = [0u16; 32 * 1024];
    let filter: Vec<u16> = "Dictionary files (*.mdx;*.mdd;*.css;*.js)\0*.mdx;*.mdd;*.css;*.js\0All files\0*.*\0\0"
        .encode_utf16().collect();
    let title = wide("Import dictionaries");
    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = parent;
    ofn.lpstrFilter = filter.as_ptr();
    ofn.lpstrFile = buffer.as_mut_ptr();
    ofn.nMaxFile = buffer.len() as u32;
    ofn.lpstrTitle = title.as_ptr();
    ofn.Flags = OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_ALLOWMULTISELECT | OFN_HIDEREADONLY;
    if unsafe { GetOpenFileNameW(&mut ofn) } == 0 { return Vec::new(); }
    let parts: Vec<String> = buffer.split(|c| *c == 0)
        .take_while(|s| !s.is_empty())
        .map(|s| String::from_utf16_lossy(s))
        .collect();
    if parts.is_empty() { return Vec::new(); }
    if parts.len() == 1 { return vec![PathBuf::from(&parts[0])]; }
    let dir = PathBuf::from(&parts[0]);
    parts[1..].iter().map(|name| dir.join(name)).collect()
}

fn handle_command(state: &mut State, id: u16) {
    match id {
        ID_IMPORT => { /* handled in dispatch: the file picker runs without the state lock */ }
        ID_REMOVE => {
            if let Some(index) = selected(state) {
                let row = state.rows.remove(index);
                state.operations.push(DictionaryOp::Remove(row.id));
                refresh_list(state);
            }
        }
        ID_TOGGLE => {
            if let Some(index) = selected(state) {
                let row = &mut state.rows[index];
                row.enabled = !row.enabled;
                let (id, enabled) = (row.id, row.enabled);
                state.operations.push(DictionaryOp::SetEnabled(id, enabled));
                refresh_list(state);
            }
        }
        ID_UP | ID_DOWN => {
            if let Some(index) = selected(state) {
                let target = if id == ID_UP { index.checked_sub(1) } else { Some(index + 1) };
                if let Some(t) = target.filter(|t| *t < state.rows.len()) {
                    state.rows.swap(index, t);
                    state.operations.push(DictionaryOp::Reorder(state.rows.iter().map(|r| r.id).collect()));
                    let list = control(state, ID_LIST);
                    refresh_list(state);
                    unsafe { SendMessageW(list, LB_SETCURSEL, t, 0) };
                }
            }
        }
        ID_SAVE => {
            state.values = collect_values(state);
            state.saved = true;
            state.done = true;
            unsafe { PostQuitMessage(0) };
        }
        ID_CANCEL | 2 => {
            state.done = true;
            unsafe { PostQuitMessage(0) };
        }
        _ => {}
    }
}

/// Imported rows get temporary ids until `app` inserts them into SQLite.
fn next_temp_id(state: &State) -> i64 {
    state.rows.iter().map(|r| r.id).min().unwrap_or(0).saturating_sub(1)
}

fn selected(state: &State) -> Option<usize> {
    let index = unsafe { SendMessageW(control(state, ID_LIST), LB_GETCURSEL, 0, 0) };
    (index >= 0 && (index as usize) < state.rows.len()).then_some(index as usize)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    std::panic::catch_unwind(|| unsafe { dispatch(hwnd, msg, wparam, lparam) }).unwrap_or(0)
}

unsafe fn dispatch(hwnd: HWND, msg: u32, wparam: WPARAM, _lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_COMMAND => {
                let id = (wparam & 0xFFFF) as u16;
                if id == ID_IMPORT {
                    // The picker runs its own message loop; never hold STATE
                    // while it can dispatch back into this wndproc.
                    let owner = with_state(|s| s.window.0).unwrap_or(hwnd);
                    let paths = pick_files(owner);
                    with_state(|s| {
                        for path in paths {
                            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                            let row = DictRow { id: next_temp_id(s), name, enabled: true };
                            s.operations.push(DictionaryOp::Import(path));
                            s.rows.push(row);
                        }
                        refresh_list(s);
                    });
                } else {
                    with_state(|s| handle_command(s, id));
                }
                0
            }
            WM_CLOSE => {
                with_state(|s| { s.done = true; });
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, _lparam),
        }
    }
}

/// Refresh the dictionary-source capsule from anywhere on the UI thread.
pub fn set_dict_list_items(items: Vec<DictItemView>) {
    crate::dict_list::set_items_global(items);
}

