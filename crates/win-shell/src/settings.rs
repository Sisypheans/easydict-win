//! Native Win32 settings / dictionary-management window.
//!
//! The UI shell keeps its business logic out: the window works on a plain
//! value snapshot and publishes operations to the host, so `app` owns SQLite,
//! config files and the dictionary set. Like iced's message/update model, the
//! settings window is non-modal: it never blocks the host event loop, never
//! disables the parent, and callbacks only enqueue messages for the host to
//! process on its normal event tick.
//!
//! Pages mirror the Android settings screens: dictionaries, general, popup,
//! audio/TTS engine settings (`TtsSettingsActivity`), network + online
//! translation engines (`OnlineEnginesActivity` / `OnlineEngineSettingsActivity`)
//! and AnkiConnect + card style (`AnkiSettingsActivity`).

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::ptr;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Controls::Dialogs::*;
use windows_sys::Win32::UI::Controls::{DRAWITEMSTRUCT, MEASUREITEMSTRUCT, ODS_DISABLED, ODS_FOCUS, ODS_SELECTED, WM_MOUSELEAVE};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetFocus, SetFocus, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use crate::i18n::{Lang, strings};
use crate::settings_ui::{self as ui, ButtonKind, Palette};
use crate::theme::Theme;
use crate::window::{SharedHwnd, wide};
use crate::Result;

const CLASS: &str = "EasyDictWinSettings";
const ID_TABS: u16 = 90;
const ID_LIST: u16 = 100;
const ID_IMPORT: u16 = 101;
const ID_REMOVE: u16 = 102;
const ID_TOGGLE: u16 = 103;
const ID_UP: u16 = 104;
const ID_DOWN: u16 = 105;
const ID_DICT_DETAILS: u16 = 106;
const ID_DBLCLICK: u16 = 200;
const ID_ZOOM: u16 = 201;
const ID_IDLE: u16 = 202;
const ID_PROXY: u16 = 203;
const ID_ANKI_ENDPOINT: u16 = 204;
const ID_ANKI_DECK: u16 = 205;
const ID_ANKI_MODEL: u16 = 206;
const ID_VOLUME: u16 = 207;
const ID_ANKI_TAGS: u16 = 209;
const ID_ANKI_FONT: u16 = 210;
const ID_THEME: u16 = 211;
const ID_QUICK_HOTKEY: u16 = 212;
const ID_MAIN_HOTKEY: u16 = 213;
const ID_QUICK_BIND: u16 = 214;
const ID_MAIN_BIND: u16 = 215;
const ID_OCR_HOTKEY: u16 = 216;
const ID_OCR_BIND: u16 = 217;
const ID_WARMUP: u16 = 300;
const ID_AUTOSTART: u16 = 306;
const ID_ANKI_ENABLED: u16 = 301;
const ID_AUTO_PRONOUNCE: u16 = 302;
const ID_ANKI_PHONETIC: u16 = 303;
const ID_ANKI_SENTENCE: u16 = 304;
const ID_ANKI_AUDIO: u16 = 305;
const ID_SAVE: u16 = 400;
const ID_CANCEL: u16 = 401;

// TTS engine page controls.
const ID_TTS_ENGINE_LIST: u16 = 500;
const ID_TTS_ENGINE_UP: u16 = 502;
const ID_TTS_ENGINE_DOWN: u16 = 503;
const ID_TTS_ENGINE_CONFIGURE: u16 = 518;
const ID_TTS_LANG_LIST: u16 = 510;
const ID_TTS_LANG_ADD: u16 = 512;
const ID_TTS_LANG_EDIT: u16 = 519;

// Online engines page controls.
const ID_ONLINE_LIST: u16 = 520;
const ID_ONLINE_UP: u16 = 522;
const ID_ONLINE_DOWN: u16 = 523;
const ID_ONLINE_ADD: u16 = 524;
const ID_ONLINE_REMOVE: u16 = 526;
const ID_ONLINE_NAME: u16 = 530;
const ID_ONLINE_API_BASE: u16 = 531;
const ID_ONLINE_API_KEY: u16 = 532;
const ID_ONLINE_MODEL: u16 = 533;
const ID_ONLINE_TEMP: u16 = 534;
const ID_ONLINE_MAX_TOKENS: u16 = 535;
const ID_ONLINE_PROMPT: u16 = 536;
// Language settings page.
const ID_LANGUAGE_JAPANESE: u16 = 600;
const ID_LANGUAGE_OCR: u16 = 601;

/// Page ids stored in `Control::page`: 0 = always visible, 1..6 = tab index+1.
const PAGE_DICT: u8 = 1;
const PAGE_GENERAL: u8 = 2;
const PAGE_AUDIO: u8 = 4;
const PAGE_NETWORK: u8 = 5;
const PAGE_ANKI: u8 = 6;
const PAGE_LANGUAGE: u8 = 7;
const PAGE_PROXY: u8 = 8;

/// Sidebar order (index -> `Control::page`). The popup-information page was
/// removed because it had no editable settings.
const PAGE_ORDER: [u8; 7] = [
    PAGE_DICT, PAGE_GENERAL, PAGE_AUDIO, PAGE_NETWORK, PAGE_ANKI, PAGE_LANGUAGE, PAGE_PROXY,
];
/// Logical layout: existing page controls are translated by this offset to
/// make room for the custom sidebar and the page header.
const CONTENT_DX: i32 = 208;
const CONTENT_DY: i32 = 92;
const SIDEBAR_W: i32 = 188;
const NAV_TOP: i32 = 76;
const NAV_H: i32 = 36;
const NAV_PITCH: i32 = 44;

fn is_toggle_id(id: u16) -> bool {
    (300..=306).contains(&id)
}

fn is_picker_id(id: u16) -> bool {
    matches!(id, ID_THEME | ID_ANKI_FONT | ID_ONLINE_MODEL)
}

fn is_setting_edit_id(id: u16) -> bool {
    matches!(id,
        ID_DBLCLICK | ID_ZOOM | ID_IDLE | ID_PROXY
        | ID_ANKI_ENDPOINT | ID_ANKI_DECK | ID_ANKI_MODEL | ID_VOLUME | ID_ANKI_TAGS
        | ID_QUICK_HOTKEY | ID_MAIN_HOTKEY | ID_OCR_HOTKEY
        | ID_ONLINE_NAME | ID_ONLINE_API_BASE | ID_ONLINE_API_KEY
        | ID_ONLINE_TEMP | ID_ONLINE_MAX_TOKENS | ID_ONLINE_PROMPT
    )
}

fn is_field_frame_id(id: u16) -> bool {
    is_setting_edit_id(id) || matches!(id, ID_LIST | ID_TTS_ENGINE_LIST | ID_TTS_LANG_LIST | ID_ONLINE_LIST)
}

const LB_ADDSTRING: u32 = 0x0180;
const LB_RESETCONTENT: u32 = 0x0184;
const LB_SETCURSEL: u32 = 0x0186;
const LB_GETCURSEL: u32 = 0x0188;
const LB_SETITEMHEIGHT: u32 = 0x01A0;
const LBN_SELCHANGE: usize = 1;
const LBN_DBLCLK: usize = 2;
const CBN_SELCHANGE: usize = 1;
const CB_ADDSTRING: u32 = 0x0143;
const CB_GETCURSEL: u32 = 0x0147;
const CB_RESETCONTENT: u32 = 0x014B;
const CB_SETCURSEL: u32 = 0x014E;
const CBS_DROPDOWN: u32 = 0x0002;
const CBS_DROPDOWNLIST: u32 = 0x0003;
const BM_GETCHECK: u32 = 0x00F0;
const BM_SETCHECK: u32 = 0x00F1;
const BST_CHECKED: usize = 1;
const WM_SETFONT: u32 = 0x0030;
const DEFAULT_GUI_FONT: i32 = 17;
const ES_WANTRETURN: u32 = 0x1000;
const ES_AUTOVSCROLL_U: u32 = ES_AUTOVSCROLL as u32;
// windows-sys declares control-style constants as i32 and WS_* as u32.
const BS_GROUPBOX_U: u32 = BS_GROUPBOX as u32;
const BS_AUTOCHECKBOX_U: u32 = BS_AUTOCHECKBOX as u32;
const LBS_NOTIFY_U: u32 = LBS_NOTIFY as u32;
const LBS_HASSTRINGS_U: u32 = LBS_HASSTRINGS as u32;
const ES_AUTOHSCROLL_U: u32 = ES_AUTOHSCROLL as u32;

/// Current DPI of the single non-modal settings window. Updated from the
/// actual window DPI on creation and from `WM_DPICHANGED` when the window is
/// moved to a monitor with a different scale factor.
static DPI: AtomicU32 = AtomicU32::new(96);
static UPDATING: AtomicBool = AtomicBool::new(false);
static SETTINGS_HWND: AtomicIsize = AtomicIsize::new(0);

fn current_dpi() -> u32 {
    DPI.load(Ordering::Relaxed).max(48)
}

/// Scale a logical (96 DPI) coordinate to the settings window's current DPI.
fn s(v: i32) -> i32 {
    crate::dpi::scale_size((v, 0), current_dpi()).0
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalVoiceOption {
    pub name: String,
    pub culture: String,
}

/// One online translation engine, mirroring `extras::online::Engine` without
/// making `win-shell` depend on `extras`.
#[derive(Debug, Clone)]
pub struct OnlineEngineValue {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub api_base: String,
    pub api_key: String,
    pub model: String,
    pub temperature: f32,
    pub max_tokens: u32,
    pub prompt: String,
    /// Model choices shown in the dropdown (`models_for(id)`), never persisted.
    pub models: Vec<String>,
}

/// Values for the TTS preview / Baidu test button. Carries unsaved form
/// values so the Baidu key/secret/per test uses exactly what is typed.
#[derive(Debug, Clone)]
pub struct PreviewRequest {
    pub engine: String,
    pub tag: String,
    pub rate: f32,
    pub pitch: f32,
    pub baidu_api_key: String,
    pub baidu_secret_key: String,
    pub baidu_per: i32,
    pub local_engine: String,
}

/// Editable settings exposed by the dialog.
#[derive(Debug, Clone)]
pub struct SettingsValues {
    pub double_click_window_ms: u32,
    pub zoom_percent: u32,
    pub autostart: bool,
    pub renderer_idle_timeout_seconds: u32,
    pub warm_up_renderer: bool,
    /// `system` | `light` | `dark`.
    pub theme_mode: String,
    pub quick_hotkey: String,
    pub main_hotkey: String,
    pub ocr_hotkey: String,
    pub proxy: String,
    pub anki_endpoint: String,
    pub anki_deck: String,
    pub anki_model: String,
    pub anki_tags: String,
    pub anki_show_phonetic_on_front: bool,
    pub anki_show_sentence_on_front: bool,
    pub anki_speak_on_front: bool,
    pub anki_font_size: String,
    pub anki_enabled: bool,
    pub volume_percent: u32,
    pub auto_pronounce: bool,
    // TTS engine settings (port of TtsPrefs).
    pub tts_engine_order: Vec<String>,
    pub tts_enabled_engines: Vec<String>,
    pub tts_selected_engine: String,
    pub tts_local_engine: String,
    pub tts_local_engine_label: String,
    pub tts_baidu_api_key: String,
    pub tts_baidu_secret_key: String,
    pub tts_baidu_per: i32,
    pub tts_languages: BTreeMap<String, Vec<String>>,
    pub tts_rate: BTreeMap<String, f32>,
    pub tts_pitch: BTreeMap<String, f32>,
    pub local_voices: Vec<LocalVoiceOption>,
    pub language_catalog: Vec<String>,
    // Online translation engines.
    pub online_engines: Vec<OnlineEngineValue>,
    /// Default engines used by the Add buttons (Index-Translate / DeepSeek).
    pub online_templates: Vec<OnlineEngineValue>,
}

/// One row in the dictionary list, keyed by the SQLite document id.
#[derive(Debug, Clone)]
pub struct DictRow {
    pub id: i64,
    pub name: String,
    pub enabled: bool,
    pub title: String,
    pub format: String,
    pub size_bytes: i64,
    pub path: String,
}

#[derive(Debug, Clone)]
pub enum DictionaryOp {
    Import { path: PathBuf, temp_id: i64 },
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
    /// Logical (96 DPI) box used to recompute the physical geometry on a
    /// per-monitor DPI change without recreating the control.
    logical: (i32, i32, i32, i32),
    single_edit: bool,
    /// Full visual box of a single-line EDIT; the child window itself is
    /// shortened and vertically centred inside it so native edit text sits in
    /// the middle of the iced-style 30px field frame.
    frame: Option<(i32, i32, i32, i32)>,
}

#[derive(Clone, Default)]
struct ChoiceData {
    items: Vec<String>,
    selected: usize,
}

struct State {
    window: SharedHwnd,
    controls: Vec<Control>,
    rows: Vec<DictRow>,
    operations: Vec<DictionaryOp>,
    values: SettingsValues,
    /// Checked state for owner-drawn toggle buttons. BS_OWNERDRAW buttons do
    /// not keep a native BM_SETCHECK state, so the checked bit lives in our
    /// state model, matching iced's state -> view -> message loop.
    toggles: BTreeMap<u16, bool>,
    active_page: u8,
    selected_lang: Option<String>,
    online_selected: Option<usize>,
    choices: BTreeMap<u16, ChoiceData>,
    hover_control: Option<u16>,
    hover_list_row: Option<(u16, usize)>,
    focused_edit: Option<u16>,
    preview: Option<Box<dyn Fn(PreviewRequest)>>,
    japanese: Option<Box<dyn Fn(HWND)>>,
    ocr: Option<Box<dyn Fn(HWND)>>,
    notify: Option<Box<dyn FnMut(SettingsResult)>>,
    dark: bool,
    hover_nav: Option<u8>,
    emit_pending: bool,
    font: HFONT,
    card_brush: HBRUSH,
    input_brush: HBRUSH,
}

static CURRENT_DARK: AtomicBool = AtomicBool::new(false);

/// Theme used by the settings-owned detail dialogs (Sudachi / OCR).
pub fn settings_dark() -> bool {
    CURRENT_DARK.load(Ordering::Relaxed)
}

impl Drop for State {
    fn drop(&mut self) {
        unsafe {
            if !self.card_brush.is_null() { DeleteObject(self.card_brush as HGDIOBJ); }
            if !self.input_brush.is_null() { DeleteObject(self.input_brush as HGDIOBJ); }
            if !self.font.is_null() { DeleteObject(self.font as HGDIOBJ); }
        }
    }
}

const GWLP_USERDATA: i32 = -21;

/// State is owned by the settings window through GWLP_USERDATA, exactly like
/// the popup shell. A global Mutex must not be used here: ShowWindow and
/// SendMessageW synchronously dispatch WM_COMMAND / WM_NOTIFY back into this
/// window procedure, so holding a non-reentrant lock across them deadlocks
/// the UI thread (that was the tab-switch freeze).
fn with_state<R>(hwnd: HWND, f: impl FnOnce(&mut State) -> R) -> Option<R> {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut State };
    if ptr.is_null() { return None; }
    Some(f(unsafe { &mut *ptr }))
}

fn control(state: &State, id: u16) -> HWND {
    state.controls.iter().find(|c| c.id == id).map(|c| c.hwnd.0).unwrap_or(ptr::null_mut())
}

/// Show or focus the non-modal settings window. Callbacks publish change
/// messages to the host instead of running business logic inside this window
/// procedure, mirroring iced's message -> update -> view loop.
pub fn show_settings(
    parent: HWND,
    values: SettingsValues,
    rows: Vec<DictRow>,
    preview: Option<Box<dyn Fn(PreviewRequest)>>,
    japanese: Option<Box<dyn Fn(HWND)>>,
    ocr: Option<Box<dyn Fn(HWND)>>,
    notify: Option<Box<dyn FnMut(SettingsResult)>>,
) -> Result<()> {
    let existing = SETTINGS_HWND.load(Ordering::Acquire) as HWND;
    if !existing.is_null() && unsafe { IsWindow(existing) } != 0 {
        unsafe {
            ShowWindow(existing, SW_SHOW);
            BringWindowToTop(existing);
            SetForegroundWindow(existing);
        }
        return Ok(());
    }
    let initial_dpi = if parent.is_null() { 96 } else { crate::dpi::for_window(parent) };
    DPI.store(initial_dpi, Ordering::Relaxed);
    let instance = unsafe { GetModuleHandleW(ptr::null()) };
    register_class(instance)?;
    let title = wide(strings().settings_title);
    let class = wide(CLASS);
    let hwnd = unsafe {
        CreateWindowExW(
            0, class.as_ptr(), title.as_ptr(),
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN,
            CW_USEDEFAULT, CW_USEDEFAULT, s(940), s(660),
            parent, ptr::null_mut(), instance, ptr::null(),
        )
    };
    if hwnd.is_null() {
        let err = unsafe { GetLastError() };
        tracing::warn!(err, class = CLASS, "CreateWindowExW(settings) failed");
        return Err(crate::Error::Win32("CreateWindowExW(settings) failed"));
    }
    // With a null owner the initial DPI is not known before the window exists.
    let actual_dpi = crate::dpi::for_window(hwnd);
    if actual_dpi != initial_dpi {
        DPI.store(actual_dpi, Ordering::Relaxed);
        unsafe {
            SetWindowPos(
                hwnd, ptr::null_mut(), 0, 0, s(940), s(660),
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }
    center(parent, hwnd);
    let dark = Theme::from_mode(&values.theme_mode).is_dark();
    let font = create_ui_font();
    let controls = create_controls(hwnd, instance, font, &values, &rows);
    let selected_lang = {
        let engine = values.tts_selected_engine.clone();
        values.tts_languages.get(&engine).and_then(|l| l.first().cloned())
    };
    let online_selected = (!values.online_engines.is_empty()).then_some(0);
    let toggles = BTreeMap::from([
        (ID_WARMUP, values.warm_up_renderer),
        (ID_AUTOSTART, values.autostart),
        (ID_ANKI_ENABLED, values.anki_enabled),
        (ID_AUTO_PRONOUNCE, values.auto_pronounce),
        (ID_ANKI_PHONETIC, values.anki_show_phonetic_on_front),
        (ID_ANKI_SENTENCE, values.anki_show_sentence_on_front),
        (ID_ANKI_AUDIO, values.anki_speak_on_front),
    ]);
    let state = Box::into_raw(Box::new(State {
        window: SharedHwnd(hwnd),
        controls,
        rows,
        operations: Vec::new(),
        values,
        toggles,
        active_page: 0,
        selected_lang,
        online_selected,
        choices: BTreeMap::new(),
        hover_control: None,
        hover_list_row: None,
        focused_edit: None,
        preview,
        japanese,
        ocr,
        notify,
        dark,
        hover_nav: None,
        emit_pending: false,
        font,
        card_brush: create_brush(Palette::new(dark).card_bg),
        input_brush: create_brush(Palette::new(dark).input_bg),
    }));
    unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, state as isize) };
    SETTINGS_HWND.store(hwnd as isize, Ordering::Release);
    CURRENT_DARK.store(dark, Ordering::Relaxed);
    init_pickers(hwnd);
    refresh_tts_engine_list(hwnd);
    refresh_tts_langs(hwnd);
    sync_tts_controls(hwnd);
    refresh_online_list(hwnd);
    load_online_fields(hwnd);
    apply_page(hwnd, 0);
    sync_renderer_controls(hwnd);
    unsafe {
        ShowWindow(hwnd, SW_SHOW);
        BringWindowToTop(hwnd);
        SetForegroundWindow(hwnd);
        SetFocus(hwnd);
    }
    Ok(())
}

