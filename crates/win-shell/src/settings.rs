//! Native Win32 settings / dictionary-management window.
//!
//! The UI shell keeps its business logic out: the dialog works on a plain
//! value snapshot and returns the operations to apply, so `app` owns SQLite,
//! config files and the dictionary set. It is modal (nested message loop),
//! uses only native controls, and never starts a background thread.
//!
//! Layout follows GoldenDict-ng's Preferences: a top tab bar, one group box
//! per page, and a button row pinned to the bottom outside the tab area. All
//! strings come from `i18n::strings()` (system UI language), and every
//! coordinate is scaled by the window's per-monitor DPI.

use std::path::PathBuf;
use std::ptr;
use std::sync::{Mutex, OnceLock};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::Dialogs::*;
use windows_sys::Win32::UI::Controls::{
    ICC_TAB_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, NMHDR, TCIF_TEXT,
    TCM_GETCURSEL, TCM_INSERTITEMW, TCN_SELCHANGE, TCITEMW, WC_TABCONTROLW,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::i18n::strings;
use crate::window::{SharedHwnd, wide};
use crate::{DictItemView, Result};

const CLASS: &str = "EasyDictWinSettings";
const ID_TABS: u16 = 90;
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

/// Page ids stored in `Control::page`: 0 = always visible, 1..6 = tab index+1.
const PAGE_DICT: u8 = 1;
const PAGE_GENERAL: u8 = 2;
const PAGE_POPUP: u8 = 3;
const PAGE_AUDIO: u8 = 4;
const PAGE_NETWORK: u8 = 5;
const PAGE_ANKI: u8 = 6;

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

static DPI: OnceLock<u32> = OnceLock::new();

/// Scale a logical (96 DPI) coordinate to the settings window's DPI.
fn s(v: i32) -> i32 {
    crate::dpi::scale_size((v, 0), *DPI.get().unwrap_or(&96)).0
}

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
    page: u8,
}

struct State {
    window: SharedHwnd,
    controls: Vec<Control>,
    rows: Vec<DictRow>,
    operations: Vec<DictionaryOp>,
    values: SettingsValues,
    active_page: u8,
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
    let _ = DPI.set(crate::dpi::for_window(parent));
    let icc = INITCOMMONCONTROLSEX {
        dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
        dwICC: ICC_TAB_CLASSES,
    };
    unsafe { InitCommonControlsEx(&icc) };
    let instance = unsafe { GetModuleHandleW(ptr::null()) };
    register_class(instance)?;
    let title = wide(strings().settings_title);
    let class = wide(CLASS);
    let hwnd = unsafe {
        CreateWindowExW(
            0, class.as_ptr(), title.as_ptr(),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
            CW_USEDEFAULT, CW_USEDEFAULT, s(720), s(560),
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
        active_page: 0,
        done: false,
        saved: false,
    });
    with_state(|st| apply_page(st, 0));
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
        if with_state(|st| st.done).unwrap_or(true) { break; }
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
        active_page: 0,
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
    ($out:expr, $parent:expr, $instance:expr, $font:expr, $class:expr, $text:expr, $style:expr, $id:expr, $page:expr, $x:expr, $y:expr, $w:expr, $h:expr) => {{
        let text = wide($text);
        let cls = wide($class);
        let h = unsafe {
            CreateWindowExW(0, cls.as_ptr(), text.as_ptr(), $style,
                s($x), s($y), s($w), s($h),
                $parent, $id as isize as HMENU, $instance, ptr::null())
        };
        if !h.is_null() {
            unsafe { SendMessageW(h, WM_SETFONT, $font as usize, 1) };
            $out.push(Control { hwnd: SharedHwnd(h), id: $id, page: $page });
        }
    }};
}

fn create_tabs(out: &mut Vec<Control>, parent: HWND, instance: HINSTANCE, font: HGDIOBJ) {
    let empty = wide("");
    let hwnd = unsafe {
        CreateWindowExW(
            0, WC_TABCONTROLW, empty.as_ptr(),
            WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS | WS_TABSTOP,
            s(12), s(12), s(696), s(440),
            parent, ID_TABS as isize as HMENU, instance, ptr::null(),
        )
    };
    if hwnd.is_null() { return; }
    unsafe { SendMessageW(hwnd, WM_SETFONT, font as usize, 1) };
    out.push(Control { hwnd: SharedHwnd(hwnd), id: ID_TABS, page: 0 });
    let t = strings();
    for (index, title) in [
        t.tab_dictionaries, t.tab_general, t.tab_popup,
        t.tab_audio, t.tab_network, t.tab_anki,
    ].iter().enumerate() {
        let mut text = wide(title);
        let item = TCITEMW {
            mask: TCIF_TEXT,
            pszText: text.as_mut_ptr(),
            ..Default::default()
        };
        unsafe { SendMessageW(hwnd, TCM_INSERTITEMW, index, &item as *const _ as isize) };
    }
}

/// Tab content coordinates are measured from the settings window's client
/// origin; the tab control's display area starts just below the tab strip.
fn create_controls(
    parent: HWND, instance: HINSTANCE, font: HGDIOBJ,
    values: &SettingsValues, rows: &[DictRow],
) -> Vec<Control> {
    let mut out = Vec::new();
    let child = WS_CHILD | WS_VISIBLE | WS_TABSTOP;
    let group = WS_CHILD | WS_VISIBLE | BS_GROUPBOX_U;
    let t = strings();
    create_tabs(&mut out, parent, instance, font);

    // Page 1: dictionaries (list + operations).
    add!(out, parent, instance, font, "BUTTON", t.group_dictionaries, group, 0, PAGE_DICT, 20, 48, 680, 392);
    add!(out, parent, instance, font, "LISTBOX", "",
        WS_CHILD | WS_VISIBLE | WS_BORDER | WS_VSCROLL | LBS_NOTIFY_U | LBS_HASSTRINGS_U | WS_TABSTOP,
        ID_LIST, PAGE_DICT, 32, 72, 440, 344);
    for (i, (id, text)) in [
        (ID_IMPORT, t.btn_import), (ID_REMOVE, t.btn_remove), (ID_TOGGLE, t.btn_toggle),
        (ID_UP, t.btn_up), (ID_DOWN, t.btn_down),
    ].iter().enumerate() {
        add!(out, parent, instance, font, "BUTTON", text, child, *id, PAGE_DICT, 490, 76 + 42 * i as i32, 190, 32);
    }

    // Page 2: general behavior, one label/field pair per row.
    add!(out, parent, instance, font, "BUTTON", t.group_general, group, 0, PAGE_GENERAL, 20, 48, 680, 392);
    label(&mut out, parent, instance, font, t.lbl_dblclick, PAGE_GENERAL, 36, 82, 300, 22);
    edit(&mut out, parent, instance, font, ID_DBLCLICK, &values.double_click_window_ms.to_string(), PAGE_GENERAL, 360, 78, 110, 26);
    label(&mut out, parent, instance, font, t.lbl_zoom, PAGE_GENERAL, 36, 128, 300, 22);
    edit(&mut out, parent, instance, font, ID_ZOOM, &values.zoom_percent.to_string(), PAGE_GENERAL, 360, 124, 110, 26);
    label(&mut out, parent, instance, font, t.lbl_idle, PAGE_GENERAL, 36, 174, 300, 22);
    edit(&mut out, parent, instance, font, ID_IDLE, &values.renderer_idle_timeout_seconds.to_string(), PAGE_GENERAL, 360, 170, 110, 26);
    check(&mut out, parent, instance, font, ID_WARMUP, t.chk_warmup, values.warm_up_renderer, PAGE_GENERAL, 36, 220, 300, 24);

    // Page 3: popup behavior (documentation of the mouse-leave / pin policy).
    add!(out, parent, instance, font, "BUTTON", t.group_popup, group, 0, PAGE_POPUP, 20, 48, 680, 392);
    label(&mut out, parent, instance, font, t.popup_hint_hide, PAGE_POPUP, 36, 88, 640, 24);
    label(&mut out, parent, instance, font, t.popup_hint_pin, PAGE_POPUP, 36, 124, 640, 24);

    // Page 4: audio.
    add!(out, parent, instance, font, "BUTTON", t.group_audio, group, 0, PAGE_AUDIO, 20, 48, 680, 392);
    check(&mut out, parent, instance, font, ID_AUTO_PRONOUNCE, t.chk_auto_pronounce, values.auto_pronounce, PAGE_AUDIO, 36, 88, 320, 24);
    label(&mut out, parent, instance, font, t.lbl_volume, PAGE_AUDIO, 36, 132, 300, 22);
    edit(&mut out, parent, instance, font, ID_VOLUME, &values.volume_percent.to_string(), PAGE_AUDIO, 360, 128, 110, 26);

    // Page 5: network.
    add!(out, parent, instance, font, "BUTTON", t.group_network, group, 0, PAGE_NETWORK, 20, 48, 680, 392);
    label(&mut out, parent, instance, font, t.lbl_proxy, PAGE_NETWORK, 36, 88, 200, 22);
    edit(&mut out, parent, instance, font, ID_PROXY, &values.proxy, PAGE_NETWORK, 36, 116, 620, 26);

    // Page 6: AnkiConnect.
    add!(out, parent, instance, font, "BUTTON", t.group_anki, group, 0, PAGE_ANKI, 20, 48, 680, 392);
    check(&mut out, parent, instance, font, ID_ANKI_ENABLED, t.chk_enable_anki, values.anki_enabled, PAGE_ANKI, 36, 82, 320, 24);
    label(&mut out, parent, instance, font, t.lbl_anki_endpoint, PAGE_ANKI, 36, 128, 300, 22);
    edit(&mut out, parent, instance, font, ID_ANKI_ENDPOINT, &values.anki_endpoint, PAGE_ANKI, 36, 154, 620, 26);
    label(&mut out, parent, instance, font, t.lbl_anki_deck, PAGE_ANKI, 36, 200, 300, 22);
    edit(&mut out, parent, instance, font, ID_ANKI_DECK, &values.anki_deck, PAGE_ANKI, 36, 226, 300, 26);
    label(&mut out, parent, instance, font, t.lbl_anki_model, PAGE_ANKI, 360, 200, 300, 22);
    edit(&mut out, parent, instance, font, ID_ANKI_MODEL, &values.anki_model, PAGE_ANKI, 360, 226, 296, 26);

    // Always-visible button row, outside the tab control's display area.
    add!(out, parent, instance, font, "BUTTON", t.btn_save, child, ID_SAVE, 0, 470, 478, 110, 32);
    add!(out, parent, instance, font, "BUTTON", t.btn_cancel, child, ID_CANCEL, 0, 590, 478, 110, 32);

    let list = out.iter().find(|c| c.id == ID_LIST).map(|c| c.hwnd.0).unwrap_or(ptr::null_mut());
    for row in rows { list_add(list, row); }
    out
}