fn defaults() -> SettingsValues {
    SettingsValues {
        double_click_window_ms: 500, zoom_percent: 100, autostart: true,
        renderer_idle_timeout_seconds: 300,
        warm_up_renderer: true, theme_mode: "system".into(),
        quick_hotkey: "Ctrl+Ctrl+C".into(), main_hotkey: "Ctrl+Alt+Q".into(),
        ocr_hotkey: "Ctrl+Shift+Q".into(),
        proxy: String::new(), anki_endpoint: String::new(),
        anki_deck: String::new(), anki_model: String::new(), anki_tags: String::new(),
        anki_show_phonetic_on_front: true, anki_show_sentence_on_front: false,
        anki_speak_on_front: false, anki_font_size: "MEDIUM".into(), anki_enabled: false,
        volume_percent: 100, auto_pronounce: true,
        tts_engine_order: vec!["local".into(), "microsoft".into(), "baidu".into()],
        tts_enabled_engines: vec!["local".into()], tts_selected_engine: "local".into(),
        tts_local_engine: String::new(), tts_local_engine_label: String::new(),
        tts_baidu_api_key: String::new(), tts_baidu_secret_key: String::new(),
        tts_baidu_per: 4119, tts_languages: BTreeMap::new(), tts_rate: BTreeMap::new(),
        tts_pitch: BTreeMap::new(), local_voices: Vec::new(), language_catalog: Vec::new(),
        online_engines: Vec::new(), online_templates: Vec::new(),
    }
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
        hbrBackground: ptr::null_mut(),
        lpszMenuName: ptr::null(),
        lpszClassName: class.as_ptr(),
        hIconSm: crate::icon::app_icon(),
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
        let style_v: u32 = $style;
        let lx = $x - 20 + CONTENT_DX;
        let ly = $y - 48 + CONTENT_DY;
        let cx = s(lx);
        let cy = s(ly);
        let cw = s($w);
        let ch = s($h);
        let single_edit = ($class).eq_ignore_ascii_case("EDIT")
            && (style_v & ES_MULTILINE as u32) == 0;
        let (wy, wh, frame) = if single_edit {
            let text_h = single_line_edit_height($font);
            (cy + ((ch - text_h) / 2).max(0), text_h, Some((cx, cy, cx + cw, cy + ch)))
        } else {
            (cy, ch, None)
        };
        let h = unsafe {
            CreateWindowExW(0, cls.as_ptr(), text.as_ptr(), style_v,
                cx, wy, cw, wh,
                $parent, $id as isize as HMENU, $instance, ptr::null())
        };
        if !h.is_null() {
            unsafe { SendMessageW(h, WM_SETFONT, $font as usize, 1) };
            $out.push(Control {
                hwnd: SharedHwnd(h), id: $id, page: $page,
                logical: (lx, ly, $w, $h), single_edit, frame,
            });
        }
    }};
}

fn single_line_edit_height(font: HGDIOBJ) -> i32 {
    unsafe {
        let dc = GetDC(ptr::null_mut());
        if dc.is_null() { return s(18); }
        let old = SelectObject(dc, font);
        let mut tm: TEXTMETRICW = std::mem::zeroed();
        let ok = GetTextMetricsW(dc, &mut tm);
        SelectObject(dc, old);
        ReleaseDC(ptr::null_mut(), dc);
        if ok != 0 { tm.tmHeight + s(2) } else { s(18) }
    }
}

fn create_ui_font() -> HFONT {
    let face = wide("Segoe UI");
    unsafe {
        CreateFontW(
            -s(13), 0, 0, 0, FW_NORMAL as i32, 0, 0, 0,
            DEFAULT_CHARSET as u32, OUT_DEFAULT_PRECIS as u32,
            CLIP_DEFAULT_PRECIS as u32, CLEARTYPE_QUALITY as u32,
            (DEFAULT_PITCH | FF_DONTCARE) as u32, face.as_ptr(),
        )
    }
}

/// Apply the new DPI to the non-modal settings window and every child control
/// in place, following Microsoft's WM_DPICHANGED guidance: resize using the
/// suggested rectangle, re-evaluate all DPI-dependent data/fonts, and never
/// keep a stale DPI cached forever.
unsafe fn apply_settings_dpi_change(hwnd: HWND, new_dpi: u32, suggested: &RECT) {
    unsafe {
        let new_dpi = if new_dpi == 0 { crate::dpi::for_window(hwnd) } else { new_dpi };
        DPI.store(new_dpi.max(48), Ordering::Relaxed);
        let w = (suggested.right - suggested.left).max(s(320));
        let h = (suggested.bottom - suggested.top).max(s(240));
        SetWindowPos(
            hwnd, ptr::null_mut(),
            suggested.left, suggested.top, w, h,
            SWP_NOZORDER | SWP_NOACTIVATE,
        );

        let new_font = create_ui_font();
        let old_font = with_state(hwnd, |st| {
            let old_font = st.font;
            if !new_font.is_null() { st.font = new_font; }
            let font = st.font;
            for c in &mut st.controls {
                let ch = c.hwnd.0;
                if ch.is_null() { continue; }
                if !new_font.is_null() {
                    SendMessageW(ch, WM_SETFONT, new_font as usize, 1);
                }
                let (lx, ly, lw, lh) = c.logical;
                let cx = s(lx);
                let cy = s(ly);
                let cw = s(lw);
                let ch_h = s(lh);
                let (wy, wh, frame) = if c.single_edit {
                    let text_h = single_line_edit_height(font);
                    (cy + ((ch_h - text_h) / 2).max(0), text_h, Some((cx, cy, cx + cw, cy + ch_h)))
                } else {
                    (cy, ch_h, None)
                };
                SetWindowPos(
                    ch, ptr::null_mut(), cx, wy, cw, wh,
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                c.frame = frame;
                if is_field_frame_id(c.id) {
                    let r = s(5) * 2;
                    let rgn = CreateRoundRectRgn(0, 0, cw + 1, wh + 1, r, r);
                    if !rgn.is_null() { SetWindowRgn(ch, rgn, 1); }
                }
            }
            old_font
        }).unwrap_or(ptr::null_mut());
        if !old_font.is_null() && old_font != new_font {
            DeleteObject(old_font as HGDIOBJ);
        }
        // Ownerdraw fixed-height listboxes cache item height; keep it in sync
        // with the new DPI so row text and switches do not clip.
        for (id, logical_h) in [
            (ID_LIST, 38i32),
            (ID_TTS_ENGINE_LIST, 40),
            (ID_ONLINE_LIST, 40),
            (ID_TTS_LANG_LIST, 30),
        ] {
            let ch = with_state(hwnd, |st| control(st, id)).unwrap_or(ptr::null_mut());
            if !ch.is_null() {
                SendMessageW(ch, LB_SETITEMHEIGHT, 0, s(logical_h) as isize);
            }
        }
        InvalidateRect(hwnd, ptr::null(), 0);
    }
}

fn create_brush(color: COLORREF) -> HBRUSH {
    unsafe { CreateSolidBrush(color) }
}

fn page_title(index: u8) -> &'static str {
    let t = strings();
    match index {
        0 => t.tab_dictionaries,
        1 => t.tab_general,
        2 => t.tab_audio,
        3 => t.tab_translate,
        4 => t.tab_anki,
        5 => t.tab_language,
        _ => t.tab_proxy,
    }
}

fn page_subtitle() -> &'static str {
    if strings().lang == Lang::ZhCn { "修改会立即生效" } else { "Changes are applied immediately" }
}

/// Paint helpers shared by the custom shell and owner-drawn controls.
unsafe fn gdi_round_rect(hdc: HDC, l: i32, t: i32, r: i32, b: i32, rad: i32, fill: Option<COLORREF>, stroke: Option<(i32, COLORREF)>) {
    unsafe { ui::round_rect(hdc, l, t, r, b, rad, fill, stroke) }
}

unsafe fn gdi_text(hdc: HDC, text: &str, rc: RECT, color: COLORREF, font: HFONT, flags: u32) {
    unsafe { ui::draw_text(hdc, text, rc, color, font, flags) }
}

fn picker(out: &mut Vec<Control>, parent: HWND, instance: HINSTANCE, font: HGDIOBJ,
          id: u16, page: u8, x: i32, y: i32, w: i32, h: i32) {
    add!(out, parent, instance, font, "BUTTON", "",
        WS_CHILD | WS_VISIBLE | WS_TABSTOP, id, page, x, y, w, h);
}

fn button(out: &mut Vec<Control>, parent: HWND, instance: HINSTANCE, font: HGDIOBJ,
          id: u16, text: &str, page: u8, x: i32, y: i32, w: i32, h: i32) {
    add!(out, parent, instance, font, "BUTTON", text,
        WS_CHILD | WS_VISIBLE | WS_TABSTOP, id, page, x, y, w, h);
}

fn create_controls(
    parent: HWND, instance: HINSTANCE, font: HGDIOBJ,
    values: &SettingsValues, rows: &[DictRow],
) -> Vec<Control> {
    let mut out = Vec::new();
    let t = strings();
    let edit_style = WS_CHILD | WS_VISIBLE | WS_TABSTOP | ES_AUTOHSCROLL_U;

    // Page 1: dictionaries (rows carry their own switch; no separate toggle button).
    add!(out, parent, instance, font, "LISTBOX", "",
        WS_CHILD | WS_VISIBLE | WS_VSCROLL | LBS_NOTIFY_U | LBS_HASSTRINGS_U
            | (LBS_OWNERDRAWFIXED as u32) | WS_TABSTOP,
        ID_LIST, PAGE_DICT, 32, 72, 460, 450);
    for (i, (id, text)) in [
        (ID_IMPORT, t.btn_import), (ID_REMOVE, t.btn_remove),
        (ID_UP, t.btn_up), (ID_DOWN, t.btn_down), (ID_DICT_DETAILS, t.btn_details),
    ].iter().enumerate() {
        button(&mut out, parent, instance, font, *id, text, PAGE_DICT, 508, 72 + 42 * i as i32, 196, 32);
    }

    // Page 2: general behavior.
    label(&mut out, parent, instance, font, t.lbl_dblclick, PAGE_GENERAL, 36, 72, 310, 24);
    add!(out, parent, instance, font, "EDIT", &values.double_click_window_ms.to_string(), edit_style, ID_DBLCLICK, PAGE_GENERAL, 380, 68, 120, 30);
    label(&mut out, parent, instance, font, t.lbl_zoom, PAGE_GENERAL, 36, 114, 310, 24);
    add!(out, parent, instance, font, "EDIT", &values.zoom_percent.to_string(), edit_style, ID_ZOOM, PAGE_GENERAL, 380, 110, 120, 30);
    label(&mut out, parent, instance, font, t.lbl_idle, PAGE_GENERAL, 36, 156, 310, 24);
    add!(out, parent, instance, font, "EDIT", &values.renderer_idle_timeout_seconds.to_string(), edit_style, ID_IDLE, PAGE_GENERAL, 380, 152, 120, 30);
    check(&mut out, parent, instance, font, ID_WARMUP, t.chk_warmup, values.warm_up_renderer, PAGE_GENERAL, 36, 202, 668, 24);
    check(&mut out, parent, instance, font, ID_AUTOSTART, t.chk_autostart, values.autostart, PAGE_GENERAL, 36, 238, 668, 24);
    label(&mut out, parent, instance, font, t.lbl_theme, PAGE_GENERAL, 36, 294, 300, 24);
    picker(&mut out, parent, instance, font, ID_THEME, PAGE_GENERAL, 480, 290, 224, 30);
    label(&mut out, parent, instance, font, t.lbl_quick_hotkey, PAGE_GENERAL, 36, 330, 330, 24);
    add!(out, parent, instance, font, "EDIT", &values.quick_hotkey, edit_style, ID_QUICK_HOTKEY, PAGE_GENERAL, 400, 326, 180, 30);
    button(&mut out, parent, instance, font, ID_QUICK_BIND, t.btn_bind_hotkey, PAGE_GENERAL, 590, 326, 114, 30);
    label(&mut out, parent, instance, font, t.lbl_main_hotkey, PAGE_GENERAL, 36, 372, 330, 24);
    add!(out, parent, instance, font, "EDIT", &values.main_hotkey, edit_style, ID_MAIN_HOTKEY, PAGE_GENERAL, 400, 368, 180, 30);
    button(&mut out, parent, instance, font, ID_MAIN_BIND, t.btn_bind_hotkey, PAGE_GENERAL, 590, 368, 114, 30);
    label(&mut out, parent, instance, font, t.lbl_ocr_hotkey, PAGE_GENERAL, 36, 414, 330, 24);
    add!(out, parent, instance, font, "EDIT", &values.ocr_hotkey, edit_style, ID_OCR_HOTKEY, PAGE_GENERAL, 400, 410, 180, 30);
    button(&mut out, parent, instance, font, ID_OCR_BIND, t.btn_bind_hotkey, PAGE_GENERAL, 590, 410, 114, 30);

    // Page 3: audio / TTS. The page keeps only primary controls (auto
    // pronounce, volume, engine list, language list). Engine details and
    // per-language tuning open in modal dialogs, matching Android's
    // TtsSettingsActivity (local voice picker / Baidu keys dialog / language
    // add dialog) without cramming secondary fields into the page.
    check(&mut out, parent, instance, font, ID_AUTO_PRONOUNCE, t.chk_auto_pronounce, values.auto_pronounce, PAGE_AUDIO, 36, 64, 668, 24);
    label(&mut out, parent, instance, font, t.lbl_volume, PAGE_AUDIO, 36, 100, 84, 24);
    add!(out, parent, instance, font, "EDIT", &values.volume_percent.to_string(), edit_style, ID_VOLUME, PAGE_AUDIO, 132, 96, 72, 30);

    label(&mut out, parent, instance, font, t.lbl_tts_engines, PAGE_AUDIO, 36, 160, 668, 22);
    list(&mut out, parent, instance, font, ID_TTS_ENGINE_LIST, PAGE_AUDIO, 36, 188, 668, 120);
    button(&mut out, parent, instance, font, ID_TTS_ENGINE_UP, t.btn_up, PAGE_AUDIO, 36, 316, 146, 30);
    button(&mut out, parent, instance, font, ID_TTS_ENGINE_DOWN, t.btn_down, PAGE_AUDIO, 194, 316, 146, 30);
    button(&mut out, parent, instance, font, ID_TTS_ENGINE_CONFIGURE, t.btn_configure_engine, PAGE_AUDIO, 352, 316, 352, 30);

    label(&mut out, parent, instance, font, t.lbl_tts_languages, PAGE_AUDIO, 36, 380, 668, 22);
    list(&mut out, parent, instance, font, ID_TTS_LANG_LIST, PAGE_AUDIO, 36, 408, 668, 90);
    button(&mut out, parent, instance, font, ID_TTS_LANG_ADD, t.btn_add_language, PAGE_AUDIO, 36, 504, 176, 30);
    button(&mut out, parent, instance, font, ID_TTS_LANG_EDIT, t.btn_edit_language, PAGE_AUDIO, 220, 504, 220, 30);

    // Page 4: online translation engines. Two clean columns: list + toolbar
    // on the left, editable engine fields on the right. A single primary Add
    // button opens a choice dialog built from the available templates.
    label(&mut out, parent, instance, font, t.lbl_online_engines, PAGE_NETWORK, 36, 72, 660, 22);
    list(&mut out, parent, instance, font, ID_ONLINE_LIST, PAGE_NETWORK, 36, 102, 260, 300);
    button(&mut out, parent, instance, font, ID_ONLINE_UP, t.btn_up, PAGE_NETWORK, 36, 410, 125, 30);
    button(&mut out, parent, instance, font, ID_ONLINE_DOWN, t.btn_down, PAGE_NETWORK, 171, 410, 125, 30);
    button(&mut out, parent, instance, font, ID_ONLINE_ADD, t.btn_add, PAGE_NETWORK, 36, 446, 260, 30);
    button(&mut out, parent, instance, font, ID_ONLINE_REMOVE, t.btn_remove, PAGE_NETWORK, 36, 482, 260, 30);

    label(&mut out, parent, instance, font, t.lbl_online_name, PAGE_NETWORK, 328, 100, 200, 20);
    add!(out, parent, instance, font, "EDIT", "", edit_style, ID_ONLINE_NAME, PAGE_NETWORK, 328, 122, 376, 30);
    label(&mut out, parent, instance, font, t.lbl_online_api_base, PAGE_NETWORK, 328, 160, 200, 20);
    add!(out, parent, instance, font, "EDIT", "", edit_style, ID_ONLINE_API_BASE, PAGE_NETWORK, 328, 182, 376, 30);
    label(&mut out, parent, instance, font, t.lbl_online_api_key, PAGE_NETWORK, 328, 220, 200, 20);
    add!(out, parent, instance, font, "EDIT", "", edit_style, ID_ONLINE_API_KEY, PAGE_NETWORK, 328, 242, 376, 30);
    label(&mut out, parent, instance, font, t.lbl_online_model, PAGE_NETWORK, 328, 280, 200, 20);
    // Reuse the same full-width custom picker widget as the Theme selector.
    picker(&mut out, parent, instance, font, ID_ONLINE_MODEL, PAGE_NETWORK, 328, 302, 376, 30);
    label(&mut out, parent, instance, font, t.lbl_online_temp, PAGE_NETWORK, 328, 340, 100, 20);
    add!(out, parent, instance, font, "EDIT", "0.3", edit_style, ID_ONLINE_TEMP, PAGE_NETWORK, 328, 362, 80, 30);
    label(&mut out, parent, instance, font, t.lbl_online_max_tokens, PAGE_NETWORK, 440, 340, 140, 20);
    add!(out, parent, instance, font, "EDIT", "512", edit_style, ID_ONLINE_MAX_TOKENS, PAGE_NETWORK, 440, 362, 84, 30);
    label(&mut out, parent, instance, font, t.lbl_online_prompt, PAGE_NETWORK, 328, 402, 120, 22);
    add!(out, parent, instance, font, "EDIT", "",
        WS_CHILD | WS_VISIBLE | WS_TABSTOP | WS_VSCROLL | ES_MULTILINE as u32 | ES_AUTOVSCROLL_U | ES_WANTRETURN,
        ID_ONLINE_PROMPT, PAGE_NETWORK, 328, 426, 376, 100);

    // Page 7: HTTP(S) proxy only; lives on its own tab at the end.
    label(&mut out, parent, instance, font, t.lbl_proxy, PAGE_PROXY, 36, 76, 400, 22);
    add!(out, parent, instance, font, "EDIT", &values.proxy, edit_style, ID_PROXY, PAGE_PROXY, 36, 102, 660, 30);

    // Page 6: AnkiConnect + card style.
    check(&mut out, parent, instance, font, ID_ANKI_ENABLED, t.chk_enable_anki, values.anki_enabled, PAGE_ANKI, 36, 72, 668, 24);
    label(&mut out, parent, instance, font, t.lbl_anki_endpoint, PAGE_ANKI, 36, 110, 300, 20);
    add!(out, parent, instance, font, "EDIT", &values.anki_endpoint, edit_style, ID_ANKI_ENDPOINT, PAGE_ANKI, 36, 138, 668, 30);
    label(&mut out, parent, instance, font, t.lbl_anki_deck, PAGE_ANKI, 36, 182, 300, 20);
    add!(out, parent, instance, font, "EDIT", &values.anki_deck, edit_style, ID_ANKI_DECK, PAGE_ANKI, 36, 210, 320, 30);
    label(&mut out, parent, instance, font, t.lbl_anki_model, PAGE_ANKI, 392, 182, 300, 20);
    add!(out, parent, instance, font, "EDIT", &values.anki_model, edit_style, ID_ANKI_MODEL, PAGE_ANKI, 392, 210, 312, 30);
    label(&mut out, parent, instance, font, t.lbl_anki_tags, PAGE_ANKI, 36, 254, 300, 20);
    add!(out, parent, instance, font, "EDIT", &values.anki_tags, edit_style, ID_ANKI_TAGS, PAGE_ANKI, 36, 282, 668, 30);
    label(&mut out, parent, instance, font, t.lbl_anki_style, PAGE_ANKI, 36, 326, 200, 20);
    check(&mut out, parent, instance, font, ID_ANKI_PHONETIC, t.chk_anki_phonetic, values.anki_show_phonetic_on_front, PAGE_ANKI, 36, 350, 668, 24);
    check(&mut out, parent, instance, font, ID_ANKI_SENTENCE, t.chk_anki_sentence, values.anki_show_sentence_on_front, PAGE_ANKI, 36, 386, 668, 24);
    check(&mut out, parent, instance, font, ID_ANKI_AUDIO, t.chk_anki_audio, values.anki_speak_on_front, PAGE_ANKI, 36, 422, 668, 24);
    label(&mut out, parent, instance, font, t.lbl_anki_font_size, PAGE_ANKI, 36, 466, 140, 24);
    picker(&mut out, parent, instance, font, ID_ANKI_FONT, PAGE_ANKI, 190, 462, 180, 30);

    // Page 7: language settings entry cards.
    button(&mut out, parent, instance, font, ID_LANGUAGE_JAPANESE,
        &format!("{}\n{}", t.language_japanese, t.sudachi_dict_section), PAGE_LANGUAGE, 36, 72, 660, 56);
    button(&mut out, parent, instance, font, ID_LANGUAGE_OCR,
        &format!("{}\n{}", t.language_ocr, t.ocr_model_section), PAGE_LANGUAGE, 36, 132, 660, 56);

    // Every BUTTON becomes an owner-drawn control so switches, pickers and
    // action buttons all share the same iced-inspired states and hover logic.
    for c in &out {
        let h = c.hwnd.0;
        let mut cls = [0u16; 32];
        let n = unsafe { GetClassNameW(h, cls.as_mut_ptr(), cls.len() as i32) };
        if n <= 0 { continue; }
        let class_name = String::from_utf16_lossy(&cls[..n as usize]);
        if class_name.eq_ignore_ascii_case("Button") {
            let style = unsafe { GetWindowLongPtrW(h, GWL_STYLE) } as u32;
            let new_style = (style & !(BS_TYPEMASK as u32)) | (BS_OWNERDRAW as u32);
            unsafe { SetWindowLongPtrW(h, GWL_STYLE, new_style as isize) };
        }
        if class_name.eq_ignore_ascii_case("Button") || class_name.eq_ignore_ascii_case("ListBox") {
            unsafe { SetWindowSubclass(h, Some(control_hover_subclass), HOVER_SUBCLASS_ID, c.id as usize); }
        }
        if class_name.eq_ignore_ascii_case("Edit") {
            let style = unsafe { GetWindowLongPtrW(h, GWL_STYLE) } as u32;
            // Single-line inputs commit on Enter and drop focus, mirroring
            // iced text_input's on_submit + unfocus flow. Multiline editors
            // (the online prompt) keep Enter for newlines.
            if style & ES_MULTILINE as u32 == 0 {
                unsafe { SetWindowSubclass(h, Some(single_line_edit_subclass), EDIT_SUBCLASS_ID, 0); }
            }
        }
        if is_field_frame_id(c.id) {
            let mut rc: RECT = unsafe { std::mem::zeroed() };
            unsafe { GetClientRect(h, &mut rc) };
            let r = s(5) * 2;
            unsafe {
                let rgn = CreateRoundRectRgn(0, 0, rc.right + 1, rc.bottom + 1, r, r);
                if !rgn.is_null() { SetWindowRgn(h, rgn, 1); }
            }
        }
    }

    // List rows carry their own iced-style toggler. Handle its hit region on
    // WM_LBUTTONDOWN directly in coordinates, so clicking the switch works even
    // when the row is already selected (LBN_SELCHANGE does not fire then).
    for id in [ID_LIST, ID_TTS_ENGINE_LIST, ID_ONLINE_LIST] {
        let h = control_id(&out, id);
        if !h.is_null() {
            unsafe { SetWindowSubclass(h, Some(list_switch_subclass), id as usize, 0); }
        }
    }

    let list = out.iter().find(|c| c.id == ID_LIST).map(|c| c.hwnd.0).unwrap_or(ptr::null_mut());
    for row in rows { list_add(list, row); }
    out
}

fn control_id(controls: &[Control], id: u16) -> HWND {
    controls.iter().find(|c| c.id == id).map(|c| c.hwnd.0).unwrap_or(ptr::null_mut())
}

const EDIT_SUBCLASS_ID: usize = 1;

/// Subclass for single-line EDIT children. iced's text_input unfocuses on
/// Enter/submit (and on clicks outside its bounds); native EDIT keeps focus on
/// Enter and beeps, so clear focus back to the settings window instead. Handle
/// WM_CHAR rather than WM_KEYDOWN so an active IME composition can consume the
/// Enter key to commit text before the edit loses focus.
unsafe extern "system" fn single_line_edit_subclass(
    hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM,
    _id: usize, _data: usize,
) -> LRESULT {
    unsafe {
        if msg == WM_CHAR && wparam as u32 == 0x0D {
            let parent = GetParent(hwnd);
            if !parent.is_null() { SetFocus(parent); }
            return 0;
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

/// iced-style pointer handling for list rows: the row toggler is a hit region
/// checked from the mouse-down coordinates, not from key state or cursor
/// globals. Consuming the press keeps the native list selection unchanged.
unsafe extern "system" fn list_switch_subclass(
    hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM,
    _id: usize, _data: usize,
) -> LRESULT {
    unsafe {
        if msg == WM_LBUTTONDOWN {
            let parent = GetParent(hwnd);
            let id = with_state(parent, |st| {
                st.controls.iter().find(|c| c.hwnd.0 == hwnd).map(|c| c.id)
            }).flatten();
            if let Some(id) = id {
                let x = crate::loword_lparam(lparam) as i16 as i32;
                let y = crate::hiword_lparam(lparam) as i16 as i32;
                let r = SendMessageW(hwnd, 0x01A9, 0, lparam); // LB_ITEMFROMPOINT
                let outside = ((r >> 16) & 0xFFFF) != 0;
                if !outside {
                    let item = (r & 0xFFFF) as usize;
                    let mut rc: RECT = std::mem::zeroed();
                    let ok = SendMessageW(hwnd, 0x0198, item, &mut rc as *mut RECT as LPARAM) != -1;
                    if ok {
                        let sr = switch_rect(rc);
                        let pad = s(6);
                        if x >= sr.left - pad && x <= sr.right + pad && y >= rc.top && y < rc.bottom {
                            SetFocus(parent);
                            match id {
                                ID_LIST => { if toggle_dict_at(parent, item) { schedule_emit(parent); } }
                                ID_TTS_ENGINE_LIST => { if toggle_tts_engine_at(parent, item) { schedule_emit(parent); } }
                                ID_ONLINE_LIST => { if toggle_online_at(parent, item) { schedule_emit(parent); } }
                                _ => {}
                            }
                            return 0;
                        }
                    }
                }
            }
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

fn anki_font_index(key: &str) -> usize {
    match key.trim().to_ascii_uppercase().as_str() {
        "SMALL" => 0,
        "LARGE" => 2,
        _ => 1,
    }
}

fn fill_combo_static(combo: HWND, items: &[&str], selected: usize) {
    if combo.is_null() { return; }
    unsafe {
        SendMessageW(combo, CB_RESETCONTENT, 0, 0);
        for item in items {
            let text = wide(item);
            SendMessageW(combo, CB_ADDSTRING, 0, text.as_ptr() as isize);
        }
        SendMessageW(combo, CB_SETCURSEL, selected, 0);
    }
}

fn label(out: &mut Vec<Control>, parent: HWND, instance: HINSTANCE, font: HGDIOBJ,
         text: &str, page: u8, x: i32, y: i32, w: i32, h: i32) {
    add!(out, parent, instance, font, "STATIC", text, WS_CHILD | WS_VISIBLE, 0, page, x, y, w, h);
}
fn edit(out: &mut Vec<Control>, parent: HWND, instance: HINSTANCE, font: HGDIOBJ,
        id: u16, text: &str, page: u8, x: i32, y: i32, w: i32, h: i32) {
    add!(out, parent, instance, font, "EDIT", text, WS_CHILD | WS_VISIBLE | WS_TABSTOP | ES_AUTOHSCROLL_U, id, page, x, y, w, h);
}
fn list(out: &mut Vec<Control>, parent: HWND, instance: HINSTANCE, font: HGDIOBJ,
        id: u16, page: u8, x: i32, y: i32, w: i32, h: i32) {
    add!(out, parent, instance, font, "LISTBOX", "",
        WS_CHILD | WS_VISIBLE | WS_VSCROLL | LBS_NOTIFY_U | LBS_HASSTRINGS_U
            | (LBS_OWNERDRAWFIXED as u32) | WS_TABSTOP,
        id, page, x, y, w, h);
}

fn init_pickers(hwnd: HWND) {
    let t = strings();
    let (theme_idx, font_idx) = with_state(hwnd, |st| {
        let theme = match st.values.theme_mode.trim().to_ascii_lowercase().as_str() {
            "light" => 1, "dark" => 2, _ => 0,
        };
        let font = anki_font_index(&st.values.anki_font_size);
        (theme, font)
    }).unwrap_or((0, 1));
    set_picker(hwnd, ID_THEME, vec![t.theme_system.to_string(), t.theme_light.to_string(), t.theme_dark.to_string()], theme_idx);
    set_picker(hwnd, ID_ANKI_FONT, vec![t.font_small.to_string(), t.font_medium.to_string(), t.font_large.to_string()], font_idx);
}

fn set_picker(hwnd: HWND, id: u16, items: Vec<String>, selected: usize) {
    let sel = if items.is_empty() { 0 } else { selected.min(items.len() - 1) };
    let label = if items.is_empty() {
        String::new()
    } else {
        items.get(sel).cloned().unwrap_or_default()
    };
    with_state(hwnd, |st| {
        st.choices.insert(id, ChoiceData { items, selected: sel });
    });
    let h = control_hwnd(hwnd, id);
    if !h.is_null() {
        let text = wide(&label);
        unsafe { SetWindowTextW(h, text.as_ptr()); InvalidateRect(h, ptr::null(), 0); }
    }
}

fn picker_index(hwnd: HWND, id: u16) -> usize {
    with_state(hwnd, |st| st.choices.get(&id).map(|c| c.selected).unwrap_or(0)).unwrap_or(0)
}

fn picker_open(hwnd: HWND, id: u16) {
    let data = with_state(hwnd, |st| st.choices.get(&id).cloned()).flatten();
    let Some(data) = data else { return; };
    if data.items.is_empty() { return; }
    let h = control_hwnd(hwnd, id);
    let enabled = unsafe { (GetWindowLongPtrW(h, GWL_STYLE) as u32 & WS_DISABLED) == 0 };
    if h.is_null() || !enabled { return; }
    let mut rc: RECT = unsafe { std::mem::zeroed() };
    unsafe { GetWindowRect(h, &mut rc) };
    let dark = with_state(hwnd, |st| st.dark).unwrap_or(false);
    ui::open_picker(hwnd, id, rc, data.items, data.selected, dark);
}

fn picker_apply_result(hwnd: HWND, id: u16, index: usize) {
    with_state(hwnd, |st| {
        if let Some(data) = st.choices.get_mut(&id) {
            if index < data.items.len() {
                data.selected = index;
            }
        }
    });
    let current = with_state(hwnd, |st| st.choices.get(&id).and_then(|c| c.items.get(c.selected).cloned())).flatten();
    if let Some(label) = current {
        let h = control_hwnd(hwnd, id);
        if !h.is_null() {
            let text = wide(&label);
            unsafe { SetWindowTextW(h, text.as_ptr()); InvalidateRect(h, ptr::null(), 0); }
        }
    }
    match id {
        ID_THEME | ID_ANKI_FONT => {
            schedule_emit(hwnd);
        }
        ID_ONLINE_MODEL => {
            flush_online(hwnd);
            schedule_emit(hwnd);
        }
        _ => {}
    }
}
fn check(out: &mut Vec<Control>, parent: HWND, instance: HINSTANCE, font: HGDIOBJ,
         id: u16, text: &str, _checked: bool, page: u8, x: i32, y: i32, w: i32, h: i32) {
    // A standalone boolean row is a plain label plus a narrow owner-drawn
    // switch button, like mainstream settings pages: text aligns with all other
    // labels and only the switch itself is clickable (no full-row hit target
    // and no row hover highlight).
    let sw = 48;
    let gap = 8;
    label(out, parent, instance, font, text, page, x, y, (w - sw - gap).max(1), h);
    add!(out, parent, instance, font, "BUTTON", "", WS_CHILD | WS_VISIBLE | (BS_OWNERDRAW as u32),
        id, page, x + w - sw, y, sw, h);
}

/// ShowWindow can synchronously dispatch WM_COMMAND / WM_NOTIFY back into
/// this window procedure, so snapshot the visibility first and release the
/// state borrow before touching Win32.
fn apply_page(hwnd: HWND, index: u8) {
    let page = PAGE_ORDER.get(index as usize).copied().unwrap_or(PAGE_DICT);
    let snapshot: Vec<(HWND, bool)> = with_state(hwnd, |st| {
        st.active_page = index;
        st.controls.iter()
            .map(|c| (c.hwnd.0, c.page == 0 || c.page == page))
            .collect()
    }).unwrap_or_default();
    ui::close_active_picker();
    set_hover_target(hwnd, None, None);
    for (h, visible) in snapshot {
        unsafe { ShowWindow(h, if visible { SW_SHOW } else { SW_HIDE }) };
    }
    update_tts_visibility(hwnd);
    unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
}

fn switch_page(hwnd: HWND, index: u8) {
    if index >= PAGE_ORDER.len() as u8 { return; }
    apply_page(hwnd, index);
    match index {
        2 => { refresh_tts_engine_list(hwnd); refresh_tts_langs(hwnd); sync_tts_controls(hwnd); }
        3 => { refresh_online_list(hwnd); load_online_fields(hwnd); }
        _ => {}
    }
}

/// `warm_up_renderer` (keep the renderer resident) and the idle timeout are
/// mutually exclusive in the UI: enabling the former disables the timeout
/// input and its stored value is preserved for when it is re-enabled.
fn sync_renderer_controls(hwnd: HWND) {
    let warm_up = checked(hwnd, ID_WARMUP);
    let idle = control_hwnd(hwnd, ID_IDLE);
    if !idle.is_null() {
        unsafe { EnableWindow(idle, if warm_up { 0 } else { 1 }); }
        unsafe { InvalidateRect(idle, ptr::null(), 0); }
    }
    unsafe { InvalidateRect(hwnd, ptr::null(), 0); }
}

/// Only the selected engine's configuration entry is meaningful; Microsoft
/// online speech needs no extra credentials, so its Configure button is
/// disabled (Android shows no detail row for it).
fn sync_tts_controls(hwnd: HWND) {
    let engine = with_state(hwnd, |st| st.values.tts_selected_engine.clone()).unwrap_or_default();
    let configure = control_hwnd(hwnd, ID_TTS_ENGINE_CONFIGURE);
    if !configure.is_null() {
        let enabled = engine != "microsoft";
        unsafe {
            EnableWindow(configure, enabled as i32);
            InvalidateRect(configure, ptr::null(), 0);
        }
    }
    unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
}

fn update_tts_visibility(hwnd: HWND) {
    sync_tts_controls(hwnd);
}

fn list_label(row: &DictRow) -> String {
    row.name.clone()
}

fn list_add(list: HWND, row: &DictRow) {
    let text = wide(&list_label(row));
    unsafe { SendMessageW(list, LB_ADDSTRING, 0, text.as_ptr() as isize) };
}

fn control_hwnd(hwnd: HWND, id: u16) -> HWND {
    with_state(hwnd, |s| control(s, id)).unwrap_or(ptr::null_mut())
}

fn refresh_list(hwnd: HWND) {
    let list = control_hwnd(hwnd, ID_LIST);
    let labels: Vec<String> = with_state(hwnd, |s| s.rows.iter().map(|r| list_label(r)).collect())
        .unwrap_or_default();
    UPDATING.store(true, Ordering::Relaxed);
    let selected = unsafe { SendMessageW(list, LB_GETCURSEL, 0, 0) } as i32;
    unsafe { SendMessageW(list, LB_RESETCONTENT, 0, 0) };
    for label in &labels {
        let text = wide(label);
        unsafe { SendMessageW(list, LB_ADDSTRING, 0, text.as_ptr() as isize) };
    }
    if selected >= 0 && (selected as usize) < labels.len() {
        unsafe { SendMessageW(list, LB_SETCURSEL, selected as usize, 0) };
    }
    UPDATING.store(false, Ordering::Relaxed);
}

fn fill_list(list: HWND, labels: &[String], selected: Option<usize>) {
    if list.is_null() { return; }
    UPDATING.store(true, Ordering::Relaxed);
    unsafe { SendMessageW(list, LB_RESETCONTENT, 0, 0) };
    for label in labels {
        let text = wide(label);
        unsafe { SendMessageW(list, LB_ADDSTRING, 0, text.as_ptr() as isize) };
    }
    if let Some(index) = selected {
        if index < labels.len() {
            unsafe { SendMessageW(list, LB_SETCURSEL, index, 0) };
        }
    }
    UPDATING.store(false, Ordering::Relaxed);
}

fn list_selected(hwnd: HWND, id: u16) -> Option<usize> {
    let index = unsafe { SendMessageW(control_hwnd(hwnd, id), LB_GETCURSEL, 0, 0) };
    (index >= 0).then_some(index as usize)
}

fn combo_selected(hwnd: HWND, id: u16) -> isize {
    unsafe { SendMessageW(control_hwnd(hwnd, id), CB_GETCURSEL, 0, 0) }
}

fn fill_combo(combo: HWND, items: &[String], selected: Option<usize>) {
    if combo.is_null() { return; }
    unsafe {
        SendMessageW(combo, CB_RESETCONTENT, 0, 0);
        for item in items {
            let text = wide(item);
            SendMessageW(combo, CB_ADDSTRING, 0, text.as_ptr() as isize);
        }
        if let Some(index) = selected {
            if index < items.len() {
                SendMessageW(combo, CB_SETCURSEL, index, 0);
            }
        }
    }
}

fn text_of(hwnd: HWND, id: u16) -> String {
    let control = control_hwnd(hwnd, id);
    if control.is_null() { return String::new(); }
    let len = unsafe { GetWindowTextLengthW(control) }.max(0) as usize;
    let mut buf = vec![0u16; len + 2];
    let n = unsafe { GetWindowTextW(control, buf.as_mut_ptr(), buf.len() as i32) };
    if n <= 0 { return String::new(); }
    String::from_utf16_lossy(&buf[..n as usize])
        .replace("\r\n", "\n")
        .replace('\r', "\n")
}

fn set_text(hwnd: HWND, id: u16, text: &str) {
    let control = control_hwnd(hwnd, id);
    if control.is_null() { return; }
    let value = wide(text);
    unsafe { SetWindowTextW(control, value.as_ptr()) };
}

fn number_of(hwnd: HWND, id: u16) -> u32 { text_of(hwnd, id).trim().parse().unwrap_or(0) }

fn checked(hwnd: HWND, id: u16) -> bool {
    with_state(hwnd, |s| s.toggles.get(&id).copied()).flatten().unwrap_or(false)
}

fn fmt_num(v: f32) -> String {
    if (v - 1.0).abs() < 0.001 { "1.0".to_string() } else { format!("{v:.2}") }
}

fn engine_title(key: &str) -> &'static str {
    let t = strings();
    match key {
        "local" => t.tts_engine_local,
        "microsoft" => t.tts_engine_microsoft,
        "baidu" => t.tts_engine_baidu,
        _ => t.tts_engine_local,
    }
}

fn normalize_engine_key(key: &str) -> String {
    match key {
        "local" | "microsoft" | "baidu" => key.to_string(),
        _ => "local".to_string(),
    }
}

// ---------------------------------------------------------------------------
// TTS engine page
// ---------------------------------------------------------------------------

fn tts_engine_meta(values: &SettingsValues, key: &str) -> String {
    let t = strings();
    match key {
        "local" => {
            if values.tts_local_engine_label.trim().is_empty() {
                t.tts_voice_default.to_string()
            } else {
                values.tts_local_engine_label.clone()
            }
        }
        "microsoft" => t.tts_microsoft_meta.to_string(),
        "baidu" => {
            if values.tts_baidu_api_key.trim().is_empty() || values.tts_baidu_secret_key.trim().is_empty() {
                t.tts_baidu_meta_missing.to_string()
            } else {
                t.tts_baidu_meta_configured.to_string()
            }
        }
        _ => String::new(),
    }
}

fn refresh_tts_engine_list(hwnd: HWND) {
    let Some((labels, selected)) = with_state(hwnd, |st| {
        let labels: Vec<String> = st.values.tts_engine_order.iter()
            .map(|k| engine_title(k).to_string()).collect();
        let selected = st.values.tts_engine_order.iter().position(|k| *k == st.values.tts_selected_engine);
        (labels, selected)
    }) else { return; };
    let list = control_hwnd(hwnd, ID_TTS_ENGINE_LIST);
    fill_list(list, &labels, selected);
}

fn voice_name_matches(listed: &str, selected: &str) -> bool {
    if listed.eq_ignore_ascii_case(selected) { return true; }
    // Saved SAPI desktop names carry a " Desktop" suffix; WinRT OneCore
    // voices expose the same display name without it.
    selected.strip_suffix(" Desktop")
        .map(|name| listed.eq_ignore_ascii_case(name))
        .unwrap_or(false)
}

/// Languages advertised by the installed WinRT voices, instead of filtering a
/// hard-coded catalog. When a specific voice is selected only its culture is
/// selectable; the default voice exposes every installed voice language.
fn local_languages(values: &SettingsValues) -> Vec<String> {
    let mut tags: Vec<String> = Vec::new();
    for voice in &values.local_voices {
        if !values.tts_local_engine.is_empty()
            && !voice_name_matches(&voice.name, &values.tts_local_engine)
        {
            continue;
        }
        let culture = voice.culture.trim();
        if culture.is_empty() { continue; }
        if !tags.iter().any(|tag| tag.eq_ignore_ascii_case(culture)) {
            tags.push(culture.to_string());
        }
    }
    tags
}

fn available_languages(engine: &str, values: &SettingsValues) -> Vec<String> {
    let enabled = values.tts_languages.get(engine).cloned().unwrap_or_default();
    let candidates: Vec<String> = match engine {
        "baidu" => values.language_catalog.iter().filter(|tag| {
            let base = tag.split('-').next().unwrap_or(tag).to_ascii_lowercase();
            base == "zh" || base == "en"
        }).cloned().collect(),
        "local" => local_languages(values),
        _ => values.language_catalog.clone(),
    };
    candidates.into_iter().filter(|tag| {
        !enabled.iter().any(|e| e.eq_ignore_ascii_case(tag))
    }).collect()
}

fn refresh_tts_langs(hwnd: HWND) {
    let enabled = with_state(hwnd, |st| {
        let engine = st.values.tts_selected_engine.clone();
        let enabled = st.values.tts_languages.get(&engine).cloned().unwrap_or_default();
        if !matches!(&st.selected_lang, Some(tag) if enabled.iter().any(|e| e == tag)) {
            st.selected_lang = enabled.first().cloned();
        }
        enabled
    }).unwrap_or_default();
    let selected_index = with_state(hwnd, |st| {
        st.selected_lang.as_ref().and_then(|tag| enabled.iter().position(|e| e == tag))
    }).flatten();
    fill_list(control_hwnd(hwnd, ID_TTS_LANG_LIST), &enabled, selected_index);
    sync_tts_controls(hwnd);
}

fn flush_tts(_hwnd: HWND) {}

/// Build the preview request from the current settings snapshot; unsaved
/// dialog values are passed separately by the dialogs.
fn trigger_preview(hwnd: HWND, request: PreviewRequest) {
    let callback = with_state(hwnd, |st| st.preview.take()).flatten();
    if let Some(callback) = &callback {
        callback(request);
    }
    with_state(hwnd, |st| st.preview = callback);
}

fn configure_local_voice(hwnd: HWND) {
    let Some((voices, current, dark)) = with_state(hwnd, |st| {
        Some((
            st.values.local_voices.clone(),
            st.values.tts_local_engine.clone(),
            st.dark,
        ))
    }).flatten() else { return; };
    let t = strings();
    let mut items = vec![t.tts_voice_default.to_string()];
    let mut selected = 0usize;
    for (i, voice) in voices.iter().enumerate() {
        items.push(format!("{} ({})", voice.name, voice.culture));
        if voice_name_matches(&voice.name, &current) {
            selected = i + 1;
        }
    }
    let Some(index) = ui::list_dialog(hwnd, dark, t.lbl_local_voice, &items, selected, t.btn_save) else { return; };
    with_state(hwnd, |st| {
        if index == 0 {
            st.values.tts_local_engine.clear();
            st.values.tts_local_engine_label = strings().tts_voice_default.to_string();
        } else if let Some(voice) = st.values.local_voices.get(index - 1) {
            st.values.tts_local_engine = voice.name.clone();
            st.values.tts_local_engine_label = format!("{} ({})", voice.name, voice.culture);
        }
    });
    refresh_tts_engine_list(hwnd);
    refresh_tts_langs(hwnd);
    schedule_emit(hwnd);
}

fn configure_baidu(hwnd: HWND) {
    let Some((api_key, secret_key, per, tag, rate, pitch, local_engine, dark)) = with_state(hwnd, |st| {
        let tag = st.selected_lang.clone().unwrap_or_else(|| "zh-CN".to_string());
        let key = format!("baidu:{tag}");
        Some((
            st.values.tts_baidu_api_key.clone(),
            st.values.tts_baidu_secret_key.clone(),
            st.values.tts_baidu_per,
            tag.clone(),
            st.values.tts_rate.get(&key).copied().unwrap_or(1.0),
            st.values.tts_pitch.get(&key).copied().unwrap_or(1.0),
            st.values.tts_local_engine.clone(),
            st.dark,
        ))
    }).flatten() else { return; };
    let t = strings();
    let fields = vec![
        (t.lbl_baidu_key.to_string(), api_key),
        (t.lbl_baidu_secret.to_string(), secret_key),
        (t.lbl_baidu_per.to_string(), per.to_string()),
    ];
    let action = Some((t.btn_test.to_string(), Box::new(move |values: &[String]| {
        let api = values.first().cloned().unwrap_or_default().trim().to_string();
        let secret = values.get(1).cloned().unwrap_or_default().trim().to_string();
        let per = values.get(2)
            .and_then(|v| v.trim().parse::<i32>().ok())
            .filter(|v| *v >= 0)
            .unwrap_or(4119);
        let request = PreviewRequest {
            engine: "baidu".to_string(),
            tag: tag.clone(),
            rate,
            pitch,
            baidu_api_key: api,
            baidu_secret_key: secret,
            baidu_per: per,
            local_engine: local_engine.clone(),
        };
        trigger_preview(hwnd, request);
    }) as Box<dyn FnMut(&[String])>));
    let result = ui::form_dialog(hwnd, dark, t.tts_engine_baidu, &fields, action, None, t.btn_save);
    if let ui::FormDialogResult::Confirm(values) = result {
        with_state(hwnd, |st| {
            st.values.tts_baidu_api_key = values.first().cloned().unwrap_or_default().trim().to_string();
            st.values.tts_baidu_secret_key = values.get(1).cloned().unwrap_or_default().trim().to_string();
            st.values.tts_baidu_per = values.get(2)
                .and_then(|v| v.trim().parse::<i32>().ok())
                .filter(|v| *v >= 0)
                .unwrap_or(4119);
        });
        refresh_tts_engine_list(hwnd);
        schedule_emit(hwnd);
    }
}

fn configure_tts_engine(hwnd: HWND) {
    let engine = with_state(hwnd, |st| st.values.tts_selected_engine.clone()).unwrap_or_default();
    match engine.as_str() {
        "local" => configure_local_voice(hwnd),
        "baidu" => configure_baidu(hwnd),
        _ => {
            let dark = with_state(hwnd, |st| st.dark).unwrap_or(false);
            let _ = ui::message_dialog(hwnd, strings().tts_engine_microsoft,
                strings().tts_no_extra_config, dark, false);
        }
    }
}

fn add_tts_language(hwnd: HWND) {
    let Some((engine, available, dark)) = with_state(hwnd, |st| {
        let engine = st.values.tts_selected_engine.clone();
        let available = available_languages(&engine, &st.values);
        Some((engine, available, st.dark))
    }).flatten() else { return; };
    let t = strings();
    if available.is_empty() {
        let _ = ui::message_dialog(hwnd, t.lbl_tts_languages, t.tts_lang_none, dark, false);
        return;
    }
    let labels: Vec<String> = available.clone();
    let Some(index) = ui::list_dialog(hwnd, dark, t.lbl_add_language, &labels, 0, t.btn_add) else { return; };
    let Some(tag) = available.get(index).cloned() else { return; };
    with_state(hwnd, |st| {
        st.values.tts_languages.entry(engine).or_default().push(tag.clone());
        st.selected_lang = Some(tag);
    });
    refresh_tts_langs(hwnd);
    schedule_emit(hwnd);
}

fn edit_tts_language(hwnd: HWND) {
    let Some(lang_index) = list_selected(hwnd, ID_TTS_LANG_LIST) else { return; };
    let Some((engine, tag, rate, pitch, baidu_key, baidu_secret, baidu_per, local_engine, dark)) =
        with_state(hwnd, |st| {
            let engine = st.values.tts_selected_engine.clone();
            let tag = st.values.tts_languages.get(&engine)?.get(lang_index)?.clone();
            let key = format!("{engine}:{tag}");
            Some((
                engine.clone(),
                tag,
                st.values.tts_rate.get(&key).copied().unwrap_or(1.0),
                st.values.tts_pitch.get(&key).copied().unwrap_or(1.0),
                st.values.tts_baidu_api_key.clone(),
                st.values.tts_baidu_secret_key.clone(),
                st.values.tts_baidu_per,
                st.values.tts_local_engine.clone(),
                st.dark,
            ))
        }).flatten()
    else { return; };
    let t = strings();
    let title = format!("{} · {}", t.lbl_edit_language, tag);
    let fields = vec![
        (format!("{} (0.5–2.0)", t.lbl_rate), fmt_num(rate)),
        (format!("{} (0.5–1.5)", t.lbl_pitch), fmt_num(pitch)),
    ];
    let preview_engine = engine.clone();
    let preview_tag = tag.clone();
    let action = Some((t.btn_preview.to_string(), Box::new(move |values: &[String]| {
        let rate = values.first().and_then(|v| v.trim().parse::<f32>().ok())
            .unwrap_or(1.0).clamp(0.5, 2.0);
        let pitch = values.get(1).and_then(|v| v.trim().parse::<f32>().ok())
            .unwrap_or(1.0).clamp(0.5, 1.5);
        let request = PreviewRequest {
            engine: preview_engine.clone(),
            tag: preview_tag.clone(),
            rate,
            pitch,
            baidu_api_key: baidu_key.clone(),
            baidu_secret_key: baidu_secret.clone(),
            baidu_per,
            local_engine: local_engine.clone(),
        };
        trigger_preview(hwnd, request);
    }) as Box<dyn FnMut(&[String])>));
    let result = ui::form_dialog(hwnd, dark, &title, &fields, action, Some(t.btn_remove.to_string()), t.btn_save);
    match result {
        ui::FormDialogResult::Confirm(values) => {
            let rate = values.first().and_then(|v| v.trim().parse::<f32>().ok())
                .unwrap_or(1.0).clamp(0.5, 2.0);
            let pitch = values.get(1).and_then(|v| v.trim().parse::<f32>().ok())
                .unwrap_or(1.0).clamp(0.5, 1.5);
            with_state(hwnd, |st| {
                let key = format!("{engine}:{tag}");
                st.values.tts_rate.insert(key.clone(), rate);
                st.values.tts_pitch.insert(key, pitch);
            });
            schedule_emit(hwnd);
        }
        ui::FormDialogResult::Danger => {
            with_state(hwnd, |st| {
                if let Some(list) = st.values.tts_languages.get_mut(&engine) {
                    list.retain(|t| *t != tag);
                }
                let key = format!("{engine}:{tag}");
                st.values.tts_rate.remove(&key);
                st.values.tts_pitch.remove(&key);
                st.selected_lang = st.values.tts_languages.get(&engine).and_then(|l| {
                    l.get(lang_index.saturating_sub(1).min(l.len().saturating_sub(1))).cloned()
                });
            });
            refresh_tts_langs(hwnd);
            schedule_emit(hwnd);
        }
        ui::FormDialogResult::Cancel => {}
    }
}

fn normalize_enabled_engines(state: &mut State) {
    let order = state.values.tts_engine_order.clone();
    let enabled = &state.values.tts_enabled_engines;
    state.values.tts_enabled_engines = order.into_iter()
        .filter(|key| enabled.iter().any(|e| e == key))
        .collect();
}

fn handle_tts_engine_selected(hwnd: HWND) {
    let Some(index) = list_selected(hwnd, ID_TTS_ENGINE_LIST) else { return; };
    let changed = with_state(hwnd, |st| {
        let Some(key) = st.values.tts_engine_order.get(index).cloned() else { return None; };
        if st.values.tts_selected_engine == key { return None; }
        st.values.tts_selected_engine = normalize_engine_key(&key);
        st.selected_lang = st.values.tts_languages.get(&key).and_then(|l| l.first().cloned());
        Some(())
    }).flatten().is_some();
    if changed {
        refresh_tts_langs(hwnd);
        sync_tts_controls(hwnd);
    }
}

fn toggle_tts_engine_at(hwnd: HWND, index: usize) -> bool {
    let changed = with_state(hwnd, |st| {
        let key = st.values.tts_engine_order.get(index)?.clone();
        if st.values.tts_enabled_engines.iter().any(|e| *e == key) {
            st.values.tts_enabled_engines.retain(|e| *e != key);
        } else {
            st.values.tts_enabled_engines.push(key);
        }
        normalize_enabled_engines(st);
        Some(())
    }).flatten().is_some();
    if changed {
        refresh_tts_engine_list(hwnd);
        refresh_tts_langs(hwnd);
        sync_tts_controls(hwnd);
    }
    changed
}

fn handle_tts_lang_selected(hwnd: HWND) {
    let Some(index) = list_selected(hwnd, ID_TTS_LANG_LIST) else { return; };
    let next = with_state(hwnd, |st| {
        let engine = st.values.tts_selected_engine.clone();
        st.values.tts_languages.get(&engine).and_then(|l| l.get(index).cloned())
    }).flatten();
    if next.is_none() { return; }
    with_state(hwnd, |st| st.selected_lang = next);
    sync_tts_controls(hwnd);
}

fn handle_tts_command(hwnd: HWND, id: u16) {
    match id {
        ID_TTS_ENGINE_UP | ID_TTS_ENGINE_DOWN => {
            let Some(index) = list_selected(hwnd, ID_TTS_ENGINE_LIST) else { return; };
            let target = if id == ID_TTS_ENGINE_UP { index.checked_sub(1) } else { Some(index + 1) };
            let moved = with_state(hwnd, |st| {
                let target = target.filter(|t| *t < st.values.tts_engine_order.len())?;
                let key = st.values.tts_engine_order.get(index)?.clone();
                st.values.tts_engine_order.swap(index, target);
                normalize_enabled_engines(st);
                Some((target, st.values.tts_selected_engine == key))
            }).flatten();
            if let Some((target, _)) = moved {
                refresh_tts_engine_list(hwnd);
                let list = control_hwnd(hwnd, ID_TTS_ENGINE_LIST);
                UPDATING.store(true, Ordering::Relaxed);
                unsafe { SendMessageW(list, LB_SETCURSEL, target, 0) };
                UPDATING.store(false, Ordering::Relaxed);
                refresh_tts_langs(hwnd);
                sync_tts_controls(hwnd);
            }
        }
        ID_TTS_LANG_ADD => add_tts_language(hwnd),
        ID_TTS_LANG_EDIT => edit_tts_language(hwnd),
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Online engine page
// ---------------------------------------------------------------------------

fn online_name(engine: &OnlineEngineValue) -> String {
    if engine.name.trim().is_empty() { engine.id.clone() } else { engine.name.clone() }
}

fn addable_online_templates(values: &SettingsValues) -> Vec<OnlineEngineValue> {
    values.online_templates.iter()
        .filter(|t| !values.online_engines.iter().any(|e| e.id == t.id))
        .cloned()
        .collect()
}

fn sync_online_add_button(hwnd: HWND) {
    let has = with_state(hwnd, |st| !addable_online_templates(&st.values).is_empty()).unwrap_or(false);
    let h = control_hwnd(hwnd, ID_ONLINE_ADD);
    if !h.is_null() {
        unsafe {
            EnableWindow(h, has as i32);
            InvalidateRect(h, ptr::null(), 0);
        }
    }
}

fn refresh_online_list(hwnd: HWND) {
    let Some((labels, selected)) = with_state(hwnd, |st| {
        let labels: Vec<String> = st.values.online_engines.iter()
            .map(|e| online_name(e)).collect();
        let selected = st.online_selected.filter(|i| *i < labels.len());
        (labels, selected)
    }) else { return; };
    fill_list(control_hwnd(hwnd, ID_ONLINE_LIST), &labels, selected);
    sync_online_add_button(hwnd);
}

fn load_online_fields(hwnd: HWND) {
    let Some(engine) = with_state(hwnd, |st| {
        st.online_selected.and_then(|i| st.values.online_engines.get(i).cloned())
    }).flatten() else {
        for id in [ID_ONLINE_NAME, ID_ONLINE_API_BASE, ID_ONLINE_API_KEY, ID_ONLINE_TEMP, ID_ONLINE_MAX_TOKENS, ID_ONLINE_PROMPT] {
            set_text(hwnd, id, "");
        }
        set_picker(hwnd, ID_ONLINE_MODEL, Vec::new(), 0);
        for id in [ID_ONLINE_NAME, ID_ONLINE_API_BASE, ID_ONLINE_API_KEY, ID_ONLINE_MODEL, ID_ONLINE_TEMP, ID_ONLINE_MAX_TOKENS, ID_ONLINE_PROMPT] {
            unsafe { EnableWindow(control_hwnd(hwnd, id), 0) };
        }
        unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
        return;
    };
    set_text(hwnd, ID_ONLINE_NAME, &engine.name);
    set_text(hwnd, ID_ONLINE_API_BASE, &engine.api_base);
    set_text(hwnd, ID_ONLINE_API_KEY, &engine.api_key);
    set_text(hwnd, ID_ONLINE_TEMP, &format!("{}", engine.temperature));
    set_text(hwnd, ID_ONLINE_MAX_TOKENS, &engine.max_tokens.to_string());
    let prompt = wide(&engine.prompt.replace('\n', "\r\n"));
    let prompt_hwnd = control_hwnd(hwnd, ID_ONLINE_PROMPT);
    unsafe { SetWindowTextW(prompt_hwnd, prompt.as_ptr()) };
    let mut models = engine.models.clone();
    if !engine.model.trim().is_empty() && !models.iter().any(|m| m == &engine.model) {
        models.insert(0, engine.model.clone());
    }
    let selected = models.iter().position(|m| *m == engine.model).unwrap_or(0);
    set_picker(hwnd, ID_ONLINE_MODEL, models, selected);
    for id in [ID_ONLINE_NAME, ID_ONLINE_API_BASE, ID_ONLINE_API_KEY, ID_ONLINE_MODEL, ID_ONLINE_TEMP, ID_ONLINE_MAX_TOKENS, ID_ONLINE_PROMPT] {
        unsafe { EnableWindow(control_hwnd(hwnd, id), 1) };
    }
    unsafe { InvalidateRect(hwnd, ptr::null(), 0) };
}

fn flush_online(hwnd: HWND) {
    let Some(index) = with_state(hwnd, |st| st.online_selected).flatten() else { return; };
    let name = text_of(hwnd, ID_ONLINE_NAME);
    let api_base = text_of(hwnd, ID_ONLINE_API_BASE);
    let api_key = text_of(hwnd, ID_ONLINE_API_KEY);
    let model = with_state(hwnd, |st| {
        st.choices.get(&ID_ONLINE_MODEL)
            .and_then(|c| c.items.get(c.selected).cloned())
    }).flatten().unwrap_or_default().trim().to_string();
    let temp_text = text_of(hwnd, ID_ONLINE_TEMP);
    let max_text = text_of(hwnd, ID_ONLINE_MAX_TOKENS);
    let prompt = text_of(hwnd, ID_ONLINE_PROMPT);
    with_state(hwnd, |st| {
        let Some(engine) = st.values.online_engines.get_mut(index) else { return; };
        // Android OnlineEngineSettingsActivity: blank name/API base keep the
        // current value, temperature clamps to 0..2 and max tokens to
        // 64..32768; a blank prompt restores the engine's default prompt.
        if !name.trim().is_empty() {
            engine.name = name.trim().to_string();
        }
        if !api_base.trim().is_empty() {
            engine.api_base = api_base.trim().to_string();
        }
        engine.api_key = api_key.trim().to_string();
        if !model.is_empty() {
            engine.model = model;
        }
        if let Ok(temp) = temp_text.trim().parse::<f32>() {
            engine.temperature = temp.clamp(0.0, 2.0);
        }
        if let Ok(max) = max_text.trim().parse::<u32>() {
            engine.max_tokens = max.clamp(64, 32768);
        }
        if prompt.trim().is_empty() {
            let fallback = st.values.online_templates.iter()
                .find(|t| t.id == engine.id || t.id.starts_with(engine.id.split('-').next().unwrap_or("")))
                .map(|t| t.prompt.clone())
                .unwrap_or_default();
            if !fallback.is_empty() { engine.prompt = fallback; } else if engine.prompt.trim().is_empty() {
                engine.prompt = prompt;
            }
        } else {
            engine.prompt = prompt;
        }
    });
}

fn handle_online_selected(hwnd: HWND) {
    let Some(index) = list_selected(hwnd, ID_ONLINE_LIST) else { return; };
    flush_online(hwnd);
    with_state(hwnd, |st| st.online_selected = Some(index));
    load_online_fields(hwnd);
}

fn handle_online_command(hwnd: HWND, id: u16) {
    match id {
        ID_ONLINE_UP | ID_ONLINE_DOWN => {
            flush_online(hwnd);
            let moved = with_state(hwnd, |st| {
                let i = st.online_selected?;
                let target = if id == ID_ONLINE_UP { i.checked_sub(1) } else { Some(i + 1) };
                let target = target.filter(|t| *t < st.values.online_engines.len())?;
                st.values.online_engines.swap(i, target);
                st.online_selected = Some(target);
                Some(())
            }).is_some();
            if moved {
                refresh_online_list(hwnd);
                load_online_fields(hwnd);
            }
        }
        ID_ONLINE_ADD => {
            flush_online(hwnd);
            let Some((addable, dark)) = with_state(hwnd, |st| {
                Some((addable_online_templates(&st.values), st.dark))
            }).flatten() else { return; };
            let t = strings();
            if addable.is_empty() {
                let _ = ui::message_dialog(hwnd, t.lbl_online_engines, t.lbl_no_addable_engine, dark, false);
                return;
            }
            let labels: Vec<String> = addable.iter().map(online_name).collect();
            let Some(index) = ui::list_dialog(hwnd, dark, t.lbl_add_engine, &labels, 0, t.btn_add) else { return; };
            let Some(template) = addable.get(index).cloned() else { return; };
            flush_online(hwnd);
            with_state(hwnd, |st| {
                st.values.online_engines.push(template);
                st.online_selected = Some(st.values.online_engines.len() - 1);
            });
            refresh_online_list(hwnd);
            load_online_fields(hwnd);
        }
        ID_ONLINE_REMOVE => {
            flush_online(hwnd);
            let Some(index) = with_state(hwnd, |st| st.online_selected).flatten() else { return; };
            let dark = with_state(hwnd, |st| st.dark).unwrap_or(false);
            if !ui::message_dialog(hwnd, strings().settings_title, strings().confirm_remove_online, dark, true) { return; }
            with_state(hwnd, |st| {
                if index < st.values.online_engines.len() {
                    st.values.online_engines.remove(index);
                }
                st.online_selected = if st.values.online_engines.is_empty() {
                    None
                } else {
                    Some(index.min(st.values.online_engines.len() - 1))
                };
            });
            refresh_online_list(hwnd);
            load_online_fields(hwnd);
        }
        _ => {}
    }
}

// ---------------------------------------------------------------------------
// Generic collection/save
// ---------------------------------------------------------------------------

fn collect_values(hwnd: HWND) -> SettingsValues {
    flush_tts(hwnd);
    flush_online(hwnd);
    let fallback = defaults();
    let base = with_state(hwnd, |st| st.values.clone()).unwrap_or(fallback);
    let font_key = match picker_index(hwnd, ID_ANKI_FONT) {
        0 => "SMALL",
        2 => "LARGE",
        _ => "MEDIUM",
    };
    SettingsValues {
        double_click_window_ms: number_of(hwnd, ID_DBLCLICK).clamp(100, 2000),
        zoom_percent: number_of(hwnd, ID_ZOOM).clamp(50, 200),
        autostart: checked(hwnd, ID_AUTOSTART),
        renderer_idle_timeout_seconds: number_of(hwnd, ID_IDLE).clamp(10, 3600),
        warm_up_renderer: checked(hwnd, ID_WARMUP),
        theme_mode: match picker_index(hwnd, ID_THEME) {
            1 => "light".to_string(),
            2 => "dark".to_string(),
            _ => "system".to_string(),
        },
        quick_hotkey: {
            let value = text_of(hwnd, ID_QUICK_HOTKEY).trim().to_string();
            if crate::hotkey::hotkey_is_valid(&value) { value } else { base.quick_hotkey.clone() }
        },
        main_hotkey: {
            let value = text_of(hwnd, ID_MAIN_HOTKEY).trim().to_string();
            if crate::hotkey::hotkey_is_valid(&value) { value } else { base.main_hotkey.clone() }
        },
        ocr_hotkey: {
            let value = text_of(hwnd, ID_OCR_HOTKEY).trim().to_string();
            if crate::hotkey::hotkey_is_valid(&value) { value } else { base.ocr_hotkey.clone() }
        },
        proxy: text_of(hwnd, ID_PROXY),
        anki_endpoint: text_of(hwnd, ID_ANKI_ENDPOINT),
        anki_deck: text_of(hwnd, ID_ANKI_DECK),
        anki_model: text_of(hwnd, ID_ANKI_MODEL),
        anki_tags: text_of(hwnd, ID_ANKI_TAGS),
        anki_show_phonetic_on_front: checked(hwnd, ID_ANKI_PHONETIC),
        anki_show_sentence_on_front: checked(hwnd, ID_ANKI_SENTENCE),
        anki_speak_on_front: checked(hwnd, ID_ANKI_AUDIO),
        anki_font_size: font_key.to_string(),
        anki_enabled: checked(hwnd, ID_ANKI_ENABLED),
        volume_percent: number_of(hwnd, ID_VOLUME).clamp(0, 100),
        auto_pronounce: checked(hwnd, ID_AUTO_PRONOUNCE),
        tts_engine_order: base.tts_engine_order,
        tts_enabled_engines: base.tts_enabled_engines,
        tts_selected_engine: base.tts_selected_engine,
        tts_local_engine: base.tts_local_engine,
        tts_local_engine_label: base.tts_local_engine_label,
        tts_baidu_api_key: base.tts_baidu_api_key,
        tts_baidu_secret_key: base.tts_baidu_secret_key,
        tts_baidu_per: base.tts_baidu_per,
        tts_languages: base.tts_languages,
        tts_rate: base.tts_rate,
        tts_pitch: base.tts_pitch,
        local_voices: base.local_voices,
        language_catalog: base.language_catalog,
        online_engines: base.online_engines,
        online_templates: base.online_templates,
    }
}

struct CaptureState {
    result: Option<String>,
    done: bool,
    /// First Ctrl+C seen; waiting for a second one within the double-click
    /// window before settling on a single Ctrl+C binding.
    pending_ctrl_c: bool,
    dark: bool,
}

const TIMER_CAPTURE_CTRL_C: usize = 1;

const HOTKEY_CAPTURE_CLASS: &str = "EasyDictWinHotkeyCapture";
static HOTKEY_CAPTURE_REGISTERED: AtomicBool = AtomicBool::new(false);

fn capture_hotkey(parent: HWND, _current: &str) -> Option<String> {
    let dpi = crate::dpi::for_window(parent);
    let instance = unsafe { GetModuleHandleW(ptr::null()) };
    unsafe {
        ui::register_modal_class(
            instance, HOTKEY_CAPTURE_CLASS, Some(hotkey_capture_wndproc),
            &HOTKEY_CAPTURE_REGISTERED,
        );
    }
    let w = crate::dpi::scale_size((920, 420), dpi).0;
    let h = crate::dpi::scale_size((920, 130), dpi).1;
    let hwnd = unsafe {
        ui::create_modal_window(parent, HOTKEY_CAPTURE_CLASS, strings().hotkey_capture_title, w, h)
    };
    if hwnd.is_null() { return None; }
    let mut state = CaptureState {
        result: None,
        done: false,
        pending_ctrl_c: false,
        dark: crate::settings_dark(),
    };
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, &mut state as *mut _ as isize);
        ui::show_modal_window(parent, hwnd, ptr::null_mut());
    }
    let mut msg: MSG = unsafe { std::mem::zeroed() };
    loop {
        let ret = unsafe { GetMessageW(&mut msg, ptr::null_mut(), 0, 0) };
        if ret <= 0 { break; }
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if state.done { break; }
    }
    unsafe {
        KillTimer(hwnd, TIMER_CAPTURE_CTRL_C);
        ui::close_modal_window(parent, hwnd);
    }
    state.result
}

unsafe extern "system" fn hotkey_capture_wndproc(
    hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM,
) -> LRESULT {
    unsafe {
        match msg {
            WM_ERASEBKGND => return 1,
            WM_PAINT => {
                let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut CaptureState;
                if p.is_null() { return DefWindowProcW(hwnd, msg, wparam, lparam); }
                let dark = (*p).dark;
                let mut ps: PAINTSTRUCT = std::mem::zeroed();
                let hdc = BeginPaint(hwnd, &mut ps);
                if !hdc.is_null() {
                    let mut rc: RECT = std::mem::zeroed();
                    GetClientRect(hwnd, &mut rc);
                    let pal = Palette::new(dark);
                    let bg = CreateSolidBrush(pal.window_bg);
                    if !bg.is_null() {
                        FillRect(hdc, &rc, bg);
                        DeleteObject(bg);
                    }
                    let dpi = crate::dpi::for_window(hwnd);
                    let font = ui::create_font(crate::dpi::scale_size((920, 13), dpi).0, 400);
                    let pad_x = crate::dpi::scale_size((920, 24), dpi).0;
                    let pad_y = crate::dpi::scale_size((920, 12), dpi).1;
                    let mut tr = RECT {
                        left: pad_x, top: pad_y,
                        right: (rc.right - pad_x).max(pad_x + 1),
                        bottom: (rc.bottom - pad_y).max(pad_y + 1),
                    };
                    ui::draw_text(
                        hdc, strings().hotkey_capture_hint, tr, pal.text, font,
                        DT_CENTER | DT_VCENTER | DT_WORDBREAK | DT_NOPREFIX,
                    );
                    if !font.is_null() { DeleteObject(font as HGDIOBJ); }
                }
                EndPaint(hwnd, &ps);
                return 0;
            }
            WM_KEYDOWN | WM_SYSKEYDOWN => {
                let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut CaptureState;
                if p.is_null() { return 0; }
                let st = &mut *p;
                let vk = wparam as u32;
                // Ignore keyboard auto-repeat: holding Ctrl+C must not count
                // as the second press of a double Ctrl+C.
                if (lparam as u32 & (1 << 30)) != 0 { return 0; }
                if vk == 0x1B { // Esc cancels
                    st.pending_ctrl_c = false;
                    KillTimer(hwnd, TIMER_CAPTURE_CTRL_C);
                    st.done = true;
                    PostMessageW(hwnd, WM_NULL, 0, 0);
                    return 0;
                }
                if crate::hotkey::is_modifier_vk(vk) { return 0; }
                let key = |vk: i32| -> bool {
                    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
                    (GetAsyncKeyState(vk) as u16 & 0x8000) != 0
                };
                let ctrl = key(0x11) || key(0xA2) || key(0xA3);
                let alt = key(0x12) || key(0xA4) || key(0xA5);
                let shift = key(0x10) || key(0xA0) || key(0xA1);
                let win = key(0x5B) || key(0x5C);
                match crate::hotkey::hotkey_from_key(vk, ctrl, alt, shift, win) {
                    Some(binding) if binding == "Ctrl+C" => {
                        if st.pending_ctrl_c {
                            st.pending_ctrl_c = false;
                            KillTimer(hwnd, TIMER_CAPTURE_CTRL_C);
                            st.result = Some("Ctrl+Ctrl+C".to_string());
                            st.done = true;
                            PostMessageW(hwnd, WM_NULL, 0, 0);
                        } else {
                            st.pending_ctrl_c = true;
                            let ms = crate::hotkey::double_click_window_ms().max(100);
                            SetTimer(hwnd, TIMER_CAPTURE_CTRL_C, ms, None);
                        }
                    }
                    Some(binding) => {
                        if st.pending_ctrl_c {
                            st.pending_ctrl_c = false;
                            KillTimer(hwnd, TIMER_CAPTURE_CTRL_C);
                        }
                        st.result = Some(binding);
                        st.done = true;
                        PostMessageW(hwnd, WM_NULL, 0, 0);
                    }
                    None => {
                        // A bare key without a modifier is not a valid global
                        // hotkey; keep the capture dialog open.
                    }
                }
                0
            }
            WM_TIMER if wparam == TIMER_CAPTURE_CTRL_C => {
                let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut CaptureState;
                if !p.is_null() {
                    let st = &mut *p;
                    if st.pending_ctrl_c {
                        st.pending_ctrl_c = false;
                        KillTimer(hwnd, TIMER_CAPTURE_CTRL_C);
                        st.result = Some("Ctrl+C".to_string());
                        st.done = true;
                        PostMessageW(hwnd, WM_NULL, 0, 0);
                    }
                }
                0
            }
            WM_CLOSE => {
                let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut CaptureState;
                if !p.is_null() {
                    (*p).pending_ctrl_c = false;
                    KillTimer(hwnd, TIMER_CAPTURE_CTRL_C);
                    (*p).done = true;
                }
                PostMessageW(hwnd, WM_NULL, 0, 0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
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

/// Every state access is a short borrow that ends before any Win32 call, so
/// synchronous WM_COMMAND / WM_NOTIFY re-entry cannot create aliasing.
fn handle_command(hwnd: HWND, id: u16) {
    match id {
        ID_IMPORT => {
            let mut paths = pick_files(hwnd);
            // Android's DictManagerActivity.importBatch order: mdx first,
            // then mdd / css / js so resources pair with the new dictionary.
            paths.sort_by_key(|p| import_priority(p));
            with_state(hwnd, |s| {
                for path in paths {
                    let temp_id = next_temp_id(s);
                    // Resource files are registered but never get their own
                    // row: the list contains dictionaries (MDX) only.
                    if is_mdx(&path) {
                        let name = path.file_name()
                            .map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        let row = DictRow {
                            id: temp_id, name, enabled: true, title: String::new(),
                            format: "MDX".into(), size_bytes: 0, path: String::new(),
                        };
                        s.rows.push(row);
                        s.operations.push(DictionaryOp::Import { path, temp_id });
                    } else {
                        s.operations.push(DictionaryOp::Import { path, temp_id });
                    }
                }
            });
            refresh_list(hwnd);
        }
        ID_DICT_DETAILS => {
            let detail = selected(hwnd).and_then(|index| with_state(hwnd, |s| s.rows.get(index).cloned())).flatten();
            if let Some(row) = detail {
                let title = if row.title.trim().is_empty() { &row.name } else { &row.title };
                let size = if row.size_bytes > 0 {
                    format!("{:.2} MB", row.size_bytes as f64 / (1024.0 * 1024.0))
                } else { "-".to_string() };
                let body = format!(
                    "{title}\n{}\n{}: {}\n{}: {}\n{}: {}",
                    row.name,
                    if strings().lang == Lang::ZhCn { "格式" } else { "Format" }, row.format,
                    if strings().lang == Lang::ZhCn { "大小" } else { "Size" }, size,
                    if strings().lang == Lang::ZhCn { "路径" } else { "Path" }, row.path,
                );
                let dark = with_state(hwnd, |s| s.dark).unwrap_or(false);
                let _ = ui::message_dialog(hwnd, strings().btn_details, &body, dark, false);
            }
        }
        ID_QUICK_BIND | ID_MAIN_BIND | ID_OCR_BIND => {
            let id = match id {
                ID_QUICK_BIND => ID_QUICK_HOTKEY,
                ID_MAIN_BIND => ID_MAIN_HOTKEY,
                _ => ID_OCR_HOTKEY,
            };
            let current = text_of(hwnd, id);
            if let Some(binding) = capture_hotkey(hwnd, &current) {
                set_text(hwnd, id, &binding);
            }
        }
        ID_REMOVE => {
            let index = selected(hwnd);
            let removed = with_state(hwnd, |s| {
                index.and_then(|index| {
                    (index < s.rows.len()).then(|| s.rows.remove(index).id)
                })
            }).flatten();
            if let Some(row_id) = removed {
                with_state(hwnd, |s| s.operations.push(DictionaryOp::Remove(row_id)));
                refresh_list(hwnd);
            }
        }
        ID_TOGGLE => {
            if let Some(index) = selected(hwnd) {
                toggle_dict_at(hwnd, index);
            }
        }
        ID_UP | ID_DOWN => {
            let index = selected(hwnd);
            let moved = with_state(hwnd, |s| {
                let index = index?;
                let target = if id == ID_UP { index.checked_sub(1) } else { Some(index + 1) };
                let t = target.filter(|t| *t < s.rows.len())?;
                s.rows.swap(index, t);
                let ids = s.rows.iter().map(|r| r.id).collect::<Vec<_>>();
                s.operations.push(DictionaryOp::Reorder(ids));
                Some(t)
            }).flatten();
            if let Some(t) = moved {
                refresh_list(hwnd);
                let list = control_hwnd(hwnd, ID_LIST);
                UPDATING.store(true, Ordering::Relaxed);
                unsafe { SendMessageW(list, LB_SETCURSEL, t, 0) };
                UPDATING.store(false, Ordering::Relaxed);
            }
        }
        ID_TTS_ENGINE_CONFIGURE => configure_tts_engine(hwnd),
        ID_TTS_ENGINE_UP | ID_TTS_ENGINE_DOWN
        | ID_TTS_LANG_ADD | ID_TTS_LANG_EDIT => handle_tts_command(hwnd, id),
        ID_LANGUAGE_JAPANESE => {
            let callback = with_state(hwnd, |st| st.japanese.take()).flatten();
            if let Some(callback) = &callback {
                callback(hwnd);
            }
            with_state(hwnd, |st| st.japanese = callback);
        }
        ID_LANGUAGE_OCR => {
            let callback = with_state(hwnd, |st| st.ocr.take()).flatten();
            if let Some(callback) = &callback {
                callback(hwnd);
            }
            with_state(hwnd, |st| st.ocr = callback);
        }
        ID_ONLINE_UP | ID_ONLINE_DOWN
        | ID_ONLINE_ADD | ID_ONLINE_REMOVE => handle_online_command(hwnd, id),
        ID_SAVE => {
            let values = collect_values(hwnd);
            with_state(hwnd, |s| s.values = values);
            unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
        }
        ID_CANCEL | 2 => {
            unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
        }
        _ => {}
    }
}

fn is_mdx(path: &PathBuf) -> bool {
    path.extension().map(|e| e.to_string_lossy().eq_ignore_ascii_case("mdx")).unwrap_or(false)
}

/// Dictionary first, then its companion files in Android's import order.
fn import_priority(path: &PathBuf) -> u8 {
    let ext = path.extension().map(|e| e.to_string_lossy().to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "mdx" => 0, "mdd" => 1, "css" => 2, "js" => 3, _ => 4,
    }
}

/// Imported rows get temporary ids until `app` inserts them into SQLite.
fn next_temp_id(state: &State) -> i64 {
    state.rows.iter().map(|r| r.id).min().unwrap_or(0).saturating_sub(1)
}

const TIMER_EMIT: usize = 1;

fn toggle_dict_at(hwnd: HWND, index: usize) -> bool {
    let changed = with_state(hwnd, |s| {
        let row = s.rows.get_mut(index)?;
        row.enabled = !row.enabled;
        Some((row.id, row.enabled))
    }).flatten();
    if let Some((row_id, enabled)) = changed {
        with_state(hwnd, |s| s.operations.push(DictionaryOp::SetEnabled(row_id, enabled)));
        refresh_list(hwnd);
        true
    } else {
        false
    }
}

fn toggle_online_at(hwnd: HWND, index: usize) -> bool {
    flush_online(hwnd);
    let changed = with_state(hwnd, |st| {
        let engine = st.values.online_engines.get_mut(index)?;
        engine.enabled = !engine.enabled;
        Some(())
    }).flatten().is_some();
    if changed {
        refresh_online_list(hwnd);
        load_online_fields(hwnd);
    }
    changed
}

fn invalidate_list_row(hwnd: HWND, id: u16, index: usize) {
    unsafe {
        let h = control_hwnd(hwnd, id);
        if h.is_null() { return; }
        let mut rc: RECT = std::mem::zeroed();
        if SendMessageW(h, 0x0198, index, &mut rc as *mut RECT as LPARAM) != -1 {
            InvalidateRect(h, &rc, 0);
        } else {
            InvalidateRect(h, ptr::null(), 0);
        }
    }
}

/// Update the hovered control/row from the mouse event that just happened
/// (iced's update-on-event model) and invalidate only the old and new targets:
/// individual buttons or the two affected row rectangles of a list.
fn set_hover_target(hwnd: HWND, new_ctrl: Option<u16>, new_row: Option<(u16, usize)>) {
    let (old_ctrl, old_row, changed_ctrl, changed_row) = with_state(hwnd, |st| {
        let oc = st.hover_control; let or = st.hover_list_row;
        let cc = oc != new_ctrl; let cr = or != new_row;
        st.hover_control = new_ctrl; st.hover_list_row = new_row;
        (oc, or, cc, cr)
    }).unwrap_or((None, None, false, false));
    unsafe {
        if changed_ctrl {
            for id in [old_ctrl, new_ctrl].into_iter().flatten() {
                let h = control_hwnd(hwnd, id);
                if !h.is_null() { InvalidateRect(h, ptr::null(), 0); }
            }
        }
        if changed_row {
            for (id, index) in [old_row, new_row].into_iter().flatten() {
                invalidate_list_row(hwnd, id, index);
            }
        }
    }
}

const HOVER_SUBCLASS_ID: usize = 0x4856;

fn is_list_row_control(id: u16) -> bool {
    matches!(id, ID_LIST | ID_TTS_ENGINE_LIST | ID_ONLINE_LIST | ID_TTS_LANG_LIST)
}

/// Subclass installed on BUTTON and LISTBOX children. Hover is derived from
/// the current mouse message coordinates and delivered synchronously, like
/// iced consuming `CursorMoved` for the widget under the pointer.
unsafe extern "system" fn control_hover_subclass(
    hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM,
    _id: usize, data: usize,
) -> LRESULT {
    unsafe {
        let owner = GetParent(hwnd);
        let control_id = data as u16;
        match msg {
            WM_MOUSEMOVE => {
                let mut tme: TRACKMOUSEEVENT = std::mem::zeroed();
                tme.cbSize = std::mem::size_of::<TRACKMOUSEEVENT>() as u32;
                tme.dwFlags = TME_LEAVE;
                tme.hwndTrack = hwnd;
                TrackMouseEvent(&mut tme);
                if is_list_row_control(control_id) {
                    let x = crate::loword_lparam(lparam) as i16 as i32;
                    let y = crate::hiword_lparam(lparam) as i16 as i32;
                    let mut cr: RECT = std::mem::zeroed();
                    GetClientRect(hwnd, &mut cr);
                    let mut row = None;
                    if x >= 0 && y >= 0 && x < cr.right && y < cr.bottom {
                        let lp = ((y as u32 & 0xFFFF) << 16) | (x as u32 & 0xFFFF);
                        let r = SendMessageW(hwnd, 0x01A9, 0, lp as isize); // LB_ITEMFROMPOINT
                        if ((r >> 16) & 0xFFFF) == 0 {
                            let index = (r & 0xFFFF) as usize;
                            let count = SendMessageW(hwnd, 0x018B, 0, 0) as usize; // LB_GETCOUNT
                            if index < count { row = Some((control_id, index)); }
                        }
                    }
                    set_hover_target(owner, None, row);
                } else if is_toggle_id(control_id) {
                    // No hover state or highlight for standalone boolean rows.
                    set_hover_target(owner, None, None);
                } else if (GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 & WS_DISABLED) == 0 {
                    set_hover_target(owner, Some(control_id), None);
                } else {
                    set_hover_target(owner, None, None);
                }
            }
            WM_MOUSELEAVE => {
                let (cur_ctrl, cur_row) = with_state(owner, |st| {
                    (st.hover_control, st.hover_list_row)
                }).unwrap_or((None, None));
                if cur_ctrl == Some(control_id) {
                    set_hover_target(owner, None, cur_row);
                } else if cur_row.map(|(id, _)| id) == Some(control_id) {
                    set_hover_target(owner, cur_ctrl, None);
                }
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, wparam, lparam)
    }
}

/// Defer the host callback out of the current WM_COMMAND so the control and
/// list first repaint, and coalesce rapid edits into one apply.
fn schedule_emit(hwnd: HWND) {
    let already = with_state(hwnd, |s| {
        if s.emit_pending { return true; }
        s.emit_pending = true;
        false
    }).unwrap_or(true);
    if !already {
        unsafe { SetTimer(hwnd, TIMER_EMIT, 80, None) };
    }
}

fn selected(hwnd: HWND) -> Option<usize> {
    let index = list_selected(hwnd, ID_LIST);
    let len = with_state(hwnd, |s| s.rows.len()).unwrap_or(0);
    index.filter(|i| *i < len)
}

/// Apply the current control values immediately via the host callback. The
/// settings window has no Save/Cancel buttons: every committed edit, toggle,
/// combo choice, list operation and dictionary operation is sent as soon as
/// it happens.
fn emit_change(hwnd: HWND) -> Option<SettingsValues> {
    let values = collect_values(hwnd);
    let operations = with_state(hwnd, |s| {
        s.values = values.clone();
        std::mem::take(&mut s.operations)
    }).unwrap_or_default();
    let mut notify = with_state(hwnd, |s| s.notify.take()).flatten();
    if let Some(callback) = notify.as_mut() {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            callback(SettingsResult { saved: true, values: values.clone(), operations });
        }));
        if let Err(payload) = result {
            crate::log_panic("settings notify", payload);
        }
    }
    with_state(hwnd, |s| s.notify = notify);
    Some(values)
}

fn sync_settings_theme(hwnd: HWND) {
    let mode = match picker_index(hwnd, ID_THEME) {
        1 => "light",
        2 => "dark",
        _ => "system",
    };
    let want_dark = Theme::from_mode(mode).is_dark();
    CURRENT_DARK.store(want_dark, Ordering::Relaxed);
    let changed = with_state(hwnd, |s| {
        if s.dark == want_dark { return None; }
        s.dark = want_dark;
        let p = Palette::new(want_dark);
        let old_card = s.card_brush;
        let old_input = s.input_brush;
        s.card_brush = create_brush(p.card_bg);
        s.input_brush = create_brush(p.input_bg);
        Some((old_card, old_input))
    }).flatten();
    if let Some((old_card, old_input)) = changed {
        unsafe {
            if !old_card.is_null() { DeleteObject(old_card as HGDIOBJ); }
            if !old_input.is_null() { DeleteObject(old_input as HGDIOBJ); }
            // Repaint the shell and every child with the new palette.
            InvalidateRect(hwnd, ptr::null(), 0);
            let mut child = GetWindow(hwnd, GW_CHILD);
            while !child.is_null() {
                InvalidateRect(child, ptr::null(), 0);
                child = GetWindow(child, GW_HWNDNEXT);
            }
        }
    }
}

unsafe fn row_background(d: &DRAWITEMSTRUCT, p: &Palette, hovered: bool) -> COLORREF {
    unsafe {
        let selected = d.itemState & (ODS_SELECTED as u32) != 0;
        let bg = if selected { p.nav_selected } else if hovered { p.row_hover } else { p.input_bg };
        let brush = CreateSolidBrush(bg);
        FillRect(d.hDC, &d.rcItem, brush);
        DeleteObject(brush);
        bg
    }
}

unsafe fn switch_rect(rc: RECT) -> RECT {
    let tw = s(40);
    let th = s(22);
    RECT {
        left: rc.right - s(14) - tw,
        top: rc.top + (rc.bottom - rc.top - th) / 2,
        right: rc.right - s(14),
        bottom: rc.top + (rc.bottom - rc.top - th) / 2 + th,
    }
}

unsafe fn draw_dict_row(d: &DRAWITEMSTRUCT, p: &Palette) {
    unsafe {
        let index = d.itemID as usize;
        if d.itemID == u32::MAX { return; }
        let parent = GetParent(d.hwndItem);
        let Some(row) = with_state(parent, |s| s.rows.get(index).cloned()).flatten() else { return; };
        let hovered = with_state(parent, |s| s.hover_list_row == Some((ID_LIST, index))).unwrap_or(false);
        let bg = row_background(d, p, hovered);
        let font = {
            let f = SendMessageW(d.hwndItem, WM_GETFONT, 0, 0) as HFONT;
            if f.is_null() { GetStockObject(DEFAULT_GUI_FONT) as HFONT } else { f }
        };
        let mut name_rc = d.rcItem;
        name_rc.left += s(12);
        name_rc.right -= s(64);
        gdi_text(d.hDC, &row.name, name_rc, p.text, font,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);
        ui::draw_toggle(d.hDC, switch_rect(d.rcItem), row.enabled, p, bg, false);
    }
}

unsafe fn draw_tts_engine_row(d: &DRAWITEMSTRUCT, p: &Palette) {
    unsafe {
        let index = d.itemID as usize;
        if d.itemID == u32::MAX { return; }
        let parent = GetParent(d.hwndItem);
        let Some((key, enabled, meta)) = with_state(parent, |s| {
            let key = s.values.tts_engine_order.get(index)?.clone();
            let enabled = s.values.tts_enabled_engines.iter().any(|e| *e == key);
            let meta = tts_engine_meta(&s.values, &key);
            Some((key, enabled, meta))
        }).flatten() else { return; };
        let hovered = with_state(parent, |s| s.hover_list_row == Some((ID_TTS_ENGINE_LIST, index))).unwrap_or(false);
        let bg = row_background(d, p, hovered);
        let font = {
            let f = SendMessageW(d.hwndItem, WM_GETFONT, 0, 0) as HFONT;
            if f.is_null() { GetStockObject(DEFAULT_GUI_FONT) as HFONT } else { f }
        };
        let small = ui::create_font(s(11), FW_NORMAL as i32);
        let mut title_rc = d.rcItem;
        title_rc.left += s(12);
        title_rc.right -= s(64);
        title_rc.top += s(4);
        title_rc.bottom = title_rc.top + s(18);
        gdi_text(d.hDC, engine_title(&key), title_rc, p.text, font,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);
        let mut meta_rc = d.rcItem;
        meta_rc.left += s(12);
        meta_rc.right -= s(64);
        meta_rc.top += s(21);
        gdi_text(d.hDC, &meta, meta_rc, p.muted, small,
            DT_LEFT | DT_TOP | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);
        DeleteObject(small as HGDIOBJ);
        ui::draw_toggle(d.hDC, switch_rect(d.rcItem), enabled, p, bg, false);
    }
}

unsafe fn draw_online_row(d: &DRAWITEMSTRUCT, p: &Palette) {
    unsafe {
        let index = d.itemID as usize;
        if d.itemID == u32::MAX { return; }
        let parent = GetParent(d.hwndItem);
        let Some((name, enabled)) = with_state(parent, |s| {
            let e = s.values.online_engines.get(index)?;
            Some((online_name(e), e.enabled))
        }).flatten() else { return; };
        let hovered = with_state(parent, |s| s.hover_list_row == Some((ID_ONLINE_LIST, index))).unwrap_or(false);
        let bg = row_background(d, p, hovered);
        let font = {
            let f = SendMessageW(d.hwndItem, WM_GETFONT, 0, 0) as HFONT;
            if f.is_null() { GetStockObject(DEFAULT_GUI_FONT) as HFONT } else { f }
        };
        let mut name_rc = d.rcItem;
        name_rc.left += s(12);
        name_rc.right -= s(64);
        gdi_text(d.hDC, &name, name_rc, if enabled { p.text } else { p.muted }, font,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);
        ui::draw_toggle(d.hDC, switch_rect(d.rcItem), enabled, p, bg, false);
    }
}

unsafe fn draw_tts_lang_row(d: &DRAWITEMSTRUCT, p: &Palette) {
    unsafe {
        let index = d.itemID as usize;
        if d.itemID == u32::MAX { return; }
        let parent = GetParent(d.hwndItem);
        let Some((tag, summary)) = with_state(parent, |s| {
            let engine = s.values.tts_selected_engine.clone();
            let tag = s.values.tts_languages.get(&engine)?.get(index)?.clone();
            let key = format!("{}:{}", engine, tag);
            let rate = s.values.tts_rate.get(&key).copied().unwrap_or(1.0);
            let pitch = s.values.tts_pitch.get(&key).copied().unwrap_or(1.0);
            let t = strings();
            Some((tag, format!("{} {} · {} {}", t.lbl_rate, fmt_num(rate), t.lbl_pitch, fmt_num(pitch))))
        }).flatten() else { return; };
        let hovered = with_state(parent, |s| s.hover_list_row == Some((ID_TTS_LANG_LIST, index))).unwrap_or(false);
        row_background(d, p, hovered);
        let font = {
            let f = SendMessageW(d.hwndItem, WM_GETFONT, 0, 0) as HFONT;
            if f.is_null() { GetStockObject(DEFAULT_GUI_FONT) as HFONT } else { f }
        };
        let small = ui::create_font(s(11), FW_NORMAL as i32);
        let mut rc = d.rcItem;
        rc.left += s(10);
        rc.right -= s(120);
        gdi_text(d.hDC, &tag, rc, p.text, font,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);
        let mut sr = d.rcItem;
        sr.left += s(130);
        sr.right -= s(10);
        gdi_text(d.hDC, &summary, sr, p.muted, small,
            DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);
        DeleteObject(small as HGDIOBJ);
    }
}

unsafe fn draw_toggle(hdc: HDC, rc: RECT, checked: bool, p: &Palette, font: HFONT, text: &str, disabled: bool, _hovered: bool) {
    unsafe {
        // Boolean rows never draw a full-row hover background; only the
        // toggler geometry changes on click, matching mainstream settings rows
        // (and avoiding flicker when the pointer crosses the row quickly).
        let base = CreateSolidBrush(p.card_bg);
        FillRect(hdc, &rc, base);
        DeleteObject(base as HGDIOBJ);
        if !text.is_empty() {
            let label_rc = RECT { left: rc.left + s(4), top: rc.top, right: rc.right - s(54), bottom: rc.bottom };
            let color = if disabled { p.muted } else { p.text };
            gdi_text(hdc, text, label_rc, color, font, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);
        }
        let tw = s(40);
        let th = s(22);
        let tr = RECT {
            left: rc.right - tw,
            top: rc.top + (rc.bottom - rc.top - th) / 2,
            right: rc.right,
            bottom: rc.top + (rc.bottom - rc.top - th) / 2 + th,
        };
        ui::draw_toggle(hdc, tr, checked, p, p.card_bg, disabled);
    }
}

fn button_kind(id: u16) -> ButtonKind {
    if matches!(id, ID_REMOVE | ID_ONLINE_REMOVE) {
        ButtonKind::Danger
    } else if matches!(id, ID_IMPORT | ID_TTS_LANG_ADD | ID_ONLINE_ADD) {
        ButtonKind::Primary
    } else {
        ButtonKind::Secondary
    }
}

unsafe fn draw_picker(hdc: HDC, rc: RECT, text: &str, p: &Palette, font: HFONT, hovered: bool, disabled: bool) {
    unsafe {
        let bg = if disabled { p.input_bg_disabled } else { p.input_bg };
        let border = if disabled {
            p.card_border
        } else if hovered {
            p.primary
        } else {
            p.input_border
        };
        let rad = s(4);
        gdi_round_rect(hdc, rc.left, rc.top, rc.right, rc.bottom, rad, Some(bg), Some((s(1), border)));
        let chev_rc = RECT { left: rc.right - s(26), top: rc.top, right: rc.right - s(6), bottom: rc.bottom };
        ui::draw_chevron(hdc, chev_rc, if disabled { p.muted } else { p.muted }, true);
        if text.is_empty() { return; }
        let mut tr = rc;
        tr.left += s(10);
        tr.right -= s(26);
        let color = if disabled { p.muted } else { p.text };
        gdi_text(hdc, text, tr, color, font,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);
    }
}

unsafe fn draw_owner_button(d: &DRAWITEMSTRUCT, p: &Palette) -> bool {
    unsafe {
        let id = d.CtlID as u16;
        let hwnd = d.hwndItem;
        let mut buf = [0u16; 1024];
        let n = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
        let text = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
        let font = {
            let f = SendMessageW(hwnd, WM_GETFONT, 0, 0) as HFONT;
            if f.is_null() { GetStockObject(DEFAULT_GUI_FONT) as HFONT } else { f }
        };
        let parent = GetParent(hwnd);
        let hovered = with_state(parent, |s| s.hover_control == Some(id)).unwrap_or(false);
        let pressed = d.itemState & (ODS_SELECTED as u32) != 0;
        let disabled = d.itemState & (ODS_DISABLED as u32) != 0;
        if is_toggle_id(id) {
            let is_checked = with_state(parent, |s| s.toggles.get(&id).copied()).flatten().unwrap_or(false);
            draw_toggle(d.hDC, d.rcItem, is_checked, p, font, &text, disabled, false);
            return true;
        }
        if is_picker_id(id) {
            draw_picker(d.hDC, d.rcItem, &text, p, font, hovered, disabled);
            if d.itemState & (ODS_FOCUS as u32) != 0 && !disabled {
                gdi_round_rect(d.hDC, d.rcItem.left, d.rcItem.top, d.rcItem.right, d.rcItem.bottom, s(4), None, Some((s(1), p.primary)));
            }
            return true;
        }
        if matches!(id, ID_LANGUAGE_JAPANESE | ID_LANGUAGE_OCR) {
            let bg = if pressed { p.button_pressed } else if hovered { p.row_hover } else { p.card_bg };
            gdi_round_rect(d.hDC, d.rcItem.left, d.rcItem.top, d.rcItem.right, d.rcItem.bottom, s(8), Some(bg), Some((s(1), p.card_border)));
            let (title, desc) = text.split_once('\n').unwrap_or((text.as_str(), ""));
            let mut tr = d.rcItem;
            tr.left += s(16);
            tr.right -= s(34);
            tr.top += s(7);
            tr.bottom = tr.top + s(22);
            gdi_text(d.hDC, title, tr, p.text, font, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);
            if !desc.is_empty() {
                let small = ui::create_font(s(11), FW_NORMAL as i32);
                let mut dr = d.rcItem;
                dr.left += s(16);
                dr.right -= s(34);
                dr.top += s(29);
                gdi_text(d.hDC, desc, dr, p.muted, small, DT_LEFT | DT_TOP | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS);
                DeleteObject(small as HGDIOBJ);
            }
            let chev = RECT { left: d.rcItem.right - s(28), top: d.rcItem.top, right: d.rcItem.right - s(12), bottom: d.rcItem.bottom };
            ui::draw_chevron_right(d.hDC, chev, p.muted);
            if d.itemState & (ODS_FOCUS as u32) != 0 {
                gdi_round_rect(d.hDC, d.rcItem.left, d.rcItem.top, d.rcItem.right, d.rcItem.bottom, s(8), None, Some((s(1), p.primary)));
            }
            return true;
        }
        let focused = d.itemState & (ODS_FOCUS as u32) != 0;
        ui::draw_button(d.hDC, d.rcItem, &text, p, font, hovered, pressed, focused, disabled, button_kind(id));
        true
    }
}

struct ShellCache {
    dc: usize,
    bmp: usize,
    old_bmp: usize,
    w: i32,
    h: i32,
    dpi: u32,
    brand: usize,
    title: usize,
}

static SHELL_CACHE: OnceLock<Mutex<Option<ShellCache>>> = OnceLock::new();

/// Reusable full-window back buffer + cached brand/title fonts for the settings
/// shell, rebuilt only when the client size or DPI changes. Partially invalid
/// repaints draw into this persistent buffer clipped to the dirty rectangle, so
/// previous pixels outside that rectangle stay valid.
unsafe fn shell_cache(hdc: HDC, w: i32, h: i32, dpi: u32) -> Option<(HDC, HFONT, HFONT, bool)> {
    let slot = SHELL_CACHE.get_or_init(|| Mutex::new(None));
    let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
    let stale = !matches!(guard.as_ref(), Some(c) if c.w == w && c.h == h && c.dpi == dpi);
    if stale {
        if let Some(old) = guard.take() {
            unsafe {
                let dc = old.dc as HDC;
                if !dc.is_null() {
                    if old.old_bmp != 0 { SelectObject(dc, old.old_bmp as HGDIOBJ); }
                    DeleteDC(dc);
                }
                if old.bmp != 0 { DeleteObject(old.bmp as HGDIOBJ); }
                if old.brand != 0 { DeleteObject(old.brand as HGDIOBJ); }
                if old.title != 0 { DeleteObject(old.title as HGDIOBJ); }
            }
        }
        unsafe {
            let dc = CreateCompatibleDC(hdc);
            if dc.is_null() { return None; }
            let bmp = CreateCompatibleBitmap(hdc, w.max(1), h.max(1));
            if bmp.is_null() { DeleteDC(dc); return None; }
            let old_bmp = SelectObject(dc, bmp);
            let face = wide("Segoe UI");
            let brand_px = crate::dpi::scale_size((920, 20), dpi).1;
            let title_px = crate::dpi::scale_size((920, 22), dpi).1;
            let brand = CreateFontW(
                -brand_px, 0, 0, 0, FW_SEMIBOLD as i32, 0, 0, 0,
                DEFAULT_CHARSET as u32, OUT_DEFAULT_PRECIS as u32,
                CLIP_DEFAULT_PRECIS as u32, CLEARTYPE_QUALITY as u32,
                (DEFAULT_PITCH | FF_DONTCARE) as u32, face.as_ptr(),
            );
            let title = CreateFontW(
                -title_px, 0, 0, 0, FW_SEMIBOLD as i32, 0, 0, 0,
                DEFAULT_CHARSET as u32, OUT_DEFAULT_PRECIS as u32,
                CLIP_DEFAULT_PRECIS as u32, CLEARTYPE_QUALITY as u32,
                (DEFAULT_PITCH | FF_DONTCARE) as u32, face.as_ptr(),
            );
            *guard = Some(ShellCache {
                dc: dc as usize, bmp: bmp as usize, old_bmp: old_bmp as usize,
                w, h, dpi, brand: brand as usize, title: title as usize,
            });
        }
    }
    guard.as_ref().map(|c| (c.dc as HDC, c.brand as HFONT, c.title as HFONT, stale))
}

fn invalidate_nav_items(hwnd: HWND, old: Option<u8>, new: Option<u8>) {
    let mut union: Option<RECT> = None;
    for idx in [old, new].into_iter().flatten() {
        let top = s(NAV_TOP + idx as i32 * NAV_PITCH);
        let r = RECT {
            left: 0, top: top - 2,
            right: s(SIDEBAR_W),
            bottom: top + s(NAV_H) + 2,
        };
        union = Some(if let Some(u) = union {
            RECT { left: u.left.min(r.left), top: u.top.min(r.top), right: u.right.max(r.right), bottom: u.bottom.max(r.bottom) }
        } else { r });
    }
    if let Some(r) = union { unsafe { InvalidateRect(hwnd, &r, 0); } }
}

fn invalidate_field_frame(hwnd: HWND, id: u16) {
    if !is_field_frame_id(id) { return; }
    let (ch, frame) = with_state(hwnd, |st| {
        st.controls.iter().find(|c| c.id == id).map(|c| (c.hwnd.0, c.frame))
    }).flatten().unwrap_or((ptr::null_mut(), None));
    if ch.is_null() || unsafe { IsWindowVisible(ch) } == 0 { return; }
    let rc = if let Some((l, t, r, b)) = frame {
        RECT { left: l, top: t, right: r, bottom: b }
    } else {
        let mut origin = POINT { x: 0, y: 0 };
        let mut wr: RECT = unsafe { std::mem::zeroed() };
        unsafe {
            GetWindowRect(ch, &mut wr);
            ClientToScreen(hwnd, &mut origin);
        }
        RECT {
            left: wr.left - origin.x, top: wr.top - origin.y,
            right: wr.right - origin.x, bottom: wr.bottom - origin.y,
        }
    };
    let margin = s(1).max(1) + 2;
    let outer = RECT {
        left: rc.left - margin, top: rc.top - margin,
        right: rc.right + margin, bottom: rc.bottom + margin,
    };
    unsafe { InvalidateRect(hwnd, &outer, 0); }
}

unsafe fn paint_shell(hwnd: HWND) {
    unsafe {
        let mut ps: PAINTSTRUCT = std::mem::zeroed();
        let hdc = BeginPaint(hwnd, &mut ps);
        if hdc.is_null() { return; }
        let mut client: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut client);
        let w = client.right;
        let h = client.bottom;
        if w <= 0 || h <= 0 {
            EndPaint(hwnd, &ps);
            return;
        }
        let dpi = current_dpi();
        let Some((mem, brand_font, title_font, fresh)) = shell_cache(hdc, w, h, dpi) else {
            EndPaint(hwnd, &ps);
            return;
        };
        // A freshly allocated back buffer starts black; force a full paint so
        // no unpainted area is ever copied to the window.
        let dirty = if fresh { client } else { ps.rcPaint };
        let dirty_w = (dirty.right - dirty.left).max(0);
        let dirty_h = (dirty.bottom - dirty.top).max(0);
        if dirty_w <= 0 || dirty_h <= 0 {
            EndPaint(hwnd, &ps);
            return;
        }
        let saved_dc = SaveDC(mem);
        IntersectClipRect(mem, dirty.left, dirty.top, dirty.right, dirty.bottom);
        let (dark, active, hover, font) = with_state(hwnd, |s| (s.dark, s.active_page, s.hover_nav, s.font))
            .unwrap_or((false, 0, None, ptr::null_mut()));
        let p = Palette::new(dark);
        let bg = CreateSolidBrush(p.window_bg);
        FillRect(mem, &client, bg);
        DeleteObject(bg);
        // Sidebar surface.
        let side = RECT { left: 0, top: 0, right: s(SIDEBAR_W), bottom: h };
        let sb = CreateSolidBrush(p.sidebar_bg);
        FillRect(mem, &side, sb);
        DeleteObject(sb);
        // Sidebar brand.
        let brand_rc = RECT { left: s(22), top: s(22), right: s(SIDEBAR_W - 12), bottom: s(54) };
        gdi_text(mem, strings().settings_title, brand_rc, p.text, brand_font, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
        // Navigation items.
        for i in 0..PAGE_ORDER.len() {
            let top = s(NAV_TOP + i as i32 * NAV_PITCH);
            let item = RECT { left: s(12), top, right: s(SIDEBAR_W - 12), bottom: top + s(NAV_H) };
            if i as u8 == active {
                gdi_round_rect(mem, item.left, item.top, item.right, item.bottom, s(8), Some(p.nav_selected), None);
                gdi_round_rect(mem, s(2), top + s(8), s(5), top + s(NAV_H - 8), s(2), Some(p.primary), None);
            } else if hover == Some(i as u8) {
                gdi_round_rect(mem, item.left, item.top, item.right, item.bottom, s(8), Some(p.nav_hover), None);
            }
            let mut text_rc = item;
            text_rc.left += s(18);
            let color = if i as u8 == active { p.primary } else { p.text };
            gdi_text(mem, page_title(i as u8), text_rc, color, font, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
        }
        // Header.
        let title_rc = RECT { left: s(208), top: s(20), right: s(910), bottom: s(52) };
        gdi_text(mem, page_title(active), title_rc, p.text, title_font, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
        let sub_rc = RECT { left: s(209), top: s(52), right: s(910), bottom: s(72) };
        gdi_text(mem, page_subtitle(), sub_rc, p.muted, font, DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX);
        // Card containers for each page (rounded iced-style containers).
        let card = |l: i32, t: i32, r: i32, b: i32| {
            gdi_round_rect(mem, s(l), s(t), s(r), s(b), s(12), Some(p.card_bg), Some((1, p.card_border)));
        };
        let page = PAGE_ORDER.get(active as usize).copied().unwrap_or(PAGE_DICT);
        match page {
            PAGE_DICT => card(204, 100, 912, 584),
            PAGE_GENERAL => {
                card(204, 100, 912, 230);
                card(204, 236, 912, 312);
                card(204, 318, 912, 504);
            }
            PAGE_AUDIO => {
                card(204, 100, 912, 180);
                card(204, 190, 912, 400);
                card(204, 410, 912, 584);
            }
            PAGE_NETWORK => card(204, 100, 912, 584),
            PAGE_ANKI => card(204, 100, 912, 554),
            PAGE_LANGUAGE => card(204, 100, 912, 244),
            PAGE_PROXY => card(204, 100, 912, 200),
            _ => {}
        }
        // Rounded field frames behind EDIT / LISTBOX children. iced text_input
        // and pick_list use the weakest surface, a 1px border, and switch that
        // border to the primary color while focused.
        let (active_controls, focused_edit) = with_state(hwnd, |st| {
            (st.controls.iter().map(|c| (c.hwnd.0, c.id, c.frame)).collect::<Vec<_>>(), st.focused_edit)
        }).unwrap_or_default();
        let mut origin = POINT { x: 0, y: 0 };
        ClientToScreen(hwnd, &mut origin);
        for (ch, id, frame) in active_controls {
            if ch.is_null() || !is_field_frame_id(id) || IsWindowVisible(ch) == 0 { continue; }
            let rc = if let Some((l, t, r, b)) = frame {
                RECT { left: l, top: t, right: r, bottom: b }
            } else {
                let mut wr: RECT = std::mem::zeroed();
                GetWindowRect(ch, &mut wr);
                RECT { left: wr.left - origin.x, top: wr.top - origin.y, right: wr.right - origin.x, bottom: wr.bottom - origin.y }
            };
            let style = GetWindowLongPtrW(ch, GWL_STYLE) as u32;
            let disabled = style & WS_DISABLED != 0;
            let fill = p.input_bg;
            let border = if disabled { p.card_border } else if focused_edit == Some(id) { p.primary } else { p.input_border };
            let pad = s(1).max(1);
            let outer = RECT {
                left: rc.left - pad,
                top: rc.top - pad,
                right: rc.right + pad,
                bottom: rc.bottom + pad,
            };
            ui::draw_field_frame(mem, outer, s(5) + pad, fill, border, pad, p.card_bg);
        }
        // Subtle divider between sidebar and content.
        let div = CreateSolidBrush(p.divider);
        let dr = RECT { left: s(SIDEBAR_W - 1), top: 0, right: s(SIDEBAR_W), bottom: h };
        FillRect(mem, &dr, div);
        DeleteObject(div);
        if saved_dc != 0 { RestoreDC(mem, saved_dc); }
        BitBlt(hdc, dirty.left, dirty.top, dirty_w, dirty_h, mem, dirty.left, dirty.top, SRCCOPY);
        EndPaint(hwnd, &ps);
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match std::panic::catch_unwind(|| unsafe { dispatch(hwnd, msg, wparam, lparam) }) {
        Ok(result) => result,
        Err(payload) => { crate::log_panic("settings_wndproc", payload); 0 }
    }
}

unsafe fn dispatch(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_NCCALCSIZE => DefWindowProcW(hwnd, msg, wparam, lparam),
            WM_NCCREATE => { DefWindowProcW(hwnd, msg, wparam, lparam); 1 }
            WM_DPICHANGED => {
                if lparam != 0 {
                    let suggested = &*(lparam as *const RECT);
                    let new_dpi = (wparam & 0xFFFF) as u32;
                    apply_settings_dpi_change(hwnd, new_dpi, suggested);
                }
                0
            }
            WM_ERASEBKGND => 1,
            WM_PAINT => {
                paint_shell(hwnd);
                0
            }
            WM_DRAWITEM => {
                if lparam != 0 {
                    let d = &*(lparam as *const DRAWITEMSTRUCT);
                    let dark = with_state(hwnd, |s| s.dark).unwrap_or(false);
                    let p = Palette::new(dark);
                    match d.CtlID as u16 {
                        ID_LIST => { draw_dict_row(d, &p); return 0; }
                        ID_TTS_ENGINE_LIST => { draw_tts_engine_row(d, &p); return 0; }
                        ID_ONLINE_LIST => { draw_online_row(d, &p); return 0; }
                        ID_TTS_LANG_LIST => { draw_tts_lang_row(d, &p); return 0; }
                        _ => {}
                    }
                    if draw_owner_button(d, &p) { return 0; }
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_MEASUREITEM => {
                if lparam != 0 {
                    let m = &mut *(lparam as *mut MEASUREITEMSTRUCT);
                    let h = match m.CtlID as u16 {
                        ID_LIST => Some(38),
                        ID_TTS_ENGINE_LIST => Some(40),
                        ID_ONLINE_LIST => Some(40),
                        ID_TTS_LANG_LIST => Some(30),
                        _ => None,
                    };
                    if let Some(h) = h {
                        m.itemHeight = s(h) as u32;
                        return 1;
                    }
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_TIMER if wparam == TIMER_EMIT => {
                KillTimer(hwnd, TIMER_EMIT);
                with_state(hwnd, |s| s.emit_pending = false);
                emit_change(hwnd);
                sync_settings_theme(hwnd);
                0
            }
            WM_CTLCOLORSTATIC => {
                let hdc = wparam as HDC;
                let child = lparam as HWND;
                let mut buf = [0u16; 16];
                let n = GetClassNameW(child, buf.as_mut_ptr(), buf.len() as i32);
                let is_edit = String::from_utf16_lossy(&buf[..n.max(0) as usize]).eq_ignore_ascii_case("Edit");
                let (text, bg, brush) = with_state(hwnd, |s| {
                    let p = Palette::new(s.dark);
                    if is_edit {
                        let disabled = (GetWindowLongPtrW(child, GWL_STYLE) as u32 & WS_DISABLED) != 0;
                        (if disabled { p.muted } else { p.text }, p.input_bg, s.input_brush)
                    } else {
                        (p.text, p.card_bg, s.card_brush)
                    }
                }).unwrap_or((0, 0, ptr::null_mut()));
                SetTextColor(hdc, text);
                SetBkColor(hdc, bg);
                SetBkMode(hdc, TRANSPARENT as i32);
                if brush.is_null() { DefWindowProcW(hwnd, msg, wparam, lparam) } else { brush as LRESULT }
            }
            WM_CTLCOLOREDIT | WM_CTLCOLORLISTBOX => {
                let hdc = wparam as HDC;
                let (text, bg, brush) = with_state(hwnd, |s| {
                    let p = Palette::new(s.dark);
                    (p.text, p.input_bg, s.input_brush)
                }).unwrap_or((0, 0, ptr::null_mut()));
                SetTextColor(hdc, text);
                SetBkColor(hdc, bg);
                if brush.is_null() { DefWindowProcW(hwnd, msg, wparam, lparam) } else { brush as LRESULT }
            }
            WM_CTLCOLORBTN => {
                // Owner-drawn buttons/pickers/toggles sit on the page card;
                // erasing them with the card brush avoids a one-frame flash
                // when hover state toggles.
                let hdc = wparam as HDC;
                let (text, bg, brush) = with_state(hwnd, |s| {
                    let p = Palette::new(s.dark);
                    (p.text, p.card_bg, s.card_brush)
                }).unwrap_or((0, 0, ptr::null_mut()));
                SetTextColor(hdc, text);
                SetBkColor(hdc, bg);
                if brush.is_null() { DefWindowProcW(hwnd, msg, wparam, lparam) } else { brush as LRESULT }
            }
            WM_MOUSEMOVE => {
                let x = crate::loword_lparam(lparam) as i32;
                let y = crate::hiword_lparam(lparam) as i32;
                let idx = if x < s(SIDEBAR_W) && y >= s(NAV_TOP) {
                    let i = (y - s(NAV_TOP)) / s(NAV_PITCH);
                    let within = (y - s(NAV_TOP)) % s(NAV_PITCH) < s(NAV_H);
                    if within && i >= 0 && (i as usize) < PAGE_ORDER.len() { Some(i as u8) } else { None }
                } else { None };
                let (changed, old) = with_state(hwnd, |s| {
                    let old = s.hover_nav;
                    if old != idx { s.hover_nav = idx; (true, old) } else { (false, old) }
                }).unwrap_or((false, None));
                if changed { invalidate_nav_items(hwnd, old, idx); }
                let mut tme: TRACKMOUSEEVENT = std::mem::zeroed();
                tme.cbSize = std::mem::size_of::<TRACKMOUSEEVENT>() as u32;
                tme.dwFlags = TME_LEAVE;
                tme.hwndTrack = hwnd;
                TrackMouseEvent(&mut tme);
                0
            }
            WM_MOUSELEAVE => {
                let old = with_state(hwnd, |s| s.hover_nav.take()).flatten();
                if let Some(old) = old { invalidate_nav_items(hwnd, Some(old), None); }
                0
            }
            WM_LBUTTONDOWN => {
                // Clicking blank content (or a static label / non-edit child,
                // handled below via WM_PARENTNOTIFY) drops edit focus, matching
                // iced text_input's unfocus-on-click-outside behavior.
                ui::close_active_picker();
                SetFocus(hwnd);
                let x = crate::loword_lparam(lparam) as i32;
                let y = crate::hiword_lparam(lparam) as i32;
                if x < s(SIDEBAR_W) && y >= s(NAV_TOP) {
                    let i = (y - s(NAV_TOP)) / s(NAV_PITCH);
                    let within = (y - s(NAV_TOP)) % s(NAV_PITCH) < s(NAV_H);
                    if within && i >= 0 && (i as usize) < PAGE_ORDER.len() {
                        switch_page(hwnd, i as u8);
                        return 0;
                    }
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_PARENTNOTIFY => {
                if (wparam & 0xFFFF) as u32 == WM_LBUTTONDOWN {
                    let mut pt: POINT = std::mem::zeroed();
                    GetCursorPos(&mut pt);
                    let under = WindowFromPoint(pt);
                    let mut interactive = true;
                    if !under.is_null() && IsChild(hwnd, under) != 0 {
                        let mut buf = [0u16; 16];
                        let n = GetClassNameW(under, buf.as_mut_ptr(), buf.len() as i32);
                        let cls = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
                        interactive = cls.eq_ignore_ascii_case("Edit")
                            || cls.eq_ignore_ascii_case("Button")
                            || cls.eq_ignore_ascii_case("ListBox")
                            || cls.eq_ignore_ascii_case("ComboBox");
                    }
                    // Do not steal focus while an interactive child is still
                    // processing WM_LBUTTONDOWN: doing so on a BUTTON prevents
                    // its click from firing. Static labels are non-interactive
                    // and can drop edit focus immediately; buttons and lists
                    // drop it from their WM_COMMAND notification instead.
                    if !interactive {
                        ui::close_active_picker();
                        SetFocus(hwnd);
                    }
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            ui::WM_APP_PICKER_RESULT => {
                picker_apply_result(hwnd, wparam as u16, lparam as usize);
                0
            }
            WM_COMMAND => {
                let id = (wparam & 0xFFFF) as u16;
                let code = ((wparam >> 16) & 0xFFFF) as usize;
                // Button clicks / list selections: drop edit focus only after
                // the interactive child has finished its click handling.
                if matches!(code, 0 | 1 | 2) {
                    let focused = GetFocus();
                    if !focused.is_null() && focused != hwnd && IsChild(hwnd, focused) != 0 {
                        let mut buf = [0u16; 16];
                        let n = GetClassNameW(focused, buf.as_mut_ptr(), buf.len() as i32);
                        if n > 0 && String::from_utf16_lossy(&buf[..n as usize])
                            .eq_ignore_ascii_case("Edit")
                        {
                            SetFocus(hwnd);
                        }
                    }
                }
                // Owner-drawn checkboxes do not toggle their check state
                // automatically; mirror a normal checkbox click first so the
                // immediate-apply callback reads the new value.
                if !UPDATING.load(Ordering::Relaxed) && is_toggle_id(id) && code == 0 {
                    let h = control_hwnd(hwnd, id);
                    if !h.is_null() {
                        with_state(hwnd, |s| {
                            let value = s.toggles.entry(id).or_insert(false);
                            *value = !*value;
                        });
                        InvalidateRect(h, ptr::null(), 0);
                        if id == ID_WARMUP { sync_renderer_controls(hwnd); }
                    }
                }
                if !UPDATING.load(Ordering::Relaxed) {
                    if is_picker_id(id) && code == 0 {
                        picker_open(hwnd, id);
                        return 0;
                    }
                    match id {
                        ID_TTS_ENGINE_LIST if code == LBN_SELCHANGE => {
                            handle_tts_engine_selected(hwnd);
                            schedule_emit(hwnd);
                            return 0;
                        }
                        ID_TTS_LANG_LIST if code == LBN_SELCHANGE => {
                            handle_tts_lang_selected(hwnd);
                            return 0;
                        }
                        ID_TTS_LANG_LIST if code == LBN_DBLCLK => {
                            handle_tts_command(hwnd, ID_TTS_LANG_EDIT);
                            return 0;
                        }
                        ID_ONLINE_LIST if code == LBN_SELCHANGE => {
                            handle_online_selected(hwnd);
                            schedule_emit(hwnd);
                            return 0;
                        }
                        ID_LIST if code == LBN_SELCHANGE => {
                            return 0;
                        }
                        _ => {}
                    }
                    if code == 0x0100 || code == 0x0200 { // EN_SETFOCUS / EN_KILLFOCUS
                        let (old, new) = with_state(hwnd, |s| {
                            let old = s.focused_edit;
                            if code == 0x0100 {
                                s.focused_edit = Some(id);
                            } else if old == Some(id) {
                                s.focused_edit = None;
                            }
                            (old, s.focused_edit)
                        }).unwrap_or((None, None));
                        if old != new {
                            if let Some(x) = old { invalidate_field_frame(hwnd, x); }
                            if let Some(x) = new { invalidate_field_frame(hwnd, x); }
                        }
                    }
                }
                let ops_before = with_state(hwnd, |s| s.operations.len()).unwrap_or(0);
                handle_command(hwnd, id);
                if !UPDATING.load(Ordering::Relaxed) {
                    let ops_after = with_state(hwnd, |s| s.operations.len()).unwrap_or(0);
                    let operation_button = matches!(id, ID_IMPORT | ID_REMOVE | ID_TOGGLE | ID_UP | ID_DOWN);
                    let should_emit = match code {
                        0x0300 => is_setting_edit_id(id), // EN_CHANGE
                        0 => !matches!(id, ID_LANGUAGE_JAPANESE | ID_LANGUAGE_OCR
                            | ID_TTS_ENGINE_CONFIGURE | ID_DICT_DETAILS)
                            && !is_picker_id(id),
                        _ => false,
                    };
                    // Up/down/remove/toggle with no selected row produce no
                    // operation; do not trigger a needless heavy refresh.
                    let has_effect = !operation_button || ops_after > ops_before;
                    if should_emit && has_effect {
                        schedule_emit(hwnd);
                    }
                }
                0
            }
            WM_CLOSE => {
                KillTimer(hwnd, TIMER_EMIT);
                let pending = with_state(hwnd, |s| {
                    let p = s.emit_pending;
                    s.emit_pending = false;
                    p
                }).unwrap_or(false);
                if pending { emit_change(hwnd); }
                DestroyWindow(hwnd);
                0
            }
            WM_NCDESTROY => {
                let p = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut State;
                if !p.is_null() {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    drop(Box::from_raw(p));
                }
                if SETTINGS_HWND.load(Ordering::Acquire) == hwnd as isize {
                    SETTINGS_HWND.store(0, Ordering::Release);
                }
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

fn _lang_is_chinese(lang: Lang) -> bool {
    matches!(lang, Lang::ZhCn)
}