fn label(out: &mut Vec<Control>, parent: HWND, instance: HINSTANCE, font: HGDIOBJ,
         text: &str, page: u8, x: i32, y: i32, w: i32, h: i32) {
    // SS_LEFT == 0 (SystemServices feature is not enabled for this crate).
    add!(out, parent, instance, font, "STATIC", text, WS_CHILD | WS_VISIBLE, 0, page, x, y, w, h);
}
fn edit(out: &mut Vec<Control>, parent: HWND, instance: HINSTANCE, font: HGDIOBJ,
        id: u16, text: &str, page: u8, x: i32, y: i32, w: i32, h: i32) {
    add!(out, parent, instance, font, "EDIT", text, WS_CHILD | WS_VISIBLE | WS_BORDER | ES_AUTOHSCROLL_U, id, page, x, y, w, h);
}
fn check(out: &mut Vec<Control>, parent: HWND, instance: HINSTANCE, font: HGDIOBJ,
         id: u16, text: &str, checked: bool, page: u8, x: i32, y: i32, w: i32, h: i32) {
    add!(out, parent, instance, font, "BUTTON", text, WS_CHILD | WS_VISIBLE | BS_AUTOCHECKBOX_U, id, page, x, y, w, h);
    if checked {
        if let Some(hwnd) = out.iter().find(|c| c.id == id).map(|c| c.hwnd.0) {
            unsafe { SendMessageW(hwnd, BM_SETCHECK, BST_CHECKED, 0) };
        }
    }
}

fn apply_page(state: &mut State, index: u8) {
    state.active_page = index;
    for c in &state.controls {
        let visible = c.page == 0 || c.page == index + 1;
        unsafe { ShowWindow(c.hwnd.0, if visible { SW_SHOW } else { SW_HIDE }) };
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
    let t = strings();
    let filter: Vec<u16> = t.import_filter.encode_utf16().collect();
    let title = wide(t.import_title);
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

unsafe fn dispatch(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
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
            WM_NOTIFY => {
                if lparam != 0 {
                    let hdr = &*(lparam as *const NMHDR);
                    if hdr.idFrom == ID_TABS as usize && hdr.code == TCN_SELCHANGE {
                        let tab = with_state(|s| control(s, ID_TABS)).unwrap_or(ptr::null_mut());
                        let index = SendMessageW(tab, TCM_GETCURSEL, 0, 0) as u8;
                        with_state(|s| apply_page(s, index));
                    }
                }
                0
            }
            WM_CLOSE => {
                with_state(|s| { s.done = true; });
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

/// Refresh the dictionary-source capsule from anywhere on the UI thread.
pub fn set_dict_list_items(items: Vec<DictItemView>) {
    crate::dict_list::set_items_global(items);
}
