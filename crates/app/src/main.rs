#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]
//! Application entry point: wires the Win32 shell, Ultralight host, dictionary
//! query thread and the optional modules (Anki, online translation, TTS).
//!
//! Threading contract: `AppSink` (and the `UlHost` it owns) only ever runs on
//! the UI thread inside `Shell`'s message loop. Dictionary lookup, Sudachi
//! tokenization, translation and TTS synthesis run on dedicated background
//! threads and communicate over bounded-id channels; results older than the
//! latest request are dropped.

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::{Duration, Instant};

/// Ultralight has no repaint callback in its C API; the app polls
/// update/refresh_display only while a view is loading or produced dirty
/// output, re-arming this interval from `Tick`. 8 ms matches the previous
/// active cadence / AppCore's display timer.
const WEB_FRAME_INTERVAL: Duration = Duration::from_millis(8);

use crossbeam_channel::{Receiver, Sender, unbounded};
use dict_core::DictSource;
use entry_render::{Providers, RenderOptions, Section, escape_html, render};
mod native_ui;
mod inline_edit;

use windows_sys::Win32::Foundation::{POINT, RECT};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject,
    InvalidateRect, ScreenToClient, SelectObject, SetViewportOrgEx, SRCCOPY,
};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows_sys::Win32::UI::Controls::{WM_MOUSELEAVE};
use windows_sys::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, GetSaveFileNameW, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT,
    OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetClientRect, GetCursorPos, MessageBoxW, PostMessageW, SetForegroundWindow,
    SW_SHOWNORMAL, IDOK, MB_ICONQUESTION, MB_OKCANCEL, WM_LBUTTONDOWN, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_RBUTTONUP,
};
use win_shell::{
    DictRow, DictionaryOp, EventSink, SettingsValues, Shell, ShellEvent,
    Theme, TopbarAction, set_hotkeys, set_search_text, set_search_text_force, set_suggestions,
    show_settings,
};

static HOST_HWND: OnceLock<usize> = OnceLock::new();
static POPUP_HWND: OnceLock<usize> = OnceLock::new();

fn host_hwnd() -> *mut c_void { HOST_HWND.get().copied().unwrap_or(0) as *mut c_void }
fn popup_hwnd() -> *mut c_void { POPUP_HWND.get().copied().unwrap_or(0) as *mut c_void }

/// `(working_set_mb, private_commit_mb)` for lifecycle diagnostics.
fn process_memory_mb() -> (f64, f64) {
    use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS};
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    unsafe {
        let mut c: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        if GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) == 0 {
            return (0.0, 0.0);
        }
        (
            c.WorkingSetSize as f64 / 1_048_576.0,
            c.PagefileUsage as f64 / 1_048_576.0,
        )
    }
}

/// Condense `ulGetMemoryUsage()` into one log-friendly line with the
    /// categories that explain where memory goes.
    fn summarize_ul_memory(report: &str) -> String {
        const LABELS: &[(&str, &str)] = &[
            ("Working Set (RSS):", "ws"),
            ("Private Commit:", "private"),
            ("bmalloc committed:", "bmalloc"),
            ("mimalloc committed:", "mimalloc"),
            ("GC Object Space:", "gc_object"),
            ("Extra Memory:", "js_extra"),
            ("Live Objects:", "js_objects"),
            ("Live Documents:", "js_docs"),
            ("Images:", "resource_images"),
            ("CSS Stylesheets:", "resource_css"),
            ("Scripts:", "resource_scripts"),
            ("Fonts:", "resource_fonts"),
            ("BitmapTexturePool:", "bitmap_texture_pool"),
            ("Compositor budget:", "compositor_budget"),
            ("Font Cache:", "font_cache"),
            ("Bitmap Pool:", "bitmap_pool"),
            ("Paint Pool:", "paint_pool"),
        ];
        let mut out = Vec::new();
        for line in report.lines() {
            let line = line.trim();
            for (prefix, name) in LABELS {
                if let Some(value) = line.strip_prefix(prefix) {
                    let value = value.split_whitespace().collect::<Vec<_>>().join(" ");
                    out.push(format!("{name}={value}"));
                }
            }
        }
        out.join("; ")
    }

    /// Log process memory for the embedded web backend.
    fn log_ul_memory(host: &ul_child_host::Host, stage: &str) {
        let summary = host.memory_usage();
        let (ws_mb, private_mb) = process_memory_mb();
        tracing::info!(stage, ws_mb, private_mb, %summary, "ul-child memory");
    }

/// Virtual `file:///res/...` namespace served by the imported dictionaries.
struct DictBacking {
    dicts: Arc<RwLock<Arc<dict_core::DictionarySet>>>,
}

/// Explicit document URL assigned to rendered entry pages. A `file:///`
/// origin is required for Ultralight to request `file:///res/...` images via
/// ULFileSystem; `ulViewLoadHTML` without a URL yields an opaque origin whose
/// file subresources are never fetched.
const PAGE_URL: &str = "file:///res/__easydict_page.html";

/// `entry-render` rewrites dictionary resources to `file:///res/<MDD path>`.
/// `ul-host`'s normaliser turns that URL into `res/<MDD path>`; drop the
/// virtual root so the lookup reaches the MDD resource.
fn resource_path(path: &str) -> &str {
    let p = path.trim_start_matches('/');
    p.strip_prefix("res/").unwrap_or(p)
}

impl ul_child_host::ResourceBacking for DictBacking {
    fn read(&self, path: &str) -> Option<Vec<u8>> {
        let set = self.dicts.read().ok()?;
        let raw = resource_path(path);
        if let Some((head, rest)) = raw.split_once('/') {
            if let Ok(dict_id) = head.parse::<u32>() {
                return set.resource_for(dict_id, rest).ok().flatten();
            }
        }
        set.resource(raw).ok().flatten()
    }
}

enum QueryRequest {
    Lookup { id: u64, text: String, active_dict: Option<u32>, replay: bool },
    Suggest { id: u64, text: String },
    SentencePicks { id: u64, text: String, inline: bool },
    Rebuild { set: Arc<dict_core::DictionarySet>, titles: Vec<(u32, String)> },
    /// Invalidate the cached Sudachi tokenizer; the next kana lookup/lemma
    /// request reloads it lazily on demand.
    ReloadTokenizer,
}

#[derive(Debug)]
struct SuggestResult {
    id: u64,
    text: String,
    items: Vec<String>,
}

#[derive(Debug, Clone)]
struct PickItem {
    /// Dictionary lookup target (dictionary form, with surface/normalized
    /// fallback when only those exist in the enabled dictionaries).
    word: String,
    surface: String,
    found: bool,
    reading: String,
    pos: String,
}

#[derive(Debug)]
struct PickResult {
    id: u64,
    sentence: String,
    picks: Vec<PickItem>,
    need_sudachi: bool,
    inline: bool,
}

#[derive(Debug)]
struct QueryResult {
    id: u64,
    word: String,
    replay: bool,
    sections: Vec<Section>,
}

enum OcrRequest {
    Recognize { id: u64, rgb: Vec<u8>, width: u32, height: u32, dpi_scale: f32 },
}

struct OcrResult {
    id: u64,
    outcome: Result<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MainTab { History, Favorites }

#[derive(Debug, Clone)]
enum SyntheticAction {
    Online(String),
    ImportDict,
}

#[derive(Debug, Clone)]
struct PickerState {
    sentence: String,
    picks: Vec<PickItem>,
    selected: Option<usize>,
    right_word: Option<String>,
    right_sections: Vec<Section>,
}

impl PickerState {
    fn new(sentence: String, picks: Vec<PickItem>) -> Self {
        Self {
            sentence, picks, selected: None, right_word: None,
            right_sections: Vec::new(),
        }
    }
}

#[derive(Debug)]
struct TranslateRequest {
    id: u64,
    text: String,
    engine: Option<extras::online::Engine>,
    proxy: Option<String>,
}

#[derive(Debug)]
struct TranslateResult {
    id: u64,
    text: Option<String>,
    engine: Option<String>,
    error: Option<String>,
}

/// Android's EntryActivity empty states: lookup loading, not-found link,
/// translating spinner text, and failure text that keeps the link available
/// for a retry.
#[derive(Debug, Clone, PartialEq, Eq)]
enum OnlinePhase {
    Loading,
    Idle,
    Translating,
    Failed(String),
}

fn sdk_dir() -> PathBuf {
    let candidates = [
        storage::install_dir().join("sdk").join("bin"),
        std::env::current_dir().unwrap_or_default().join("sdk").join("bin"),
    ];
    candidates.iter().find(|p| p.is_dir()).cloned().unwrap_or_else(|| candidates[0].clone())
}

fn build_pronouncer(config: &storage::Config) -> extras::tts::Pronouncer {
    use extras::tts::{BaiduCredentials, Engine, TtsSettings};
    let c = &config.tts;
    let mut settings = TtsSettings::default();
    settings.auto_pronounce = c.auto_pronounce;
    settings.volume = c.volume;
    settings.proxy = if config.online.proxy.is_empty() { None } else { Some(config.online.proxy.clone()) };
    settings.cache_root = storage::data_dir();
    settings.local_engine = c.local_engine.clone();
    settings.baidu = BaiduCredentials {
        api_key: c.baidu_api_key.clone(),
        secret_key: c.baidu_secret_key.clone(),
        per: c.baidu_per,
        ..Default::default()
    };
    // `engine_order` includes disabled engines; any engine missing from an old
    // config is appended so every engine can still be enabled in Settings.
    let mut order: Vec<Engine> = c.engine_order.iter().filter_map(|k| Engine::from_key(k)).collect();
    for engine in Engine::ALL {
        if !order.contains(&engine) {
            order.push(engine);
        }
    }
    settings.engine_order = order.clone();
    settings.enabled_engines = order.iter().copied()
        .filter(|e| c.enabled_engines.iter().any(|k| k == e.key()))
        .collect();
    let mut languages = std::collections::HashMap::new();
    for engine in Engine::ALL {
        let tags = c.languages.get(engine.key()).cloned().unwrap_or_default();
        languages.insert(engine, tags);
    }
    settings.languages = languages;
    settings.rate = c.rate.iter().map(|(k, v)| (k.clone(), *v)).collect();
    settings.pitch = c.pitch.iter().map(|(k, v)| (k.clone(), *v)).collect();
    extras::tts::Pronouncer::new(settings)
}

/// Physical client size of the popup. This is the single source of truth for
/// the CPU surface: the top bar is painted with the same rect, so a resize or
/// DPI change can never push the page outside the window.
fn popup_client_size() -> (u32, u32) {
    let hwnd = popup_hwnd();
    if hwnd.is_null() { return (920, 600); }
    let mut rect: RECT = unsafe { std::mem::zeroed() };
    if unsafe { GetClientRect(hwnd, &mut rect) } == 0 { return (920, 600); }
    ((rect.right - rect.left).max(1) as u32, (rect.bottom - rect.top).max(1) as u32)
}

/// Physical height of the native top bar; shared by the View offset and the
/// viewport-only invalidation rectangle.
fn topbar_height(dpi: u32) -> i32 {
    win_shell::topbar_height_px(dpi)
}

/// Returns `(width, height, scale, top, left)` for the Ultralight viewport.
/// In the main window the left inset is the self-drawn sidebar plus splitter.
/// The right/bottom edges and the quick popup's left edge are inset by the
/// outer border thickness: the embedded renderer is a WS_CHILD window and the
/// parent has WS_CLIPCHILDREN, so a child reaching the client edge would clip
/// the parent-painted outer frame away.
fn view_metrics(
    config: &storage::Config, dpi: u32, client: (u32, u32), main_mode: bool,
) -> (u32, u32, f64, i32, i32) {
    let zoom = (config.zoom_percent as f64 / 100.0).max(0.5);
    let dpi_scale = dpi.max(48) as f64 / 96.0;
    let scale = (dpi_scale * zoom).max(0.5);
    let top = topbar_height(dpi);
    let border = win_shell::window_border_px();
    let left = if main_mode {
        win_shell::sidebar_width_px(config.main_sidebar_width, dpi)
            + win_shell::splitter_width_px(dpi)
    } else {
        border
    };
    let width = (client.0 as i32 - left - border).max(1) as u32;
    let height = (client.1 as i32 - top - border).max(1) as u32;
    (width, height, scale, top, left)
}

/// Keep the Ultralight view in sync with the real popup client rect.
fn apply_view_metrics(host: &mut ul_child_host::Host, config: &storage::Config, dpi: u32, main_mode: bool) {
    let client = popup_client_size();
    let (w, h, scale, top, left) = view_metrics(config, dpi, client, main_mode);
    host.resize(w, h, scale);
    host.set_viewport_top(top);
    host.set_viewport_left(left);
    tracing::info!(
        dpi, client_w = client.0, client_h = client.1,
        view_w = w, view_h = h, scale, top, left, "view metrics"
    );
}

struct AppSink {
    query_tx: Sender<QueryRequest>,
    result_rx: Receiver<QueryResult>,
    suggest_rx: Receiver<SuggestResult>,
    pick_rx: Receiver<PickResult>,
    translate_tx: Sender<TranslateRequest>,
    translate_rx: Receiver<TranslateResult>,
    url_rx: Receiver<String>,
    sound_rx: Receiver<String>,
    selection_rx: Receiver<String>,
    ocr_req_tx: Sender<OcrRequest>,
    ocr_res_rx: Receiver<OcrResult>,
    next_ocr_id: u64,
    latest_ocr_id: u64,
    next_id: u64,
    latest_id: u64,
    next_suggest_id: u64,
    latest_suggest_id: u64,
    next_pick_id: u64,
    latest_pick_id: u64,
    /// Inline tokenization request id/state for the empty result page's
    /// "分词查询" section (separate from the full word-picker request).
    next_inline_id: u64,
    latest_inline_id: u64,
    pending_suggest: Option<(String, Instant)>,
    theme: Theme,
    config: storage::Config,
    db: storage::Db,
    dicts: Arc<RwLock<Arc<dict_core::DictionarySet>>>,
    titles: Vec<(u32, String)>,
    host: Option<ul_child_host::Host>,
    /// Re-entrant events queued while `on_event` is running. Host creation can
    /// synchronously pump Win32 messages, so WM_SIZE/WM_PAINT can fire before
    /// the creation call returns.
    in_event: bool,
    pending_events: std::collections::VecDeque<ShellEvent>,
    dpi: u32,
    pronouncer: Arc<extras::tts::Pronouncer>,
    anki_client: extras::anki::Client,
    current_word: String,
    current_sections: Vec<Section>,
    /// True after hiding released the last displayed result; the next show
    /// re-runs the lookup for `current_word` instead of keeping HTML in RAM.
    result_released: bool,
    online_text: Option<String>,
    /// Display name of the engine that produced `online_text`; drawn as the
    /// section header bar just like a dictionary title on Android.
    online_engine: Option<String>,
    online_phase: OnlinePhase,
    has_online_engine: bool,
    online_engines: Vec<extras::online::Engine>,
    local_voices: Arc<Mutex<Vec<win_shell::LocalVoiceOption>>>,
    /// True after the main window was closed/hidden to the tray. Minimizing
    /// the main window does not set this.
    closed_to_tray: bool,
    /// When `Some`, destroy the Ultralight View at this instant if still
    /// closed to tray with no visible popup. The Renderer stays alive.
    tray_view_destroy_deadline: Option<Instant>,
    /// Time the web view was hidden; memory is purged after the configured
    /// renderer idle timeout instead of on every hide.
    web_hidden_at: Option<Instant>,
    web_purged: bool,
    notifications: Arc<Mutex<Vec<(String, String, bool)>>>,
    sidebar_cache_tab: Option<MainTab>,
    sidebar_cache: Vec<(String, i64)>,
    sidebar_history_count: usize,
    sidebar_favorite_count: usize,
    sidebar_cache_dirty: bool,
    /// Temporary dictionary ids shown in the real-time settings window map to
    /// their SQLite ids after import; kept across immediate-apply callbacks.
    dict_temp_ids: std::collections::HashMap<i64, i64>,
    /// Messages published by the non-modal settings window. Drained on the
    /// normal event tick, mirroring iced's message -> update loop instead of
    /// running host mutations inside the settings window procedure.
    settings_queue: Arc<Mutex<Vec<win_shell::SettingsResult>>>,
    locale: String,
    history: Vec<String>,
    history_index: usize,
    main_mode: bool,
    main_tab: MainTab,
    picker: Option<PickerState>,
    synthetic_suggest: Vec<(String, SyntheticAction)>,
    /// Sentence context captured by WordPicker for the next Anki preview.
    pending_anki_context: Option<String>,
    active_dict: Option<u32>,
    /// Next WM_PAINT must blit the whole surface: incremental dirty rects
    /// assume the previous frame is still on screen after a resize.
    force_full_paint: bool,
    /// Mirrors the shell's popup visibility so Tick does not drive the CPU
    /// renderer at 60 Hz while the popup is hidden.
    popup_visible: bool,
    last_url: String,
    last_url_at: Instant,
    /// URL the view's document was navigated to by the user's last link
    /// click. `ulViewLoadHTML` never changes the View URL and re-reports this
    /// stale URL after every load; suppress that echo.
    doc_url: String,
    suppress_url_echo: Option<(String, Instant)>,
    /// Custom-drawn sidebar state.
    sidebar_scroll: i32,
    sidebar_hover_row: Option<usize>,
    sidebar_hover_tab: Option<u8>,
    /// Native Markdown / empty-state scroll and link hit rect.
    native_scroll: i32,
    native_max_scroll: i32,
    native_link_rect: Option<(i32, i32, i32, i32)>,
    native_scissors_rect: Option<(i32, i32, i32, i32)>,
    /// Hovered row in the native empty-state action card: 0 none, 1 translate, 2 picker.
    native_hover: u8,
    /// Inline tokens under the empty-state action tiles.
    inline_token_word: Option<String>,
    inline_tokens: Vec<PickItem>,
    inline_token_loading: bool,
    inline_token_need_sudachi: bool,
    native_token_hover: Option<usize>,
    native_token_rects: Vec<(i32, i32, i32, i32)>,
    /// Not-found page inline query editor (pencil -> check flow).
    inline_edit: Option<inline_edit::InlineEdit>,
    inline_edit_width: i32,
    native_edit_icon_rect: Option<(i32, i32, i32, i32)>,
    native_sentence_rect: Option<(i32, i32, i32, i32)>,
    native_edit_text_width: i32,
    native_edit_hover: bool,
    /// Whether the Ultralight view currently contributes pixels to the window.
    web_visible: bool,
}

impl AppSink {
    fn has_enabled_dicts(&self) -> bool {
        self.db.list().map(|docs| docs.iter().any(|d| d.kind == storage::DocKind::Mdx && d.enabled))
            .unwrap_or(false)
    }

    /// Android `HistoryDb.recordHistory`: record the raw user input as soon as
    /// the lookup starts, even when no entry exists. No enabled dictionary =>
    /// Android refuses the query and records nothing.
    fn remember_history(&mut self, word: &str) {
        if word.is_empty() { return; }
        if let Err(e) = self.db.history_record(word) {
            tracing::warn!(%e, "record history failed");
        }
        self.sidebar_cache_dirty = true;
        if self.history.last().map(|w| w.as_str()) == Some(word) {
            self.history_index = self.history.len().saturating_sub(1);
            return;
        }
        self.history.push(word.to_string());
        if self.history.len() > 200 { self.history.remove(0); }
        self.history_index = self.history.len().saturating_sub(1);
    }

    fn mark_sidebar_dirty(&mut self) { self.sidebar_cache_dirty = true; }

    fn refresh_favorite_indicator(&mut self) {
        win_shell::post_favorite_indicator(
            !self.current_word.is_empty() && self.db.is_favorite(&self.current_word),
        );
    }

    fn submit(&mut self, text: String) {
        self.submit_with_history(text, true);
    }

    /// History back/forward navigation: run the same lookup path as a normal
    /// submit, but never append to the history stack or reset `history_index`.
    /// Calling `submit` here used to record the previous word again and set
    /// `history_index` back to the end, so Forward could never advance.
    fn navigate_history(&mut self, text: String) {
        self.submit_with_history(text, false);
    }

    /// Clicking the pencil on the not-found page replaces the query sentence
    /// with an inline editor; iced's text editor model: focus owns caret and
    /// selection, Enter submits, Escape cancels.
    fn begin_inline_edit(&mut self) {
        if self.inline_edit.is_some() { return; }
        let Some(sr) = self.native_sentence_rect else { return; };
        if self.native_edit_icon_rect.is_none() { return; }
        let dpi = self.dpi;
        // Same bounds / font / wrapping width as the static sentence
        // (iced text_editor: same text_size, line_height and wrapping).
        let rect = sr;
        let (bg, fg, border) = native_ui::inline_edit_palette(self.theme);
        let Some(edit) = inline_edit::InlineEdit::create(
            popup_hwnd(), host_hwnd(), rect,
            &self.current_word, dpi, bg, fg, border,
        ) else { return; };
        self.inline_edit = Some(edit);
        self.inline_edit_width = (rect.2 - rect.0).max(1);
        self.native_edit_icon_rect = None;
        self.native_edit_hover = false;
        self.native_scroll = 0;
        self.invalidate_content();
    }

    fn discard_inline_edit(&mut self) {
        if self.inline_edit.take().is_some() {
            self.inline_edit_width = 0;
            self.native_edit_hover = false;
            self.native_edit_icon_rect = None;
        }
    }

    fn cancel_inline_edit(&mut self) {
        if self.inline_edit.is_some() {
            self.discard_inline_edit();
            win_shell::focus_search();
            self.invalidate_content();
        }
    }

    /// Enter / focus loss / clicking outside: save the edited query in memory
    /// only, keep it in sync with the main search box, and refresh the inline
    /// tokenization.
    fn commit_inline_edit(&mut self) {
        let Some(edit) = self.inline_edit.take() else { return; };
        let raw = edit.text();
        drop(edit);
        self.inline_edit_width = 0;
        self.native_edit_hover = false;
        self.native_edit_icon_rect = None;
        let cleaned = entry_render::sanitize_selection(&raw);
        if cleaned.is_empty() {
            self.invalidate_content();
            return;
        }
        if cleaned != self.current_word {
            self.current_word = cleaned.clone();
            win_shell::set_search_text_force(&cleaned);
            self.refresh_favorite_indicator();
            self.reset_inline_tokens();
            self.inline_token_word = None;
            self.native_scroll = 0;
        }
        self.render_current();
    }

    fn submit_with_history(&mut self, text: String, record_history: bool) {
        let cleaned = entry_render::sanitize_selection(&text);
        if cleaned.is_empty() { return; }
        self.discard_inline_edit();
        self.cancel_suggestions();
        set_suggestions(&[]);
        self.synthetic_suggest.clear();
        self.next_id += 1;
        self.latest_id = self.next_id;
        self.online_text = None;
        self.online_engine = None;
        self.online_phase = OnlinePhase::Idle;
        self.result_released = false;
        self.native_scroll = 0;
        self.native_link_rect = None;
        self.native_scissors_rect = None;
        self.reset_inline_tokens();
        self.current_word = cleaned.clone();
        self.picker = None;
        self.latest_pick_id = {
            self.next_pick_id += 1;
            self.next_pick_id
        };
        if !self.has_enabled_dicts() {
            // Android MainActivity/EntryActivity: no enabled dictionary shows
            // "无词典 / 导入词典 / 在线翻译 xxx" and does not hit or record.
            self.current_sections.clear();
            set_search_text_force(&cleaned);
            self.refresh_favorite_indicator();
            self.render_current();
            return;
        }
        if record_history { self.remember_history(&cleaned); }
        set_search_text_force(&cleaned);
        self.refresh_favorite_indicator();
        // Android beginLookup calls showMessage(R.string.loading) before the
        // background lookup; without this phase the previous native empty
        // state painted "not found" with the new word while the dictionary
        // worker was still reading. Clear the old page and show the centred
        // loading message immediately.
        self.current_sections.clear();
        self.online_phase = OnlinePhase::Loading;
        self.render_current();
        let _ = self.query_tx.send(QueryRequest::Lookup {
            id: self.next_id, text: cleaned, active_dict: self.active_dict, replay: false,
        });
    }

    /// Re-run a query without recording history or auto-pronouncing, used when
    /// the dictionary set changes (Android EntryActivity.onResume revision).
    fn requery_current(&mut self) {
        if self.current_word.is_empty() || !self.has_enabled_dicts() {
            self.render_current();
            return;
        }
        self.result_released = false;
        self.reset_inline_tokens();
        self.next_id += 1;
        self.latest_id = self.next_id;
        let text = self.current_word.clone();
        let _ = self.query_tx.send(QueryRequest::Lookup {
            id: self.next_id, text, active_dict: self.active_dict, replay: true,
        });
    }

    /// Release the last displayed dictionary/online result when the window
    /// is hidden. Only the tiny `current_word` string is kept so opening the
    /// window again can replay the lookup with `replay: true`.
    fn release_last_result(&mut self) {
        self.current_sections = Vec::new();
        self.online_text = None;
        self.online_engine = None;
        self.online_phase = OnlinePhase::Idle;
        self.picker = None;
        self.synthetic_suggest.clear();
        self.pending_anki_context = None;
        self.inline_edit = None;
        self.native_edit_icon_rect = None;
        self.inline_token_word = None;
        self.inline_tokens.clear();
        self.inline_token_loading = false;
        self.inline_token_need_sudachi = false;
        self.native_token_hover = None;
        self.native_token_rects.clear();
        self.native_scroll = 0;
        self.native_link_rect = None;
        self.native_scissors_rect = None;
        self.result_released = !self.current_word.trim().is_empty();
    }

    /// Restore a previously released result by replaying the lookup without
    /// recording history or auto-pronouncing. If there is no word, repaint the
    /// normal empty/start page.
    fn restore_released_result(&mut self) {
        if !self.result_released {
            self.render_current();
            return;
        }
        self.result_released = false;
        self.discard_inline_edit();
        self.reset_inline_tokens();
        self.picker = None;
        self.current_sections = Vec::new();
        self.online_text = None;
        self.online_engine = None;
        self.pending_anki_context = None;
        let word = self.current_word.clone();
        if !word.trim().is_empty() && self.has_enabled_dicts() {
            self.online_phase = OnlinePhase::Loading;
            self.next_id += 1;
            self.latest_id = self.next_id;
            let _ = self.query_tx.send(QueryRequest::Lookup {
                id: self.next_id, text: word, active_dict: self.active_dict, replay: true,
            });
        } else {
            self.online_phase = OnlinePhase::Idle;
        }
        self.render_current();
    }

    /// Android startOnlineTranslate: record the original input as history and
    /// show the translating state without a local dictionary lookup.
    fn submit_online(&mut self, text: String) {
        let cleaned = entry_render::sanitize_selection(&text);
        if cleaned.is_empty() { return; }
        if !self.has_online_engine {
            let t = win_shell::strings();
            win_shell::show_message(popup_hwnd(), t.online_no_engine, t.settings_title, false);
            self.open_settings();
            set_search_text_force(&self.current_word);
            return;
        }
        self.cancel_suggestions();
        set_suggestions(&[]);
        self.synthetic_suggest.clear();
        self.next_id += 1;
        self.latest_id = self.next_id;
        self.current_sections.clear();
        self.online_text = None;
        self.online_engine = None;
        self.online_phase = OnlinePhase::Translating;
        self.result_released = false;
        self.native_scroll = 0;
        self.native_link_rect = None;
        self.native_scissors_rect = None;
        self.reset_inline_tokens();
        self.current_word = cleaned.clone();
        self.picker = None;
        self.latest_pick_id = {
            self.next_pick_id += 1;
            self.next_pick_id
        };
        self.remember_history(&cleaned);
        set_search_text_force(&cleaned);
        self.refresh_favorite_indicator();
        self.render_current();
        self.send_translate(self.latest_id, cleaned);
    }

    /// Dispatch online translation with a snapshot of the currently selected
    /// engine and proxy, so the worker never re-reads config files per request.
    fn send_translate(&self, id: u64, text: String) {
        let engine = self.online_engines.iter().find(|e| e.enabled).cloned();
        let proxy = Some(self.config.online.proxy.trim()).filter(|p| !p.is_empty()).map(str::to_string);
        let _ = self.translate_tx.send(TranslateRequest { id, text, engine, proxy });
    }

    fn cancel_suggestions(&mut self) {
        self.pending_suggest = None;
        self.next_suggest_id += 1;
        self.latest_suggest_id = self.next_suggest_id;
    }

    fn poll_suggestions(&mut self) {
        while let Ok(result) = self.suggest_rx.try_recv() {
            if result.id != self.latest_suggest_id { continue; }
            let t = win_shell::strings();
            let mut items: Vec<win_shell::SuggestItem> = Vec::new();
            let mut actions: Vec<(String, SyntheticAction)> = Vec::new();
            if result.items.is_empty() {
                if !self.has_enabled_dicts() {
                    let import_row = format!("{} · {}", t.no_dict, t.import_dict_entry);
                    actions.push((import_row.clone(), SyntheticAction::ImportDict));
                    items.push(win_shell::SuggestItem {
                        text: import_row,
                        kind: win_shell::SuggestKind::Import,
                    });
                }
                // Android shows only the clickable "在线翻译 xxx" entry when
                // there is no prefix/lemma match; there is no "未找到相关建议"
                // row. The Windows popup therefore contains the online entry
                // alone (plus import when no dictionary is enabled).
                let online = fill(t.online_translate_link, &result.text);
                actions.push((online.clone(), SyntheticAction::Online(result.text.clone())));
                items.push(win_shell::SuggestItem {
                    text: online,
                    kind: win_shell::SuggestKind::Online,
                });
            } else {
                items = result.items.into_iter().map(|text| win_shell::SuggestItem {
                    text,
                    kind: win_shell::SuggestKind::Word,
                }).collect();
            }
            self.synthetic_suggest = actions;
            win_shell::set_suggestions_ex(&items);
        }
    }

    fn poll_picks(&mut self) {
        while let Ok(result) = self.pick_rx.try_recv() {
            if result.inline {
                if result.id != self.latest_inline_id { continue; }
            } else if result.id != self.latest_pick_id {
                continue;
            }
            // A newer query may have been submitted while tokenization was in
            // flight; never cover that result with a stale picker.
            if result.sentence != self.current_word.trim() { continue; }
            if result.inline {
                if self.inline_token_word.as_deref() != Some(result.sentence.trim()) {
                    continue;
                }
                self.inline_token_loading = false;
                self.inline_token_need_sudachi = result.need_sudachi;
                self.inline_tokens = result.picks;
                self.native_token_hover = None;
                if self.picker.is_none() { self.render_current(); }
                continue;
            }
            let t = win_shell::strings();
            if result.need_sudachi {
                // Android EntryActivity.showWordPicker: Toast + open
                // JapaneseSettingsActivity when Sudachi is not ready.
                win_shell::show_message(popup_hwnd(), t.sudachi_need_download, t.japanese_settings, false);
                self.open_japanese_settings();
                continue;
            }
            if result.picks.is_empty() {
                win_shell::show_message(popup_hwnd(), t.word_not_found, t.japanese_settings, false);
                continue;
            }
            let picker = PickerState::new(result.sentence, result.picks);
            self.picker = Some(picker);
            self.native_scroll = 0;
            self.native_link_rect = None;
            self.native_scissors_rect = None;
            self.render_current();
        }
    }

    fn select_picker_item(&mut self, index: usize) {
        let Some(word) = self.picker.as_ref().and_then(|p| p.picks.get(index).map(|item| item.word.clone()))
        else { return; };
        let sections = self.picker_lookup_sections(&word);
        if let Some(p) = self.picker.as_mut() {
            p.selected = Some(index);
            p.right_word = Some(word);
            p.right_sections = sections;
        }
        self.render_current();
    }

    fn needs_web_view(&self) -> bool {
        // Dictionary entries, online translation results and the word picker
        // need HTML/CSS/JS (inlined dictionary stylesheets/scripts, Markdown
        // to HTML matching Android EntryActivity, collapsible sections and
        // result selection), so they render through Ultralight. Empty,
        // not-found and loading states stay native.
        if self.picker.is_some() { return true; }
        !self.current_sections.is_empty() || self.online_text.is_some()
    }

    /// Word-picker lookup: raw dictionary hits grouped per dictionary so the
    /// picker's right pane can render the same entry HTML/CSS/JS as a lookup.
    fn picker_lookup_sections(&self, word: &str) -> Vec<Section> {
        let set = match self.dicts.read() {
            Ok(g) => Arc::clone(&g),
            Err(_) => return Vec::new(),
        };
        let hits = match set.lookup(word) {
            Ok(h) => h,
            Err(e) => { tracing::warn!(%e, word, "picker lookup failed"); Vec::new() }
        };
        let mut sections: Vec<Section> = Vec::new();
        for hit in hits {
            let title = self.dict_title(hit.dict_id);
            if let Some(section) = sections.iter_mut().find(|s| s.dict_id == hit.dict_id) {
                section.entries.push(hit.html);
            } else {
                sections.push(Section {
                    dict_id: hit.dict_id, title, entries: vec![hit.html], plain_text: false,
                });
            }
        }
        sections
    }

    fn dict_title(&self, dict_id: u32) -> String {
        self.titles.iter().find(|t| t.0 == dict_id)
            .map(|t| t.1.clone())
            .unwrap_or_else(|| dict_id.to_string())
    }

    fn open_japanese_settings(&mut self) {
        let snapshot = japanese_snapshot();
        let query_tx = self.query_tx.clone();
        let proxy = self.config.sudachi_proxy.clone();
        let runner = Arc::new(move |job: win_shell::JapaneseJob,
                                    tx: std::sync::mpsc::Sender<win_shell::JapaneseEvent>| {
            spawn_japanese_job(job, tx, proxy.clone(), query_tx.clone());
        });
        if let Err(e) = win_shell::show_japanese_settings(popup_hwnd(), snapshot, runner) {
            tracing::warn!(%e, "japanese settings window failed");
        }
    }

    fn invalidate_content(&self) {
        let hwnd = popup_hwnd();
        if hwnd.is_null() { return; }
        let (w, h) = popup_client_size();
        let (vw, vh, _scale, top, left) = view_metrics(&self.config, self.dpi, (w, h), self.main_mode);
        let rect = RECT {
            left,
            top,
            right: left + vw as i32,
            bottom: top + vh as i32,
        };
        if rect.right > rect.left && rect.bottom > rect.top {
            unsafe { InvalidateRect(hwnd, &rect, 0) };
        }
    }

    fn ensure_host(&mut self) {
        if let Some(host) = self.host.as_ref() {
            if host.is_alive() {
                return;
            }
            tracing::warn!(pid = host.child_pid(), "UL renderer child died; recreating");
            self.host = None;
        }
        let (width, height, scale, top, left) =
            view_metrics(&self.config, self.dpi, popup_client_size(), self.main_mode);
        let (parent_ws_before, parent_priv_before) = process_memory_mb();
        tracing::info!(
            parent_ws_before, parent_priv_before,
            "spawning UL renderer child host"
        );
        let cfg = ul_child_host::HostConfig {
            parent_hwnd: popup_hwnd() as isize,
            x: left,
            y: top,
            width,
            height,
            device_scale: scale,
            sdk_dir: sdk_dir(),
            cache_dir: storage::data_dir().join("cache"),
            log_path: storage::data_dir().join("ultralight.log"),
        };
        let backing = Arc::new(DictBacking { dicts: Arc::clone(&self.dicts) });
        match ul_child_host::Host::new(cfg, backing) {
            Ok(host) => {
                let (parent_ws_after, parent_priv_after) = process_memory_mb();
                tracing::info!(
                    pid = host.child_pid(),
                    parent_ws_before, parent_ws_after, parent_priv_before, parent_priv_after,
                    width, height, scale, top, left,
                    "UL renderer child host spawned"
                );
                log_ul_memory(&host, "host ready");
                self.host = Some(host);
                self.force_full_paint = true;
            }
            Err(e) => tracing::error!(%e, "UL renderer child host unavailable"),
        }
    }

    fn renderer_idle_timeout(&self) -> Duration {
        Duration::from_secs(self.config.renderer_idle_timeout_seconds.max(1) as u64)
    }

    fn set_web_visible(&mut self, visible: bool) {
        if self.web_visible == visible { return; }
        self.web_visible = visible;
        if let Some(host) = self.host.as_mut() {
            host.set_visible(visible);
            if !visible {
                host.unfocus();
                if self.config.warm_up_renderer {
                    // Warm/keep-alive mode: do not purge or terminate the
                    // renderer while it is idle.
                    self.web_hidden_at = None;
                    self.web_purged = false;
                } else {
                    self.web_hidden_at = Some(Instant::now());
                    self.web_purged = false;
                    win_shell::wake_after(self.renderer_idle_timeout());
                }
            } else {
                self.web_hidden_at = None;
                self.web_purged = false;
            }
        }
    }

    /// Terminate the hidden Ultralight renderer child process. The next lookup
    /// calls `ensure_host()` and spawns a fresh process/host.
    fn destroy_host_view(&mut self, reason: &'static str) {
        let Some(mut host) = self.host.take() else { return; };
        let pid = host.child_pid();
        let (parent_ws_before, parent_priv_before) = process_memory_mb();
        host.set_visible(false);
        drop(host);
        let (parent_ws_after, parent_priv_after) = process_memory_mb();
        tracing::info!(
            pid, parent_ws_before, parent_ws_after, parent_priv_before, parent_priv_after, reason,
            "terminated UL renderer child host"
        );
        self.web_visible = false;
        self.force_full_paint = true;
        self.suppress_url_echo = None;
    }

    fn invalidate_all(&self) {
        let hwnd = popup_hwnd();
        if !hwnd.is_null() {
            unsafe { InvalidateRect(hwnd, std::ptr::null(), 0) };
        }
    }

    /// Double-buffer native GDI paints into an offscreen bitmap sized to the
    /// `WM_PAINT` update rectangle (excluding the top bar, which the shell
    /// paints itself). Painting directly into BeginPaint's clipped window DC
    /// meant the background fill and card were visible on screen one after
    /// the other, which showed up as flicker on hover/scroll.
    fn paint_native_buffered(
        &mut self, hdc: *mut c_void, client_w: i32, client_h: i32,
        paint: (i32, i32, i32, i32),
    ) {
        let bar = topbar_height(self.dpi);
        let left = paint.0.max(0);
        let top = paint.1.max(bar);
        let right = paint.2.min(client_w);
        let bottom = paint.3.min(client_h);
        if right <= left || bottom <= top {
            return;
        }
        let bw = right - left;
        let bh = bottom - top;
        unsafe {
            let mem = CreateCompatibleDC(hdc);
            if mem.is_null() {
                if self.main_mode {
                    native_ui::paint_sidebar(self, hdc, client_w, client_h);
                }
                native_ui::paint_content(self, hdc, client_w, client_h);
                return;
            }
            let bmp = CreateCompatibleBitmap(hdc, bw, bh);
            if bmp.is_null() {
                DeleteDC(mem);
                if self.main_mode {
                    native_ui::paint_sidebar(self, hdc, client_w, client_h);
                }
                native_ui::paint_content(self, hdc, client_w, client_h);
                return;
            }
            let old = SelectObject(mem, bmp);
            // Map absolute client coordinates onto the offscreen bitmap.
            SetViewportOrgEx(mem, -left, -top, std::ptr::null_mut());
            if self.main_mode {
                native_ui::paint_sidebar(self, mem, client_w, client_h);
            }
            native_ui::paint_content(self, mem, client_w, client_h);
            SetViewportOrgEx(mem, 0, 0, std::ptr::null_mut());
            BitBlt(hdc, left, top, bw, bh, mem, 0, 0, SRCCOPY);
            SelectObject(mem, old);
            DeleteObject(bmp);
            DeleteDC(mem);
        }
    }

    fn handle_chrome_mouse(&mut self, msg: u32, wparam: usize, lparam: isize) -> bool {
        let (w, h) = popup_client_size();
        let (cw, ch) = (w as i32, h as i32);
        let mut xy = None;
        if msg == WM_MOUSEWHEEL {
            let sx = (lparam & 0xFFFF) as i16 as i32;
            let sy = ((lparam >> 16) & 0xFFFF) as i16 as i32;
            let mut p = POINT { x: sx, y: sy };
            if !popup_hwnd().is_null() {
                unsafe { ScreenToClient(popup_hwnd(), &mut p) };
            }
            xy = Some((p.x, p.y));
        } else if matches!(msg, WM_LBUTTONDOWN | WM_MOUSEMOVE | WM_RBUTTONUP) {
            xy = Some((win_shell::loword_lparam(lparam), win_shell::hiword_lparam(lparam)));
        }
        let Some((x, y)) = xy else { return false; };

        if self.main_mode && native_ui::in_sidebar(self, cw, x, y) {
            if self.native_hover != 0 || self.native_token_hover.is_some() {
                self.native_hover = 0;
                self.native_token_hover = None;
                self.invalidate_content();
            }
            match msg {
                WM_LBUTTONDOWN => {
                    match native_ui::hit_sidebar(self, cw, ch, x, y) {
                        Some(native_ui::SidebarHit::Tab(tab)) => {
                            if self.main_tab != tab {
                                self.main_tab = tab;
                                self.sidebar_scroll = 0;
                                self.sidebar_hover_row = None;
                                self.invalidate_sidebar();
                            }
                        }
                        Some(native_ui::SidebarHit::Row(index)) => {
                            let entries = native_ui::sidebar_entries(self);
                            if let Some((word, _)) = entries.get(index).cloned() {
                                set_search_text_force(&word);
                                self.submit(word);
                            }
                        }
                        None => {}
                    }
                    return true;
                }
                WM_MOUSEMOVE => {
                    let hit = native_ui::hit_sidebar(self, cw, ch, x, y);
                    let (row, tab) = match hit {
                        Some(native_ui::SidebarHit::Row(i)) => (Some(i), None),
                        Some(native_ui::SidebarHit::Tab(t)) => {
                            (None, Some(if t == MainTab::History { 0 } else { 1 }))
                        }
                        None => (None, None),
                    };
                    if self.sidebar_hover_row != row || self.sidebar_hover_tab != tab {
                        let old_row = self.sidebar_hover_row;
                        let old_tab = self.sidebar_hover_tab;
                        self.sidebar_hover_row = row;
                        self.sidebar_hover_tab = tab;
                        self.invalidate_sidebar_hover(old_row, old_tab, row, tab);
                    }
                    return true;
                }
                WM_RBUTTONUP => {
                    match native_ui::hit_sidebar(self, cw, ch, x, y) {
                        Some(native_ui::SidebarHit::Tab(tab)) => {
                            self.main_tab = tab;
                            self.sidebar_scroll = 0;
                            self.invalidate_sidebar();
                        }
                        _ => {}
                    }
                    let (sx, sy) = native_ui::screen_point_from_client(popup_hwnd(), x, y);
                    self.show_sidebar_context(sx, sy);
                    return true;
                }
                WM_MOUSEWHEEL => {
                    let delta = ((wparam >> 16) & 0xFFFF) as i16 as i32;
                    let step = win_shell::scale_dip(60, self.dpi);
                    let old = self.sidebar_scroll;
                    self.sidebar_scroll -= delta * step / 120;
                    native_ui::clamp_sidebar_scroll(self, cw, ch);
                    if self.sidebar_scroll != old {
                        self.invalidate_sidebar();
                    }
                    return true;
                }
                _ => return true,
            }
        }
        if msg == WM_MOUSEMOVE && self.main_mode
            && (self.sidebar_hover_row.is_some() || self.sidebar_hover_tab.is_some())
        {
            let old_row = self.sidebar_hover_row;
            let old_tab = self.sidebar_hover_tab;
            self.sidebar_hover_row = None;
            self.sidebar_hover_tab = None;
            self.invalidate_sidebar_hover(old_row, old_tab, None, None);
        }

        if msg == WM_MOUSEMOVE && !self.web_visible {
            let hit = |rect: Option<(i32, i32, i32, i32)>| rect.map(|(l, t, r, b)| {
                x >= l && x <= r && y >= t && y <= b
            }).unwrap_or(false);
            let hover = if hit(self.native_link_rect) { 1 } else if hit(self.native_scissors_rect) { 2 } else { 0 };
            let token_hover = self.native_token_rects.iter().position(|&(l, t, r, b)| {
                x >= l && x <= r && y >= t && y <= b
            });
            if self.native_hover != hover || self.native_token_hover != token_hover {
                self.native_hover = hover;
                self.native_token_hover = token_hover;
                self.invalidate_content();
            }
        }

        if msg == WM_MOUSEWHEEL && !self.web_visible {
            let delta = ((wparam >> 16) & 0xFFFF) as i16 as i32;
            let step = win_shell::scale_dip(60, self.dpi);
            let old = self.native_scroll;
            self.native_scroll = (self.native_scroll - delta * step / 120)
                .clamp(0, self.native_max_scroll.max(0));
            if self.native_scroll != old {
                self.invalidate_content();
            }
            return true;
        }
        false
    }

    fn confirm_dialog(&self, text: &str, title: &str) -> bool {
        let text = to_wide(text);
        let title = to_wide(title);
        let result = unsafe {
            MessageBoxW(
                popup_hwnd(),
                text.as_ptr(),
                title.as_ptr(),
                MB_OKCANCEL | MB_ICONQUESTION,
            )
        };
        result == IDOK
    }

    fn show_sidebar_context(&mut self, screen_x: i32, screen_y: i32) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            AppendMenuW, CreatePopupMenu, DestroyMenu, TrackPopupMenu, MF_SEPARATOR, MF_STRING,
            TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON,
        };
        let t = win_shell::strings();
        let menu = unsafe { CreatePopupMenu() };
        if menu.is_null() { return; }
        if self.main_tab == MainTab::History {
            let label = to_wide(t.sidebar_clear);
            unsafe { AppendMenuW(menu, MF_STRING, 1, label.as_ptr()) };
        } else {
            let export = to_wide(t.sidebar_export);
            let import = to_wide(t.sidebar_import);
            let clear = to_wide(t.sidebar_clear);
            unsafe {
                AppendMenuW(menu, MF_STRING, 2, export.as_ptr());
                AppendMenuW(menu, MF_STRING, 3, import.as_ptr());
                AppendMenuW(menu, MF_SEPARATOR, 0, std::ptr::null());
                AppendMenuW(menu, MF_STRING, 1, clear.as_ptr());
            }
        }
        let hwnd = popup_hwnd();
        unsafe {
            SetForegroundWindow(hwnd);
        }
        let command = unsafe {
            TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
                screen_x,
                screen_y,
                0,
                hwnd,
                std::ptr::null(),
            )
        };
        unsafe {
            PostMessageW(hwnd, 0 /* WM_NULL */, 0, 0);
            DestroyMenu(menu);
        }
        match command {
            1 => {
                let (question, title) = if self.main_tab == MainTab::History {
                    (t.confirm_clear_history, t.history)
                } else {
                    (t.confirm_clear_favorites, t.favorites)
                };
                if self.confirm_dialog(question, title) {
                    if self.main_tab == MainTab::History {
                        if let Err(e) = self.db.history_clear() {
                            tracing::warn!(%e, "clear history failed");
                        }
                        self.sidebar_cache_dirty = true;
                        self.history.clear();
                        self.history_index = 0;
                    } else {
                        if let Err(e) = self.db.favorite_clear() {
                            tracing::warn!(%e, "clear favorites failed");
                        }
                        self.sidebar_cache_dirty = true;
                        self.refresh_favorite_indicator();
                    }
                    self.sidebar_scroll = 0;
                    self.invalidate_sidebar();
                }
            }
            2 => self.export_favorites(),
            3 => {
                self.import_favorites();
                self.sidebar_scroll = 0;
                self.refresh_favorite_indicator();
                self.invalidate_sidebar();
            }
            _ => {}
        }
    }

    /// Invalidate only the rows/tabs whose hover appearance changed. egui/iced
    /// request repaint only for widgets whose interaction state changed; a
    /// full-sidebar invalidation on every WM_MOUSEMOVE made fast cursor sweeps
    /// flash because a large GDI region was repainted per mouse event.
    fn invalidate_sidebar_hover(
        &self,
        old_row: Option<usize>,
        old_tab: Option<u8>,
        new_row: Option<usize>,
        new_tab: Option<u8>,
    ) {
        let hwnd = popup_hwnd();
        if hwnd.is_null() || !self.main_mode { return; }
        let (w, h) = popup_client_size();
        let (cw, ch) = (w as i32, h as i32);
        let mut rects = Vec::new();
        for (row, tab) in [(old_row, old_tab), (new_row, new_tab)] {
            if let Some(r) = native_ui::sidebar_hover_rect(self, cw, ch, row, tab) {
                rects.push(r);
            }
        }
        // If the index stayed at the same row while the tab changed, still
        // include both; duplicates are harmless and GetInvalidRect coalesces.
        for (l, t, r, b) in rects {
            let rect = RECT { left: l, top: t, right: r, bottom: b };
            if rect.right > rect.left && rect.bottom > rect.top {
                unsafe { InvalidateRect(hwnd, &rect, 0) };
            }
        }
    }

    fn invalidate_sidebar(&self) {
        let hwnd = popup_hwnd();
        if hwnd.is_null() || !self.main_mode { return; }
        let (w, h) = popup_client_size();
        let sw = win_shell::sidebar_width_px(self.config.main_sidebar_width, self.dpi)
            + win_shell::splitter_width_px(self.dpi);
        let rect = RECT { left: 0, top: topbar_height(self.dpi), right: sw.min(w as i32), bottom: h as i32 };
        if rect.right > rect.left && rect.bottom > rect.top {
            unsafe { InvalidateRect(hwnd, &rect, 0) };
        }
    }

    /// Rebuild the page on the UI thread from the current sections.
    fn render_current(&mut self) {
        // Nothing is visible: keep state updates only and let the next
        // MainShown/DoubleCopy render the latest snapshot. Avoids rebuilding
        // HTML and waking a just-purged renderer while hidden.
        if !self.popup_visible {
            return;
        }
        if !self.needs_web_view() {
            // Native GDI path: sidebar, empty state and not-found link render
            // without WebCore. Hide and purge the view.
            self.ensure_inline_tokens();
            self.set_web_visible(false);
            self.invalidate_all();
            return;
        }
        // Dictionary entries, online translation results (Markdown converted
        // to HTML exactly like Android's EntryActivity) and the word picker
        // need Ultralight to inline CSS/JS, run entry scripts and support
        // collapsible sections and text selection.
        self.discard_inline_edit();
        self.ensure_host();
        let set = self.dicts.read().ok().map(|g| Arc::clone(&g));
        let css = |dict_id: u32, href: &str| -> Option<String> {
            let set = set.as_ref()?;
            set.stylesheet(dict_id, href)
                .or_else(|| set.styles(dict_id).into_iter().find(|s| !s.trim().is_empty()))
        };
        let js = |dict_id: u32, href: &str| -> Option<String> {
            let set = set.as_ref()?;
            set.script(dict_id, href)
                .or_else(|| set.scripts(dict_id).into_iter().find(|s| !s.trim().is_empty()))
        };
        let providers = Providers { css: &css, js: &js };
        let dark = self.theme.is_dark();
        let mut html = if let Some(picker) = self.picker.clone() {
            self.render_picker_page(&picker, &providers)
        } else {
            let online_section = self.online_text.as_ref().map(|markdown| Section {
                dict_id: 0,
                title: self.online_engine.clone().unwrap_or_default(),
                entries: vec![markdown_body_html(markdown)],
                plain_text: false,
            });
            let (sections, show_anki_button) = if let Some(section) = online_section {
                (vec![section], false)
            } else {
                (self.current_sections.clone(), self.config.anki.enabled)
            };
            let mut html = render(&sections, &providers, RenderOptions {
                show_anki_button,
            });
            let mut classes = String::new();
            if dark { classes.push_str("edc-dark"); }
            if !classes.is_empty() {
                html = html.replacen("<html", &format!("<html class=\"{classes}\""), 1);
            }
            let style = format!("{}{}", theme_css(dark), MAIN_CSS);
            html = html.replacen("</head>", &format!("<style>{style}</style></head>"), 1);
            html
        };
        // Text selection + right-click lookup on every Ultralight result page.
        if let Some(pos) = html.rfind("</body>") {
            html.insert_str(pos, &format!("<script>{RESULT_SELECTION_SCRIPT}</script>"));
        }
        if let Some(host) = self.host.as_mut() {
            apply_view_metrics(host, &self.config, self.dpi, self.main_mode);
            self.suppress_url_echo = None;
            host.load_html_with_url(&html, PAGE_URL);
            host.set_visible(true);
            // Rasterize immediately so the first WM_PAINT presents the new
            // page instead of the previous DIB frame.
            host.update();
            host.refresh_display();
            host.render();
            if std::env::var_os("EASYDICT_UL_REPORT").is_some() {
                let (ws_mb, private_mb) = process_memory_mb();
                tracing::info!(ws_mb, private_mb, html_bytes = html.len(), "view rendered");
                log_ul_memory(host, "after render");
            }
        }
        self.web_visible = true;
        self.web_hidden_at = None;
        self.web_purged = false;
        self.force_full_paint = true;
        self.invalidate_all();
        // The HTML load and its scripts/styles complete asynchronously inside
        // Ultralight; schedule one follow-up UI pass. Tick keeps re-arming
        // while the view is loading or reporting dirty output, then stops.
        win_shell::wake_after(WEB_FRAME_INTERVAL);
    }

    /// Word-picker page modeled on `analyze.py`: 40 % left column with
    /// sentence header + token cards, right column loading the selected word's
    /// dictionary entry HTML (with dictionary CSS/JS) in `srcdoc` iframe.
    fn render_picker_page(&self, picker: &PickerState, providers: &Providers<'_>) -> String {
        let dark = self.theme.is_dark();
        let t = win_shell::strings();
        let right_inner = if picker.selected.is_some() && !picker.right_sections.is_empty() {
            let mut doc = render(&picker.right_sections, providers, RenderOptions {
                // Android EntryActivity always enables the per-dictionary "+"
                // button on entry pages; the picker's right pane is the same
                // dictionary entry view.
                show_anki_button: true,
            });
            if dark {
                doc = doc.replacen("<html", "<html class=\"edc-dark\"", 1);
            }
            let style = format!("{}{}", theme_css(dark), MAIN_CSS);
            doc = doc.replacen("</head>", &format!("<style>{style}</style></head>"), 1);
            if let Some(pos) = doc.rfind("</body>") {
                doc.insert_str(pos, &format!("<script>{PICKER_FRAME_SCRIPT}</script>"));
            }
            format!("<iframe class=\"sudachi-frame\" srcdoc=\"{}\"></iframe>", escape_html(&doc))
        } else {
            let text = if picker.selected.is_some() {
                fill(t.picker_not_found, picker.right_word.as_deref().unwrap_or(""))
            } else {
                t.picker_placeholder.to_string()
            };
            format!("<div class=\"sudachi-placeholder\">{}</div>", escape_html(&text))
        };
        let mut cards = String::new();
        for (index, item) in picker.picks.iter().enumerate() {
            let active = if picker.selected == Some(index) { " active" } else { "" };
            cards.push_str(&format!(
                "<div class=\"sudachi-card{}\" data-index=\"{}\"><div class=\"sudachi-word\"><b>{}</b> &rarr; <a href=\"app://picker_lookup?i={}\">{}</a></div>",
                active, index, escape_html(&item.surface), index, escape_html(&item.word),
            ));
            if !item.reading.is_empty() {
                cards.push_str(&format!("<div class=\"sudachi-reading\">{}</div>", escape_html(&item.reading)));
            }
            if !item.pos.is_empty() {
                cards.push_str(&format!("<div class=\"sudachi-pos\">{}</div>", escape_html(&item.pos)));
            }
            cards.push_str("</div>");
        }
        let style = format!("{}{}{}", theme_css(dark), MAIN_CSS, PICKER_CSS);
        let mut out = String::new();
        out.push_str("<!doctype html><html");
        if dark { out.push_str(" class=\"edc-dark\""); }
        out.push_str("><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><style>");
        out.push_str(&style);
        out.push_str("</style></head><body><div class=\"sudachi-container\" data-scroll-key=\"");
        out.push_str(&enc_path(&picker.sentence));
        out.push_str("\"><div class=\"sudachi-left\"><div class=\"sudachi-header\"><div class=\"sudachi-title\">");
        out.push_str(&escape_html(&picker.sentence));
        out.push_str("</div></div><div class=\"sudachi-scroll\">");
        out.push_str(&cards);
        out.push_str("</div></div><div class=\"sudachi-right\">");
        out.push_str(&right_inner);
        out.push_str("</div></div><script>");
        out.push_str(PICKER_PAGE_SCRIPT);
        out.push_str("</script></body></html>");
        out
    }

    /// Empty-state text plus the clickable "translate online" link, mirroring
    /// EntryActivity.showNotFound / startOnlineTranslate / its failure path.
    fn online_state_html(&self) -> String {
        let t = win_shell::strings();
        let word = self.current_word.clone();
        let link = || {
            format!(
                "<p><a href=\"app://translate\">{}</a></p>",
                escape_html(&fill(t.online_translate_link, &word))
            )
        };
        let mut out = String::from("<div class=\"edc-section\"><div class=\"edc-body\">");
        match &self.online_phase {
            OnlinePhase::Loading => {
                out.push_str(&format!("<p>{}</p>", escape_html(t.loading)));
            }
            OnlinePhase::Idle => {
                // EntryActivity.showNotFound: when an online engine exists the
                // empty state is ONLY the clickable "translate online" link;
                // the plain "not found" text is used only when there is no
                // enabled engine.
                if self.has_online_engine {
                    out.push_str(&link());
                } else {
                    out.push_str(&format!(
                        "<p>{}</p>",
                        escape_html(&fill(t.online_not_found, &word))
                    ));
                }
            }
            OnlinePhase::Translating => {
                out.push_str(&format!("<p>{}</p>", escape_html(&fill(t.online_translating, &word))));
            }
            OnlinePhase::Failed(error) => {
                out.push_str(&format!("<p>{}</p>", escape_html(&fill(t.online_failed, error))));
                if self.has_online_engine { out.push_str(&link()); }
            }
        }
        out.push_str("</div></div>");
        out
    }

    fn sidebar_html(&self) -> String {
        let t = win_shell::strings();
        let history_active = self.main_tab == MainTab::History;
        let mut out = String::from("<aside class=\"edc-sidebar\">");
        out.push_str(&format!(
            "<div class=\"edc-side-tabs\"><a class=\"edc-side-tab{}\" href=\"app://main?tab=history\">{}</a><a class=\"edc-side-tab{}\" href=\"app://main?tab=favorites\">{}</a></div>",
            if history_active { " active" } else { "" }, escape_html(t.history),
            if history_active { "" } else { " active" }, escape_html(t.favorites),
        ));
        out.push_str("<div class=\"edc-side-actions\">");
        if history_active {
            let confirm = js_escape(t.confirm_clear_history);
            out.push_str(&format!(
                "<a href=\"app://main?clear_history\" onclick=\"return confirm('{}')\">{}</a>",
                confirm, escape_html(t.sidebar_clear)
            ));
        } else {
            let confirm = js_escape(t.confirm_clear_favorites);
            out.push_str(&format!(
                "<a href=\"app://main?export_favorites\">{}</a><a href=\"app://main?import_favorites\">{}</a><a href=\"app://main?clear_favorites\" onclick=\"return confirm('{}')\">{}</a>",
                escape_html(t.sidebar_export), escape_html(t.sidebar_import), confirm, escape_html(t.sidebar_clear)
            ));
        }
        out.push_str("</div><div class=\"edc-side-list\">");
        if history_active {
            for entry in self.db.history_entries(300).unwrap_or_default() {
                let word = enc_path(&entry.word);
                out.push_str(&format!(
                    "<div class=\"edc-side-item\"><a class=\"edc-side-word\" href=\"app://main?word={}\">{}</a><a class=\"edc-side-del\" title=\"{}\" href=\"app://main?del_history={}\">×</a></div>",
                    word, escape_html(&entry.word), escape_html(t.sidebar_delete), word
                ));
            }
        } else {
            for entry in self.db.favorite_entries(500).unwrap_or_default() {
                let word = enc_path(&entry.word);
                let meta = if entry.count > 0 { format!("<span class=\"edc-side-meta\">{}</span>", entry.count) } else { String::new() };
                out.push_str(&format!(
                    "<div class=\"edc-side-item\"><a class=\"edc-side-word\" href=\"app://main?word={}\">{}</a>{}<a class=\"edc-side-del\" title=\"{}\" href=\"app://main?del_favorite={}\">×</a></div>",
                    word, escape_html(&entry.word), meta, escape_html(t.sidebar_delete), word
                ));
            }
        }
        out.push_str("</div></aside>");
        out
    }

    fn poll_results(&mut self) {
        while let Ok(result) = self.result_rx.try_recv() {
            if result.id != self.latest_id { continue; }
            // The window was hidden while the lookup was in flight: drop the
            // result instead of keeping dictionary HTML in background memory.
            if !self.popup_visible { continue; }
            self.result_released = false;
            self.current_sections = result.sections;
            self.current_word = result.word.clone();
            self.online_text = None;
            self.online_engine = None;
            self.online_phase = OnlinePhase::Idle;
            self.native_scroll = 0;
            self.native_link_rect = None;
            self.native_scissors_rect = None;
            if !result.word.is_empty() {
                set_search_text_force(&result.word);
            }
            self.refresh_favorite_indicator();
            if self.picker.is_none() { self.render_current(); }
            if result.replay { continue; }
            if let Some(context) = self.pending_anki_context.take() {
                if !self.current_sections.is_empty() {
                    self.add_anki_note_with_context(None, &context);
                }
            }
            // Android shows a clickable "translate online" link on
            // not-found; it does not fire a network request until the user
            // selects it. Only a successful lookup auto-pronounces.
            if !self.current_sections.is_empty() {
                if let Some(dict_title) = self.current_sections.first().map(|s| s.title.as_str()) {
                    self.speak_async(result.word.clone(), Some(dict_title.to_string()), true);
                }
            }
        }
    }

    fn poll_translation(&mut self) {
        while let Ok(result) = self.translate_rx.try_recv() {
            if result.id != self.latest_id { continue; }
            if !self.popup_visible { continue; }
            self.result_released = false;
            self.native_scroll = 0;
            match (result.text, result.error) {
                (Some(text), _) => {
                    self.online_text = Some(text);
                    self.online_engine = result.engine;
                    self.online_phase = OnlinePhase::Idle;
                }
                (None, Some(error)) => {
                    self.online_engine = None;
                    self.online_phase = OnlinePhase::Failed(error);
                }
                _ => {}
            }
            self.render_current();
        }
    }

    /// Dictionary audio paths delivered by the native `easydict.playSound` JS API.
    fn poll_sounds(&mut self) {
        while let Ok(path) = self.sound_rx.try_recv() {
            let key = entry_render::decode_path(&path);
            if let Ok(set) = self.dicts.read() {
                if let Ok(Some(bytes)) = set.resource(&key) {
                    self.pronouncer.play_mdd(&bytes);
                } else {
                    tracing::warn!(%key, "dictionary audio not found");
                }
            }
        }
    }

    /// Text selected in the entry page when the native context menu was
    /// requested via `easydict.showContextMenu`: open Copy / Look up menu and
    /// act on the chosen item.
    fn poll_selections(&mut self) {
        let mut latest = None;
        while let Ok(text) = self.selection_rx.try_recv() {
            latest = Some(text);
        }
        if let Some(text) = latest {
            match win_shell::show_text_context_menu(popup_hwnd(), &text) {
                Some(win_shell::TextMenuAction::Copy) => {
                    win_shell::clipboard_write_text(&text);
                }
                Some(win_shell::TextMenuAction::Lookup) => {
                    let clean = entry_render::sanitize_selection(&text);
                    if !clean.is_empty() { self.submit(clean); }
                }
                None => {}
            }
        }
    }

    fn poll_urls(&mut self) {
        while let Ok(url) = self.url_rx.try_recv() {
            // Ignore the stale URL that ulViewLoadHTML re-reports from the
            // previous click instead of treating it as a new navigation.
            if let Some((echo, until)) = &self.suppress_url_echo {
                if Instant::now() >= *until {
                    self.suppress_url_echo = None;
                } else if url == *echo {
                    self.suppress_url_echo = None;
                    self.last_url = url;
                    self.last_url_at = Instant::now();
                    continue;
                }
            }
            // OnChangeURL and BeginLoading can both report the same link.
            if url == self.last_url && self.last_url_at.elapsed() < Duration::from_millis(300) {
                continue;
            }
            self.last_url = url.clone();
            self.last_url_at = Instant::now();
            self.doc_url = url.clone();
            let lower = url.to_ascii_lowercase();
            if lower.starts_with("entry://") {
                {
                    // Android EntryActivity.handleUrl: strip the `#fragment`
                    // and percent-decode before looking the word up. Hash-only
                    // links (`entry://#anchor`) target the current page and
                    // must not start a lookup.
                    let raw = &url[8..];
                    let before_fragment = raw.split('#').next().unwrap_or("");
                    let word = entry_render::decode_path(before_fragment).trim().to_string();
                    if !word.is_empty() {
                        self.submit(word);
                    }
                }
            } else if lower.starts_with("http://") || lower.starts_with("https://") {
                let file = to_wide(&url);
                let open = to_wide("open");
                unsafe {
                    ShellExecuteW(host_hwnd(), open.as_ptr(), file.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL);
                }
            } else if lower.starts_with("app://anki") {
                let index = url.split("dict=").nth(1)
                    .and_then(|s| s.split(['&', '#']).next())
                    .and_then(|s| s.parse::<usize>().ok());
                self.add_anki_note(index);
            } else if lower.starts_with("app://main") {
                self.handle_main_link(&url);
            } else if lower.starts_with("app://picker_lookup?") {
                if let Some(index) = url_param(&url, "i").and_then(|s| s.parse::<usize>().ok()) {
                    self.select_picker_item(index);
                }
            } else if lower.starts_with("app://picker_open") {
                self.start_word_picker();
            } else if lower.starts_with("app://pick?") {
                if let Some(word) = url_param(&url, "word") {
                    if let Some(p) = self.picker.take() {
                        self.pending_anki_context = Some(p.sentence);
                    }
                    self.submit(word);
                }
            } else if lower.starts_with("app://picker_close") {
                self.picker = None;
                self.render_current();
            } else if lower.starts_with("app://translate") {
                let id = self.latest_id;
                let text = self.current_word.clone();
                if !text.is_empty() && self.online_phase != OnlinePhase::Translating {
                    self.online_text = None;
                    self.online_engine = None;
                    self.online_phase = OnlinePhase::Translating;
                    self.render_current();
                    self.send_translate(id, text);
                }
            }
        }
    }

    fn start_word_picker(&mut self) {
        let text = self.current_word.trim().to_string();
        if text.is_empty() { return; }
        self.next_pick_id += 1;
        self.latest_pick_id = self.next_pick_id;
        let _ = self.query_tx.send(QueryRequest::SentencePicks {
            id: self.latest_pick_id, text, inline: false,
        });
    }

    fn reset_inline_tokens(&mut self) {
        self.next_inline_id += 1;
        self.latest_inline_id = self.next_inline_id;
        self.inline_token_word = None;
        self.inline_tokens.clear();
        self.inline_token_loading = false;
        self.inline_token_need_sudachi = false;
        self.native_token_hover = None;
        self.native_token_rects.clear();
    }

    /// Request tokenization for the native empty-result page as soon as that
    /// page is shown; the result is rendered inline instead of opening the
    /// full word-picker page.
    fn ensure_inline_tokens(&mut self) {
        let word = self.current_word.trim().to_string();
        if word.is_empty()
            || !self.has_online_engine
            || !self.current_sections.is_empty()
            || self.online_text.is_some()
            || !matches!(self.online_phase, OnlinePhase::Idle | OnlinePhase::Failed(_))
        {
            return;
        }
        if self.inline_token_word.as_deref() == Some(word.as_str()) {
            return;
        }
        self.next_inline_id += 1;
        self.latest_inline_id = self.next_inline_id;
        self.inline_token_word = Some(word.clone());
        self.inline_tokens.clear();
        self.inline_token_loading = true;
        self.inline_token_need_sudachi = false;
        self.native_token_hover = None;
        self.native_token_rects.clear();
        let _ = self.query_tx.send(QueryRequest::SentencePicks {
            id: self.latest_inline_id, text: word, inline: true,
        });
    }

    fn lookup_inline_token(&mut self, index: usize) {
        let Some(item) = self.inline_tokens.get(index) else { return; };
        let word = if item.word.trim().is_empty() {
            item.surface.clone()
        } else {
            item.word.clone()
        };
        if word.trim().is_empty() { return; }
        self.submit(word);
    }

    fn handle_main_link(&mut self, url: &str) {
        if let Some(word) = url_param(url, "word") {
            self.picker = None;
            self.submit(word);
            return;
        }
        if let Some(word) = url_param(url, "del_history") {
            let _ = self.db.history_delete(&word);
            self.render_current();
            return;
        }
        if let Some(word) = url_param(url, "del_favorite") {
            let _ = self.db.favorite_remove(&word);
            self.sidebar_cache_dirty = true;
            self.refresh_favorite_indicator();
            self.render_current();
            return;
        }
        if url.contains("clear_history") {
            let _ = self.db.history_clear();
            self.render_current();
            return;
        }
        if url.contains("clear_favorites") {
            let _ = self.db.favorite_clear();
            self.sidebar_cache_dirty = true;
            self.refresh_favorite_indicator();
            self.render_current();
            return;
        }
        if url.contains("export_favorites") {
            self.export_favorites();
            return;
        }
        if url.contains("import_favorites") {
            self.import_favorites();
            return;
        }
        if let Some(tab) = url_param(url, "tab") {
            self.main_tab = if tab == "favorites" { MainTab::Favorites } else { MainTab::History };
            self.render_current();
        }
    }

    fn export_favorites(&self) {
        let t = win_shell::strings();
        let Some(path) = pick_save_path(popup_hwnd(), "easydict-favorites.json") else { return; };
        let entries = self.db.favorite_entries(500).unwrap_or_default();
        let data: Vec<serde_json::Value> = entries.iter().map(|e| {
            serde_json::json!({ "word": e.word, "time": e.time })
        }).collect();
        let message = match serde_json::to_string_pretty(&data)
            .ok().and_then(|json| std::fs::write(&path, json).ok())
        {
            Some(()) => t.favorites_exported,
            None => t.favorites_export_failed,
        };
        win_shell::show_message(popup_hwnd(), message, t.favorites, message != t.favorites_exported);
    }

    fn import_favorites(&mut self) {
        let t = win_shell::strings();
        let Some(path) = pick_open_path(popup_hwnd()) else { return; };
        let imported = (|| -> Result<usize, String> {
            let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
            let value: serde_json::Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
            let array = value.as_array().ok_or_else(|| "not an array".to_string())?;
            let mut count = 0;
            let now = now_millis();
            for item in array {
                let (word, time) = match item {
                    serde_json::Value::String(s) => (s.trim().to_string(), now),
                    serde_json::Value::Object(obj) => {
                        let word = obj.get("word").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
                        let time = obj.get("time").and_then(|v| v.as_i64()).unwrap_or(now);
                        (word, time)
                    }
                    _ => continue,
                };
                if word.is_empty() { continue; }
                self.db.favorite_add_at(&word, time).map_err(|e| e.to_string())?;
                count += 1;
            }
            Ok(count)
        })();
        match imported {
            Ok(_) => {
                self.sidebar_cache_dirty = true;
                self.refresh_favorite_indicator();
                self.render_current();
                win_shell::show_message(popup_hwnd(), t.favorites_imported, t.favorites, false);
            }
            Err(e) => {
                tracing::warn!(%e, "import favorites failed");
                win_shell::show_message(popup_hwnd(), t.favorites_import_failed, t.favorites, true);
            }
        }
    }

    /// Pronunciation and Anki media upload must never block the UI thread.
    fn speak_async(&self, word: String, title: Option<String>, auto: bool) {
        let pronouncer = Arc::clone(&self.pronouncer);
        let notifications = Arc::clone(&self.notifications);
        std::thread::spawn(move || {
            let outcome = if auto {
                pronouncer.auto_speak(&word, title.as_deref())
            } else {
                pronouncer.speak_text(&word, title.as_deref())
            };
            tracing::debug!(?outcome, "pronounce finished");
            if outcome == extras::tts::SpeakOutcome::Failed {
                let t = win_shell::strings();
                if let Ok(mut q) = notifications.lock() {
                    q.push((t.tts_failed.to_string(), t.topbar_pronounce.to_string(), true));
                }
                win_shell::wake();
            }
        });
    }

    /// Android's `AnkiBridge.edAnki(index)` + `openAnkiPreview`: build the
    /// card fields for the chosen dictionary (or all dictionaries), show the
    /// editable Word/Phonetic preview, then add the confirmed note.
    fn add_anki_note(&mut self, section_index: Option<usize>) {
        if let Some(picker) = self.picker.as_ref() {
            // Android EntryActivity.lookupWordForCard / openAnkiPreview:
            // word = picked token, context = original sentence, highlight =
            // the surface form that appeared in that sentence.
            let word = picker.right_word.clone().unwrap_or_default();
            if word.is_empty() || picker.right_sections.is_empty() { return; }
            let highlight = picker.selected
                .and_then(|i| picker.picks.get(i))
                .map(|p| p.surface.clone())
                .unwrap_or_else(|| word.clone());
            let context = picker.sentence.clone();
            let sections = picker.right_sections.clone();
            self.add_anki_note_from(&sections, section_index, &word, &context, &highlight);
        } else {
            let word = self.current_word.clone();
            let sections = self.current_sections.clone();
            self.add_anki_note_from(&sections, section_index, &word, "", &word);
        }
    }

    fn add_anki_note_with_context(&mut self, section_index: Option<usize>, context: &str) {
        let word = self.current_word.clone();
        let sections = self.current_sections.clone();
        self.add_anki_note_from(&sections, section_index, &word, context, &word);
    }

    fn add_anki_note_from(
        &mut self,
        sections: &[Section],
        section_index: Option<usize>,
        word: &str,
        context: &str,
        highlight_word: &str,
    ) {
        let chosen: Vec<&Section> = match section_index.and_then(|i| sections.get(i)) {
            Some(section) => vec![section],
            None => sections.iter().collect(),
        };
        if chosen.is_empty() { return; }
        let groups: Vec<extras::anki::EntryGroup> = chosen.iter().map(|s| {
            extras::anki::EntryGroup {
                dict_title: s.title.clone(), dict_id: s.dict_id.to_string(), entries: s.entries.clone(),
            }
        }).collect();
        let display_word = word.to_string();
        let set = self.dicts.read().ok().map(|g| Arc::clone(&g));
        let style_provider = move |dict_id: &str, href: &str| -> Option<String> {
            let set = set.as_ref()?;
            set.stylesheet(dict_id.parse().unwrap_or(0), href)
        };
        let mut fields = extras::anki::build_multi(
            &display_word, &groups, context, highlight_word, Some(&style_provider),
        );
        // Android opens the Anki settings page when AnkiDroid is not ready.
        if !self.config.anki.enabled {
            self.open_settings();
            return;
        }
        let word = display_word.clone();
        let phonetic = fields.get("Phonetic").cloned().unwrap_or_default();
        let dict_title = chosen.first().map(|s| s.title.clone()).unwrap_or_default();
        let preview = match win_shell::show_anki_preview(popup_hwnd(), &word, &phonetic) {
            Ok(Some(p)) => p,
            Ok(None) => return,
            Err(e) => { tracing::warn!(%e, "Anki preview failed"); return; }
        };
        fields.insert("Word".to_string(), preview.word.clone());
        fields.insert("Phonetic".to_string(), preview.phonetic);
        let preview_word = preview.word.clone();
        let client = self.anki_client.clone();
        let pronouncer = Arc::clone(&self.pronouncer);
        let deck = self.config.anki.deck.clone();
        let model = self.config.anki.model.clone();
        let tags = self.config.anki.tags.clone();
        let style = anki_style(&self.config.anki);
        let notifications = Arc::clone(&self.notifications);
        std::thread::spawn(move || {
            // Android AnkiAudio: media filename is SHA-256(word, dictTitle, tag).
            let audio = pronouncer.synthesize_for_anki(&preview_word, Some(&dict_title));
            let owned = audio.map(|a| {
                let name = format!(
                    "{}.{}",
                    anki_audio_hash(&preview_word, &a.tag),
                    a.extension
                );
                (name, a.bytes)
            });
            let attachment = owned.as_ref().map(|(n, b)| (n.as_str(), b.as_slice()));
            let (message, error) = match client.add_easydict_note(&deck, &model, fields, &tags, attachment, &style) {
                Ok(id) => {
                    tracing::info!(id, "Anki note added");
                    (win_shell::strings().anki_added, false)
                }
                Err(e) => {
                    tracing::warn!(%e, "Anki note failed");
                    (win_shell::strings().anki_add_failed, true)
                }
            };
            if let Ok(mut q) = notifications.lock() {
                q.push((message.to_string(), win_shell::strings().anki_add_title.to_string(), error));
            }
            win_shell::wake();
        });
    }

    fn rebuild_dicts(&mut self, reuse: bool) {
        let docs = match self.db.list() { Ok(d) => d, Err(e) => { tracing::warn!(%e, "list dictionaries failed"); return; } };
        let previous = if reuse {
            self.dicts.read().ok().map(|g| Arc::clone(&*g))
        } else {
            None
        };
        let opened = match previous {
            Some(prev) => dict_core::reopen_docs(&prev, &docs),
            None => dict_core::open_docs(&docs),
        };
        match opened {
            Ok(set) => {
                let set = Arc::new(set);
                self.titles = set.titles();
                if let Ok(mut guard) = self.dicts.write() { *guard = Arc::clone(&set); }
                let _ = self.query_tx.send(QueryRequest::Rebuild { set, titles: self.titles.clone() });
                // The Ultralight resource backing holds Arc<self.dicts>, so it
                // already sees the replaced snapshot. Do not grab its global
                // write lock from the UI thread during settings callbacks.
            }
            Err(e) => tracing::warn!(%e, "open dictionaries failed"),
        }
    }

    /// Like `rebuild_dicts`, but after import/remove only the added, removed
    /// or companion-affected dictionaries are reopened; all other opened MDX
    /// instances are reused from the previous snapshot.
    fn refresh_dicts(&mut self, invalidated: &std::collections::HashSet<i64>) {
        let docs = match self.db.list() { Ok(d) => d, Err(e) => { tracing::warn!(%e, "list dictionaries failed"); return; } };
        let previous = self.dicts.read().ok().map(|g| Arc::clone(&*g));
        let opened = match previous {
            Some(prev) => dict_core::refresh_docs(&prev, &docs, invalidated),
            None => dict_core::open_docs(&docs),
        };
        match opened {
            Ok(set) => {
                let set = Arc::new(set);
                self.titles = set.titles();
                if let Ok(mut guard) = self.dicts.write() { *guard = Arc::clone(&set); }
                let _ = self.query_tx.send(QueryRequest::Rebuild { set, titles: self.titles.clone() });
            }
            Err(e) => tracing::warn!(%e, "refresh dictionaries failed"),
        }
    }

    fn trigger_ocr(&mut self) {
        let t = win_shell::strings();
        if !ocr::is_installed(&storage::ocr_dir()) {
            win_shell::show_message(popup_hwnd(), t.ocr_need_download, t.ocr_settings, false);
            return;
        }
        let Some(image) = win_shell::capture_region(popup_hwnd()) else {
            return;
        };
        self.next_ocr_id += 1;
        let id = self.next_ocr_id;
        self.latest_ocr_id = id;
        let dpi_scale = win_shell::window_dpi_scale(popup_hwnd());
        tracing::info!(width = image.width, height = image.height, dpi_scale, "ocr capture");
        let _ = self.ocr_req_tx.send(OcrRequest::Recognize {
            id, rgb: image.rgb, width: image.width, height: image.height, dpi_scale,
        });
    }

    fn poll_ocr(&mut self) {
        let t = win_shell::strings();
        while let Ok(result) = self.ocr_res_rx.try_recv() {
            if result.id != self.latest_ocr_id {
                continue;
            }
            match result.outcome {
                Ok(text) => {
                    let text = text.trim().to_string();
                    if text.is_empty() {
                        win_shell::show_message(popup_hwnd(), t.ocr_no_text, t.ocr_settings, false);
                    } else {
                        win_shell::show_main();
                        self.submit(text);
                    }
                }
                Err(error) => {
                    let message = t.ocr_failed.replace("{}", &error);
                    win_shell::show_message(popup_hwnd(), &message, t.ocr_settings, true);
                }
            }
        }
    }

    fn open_settings(&mut self) {
        self.discard_inline_edit();
        let online_engines: Vec<win_shell::OnlineEngineValue> =
            self.online_engines.iter().map(online_to_value).collect();
        let online_templates = vec![
            online_to_value(&extras::online::Engine::index(&self.locale)),
            online_to_value(&extras::online::Engine::deepseek(&self.locale)),
        ];
        let local_voices: Vec<win_shell::LocalVoiceOption> = self.local_voices
            .lock().map(|g| g.clone()).unwrap_or_default();
        let language_catalog: Vec<String> =
            extras::tts::LANGUAGES.iter().map(|o| o.tag.to_string()).collect();
        let values = {
            let config = &self.config;
            let tts = &config.tts;
            let anki = &config.anki;
            SettingsValues {
                double_click_window_ms: config.double_click_window_ms,
                zoom_percent: config.zoom_percent,
                autostart: config.autostart,
                renderer_idle_timeout_seconds: config.renderer_idle_timeout_seconds,
                warm_up_renderer: config.warm_up_renderer,
                theme_mode: config.theme_mode.clone(),
                quick_hotkey: config.quick_hotkey.clone(),
                main_hotkey: config.main_hotkey.clone(),
                ocr_hotkey: config.ocr_hotkey.clone(),
                proxy: config.online.proxy.clone(),
                anki_endpoint: anki.endpoint.clone(),
                anki_deck: anki.deck.clone(),
                anki_model: anki.model.clone(),
                anki_tags: anki.tags.clone(),
                anki_show_phonetic_on_front: anki.show_phonetic_on_front,
                anki_show_sentence_on_front: anki.show_sentence_on_front,
                anki_speak_on_front: anki.speak_on_front,
                anki_font_size: anki.font_size.clone(),
                anki_enabled: anki.enabled,
                volume_percent: (tts.volume * 100.0).round() as u32,
                auto_pronounce: tts.auto_pronounce,
                tts_engine_order: tts.engine_order.clone(),
                tts_enabled_engines: tts.enabled_engines.clone(),
                tts_selected_engine: tts.selected_engine.clone(),
                tts_local_engine: tts.local_engine.clone(),
                tts_local_engine_label: tts.local_engine_label.clone(),
                tts_baidu_api_key: tts.baidu_api_key.clone(),
                tts_baidu_secret_key: tts.baidu_secret_key.clone(),
                tts_baidu_per: tts.baidu_per,
                tts_languages: tts.languages.clone(),
                tts_rate: tts.rate.clone(),
                tts_pitch: tts.pitch.clone(),
                local_voices,
                language_catalog,
                online_engines,
                online_templates,
            }
        };
        // Android's DictionaryManager.list() filters out resources,
        // stylesheets and scripts: one row in the manager is one MDX, with
        // its .mdd/.css/.js companions attached by base name.
        let rows = dictionary_rows(&self.db.list().unwrap_or_default());
        let preview_volume = self.config.tts.volume;
        let preview_proxy = self.config.online.proxy.clone();
        let preview = Box::new(move |req: win_shell::PreviewRequest| {
            use extras::tts::{BaiduCredentials, Engine, Pronouncer, TtsSettings};
            let engine = Engine::from_key(&req.engine).unwrap_or(Engine::Local);
            let mut settings = TtsSettings::default();
            settings.auto_pronounce = false;
            settings.volume = preview_volume;
            settings.proxy = if preview_proxy.is_empty() { None } else { Some(preview_proxy.clone()) };
            settings.cache_root = storage::data_dir();
            settings.local_engine = req.local_engine.clone();
            settings.baidu = BaiduCredentials {
                api_key: req.baidu_api_key.clone(),
                secret_key: req.baidu_secret_key.clone(),
                per: req.baidu_per,
                ..Default::default()
            };
            settings.engine_order = vec![engine];
            settings.enabled_engines = vec![engine];
            settings.languages.insert(engine, vec![req.tag.clone()]);
            let key = format!("{}:{}", req.engine, req.tag);
            settings.rate.insert(key.clone(), req.rate);
            settings.pitch.insert(key, req.pitch);
            let tag = req.tag.clone();
            let sample = extras::tts::sample(&tag).to_string();
            // Build the pronouncer on the worker thread: a preview may hit
            // the network (Microsoft/Baidu) or spawn PowerShell (local).
            std::thread::spawn(move || {
                let pronouncer = Pronouncer::new(settings);
                let outcome = pronouncer.speak_tag(&sample, &tag, engine);
                tracing::debug!(?outcome, "tts preview");
            });
        });
        let jp_query_tx = self.query_tx.clone();
        let jp_proxy = self.config.sudachi_proxy.clone();
        let japanese = Box::new(move |parent: *mut c_void| {
            let snapshot = japanese_snapshot();
            let query_tx = jp_query_tx.clone();
            let proxy = jp_proxy.clone();
            let runner = Arc::new(move |job: win_shell::JapaneseJob,
                                        tx: std::sync::mpsc::Sender<win_shell::JapaneseEvent>| {
                spawn_japanese_job(job, tx, proxy.clone(), query_tx.clone());
            });
            if let Err(e) = win_shell::show_japanese_settings(parent, snapshot, runner) {
                tracing::warn!(%e, "japanese settings window failed");
            }
        });
        let ocr_proxy = self.config.sudachi_proxy.clone();
        let ocr = Box::new(move |parent: *mut c_void| {
            let snapshot = win_shell::OcrSnapshot { installed: ocr::is_installed(&storage::ocr_dir()) };
            let proxy = ocr_proxy.clone();
            let runner = Arc::new(move |job: win_shell::OcrJob,
                                        tx: std::sync::mpsc::Sender<win_shell::OcrEvent>| {
                spawn_ocr_job(job, tx, proxy.clone());
            });
            if let Err(e) = win_shell::show_ocr_settings(parent, snapshot, runner) {
                tracing::warn!(%e, "OCR settings window failed");
            }
        });
        // Publish settings changes as messages; the main event tick applies
        // them outside the settings window procedure (iced-style update loop).
        let queue = Arc::clone(&self.settings_queue);
        let notify = Box::new(move |res: win_shell::SettingsResult| {
            if let Ok(mut pending) = queue.lock() {
                pending.push(res);
            }
            win_shell::wake();
        });
        if let Err(e) = show_settings(popup_hwnd(), values, rows, Some(preview), Some(japanese), Some(ocr), Some(notify)) {
            tracing::warn!(%e, "settings window failed");
        }
    }

    fn apply_settings_result(&mut self, result: win_shell::SettingsResult) {
        if !result.saved { return; }
        let had_ops = !result.operations.is_empty();
        let v = result.values;
        let old_config = self.config.clone();
        let old_autostart = self.config.autostart;
        let old_theme = self.config.theme_mode.clone();
        {
            let c = &mut self.config;
            c.double_click_window_ms = v.double_click_window_ms;
            c.zoom_percent = v.zoom_percent;
            c.autostart = v.autostart;
            c.renderer_idle_timeout_seconds = v.renderer_idle_timeout_seconds;
            c.warm_up_renderer = v.warm_up_renderer;
            c.theme_mode = v.theme_mode.clone();
            c.quick_hotkey = v.quick_hotkey.clone();
            c.main_hotkey = v.main_hotkey.clone();
            c.ocr_hotkey = v.ocr_hotkey.clone();
            c.online.proxy = v.proxy.clone();
            c.tts.volume = v.volume_percent as f32 / 100.0;
            c.tts.auto_pronounce = v.auto_pronounce;
            c.tts.engine_order = v.tts_engine_order.clone();
            c.tts.enabled_engines = v.tts_enabled_engines.clone();
            c.tts.selected_engine = v.tts_selected_engine.clone();
            c.tts.local_engine = v.tts_local_engine.clone();
            c.tts.local_engine_label = v.tts_local_engine_label.clone();
            c.tts.baidu_api_key = v.tts_baidu_api_key.clone();
            c.tts.baidu_secret_key = v.tts_baidu_secret_key.clone();
            c.tts.baidu_per = v.tts_baidu_per;
            c.tts.languages = v.tts_languages.clone();
            c.tts.rate = v.tts_rate.clone();
            c.tts.pitch = v.tts_pitch.clone();
            c.anki.endpoint = v.anki_endpoint.clone();
            c.anki.deck = v.anki_deck.clone();
            c.anki.model = v.anki_model.clone();
            c.anki.tags = v.anki_tags.clone();
            c.anki.show_phonetic_on_front = v.anki_show_phonetic_on_front;
            c.anki.show_sentence_on_front = v.anki_show_sentence_on_front;
            c.anki.speak_on_front = v.anki_speak_on_front;
            c.anki.font_size = v.anki_font_size.clone();
            c.anki.enabled = v.anki_enabled;
        }
        if self.config != old_config {
            if let Err(e) = self.config.save(&storage::config_path()) { tracing::warn!(%e, "save config failed"); }
        }
        if old_config.double_click_window_ms != self.config.double_click_window_ms {
            win_shell::set_double_click_window_ms(self.config.double_click_window_ms);
        }
        if old_autostart != self.config.autostart {
            if let Err(e) = win_shell::sync_autostart(self.config.autostart) {
                tracing::warn!(%e, enabled = self.config.autostart, "sync autostart registry failed");
            }
        }
        if old_config.quick_hotkey != self.config.quick_hotkey
            || old_config.main_hotkey != self.config.main_hotkey
            || old_config.ocr_hotkey != self.config.ocr_hotkey
        {
            set_hotkeys(&self.config.quick_hotkey, &self.config.main_hotkey, &self.config.ocr_hotkey);
        }
        if old_config.warm_up_renderer != self.config.warm_up_renderer
            || old_config.renderer_idle_timeout_seconds != self.config.renderer_idle_timeout_seconds
        {
            if self.config.warm_up_renderer {
                self.tray_view_destroy_deadline = None;
                self.web_hidden_at = None;
                self.web_purged = false;
            } else if self.closed_to_tray && !self.popup_visible {
                let delay = self.renderer_idle_timeout();
                self.tray_view_destroy_deadline = Some(Instant::now() + delay);
                win_shell::wake_after(delay);
                self.web_hidden_at = Some(Instant::now());
                self.web_purged = false;
            }
        }
        let new_theme = Theme::from_mode(&self.config.theme_mode);
        if new_theme != self.theme || old_theme != self.config.theme_mode {
            self.theme = new_theme;
            win_shell::post_theme(self.theme);
        }
        let mut online_changed = false;
        // Persist the online engine list only when its section actually changed.
        let engines: Vec<extras::online::Engine> = v.online_engines.iter().map(online_from_value).collect();
        if engines != self.online_engines {
            if let Ok(mut store) = extras::online::EngineStore::open(
                storage::data_dir().join("online_engines.json"), &self.locale,
            ) {
                if let Err(e) = store.replace_all(engines.clone()) {
                    tracing::warn!(%e, "save online engines failed");
                }
                let has_engine = engines.iter().any(|e| e.enabled);
                if has_engine != self.has_online_engine {
                    self.has_online_engine = has_engine;
                    online_changed = true;
                }
                self.online_engines = engines;
            }
        }
        let anki_endpoint_changed = old_config.anki.endpoint != self.config.anki.endpoint;
        let anki_style_changed = old_config.anki.model != self.config.anki.model
            || old_config.anki.show_phonetic_on_front != self.config.anki.show_phonetic_on_front
            || old_config.anki.show_sentence_on_front != self.config.anki.show_sentence_on_front
            || old_config.anki.speak_on_front != self.config.anki.speak_on_front
            || old_config.anki.font_size != self.config.anki.font_size
            || (!old_config.anki.enabled && self.config.anki.enabled);
        if anki_endpoint_changed || anki_style_changed {
            if anki_endpoint_changed {
                self.anki_client = extras::anki::Client::new(&self.config.anki.endpoint, None);
            }
            if self.config.anki.enabled && anki_style_changed {
                let client = self.anki_client.clone();
                let model = self.config.anki.model.clone();
                let style = anki_style(&self.config.anki);
                std::thread::spawn(move || {
                    if let Err(e) = client.ensure_model_with_style(&model, &style) {
                        tracing::warn!(%e, "sync Anki card style failed");
                    }
                });
            }
        }
        if old_config.tts != self.config.tts {
            self.pronouncer = Arc::new(build_pronouncer(&self.config));
        }
        let mut temp_ids: std::collections::HashMap<i64, i64> = std::mem::take(&mut self.dict_temp_ids);
        let mut import_failed = 0usize;
        let mut import_ok = 0usize;
        let before_docs = if had_ops { self.db.list().unwrap_or_default() } else { Vec::new() };
        for op in result.operations {
            let outcome: Result<(), storage::Error> = match op {
                DictionaryOp::Import { path, temp_id } => {
                    let before: std::collections::HashSet<i64> = self.db.list()
                        .map(|docs| docs.into_iter().map(|d| d.id).collect())
                        .unwrap_or_default();
                    match self.db.import(&path) {
                        Ok(_) => {
                            // Validate every newly imported MDX the way Android
                            // does before accepting it into the list.
                            let docs = self.db.list().unwrap_or_default();
                            let new_docs: Vec<storage::DictDoc> = docs.into_iter()
                                .filter(|d| !before.contains(&d.id)).collect();
                            let mut first_valid: Option<i64> = None;
                            for doc in new_docs {
                                if doc.kind == storage::DocKind::Mdx {
                                    if dict_core::open_docs(std::slice::from_ref(&doc)).is_ok() {
                                        if first_valid.is_none() { first_valid = Some(doc.id); }
                                        import_ok += 1;
                                    } else {
                                        let _ = self.db.remove_with_resources(doc.id);
                                        import_failed += 1;
                                    }
                                }
                            }
                            if let Some(id) = first_valid {
                                temp_ids.insert(temp_id, id);
                            } else if import_failed == 0 {
                                // mdd/css/js companion selected on its own.
                                if let Some(doc) = self.db.list().unwrap_or_default().into_iter()
                                    .filter(|d| !before.contains(&d.id)).min_by_key(|d| d.id)
                                {
                                    temp_ids.insert(temp_id, doc.id);
                                }
                            }
                            Ok(())
                        }
                        Err(e) => { import_failed += 1; Err(e) }
                    }
                }
                DictionaryOp::Remove(id) => {
                    let id = *temp_ids.get(&id).unwrap_or(&id);
                    if id > 0 { self.db.remove_with_resources(id).map(|_| ()) } else { Ok(()) }
                }
                DictionaryOp::SetEnabled(id, enabled) => {
                    let id = *temp_ids.get(&id).unwrap_or(&id);
                    if id > 0 { self.db.set_enabled(id, enabled) } else { Ok(()) }
                }
                DictionaryOp::Reorder(ids) => {
                    let mapped: Vec<i64> = ids.iter().map(|id| *temp_ids.get(id).unwrap_or(id)).filter(|id| *id > 0).collect();
                    self.db.reorder(&mapped)
                }
            };
            if let Err(e) = outcome { tracing::warn!(%e, "dictionary operation failed"); }
        }
        self.dict_temp_ids = temp_ids;
        if import_failed > 0 {
            let t = win_shell::strings();
            let message = if import_ok > 0 {
                format!("{} ({} / {})", t.import_title, import_ok, import_ok + import_failed)
            } else {
                t.import_title.to_string()
            };
            win_shell::show_message(popup_hwnd(), &message, t.import_title, true);
        }
        // Compare database snapshots: only a real change triggers dictionary
        // refresh and re-query; no-op or failed operations do nothing.
        let mut actual_dict_change = false;
        let mut invalidated: std::collections::HashSet<i64> = std::collections::HashSet::new();
        if had_ops {
            let after_docs = self.db.list().unwrap_or_default();
            let before_map: std::collections::HashMap<i64, &storage::DictDoc> =
                before_docs.iter().map(|d| (d.id, d)).collect();
            let after_map: std::collections::HashMap<i64, &storage::DictDoc> =
                after_docs.iter().map(|d| (d.id, d)).collect();
            for (id, doc) in &after_map {
                if !before_map.contains_key(id) { invalidated.insert(*id); actual_dict_change = true; }
                else if let Some(old) = before_map.get(id) {
                    if old.enabled != doc.enabled || old.sort_order != doc.sort_order || old.path != doc.path {
                        actual_dict_change = true;
                    }
                    if old.path != doc.path { invalidated.insert(*id); }
                }
            }
            for (id, doc) in &before_map {
                if !after_map.contains_key(id) {
                    invalidated.insert(*id);
                    actual_dict_change = true;
                    for mdx in after_docs.iter().filter(|d| d.kind == storage::DocKind::Mdx) {
                        if companion_affects_mdx(mdx, doc) { invalidated.insert(mdx.id); }
                    }
                }
            }
            // Newly added companion files invalidate only their matching MDX.
            for (id, doc) in &after_map {
                if before_map.contains_key(id) || doc.kind == storage::DocKind::Mdx { continue; }
                for mdx in after_docs.iter().filter(|d| d.kind == storage::DocKind::Mdx) {
                    if companion_affects_mdx(mdx, doc) { invalidated.insert(mdx.id); }
                }
            }
            // Reorder compares only the visible MDX sequence.
            if !actual_dict_change {
                let seq = |docs: &[storage::DictDoc]| docs.iter()
                    .filter(|d| d.kind == storage::DocKind::Mdx)
                    .map(|d| d.id).collect::<Vec<_>>();
                if seq(&before_docs) != seq(&after_docs) { actual_dict_change = true; }
            }
        }
        let zoom_changed = old_config.zoom_percent != self.config.zoom_percent;
        let mut needs_render = false;
        if actual_dict_change {
            self.refresh_dicts(&invalidated);
            self.requery_current();
            needs_render = true;
        } else if online_changed {
            self.requery_current();
            needs_render = true;
        }
        if zoom_changed {
            if let Some(host) = self.host.as_mut() {
                apply_view_metrics(host, &self.config, self.dpi, self.main_mode);
            }
            needs_render = true;
        }
        if needs_render {
            self.force_full_paint = true;
            if self.popup_visible || actual_dict_change || online_changed {
                self.render_current();
            } else {
                self.invalidate_all();
            }
        }
    }
}

fn anki_style(config: &storage::AnkiConfig) -> extras::anki::AnkiStyle {
    extras::anki::AnkiStyle {
        show_phonetic_on_front: config.show_phonetic_on_front,
        show_sentence_on_front: config.show_sentence_on_front,
        speak_on_front: config.speak_on_front,
        font_size: extras::anki::FontSize::from_key(&config.font_size),
    }
}

fn companion_stem(path: &std::path::Path, kind: storage::DocKind) -> String {
    let mut s = path.file_name().map(|v| v.to_string_lossy().into_owned()).unwrap_or_default();
    let lower = s.to_ascii_lowercase();
    if kind == storage::DocKind::Mdd && lower.ends_with(".mdd") {
        s.truncate(s.len() - 4);
        let tail = s.rsplit('.').next().unwrap_or("");
        if !tail.is_empty() && tail.chars().all(|c| c.is_ascii_digit()) {
            s.truncate(s.len() - tail.len() - 1);
        }
    } else if let Some(pos) = s.rfind('.') {
        s.truncate(pos);
    }
    s
}

/// Whether a companion file (MDD/CSS/JS) belongs to an MDX dictionary under
/// the same matching rule as `dict_core::mdict::Dictionary::open`.
fn companion_affects_mdx(mdx: &storage::DictDoc, companion: &storage::DictDoc) -> bool {
    if mdx.id == companion.id || mdx.path.parent() != companion.path.parent() { return false; }
    let stem = companion_stem(&mdx.path, storage::DocKind::Mdx);
    let cstem = companion_stem(&companion.path, companion.kind);
    match companion.kind {
        storage::DocKind::Mdd => cstem == stem || cstem.starts_with(&format!("{stem}.")),
        storage::DocKind::Css | storage::DocKind::Js => cstem == stem || cstem.contains(&stem),
        _ => false,
    }
}

fn japanese_snapshot() -> win_shell::JapaneseSnapshot {
    let prefs = storage::load_sudachi_prefs();
    let root = storage::sudachi_dir();
    let effective = jp_tokenizer::active(&root, &prefs.active_type);
    let dicts = [
        jp_tokenizer::DictType::Small,
        jp_tokenizer::DictType::Core,
        jp_tokenizer::DictType::Full,
    ].iter().map(|ty| {
        let path = jp_tokenizer::dic_path(&root, *ty);
        let installed = path.is_file();
        win_shell::JapaneseDictRow {
            key: ty.key().to_string(),
            installed,
            version: jp_tokenizer::installed_version(&root, *ty).unwrap_or_default(),
            active: installed && effective.as_deref() == Some(path.as_path()),
        }
    }).collect();
    win_shell::JapaneseSnapshot { source: prefs.source, dicts }
}

fn spawn_ocr_job(
    job: win_shell::OcrJob,
    tx: std::sync::mpsc::Sender<win_shell::OcrEvent>,
    proxy: String,
) {
    use win_shell::{OcrEvent, OcrJob};
    let t = win_shell::strings();
    let root = storage::ocr_dir();
    match job {
        OcrJob::Download => {
            let progress_tx = tx.clone();
            let result = ocr::install_with_progress(&root, Some(proxy.as_str()), |downloaded, total| {
                let _ = progress_tx.send(OcrEvent::Progress { downloaded, total });
            });
            let installed = ocr::is_installed(&root);
            match result {
                Ok(()) => {
                    let _ = tx.send(OcrEvent::Finished {
                        installed: true,
                        status: t.ocr_download_done.to_string(),
                        ok: true,
                    });
                }
                Err(e) => {
                    tracing::warn!(%e, "OCR model download failed");
                    let _ = tx.send(OcrEvent::Finished {
                        installed,
                        status: t.ocr_download_failed.replace("{}", &e.to_string()),
                        ok: false,
                    });
                }
            }
        }
        OcrJob::Delete => {
            let outcome = ocr::remove_installed(&root);
            let installed = ocr::is_installed(&root);
            let status = match outcome {
                Ok(()) => String::new(),
                Err(e) => e.to_string(),
            };
            let _ = tx.send(OcrEvent::Finished {
                installed,
                status,
                ok: installed == false,
            });
        }
    }
}

fn ocr_thread(rx: Receiver<OcrRequest>, tx: Sender<OcrResult>) {
    let mut engine: Option<ocr::OcrEngine> = None;
    loop {
        match rx.recv_timeout(Duration::from_secs(30)) {
            Ok(OcrRequest::Recognize { id, rgb, width, height, dpi_scale }) => {
                if engine.is_none() {
                    let started = Instant::now();
                    match ocr::OcrEngine::load(&storage::ocr_dir()) {
                        Ok(loaded) => {
                            tracing::info!(elapsed_ms = started.elapsed().as_millis() as u64, "OCR engine loaded");
                            engine = Some(loaded);
                        }
                        Err(e) => {
                            let _ = tx.send(OcrResult { id, outcome: Err(e.to_string()) });
                            win_shell::wake();
                            continue;
                        }
                    }
                }
                let started = Instant::now();
                let outcome = match engine.as_mut() {
                    Some(engine) => engine.recognize_rgb(&rgb, width, height, dpi_scale)
                        .map_err(|e| e.to_string()),
                    None => Err("OCR engine unavailable".to_string()),
                };
                tracing::info!(
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    ok = outcome.is_ok(),
                    "OCR recognition finished"
                );
                let _ = tx.send(OcrResult { id, outcome });
                win_shell::wake();
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                if engine.take().is_some() {
                    tracing::info!("OCR engine released after 30s idle");
                }
            }
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => break,
        }
    }
}

fn spawn_japanese_job(
    job: win_shell::JapaneseJob,
    tx: std::sync::mpsc::Sender<win_shell::JapaneseEvent>,
    proxy: String,
    query_tx: Sender<QueryRequest>,
) {
    std::thread::spawn(move || {
        use win_shell::{JapaneseEvent, JapaneseJob, JapaneseStage};
        let t = win_shell::strings();
        let root = storage::sudachi_dir();
        let proxy_opt = if proxy.trim().is_empty() { None } else { Some(proxy.as_str()) };
        let mut prefs = storage::load_sudachi_prefs();
        let mut status = String::new();
        let mut ok = true;
        let mut reload = false;
        match job {
            JapaneseJob::SetSource(source) => {
                prefs.source = source;
                if let Err(e) = storage::save_sudachi_prefs(&prefs) {
                    ok = false;
                    status = e.to_string();
                }
            }
            JapaneseJob::SetActive(key) => {
                let Some(ty) = jp_tokenizer::DictType::from_key(&key) else {
                    ok = false;
                    status = "invalid dictionary type".into();
                    let _ = tx.send(JapaneseEvent::Finished { snapshot: japanese_snapshot(), status, ok });
                    return;
                };
                if jp_tokenizer::dic_path(&root, ty).is_file() {
                    prefs.active_type = key;
                    if let Err(e) = storage::save_sudachi_prefs(&prefs) {
                        ok = false;
                        status = e.to_string();
                    } else {
                        reload = true;
                    }
                }
            }
            JapaneseJob::Delete(key) => {
                if let Some(ty) = jp_tokenizer::DictType::from_key(&key) {
                    if let Err(e) = jp_tokenizer::remove(&root, ty) {
                        ok = false;
                        status = e.to_string();
                    } else {
                        if prefs.active_type == key { prefs.active_type.clear(); }
                        let _ = storage::save_sudachi_prefs(&prefs);
                        reload = true;
                    }
                }
            }
            JapaneseJob::Download { key, update } => {
                let Some(ty) = jp_tokenizer::DictType::from_key(&key) else {
                    ok = false;
                    status = "invalid dictionary type".into();
                    let _ = tx.send(JapaneseEvent::Finished { snapshot: japanese_snapshot(), status, ok });
                    return;
                };
                let source = jp_tokenizer::Source::from_key(&prefs.source)
                    .unwrap_or(jp_tokenizer::Source::Github);
                match jp_tokenizer::latest_version(source, proxy_opt) {
                    Ok(version) => {
                        let current = jp_tokenizer::installed_version(&root, ty);
                        if update && !jp_tokenizer::is_newer(&version, current.as_deref()) {
                            status = fill(t.sudachi_up_to_date, &version);
                        } else {
                            let key_tx = key.clone();
                            let progress_tx = tx.clone();
                            let result = jp_tokenizer::install_with_progress(
                                &root, ty, &version, source, proxy_opt,
                                move |done, total| {
                                    let _ = progress_tx.send(JapaneseEvent::Progress {
                                        key: key_tx.clone(),
                                        stage: JapaneseStage::Downloading,
                                        downloaded: done,
                                        total,
                                    });
                                },
                                || {
                                    let _ = tx.send(JapaneseEvent::Progress {
                                        key: key.clone(),
                                        stage: JapaneseStage::Extracting,
                                        downloaded: 0,
                                        total: None,
                                    });
                                },
                            );
                            match result {
                                Ok(_) => {
                                    if prefs.active_type.is_empty()
                                        || jp_tokenizer::active(&root, &prefs.active_type).is_none()
                                    {
                                        prefs.active_type = key.clone();
                                        let _ = storage::save_sudachi_prefs(&prefs);
                                    }
                                    reload = true;
                                    let label = match key.as_str() {
                                        "small" => t.sudachi_dict_small,
                                        "full" => t.sudachi_dict_full,
                                        _ => t.sudachi_dict_core,
                                    };
                                    let first = fill(t.sudachi_download_done, label);
                                    status = first.replacen("{}", &version, 1);
                                }
                                Err(e) => {
                                    ok = false;
                                    status = fill(t.sudachi_download_failed, &e.to_string());
                                }
                            }
                        }
                    }
                    Err(e) => {
                        ok = false;
                        status = fill(t.sudachi_download_failed, &e.to_string());
                    }
                }
            }
        }
        if reload { let _ = query_tx.send(QueryRequest::ReloadTokenizer); }
        let _ = tx.send(JapaneseEvent::Finished { snapshot: japanese_snapshot(), status, ok });
    });
}

fn online_to_value(engine: &extras::online::Engine) -> win_shell::OnlineEngineValue {
    win_shell::OnlineEngineValue {
        id: engine.id.clone(),
        name: engine.name.clone(),
        enabled: engine.enabled,
        api_base: engine.api_base.clone(),
        api_key: engine.api_key.clone(),
        model: engine.model.clone(),
        temperature: engine.temperature,
        max_tokens: engine.max_tokens,
        prompt: engine.prompt.clone(),
        models: extras::online::models_for(&engine.id)
            .iter().map(|s| s.to_string()).collect(),
    }
}

fn online_from_value(engine: &win_shell::OnlineEngineValue) -> extras::online::Engine {
    extras::online::Engine {
        id: engine.id.clone(),
        name: engine.name.clone(),
        enabled: engine.enabled,
        api_base: engine.api_base.clone(),
        api_key: engine.api_key.clone(),
        model: engine.model.clone(),
        temperature: engine.temperature,
        max_tokens: engine.max_tokens,
        prompt: engine.prompt.clone(),
    }
}

impl AppSink {
    fn dispatch_event(&mut self, event: ShellEvent) {
        match event {
            ShellEvent::DoubleCopy { text, cursor } => {
                tracing::debug!(?cursor, "double Ctrl+C");
                self.submit(text);
            }
            ShellEvent::OcrHotkey => self.trigger_ocr(),
            ShellEvent::Shown { .. } => {
                self.discard_inline_edit();
                // A visible popup must never lose its View; restart the trial
                // countdown when it hides again if the main window is in tray.
                self.tray_view_destroy_deadline = None;
                self.main_mode = false;
                self.picker = None;
                self.popup_visible = true;
                self.force_full_paint = true;
                set_search_text(&self.current_word);
                self.restore_released_result();
            }
            ShellEvent::MainShown => {
                // Tray click / main hotkey: persistent main lookup page with
                // the history/favorites sidebar; never auto-hides.
                self.discard_inline_edit();
                self.closed_to_tray = false;
                self.tray_view_destroy_deadline = None;
                self.main_mode = true;
                self.popup_visible = true;
                self.picker = None;
                self.force_full_paint = true;
                self.sidebar_scroll = 0;
                set_search_text_force(&self.current_word);
                self.restore_released_result();
            }
            ShellEvent::Hidden => {
                // Only a main-window close/hide to tray starts the countdown.
                // Minimizing the main window emits no Hidden event, and a
                // quick-popup hide never sets closed_to_tray.
                let was_main = self.main_mode;
                if self.inline_edit.is_some() {
                    self.commit_inline_edit();
                }
                self.popup_visible = false;
                self.main_mode = false;
                self.cancel_suggestions();
                set_suggestions(&[]);
                self.release_last_result();
                self.set_web_visible(false);
                // Keep latest_id unchanged: results that arrive while hidden
                // are dropped by poll_results/poll_translation instead of being
                // retained in background memory; the next show replays
                // current_word. set_web_visible(false) already unfocuses and
                // releases renderer idle memory.
                self.pronouncer.stop();
                if was_main {
                    self.closed_to_tray = true;
                }
                if self.closed_to_tray && !self.config.warm_up_renderer {
                    // User-configured renderer idle timeout doubles as the
                    // trial delay before the hidden renderer child process is
                    // explicitly terminated.
                    let delay = self.renderer_idle_timeout();
                    self.tray_view_destroy_deadline = Some(Instant::now() + delay);
                    win_shell::wake_after(delay);
                } else {
                    self.tray_view_destroy_deadline = None;
                }
            }
            ShellEvent::Interactive => {
                if self.web_visible {
                    if let Some(host) = self.host.as_mut() { host.focus(); }
                }
            }
            ShellEvent::ToggleDrawer => self.open_settings(),
            ShellEvent::Topbar(action) => match action {
                TopbarAction::HistoryBack => {
                    // In the native word picker, Back returns to the page the
                    // picker was opened from (the not-found / online-link view).
                    if self.picker.take().is_some() {
                        self.render_current();
                        return;
                    }
                    if self.history_index > 0 { self.history_index -= 1; }
                    if let Some(word) = self.history.get(self.history_index).cloned() { self.navigate_history(word); }
                }
                TopbarAction::HistoryForward => {
                    if self.history_index + 1 < self.history.len() { self.history_index += 1; }
                    if let Some(word) = self.history.get(self.history_index).cloned() { self.navigate_history(word); }
                }
                TopbarAction::Pronounce => {
                    let word = self.current_word.clone();
                    let title = self.current_sections.first().map(|s| s.title.clone());
                    self.speak_async(word, title, false);
                }
                TopbarAction::Favorite => {
                    let word = self.current_word.clone();
                    if word.trim().is_empty() { }
                    else if let Ok(fav) = self.db.favorite_toggle(&word) {
                        self.sidebar_cache_dirty = true;
                        win_shell::post_favorite_indicator(fav);
                    }
                }
                // Pin state is owned by the shell (it gates WM_MOUSELEAVE).
                TopbarAction::Pin => tracing::debug!("pin toggled"),
                TopbarAction::OpenMain => tracing::debug!("open main handled by shell"),
                TopbarAction::Settings => self.open_settings(),
                // Handled by the shell as a popup hide; reaching here means
                // an unexpected path, so log instead of exiting the process.
                TopbarAction::MinimizeToTray | TopbarAction::MaximizeRestore | TopbarAction::Close => {
                    tracing::debug!("topbar window control handled by shell");
                }
            },
            ShellEvent::SearchSubmit { text } => self.submit(text),
            ShellEvent::SearchPick { text } => {
                if let Some((_, action)) = self.synthetic_suggest.iter()
                    .find(|(label, _)| label == &text).cloned()
                {
                    self.synthetic_suggest.clear();
                    set_suggestions(&[]);
                    match action {
                        SyntheticAction::Online(word) => self.submit_online(word),
                        SyntheticAction::ImportDict => {
                            set_search_text_force(&self.current_word);
                            self.open_settings();
                        }
                    }
                } else {
                    set_search_text_force(&text);
                    self.submit(text);
                }
            }
            ShellEvent::SearchChanged { text } => {
                // Android debounces input suggestions by 150 ms; older
                // in-flight queries are invalidated by bumping the sequence.
                self.cancel_suggestions();
                let trimmed = text.trim().to_string();
                if trimmed.is_empty() {
                    self.synthetic_suggest.clear();
                    // No history list in the suggestion dropdown: history is
                    // shown in the main window's self-drawn sidebar instead.
                    set_suggestions(&[]);
                } else {
                    self.pending_suggest =
                        Some((trimmed, Instant::now() + Duration::from_millis(150)));
                    // Event-driven debounce: wake the loop when the 150 ms
                    // window expires instead of relying on a periodic timer.
                    win_shell::wake_after(Duration::from_millis(150));
                }
            }
            ShellEvent::Resized { .. } => {
                self.force_full_paint = true;
                let (w, h) = popup_client_size();
                native_ui::clamp_sidebar_scroll(self, w as i32, h as i32);
                let need_web = self.needs_web_view();
                if let Some(host) = self.host.as_mut() {
                    apply_view_metrics(host, &self.config, self.dpi, self.main_mode);
                    if need_web {
                        host.update();
                        host.refresh_display();
                        host.render();
                        win_shell::wake_after(WEB_FRAME_INTERVAL);
                    }
                }
            }
            ShellEvent::SizeCommitted => {
                let (w, h) = popup_client_size();
                if self.main_mode {
                    self.config.main_window_width = w as i32;
                    self.config.main_window_height = h as i32;
                } else {
                    self.config.window_width = w as i32;
                    self.config.window_height = h as i32;
                }
                if let Err(e) = self.config.save(&storage::config_path()) {
                    tracing::warn!(%e, "save window size failed");
                }
            }
            ShellEvent::DpiChanged { dpi } => {
                self.dpi = dpi;
                self.force_full_paint = true;
                let need_web = self.needs_web_view();
                if let Some(host) = self.host.as_mut() {
                    apply_view_metrics(host, &self.config, dpi, self.main_mode);
                    if need_web {
                        host.update();
                        host.refresh_display();
                        host.render();
                        win_shell::wake_after(WEB_FRAME_INTERVAL);
                    }
                }
                self.invalidate_all();
            }
            ShellEvent::Repaint { hdc, viewport, paint } => {
                if !viewport { return; }
                let (w, h) = popup_client_size();
                let (client_w, client_h) = (w as i32, h as i32);
                if self.needs_web_view() {
                    if self.main_mode {
                        native_ui::paint_sidebar(self, hdc, client_w, client_h);
                    }
                    if let Some(host) = self.host.as_mut() {
                        // WM_PAINT only presents the already rendered DIB.
                        // Rendering here (layout/JS on every paint) and
                        // blitting Ultralight's dirty rect through BeginPaint's
                        // clipped HDC caused flicker on hover and scroll.
                        self.force_full_paint = false;
                        host.paint(hdc);
                    }
                } else {
                    self.paint_native_buffered(hdc, client_w, client_h, paint);
                }
            }
            ShellEvent::Tick => {
                let settings_messages = self.settings_queue.lock()
                    .map(|mut q| std::mem::take(&mut *q))
                    .unwrap_or_default();
                for result in settings_messages {
                    self.apply_settings_result(result);
                }
                let notes = self.notifications.lock()
                    .map(|mut q| std::mem::take(&mut *q))
                    .unwrap_or_default();
                for (message, title, error) in notes {
                    win_shell::show_message(popup_hwnd(), &message, &title, error);
                }
                self.poll_results();
                self.poll_translation();
                self.poll_urls();
                self.poll_sounds();
                self.poll_selections();
                self.poll_suggestions();
                self.poll_picks();
                self.poll_ocr();
                if let Some((text, deadline)) = self.pending_suggest.clone() {
                    let now = Instant::now();
                    if now >= deadline {
                        self.pending_suggest = None;
                        self.next_suggest_id += 1;
                        let id = self.next_suggest_id;
                        self.latest_suggest_id = id;
                        let _ = self.query_tx.send(QueryRequest::Suggest { id, text });
                    } else {
                        // Re-arm: an earlier unrelated wake may have consumed
                        // the shared deadline slot before this one was due.
                        win_shell::wake_after(deadline - now);
                    }
                }
                let mut next_web_frame = false;
                if self.popup_visible && self.web_visible && self.needs_web_view() {
                    let client = popup_client_size();
                    let (vw, vh, _scale, top, left) = view_metrics(&self.config, self.dpi, client, self.main_mode);
                    if let Some(host) = self.host.as_mut() {
                        host.update();
                        host.refresh_display();
                        let changed = host.needs_paint() || host.has_dirty();
                        if changed {
                            host.render();
                        }
                        // Self-clocking render loop: keep requesting 8 ms
                        // passes only while Ultralight is still loading or
                        // changed pixels. Once a pass is idle, no timer or
                        // wake-up remains until the next input/worker wake.
                        next_web_frame = changed || host.is_loading();
                        // Full-frame presentation (egui/iced/GPUI and
                        // softbuffer all present one complete composited frame
                        // per tick). During smooth wheel scrolling Ultralight
                        // shifts its surface and reports many small dirty
                        // rectangles; invalidating those piecemeal made GDI
                        // expose partially updated scroll frames as flicker.
                        // Present the whole viewport in one SRCCOPY instead.
                        let rect = RECT {
                            left,
                            top,
                            right: left + vw as i32,
                            bottom: top + vh as i32,
                        };
                        if changed && rect.right > rect.left && rect.bottom > rect.top {
                            unsafe { InvalidateRect(popup_hwnd(), &rect, 0) };
                        }
                    }
                }
                if next_web_frame {
                    win_shell::wake_after(WEB_FRAME_INTERVAL);
                }
                // Release renderer idle memory only in recycle mode and only
                // when the host is not about to be terminated by the tray
                // countdown. Warm/keep-alive mode skips idle reclamation.
                if self.config.warm_up_renderer {
                    self.web_hidden_at = None;
                    self.web_purged = false;
                } else if !self.closed_to_tray && (!self.web_visible || !self.popup_visible) {
                    if self.web_hidden_at.is_none() {
                        self.web_hidden_at = Some(Instant::now());
                        self.web_purged = false;
                    }
                    if !self.web_purged {
                        let timeout = self.renderer_idle_timeout();
                        let elapsed = self.web_hidden_at.map(|t| t.elapsed()).unwrap_or_default();
                        if elapsed >= timeout {
                            if let Some(host) = self.host.as_mut() {
                                let (ws_before, priv_before) = process_memory_mb();
                                host.purge_memory();
                                let (ws_after, priv_after) = process_memory_mb();
                                tracing::info!(
                                    ws_before, ws_after, priv_before, priv_after,
                                    "released renderer idle memory"
                                );
                                log_ul_memory(host, "after idle release");
                            }
                            self.web_purged = true;
                        } else {
                            // Re-arm the remaining idle delay on every Tick;
                            // an earlier unrelated wake cannot lose it.
                            win_shell::wake_after(timeout - elapsed);
                        }
                    }
                } else {
                    self.web_hidden_at = None;
                }
                // Explicitly terminate the hidden renderer child after the
                // configured tray delay unless warm/keep-alive mode is on.
                // Minimized main window (closed_to_tray=false) never enters
                // here; a visible popup also cancels the countdown.
                if self.closed_to_tray && !self.popup_visible {
                    if let Some(deadline) = self.tray_view_destroy_deadline {
                        let now = Instant::now();
                        if now >= deadline {
                            self.tray_view_destroy_deadline = None;
                            self.destroy_host_view("closed to tray timeout");
                        } else {
                            win_shell::wake_after(deadline - now);
                        }
                    }
                } else {
                    self.tray_view_destroy_deadline = None;
                }
            }
            ShellEvent::ThemeChanged => {
                // Only "follow system" reacts to OS theme broadcasts; explicit
                // light/dark modes stay fixed (Android AppPrefs.themeMode).
                let mode = self.config.theme_mode.clone();
                if mode == "system" {
                    let next = Theme::from_mode(&mode);
                    if next != self.theme {
                        self.theme = next;
                        win_shell::post_theme(next);
                        self.render_current();
                    }
                }
            }
            ShellEvent::TraySettings => self.open_settings(),
            ShellEvent::TrayExit => tracing::info!("exiting"),
            ShellEvent::Mouse { msg, wparam, lparam } => {
                if msg == WM_MOUSELEAVE {
                    if self.native_hover != 0 || self.native_token_hover.is_some() || self.native_edit_hover {
                        self.native_hover = 0;
                        self.native_token_hover = None;
                        self.native_edit_hover = false;
                        self.invalidate_content();
                    }
                    return;
                }
                if msg == WM_MOUSEWHEEL && self.inline_edit.is_some() {
                    return;
                }
                if msg == WM_LBUTTONDOWN && self.inline_edit.is_some() {
                    // A click reaching the popup is outside the child EDIT:
                    // finish editing automatically. Use the physical cursor
                    // position because WM_PARENTNOTIFY click coordinates can
                    // be relative to the nested container, not the popup.
                    let mut pt = POINT { x: 0, y: 0 };
                    unsafe {
                        GetCursorPos(&mut pt);
                        ScreenToClient(popup_hwnd(), &mut pt);
                    }
                    let inside_edit = self.native_sentence_rect.map(|(l, t, r, b)| {
                        pt.x >= l - 4 && pt.x <= r + 4 && pt.y >= t - 4 && pt.y <= b + 4
                    }).unwrap_or(false);
                    if inside_edit {
                        // Click belongs to the child EDIT; do not treat it as
                        // a parent-page interaction or commit.
                        return;
                    }
                    // Clicking outside the editor is equivalent to the editor
                    // losing focus: move focus to the popup and let the
                    // EDIT's WM_KILLFOCUS path perform the single commit.
                    unsafe { SetFocus(popup_hwnd()) };
                }
                if self.handle_chrome_mouse(msg, wparam, lparam) { return; }
                if !self.web_visible {
                    let x = win_shell::loword_lparam(lparam);
                    let y = win_shell::hiword_lparam(lparam);
                    if msg == WM_MOUSEMOVE {
                        let hover = self.native_edit_icon_rect
                            .map(|(l, t, r, b)| x >= l && x <= r && y >= t && y <= b)
                            .unwrap_or(false);
                        if hover != self.native_edit_hover {
                            self.native_edit_hover = hover;
                            self.invalidate_content();
                        }
                        return;
                    }
                    if msg == WM_LBUTTONDOWN {
                        if let Some((l, t, r, b)) = self.native_edit_icon_rect {
                            if x >= l && x <= r && y >= t && y <= b {
                                self.native_hover = 0;
                                self.native_token_hover = None;
                                self.begin_inline_edit();
                                return;
                            }
                        }
                        if self.picker.is_none() {
                    // Inline token chip hit test (empty result page).
                    if let Some(index) = self.native_token_rects.iter().position(|&(l, t, r, b)| {
                        x >= l && x <= r && y >= t && y <= b
                    }) {
                        self.native_hover = 0;
                        self.native_token_hover = None;
                        self.lookup_inline_token(index);
                        return;
                    }
                    if let Some((l, t, r, b)) = self.native_scissors_rect {
                        if x >= l && x <= r && y >= t && y <= b {
                            self.native_hover = 0;
                            self.start_word_picker();
                            return;
                        }
                    }
                    if let Some((l, t, r, b)) = self.native_link_rect {
                        if x >= l && x <= r && y >= t && y <= b {
                            self.native_hover = 0;
                            let word = self.current_word.clone();
                            self.submit_online(word);
                        }
                    }
                }
                    }
                    return;
                }
                if let Some(host) = self.host.as_mut() {
                    // Ultralight only allows dragging a text selection in a
                    // focused View; a click into the result pane must focus it
                    // before the mouse-down is dispatched.
                    if msg == WM_LBUTTONDOWN { host.focus(); }
                    host.on_win32_message(msg, wparam, lparam);
                }
            }
        }
    }
}

impl EventSink for AppSink {
    fn on_event(&mut self, event: ShellEvent) {
        // Host creation can pump Win32 messages synchronously. Queue any
        // re-entrant Shell events instead of mutating AppSink while the outer
        // dispatch is in progress, then drain them in order once the current
        // event finishes.
        if self.in_event {
            // Repaint carries a BeginPaint HDC that is only valid inside the
            // nested wndproc call; drop it here and let the outer event's
            // InvalidateRect produce a fresh paint after host creation returns.
            if !matches!(event, ShellEvent::Repaint { .. }) {
                self.pending_events.push_back(event);
            }
            return;
        }
        self.in_event = true;
        let first = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.dispatch_event(event);
        }));
        self.in_event = false;
        let mut panic_payload = first.err();
        while let Some(queued) = self.pending_events.pop_front() {
            self.in_event = true;
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.dispatch_event(queued);
            }));
            self.in_event = false;
            if result.is_err() && panic_payload.is_none() {
                panic_payload = result.err();
            }
        }
        if let Some(payload) = panic_payload {
            std::panic::resume_unwind(payload);
        }
    }

    fn on_host_message(&mut self, msg: u32, _wparam: usize, _lparam: isize) -> bool {
        match msg {
            inline_edit::WM_APP_INLINE_EDIT_COMMIT => {
                self.commit_inline_edit();
                true
            }
            inline_edit::WM_APP_INLINE_EDIT_CANCEL => {
                self.cancel_inline_edit();
                true
            }
            _ => false,
        }
    }
}

/// Rows for the settings dictionary manager: MDX only, in database order.
fn dictionary_rows(docs: &[storage::DictDoc]) -> Vec<DictRow> {
    docs.iter().filter(|d| d.kind == storage::DocKind::Mdx).map(|d| DictRow {
        id: d.id,
        name: d.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| d.title.clone()),
        enabled: d.enabled,
        title: d.title.clone(),
        format: "MDX".to_string(),
        size_bytes: d.size_bytes,
        path: d.path.display().to_string(),
    }).collect()
}

fn to_wide(s: &str) -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() }

fn load_sudachi_tokenizer() -> Option<jp_tokenizer::JpTokenizer> {
    let prefs = storage::load_sudachi_prefs();
    jp_tokenizer::active(&storage::sudachi_dir(), &prefs.active_type)
        .and_then(|p| jp_tokenizer::JpTokenizer::open(&p).ok())
}

/// Load Sudachi on first actual need (Japanese lemma/tokenization), matching
/// Android's lazy `SudachiTokenizer.tokenize` initialization instead of
/// keeping the dictionary resident from application startup. A failed attempt
/// is cached until the settings/download path sends ReloadTokenizer.
fn ensure_tokenizer(
    slot: &mut Option<Arc<jp_tokenizer::JpTokenizer>>,
    attempted: &mut bool,
) -> bool {
    if slot.is_some() { return true; }
    if *attempted { return false; }
    *attempted = true;
    let started = Instant::now();
    *slot = load_sudachi_tokenizer().map(Arc::new);
    let elapsed_ms = started.elapsed().as_millis();
    if slot.is_some() {
        tracing::info!(elapsed_ms, "Sudachi tokenizer loaded lazily");
    } else {
        tracing::info!(elapsed_ms, "Sudachi tokenizer unavailable");
    }
    slot.is_some()
}

/// Must match entry_render::html::render's empty-state markup.
const EMPTY_STATE_MARKUP: &str = "<div class=\"edc-empty\">No dictionaries imported yet.</div>";

fn fill(template: &str, value: &str) -> String { template.replace("{}", value) }

fn enc_path(s: &str) -> String {
    let mut out = String::new();
    for b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(*b, b'-' | b'_' | b'.' | b'~') {
            out.push(*b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

fn url_param(url: &str, name: &str) -> Option<String> {
    let query = url.split_once('?')?.1.split('#').next().unwrap_or("");
    for pair in query.split('&') {
        let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
        if k == name {
            return Some(entry_render::decode_path(v));
        }
    }
    None
}

fn js_escape(s: &str) -> String {
    s.replace('\\', "\\\\").replace('\'', "\\'").replace('\n', " ")
}

fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn theme_css(dark: bool) -> &'static str {
    if !dark { return ""; }
    "html.edc-dark,html.edc-dark body{background:#202124!important;color:#e8eaed!important;}\
     html.edc-dark .edc-section{background:#2a2b2e!important;border-color:#3c4043!important;}\
     html.edc-dark .edc-body{color:#e8eaed!important;}\
     html.edc-dark .edc-body a{color:#8ab4f8!important;}\
     html.edc-dark .edc-empty,html.edc-dark .edc-main-hint{color:#9aa0a6!important;}"
}

const MAIN_CSS: &str = r#"
.md-table { width:100%; border-collapse:collapse; margin:8px 0; }
.md-table th,.md-table td { border:1px solid #E6E9EE; padding:6px 8px; text-align:left; vertical-align:top; }
.md-table th { background:#F7F8FA; font-weight:600; }
.md-body blockquote { margin:8px 0; padding:6px 12px; border-left:3px solid #E6E9EE; color:#4A5058; }
.md-body code { background:#F2F4F8; border-radius:4px; padding:1px 4px; font-size:0.92em; }
.md-body pre { background:#F7F8FA; border-radius:8px; padding:10px 12px; overflow:auto; }
.md-body pre code { background:none; padding:0; }
.md-body hr { border:none; border-top:1px solid #ECEDF0; margin:14px 0; }
.md-body h4 { font-size:17px; font-weight:600; margin:0.6em 0 0.3em; }
.md-body h5,.md-body h6 { font-size:16px; font-weight:600; margin:0.6em 0 0.3em; }
.edc-dark .md-table th,.edc-dark .md-table td { border-color:#3c4043; }
.edc-dark .md-table th { background:#303134; }
.edc-dark .md-body blockquote { border-left-color:#5f6368; color:#bdc1c6; }
.edc-dark .md-body code,.edc-dark .md-body pre { background:#303134; color:#e8eaed; }
"#;

/// Word-picker page styles ported from `analyze.py` (Sudachi/Mecab picker UI):
/// `.sudachi-container` flex layout, 40% left card column, right result pane,
/// active/hover card states. No MeCab switch because only Sudachi is bundled.
const PICKER_CSS: &str = r#"
html,body{margin:0;padding:0;height:100%;overflow:hidden;background:#fff;color:#333;}
body{font-family:"Segoe UI","Microsoft YaHei",sans-serif;font-size:14px;line-height:1.4;padding:0;}
*,*::before,*::after{box-sizing:border-box;}
.sudachi-container{display:flex;gap:12px;height:100%;}
.sudachi-left{flex:0 0 40%;max-height:100%;overflow:hidden;font-family:Arial,"Segoe UI","Microsoft YaHei",sans-serif;line-height:1.4;padding:10px;display:flex;flex-direction:column;}
.sudachi-header{display:block;margin-bottom:10px;padding-bottom:6px;border-bottom:1px solid #eee;flex:none;}
.sudachi-title{font-size:16px;font-weight:bold;color:#2c3e50;word-break:break-word;}
.sudachi-scroll{flex:1;overflow-y:auto;min-height:0;}
.sudachi-card{border:1px solid #e5e5e5;border-radius:8px;padding:8px 10px;margin-bottom:8px;background:#fafafa;cursor:default;transition:background .2s;}
.sudachi-card:hover{background:#f0f0f0;}
.sudachi-card.active{background:#dbeafe;border-color:#93c5fd;}
.sudachi-word{font-size:15px;line-height:1.5;}
.sudachi-word b{color:#333;}
.sudachi-word a{color:#2980b9;font-weight:bold;text-decoration:none;cursor:pointer;}
.sudachi-word a:hover{text-decoration:underline;}
.sudachi-reading{font-size:12px;color:#8e44ad;margin-top:4px;}
.sudachi-pos{font-size:11px;color:#e67e22;margin-top:2px;}
.sudachi-right{flex:1;max-height:100%;overflow:hidden;border:1px solid #e5e5e5;border-radius:8px;padding:0;background:#fff;position:relative;margin:10px 10px 10px 0;display:flex;flex-direction:column;}
.sudachi-frame{width:100%;height:100%;border:none;display:block;flex:1;background:transparent;}
.sudachi-placeholder{color:#ccc;text-align:center;padding-top:40%;font-size:14px;}
html.edc-dark .sudachi-title{color:#e8eaed;}
html.edc-dark .sudachi-header{border-bottom-color:#3c4043;}
html.edc-dark .sudachi-card{background:#2a2b2e;border-color:#3c4043;}
html.edc-dark .sudachi-card:hover{background:#303134;}
html.edc-dark .sudachi-card.active{background:#1f3a5f;border-color:#5b8def;}
html.edc-dark .sudachi-word b{color:#e8eaed;}
html.edc-dark .sudachi-word a{color:#8ab4f8;}
html.edc-dark .sudachi-reading{color:#c58af9;}
html.edc-dark .sudachi-pos{color:#f2994a;}
html.edc-dark .sudachi-right{background:#2a2b2e;border-color:#3c4043;}
html.edc-dark .sudachi-placeholder{color:#9aa0a6;}
"#;

/// Restore the left card-list scroll position across `load_html` reloads and
/// forward dictionary audio clicks from the right pane iframe to the native
/// `easydict.playSound` bridge on the main frame.
const PICKER_PAGE_SCRIPT: &str = r#"
(function(){
  var cont=document.querySelector('.sudachi-container');
  var key='edc-picker-scroll:'+(cont?(cont.getAttribute('data-scroll-key')||''):'');
  var sc=document.querySelector('.sudachi-scroll');
  try{var y=parseInt(sessionStorage.getItem(key)||'0',10); if(sc&&y>0){sc.scrollTop=y;}}catch(e){}
  document.addEventListener('click',function(e){
    var a=e.target&&e.target.closest?e.target.closest('a[href^="app://picker_lookup"]'):null;
    if(a){try{if(sc)sessionStorage.setItem(key,String(sc.scrollTop));}catch(err){}}
  },true);
  window.addEventListener('message',function(ev){
    var d=ev.data;
    if(d&&d.type==='edc-sound'&&window.easydict&&window.easydict.playSound){
      window.easydict.playSound(d.path);
    }
  });
})();
"#;

/// Runs in every result page (and the picker's outer page): a right click on
/// non-empty selected text calls the native `easydict.lookupSelection` API so
/// the selection is looked up in the current window. The picker's right-pane
/// iframe forwards its selection to this outer page via postMessage.
const RESULT_SELECTION_SCRIPT: &str = r#"
(function(){
  function openMenu(text){
    text=(text||'').toString();
    if(window.easydict&&window.easydict.showContextMenu){
      window.easydict.showContextMenu(text);
    }
  }
  document.addEventListener('contextmenu',function(e){
    var sel=window.getSelection&&window.getSelection();
    var text=sel?sel.toString():'';
    e.preventDefault();
    openMenu(text);
  },true);
  window.addEventListener('message',function(ev){
    var d=ev.data;
    if(d&&d.type==='edc-menu'){ openMenu(d.text||''); }
  });
})();
"#;

/// Runs inside the right-pane iframe document: dictionary `sound://`,
/// `entry://`, `app://` and http links are forwarded to the outer frame so
/// the existing native bridge / URL handler keeps working. Selected-text
/// right clicks are forwarded to the outer page's lookup bridge as well.
const PICKER_FRAME_SCRIPT: &str = r#"
(function(){
  document.addEventListener('contextmenu',function(e){
    e.preventDefault();
    var sel=window.getSelection&&window.getSelection();
    var text=sel?sel.toString():'';
    parent.postMessage({type:'edc-menu',text:text},'*');
  },true);
  document.addEventListener('click',function(e){
    var n=e.target;
    while(n&&n.nodeType===1){
      if(n.tagName==='A'){
        var h=n.getAttribute('href')||'';
        if(h.indexOf('sound://')===0){
          e.preventDefault();
          if(window.easydict&&window.easydict.playSound){return;}
          parent.postMessage({type:'edc-sound',path:h.substring(8)},'*');
          return;
        }
        if(/^(entry|app|https?):/i.test(h)){
          e.preventDefault();
          parent.location.href=h;
          return;
        }
        if(h.charAt(0)==='#'){return;}
      }
      n=n.parentNode;
    }
  },true);
})();
"#;

fn md_escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn md_inline(text: &str) -> String {
    let escaped = md_escape(text);
    let mut out = String::new();
    let mut i = 0usize;
    while i < escaped.len() {
        let rest = &escaped[i..];
        if rest.starts_with('`') {
            if let Some(end) = rest[1..].find('`') {
                let inner = &rest[1..1 + end];
                if !inner.contains('\n') && !inner.is_empty() {
                    out.push_str("<code>");
                    out.push_str(inner);
                    out.push_str("</code>");
                    i += 1 + end + 1;
                    continue;
                }
            }
        }
        if rest.starts_with("**") {
            if let Some(end) = rest[2..].find("**") {
                let inner = &rest[2..2 + end];
                if !inner.is_empty() && !inner.contains('*') {
                    out.push_str("<strong>");
                    out.push_str(inner);
                    out.push_str("</strong>");
                    i += 2 + end + 2;
                    continue;
                }
            }
        }
        if rest.starts_with('*') && !rest.starts_with("**") {
            if let Some(end) = rest[1..].find('*') {
                let inner = &rest[1..1 + end];
                if !inner.is_empty() && !inner.contains('\n') {
                    out.push_str("<em>");
                    out.push_str(inner);
                    out.push_str("</em>");
                    i += 1 + end + 1;
                    continue;
                }
            }
        }
        if rest.starts_with('[') {
            if let Some(close) = rest[1..].find("](") {
                let label = &rest[1..1 + close];
                let url_start = 1 + close + 2;
                if let Some(end) = rest[url_start..].find(')') {
                    let url = &rest[url_start..url_start + end];
                    if !label.is_empty() && !url.is_empty() && !url.contains(char::is_whitespace) {
                        out.push_str("<a href=\"");
                        out.push_str(url);
                        out.push_str("\">");
                        out.push_str(label);
                        out.push_str("</a>");
                        i += url_start + end + 1;
                        continue;
                    }
                }
            }
        }
        if let Some(ch) = rest.chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out.replace('\n', "<br>")
}

fn md_heading(line: &str) -> Option<(usize, &str)> {
    let hashes = line.chars().take_while(|c| *c == '#').count();
    if hashes == 0 || hashes > 6 { return None; }
    let rest = &line[hashes..];
    if !rest.starts_with(' ') && !rest.starts_with('\t') { return None; }
    Some((hashes, rest.trim()))
}

fn md_bullet(line: &str) -> Option<&str> {
    let mut chars = line.chars();
    let first = chars.next()?;
    if !matches!(first, '-' | '*' | '+') { return None; }
    let rest = &line[first.len_utf8()..];
    if !rest.starts_with(' ') && !rest.starts_with('\t') { return None; }
    Some(rest.trim())
}

fn md_ordered(line: &str) -> Option<&str> {
    let digits = line.chars().take_while(|c| c.is_ascii_digit()).count();
    if digits == 0 { return None; }
    let rest = &line[digits..];
    let mut chars = rest.chars();
    let marker = chars.next()?;
    if marker != '.' && marker != ')' { return None; }
    let after = &rest[marker.len_utf8()..];
    if !after.starts_with(' ') && !after.starts_with('\t') { return None; }
    Some(after.trim())
}

fn md_table_divider(line: &str) -> bool {
    let inner = line.trim().trim_matches('|');
    let mut any = false;
    for cell in inner.split('|') {
        any = true;
        let c = cell.trim().trim_start_matches(':').trim_end_matches(':');
        if c.len() < 2 || !c.chars().all(|ch| ch == '-') { return false; }
    }
    any
}

fn md_table_cells(line: &str) -> Vec<String> {
    line.trim().trim_matches('|').split('|').map(|c| c.trim().to_string()).collect()
}

fn md_block_start(line: &str) -> bool {
    line.starts_with('#') || line.starts_with('|') || line.starts_with('>') ||
        line.starts_with("```") || matches!(line, "---" | "***" | "___") ||
        md_bullet(line).is_some() || md_ordered(line).is_some()
}

fn close_md_list(out: &mut String, open: &mut Option<&'static str>) {
    if let Some(tag) = open.take() {
        out.push_str("</");
        out.push_str(tag);
        out.push('>');
    }
}

/// Port of Android `ui/Markdown.kt`: minimal Markdown -> HTML covering the
/// syntax produced by online translation engines (headings, bold, italic,
/// inline code, code blocks, lists, quotes, tables, rules, links).
/// Returns only the section body; `entry-render::render` wraps it in the
/// same collapsible `.edc-section` / `.edc-head` structure as dictionaries.
fn markdown_body_html(text: &str) -> String {
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut out = String::new();
    let mut index = 0usize;
    let mut open_list: Option<&'static str> = None;
    while index < lines.len() {
        let trimmed = lines[index].trim();
        if trimmed.starts_with("```") {
            close_md_list(&mut out, &mut open_list);
            let mut code = String::new();
            index += 1;
            while index < lines.len() && !lines[index].trim().starts_with("```") {
                code.push_str(lines[index]);
                code.push('\n');
                index += 1;
            }
            index += 1;
            out.push_str("<pre><code>");
            out.push_str(&md_escape(code.trim_end_matches('\n')));
            out.push_str("</code></pre>");
            continue;
        }
        if trimmed.is_empty() {
            close_md_list(&mut out, &mut open_list);
            index += 1;
            continue;
        }
        if matches!(trimmed, "---" | "***" | "___") {
            close_md_list(&mut out, &mut open_list);
            out.push_str("<hr>");
            index += 1;
            continue;
        }
        if let Some((hashes, content)) = md_heading(trimmed) {
            close_md_list(&mut out, &mut open_list);
            // Android ui/Markdown.kt: level = hash count + 1, capped at 6.
            let level = (hashes + 1).min(6);
            out.push_str(&format!("<h{0}>{1}</h{0}>", level, md_inline(content)));
            index += 1;
            continue;
        }
        if trimmed.starts_with('|') && index + 1 < lines.len() && md_table_divider(lines[index + 1].trim()) {
            close_md_list(&mut out, &mut open_list);
            out.push_str("<table class=\"md-table\"><thead><tr>");
            for cell in md_table_cells(trimmed) {
                out.push_str(&format!("<th>{}</th>", md_inline(&cell)));
            }
            out.push_str("</tr></thead><tbody>");
            index += 2;
            while index < lines.len() && lines[index].trim().starts_with('|') {
                out.push_str("<tr>");
                for cell in md_table_cells(lines[index].trim()) {
                    out.push_str(&format!("<td>{}</td>", md_inline(&cell)));
                }
                out.push_str("</tr>");
                index += 1;
            }
            out.push_str("</tbody></table>");
            continue;
        }
        if trimmed.starts_with('>') {
            close_md_list(&mut out, &mut open_list);
            let mut quote = String::new();
            while index < lines.len() && lines[index].trim().starts_with('>') {
                if !quote.is_empty() { quote.push('\n'); }
                let content = lines[index].trim().strip_prefix('>').unwrap_or("").trim();
                quote.push_str(content);
                index += 1;
            }
            out.push_str(&format!("<blockquote>{}</blockquote>", md_inline(&quote)));
            continue;
        }
        if let Some(content) = md_bullet(trimmed) {
            if open_list != Some("ul") {
                close_md_list(&mut out, &mut open_list);
                out.push_str("<ul>");
                open_list = Some("ul");
            }
            out.push_str(&format!("<li>{}</li>", md_inline(content)));
            index += 1;
            continue;
        }
        if let Some(content) = md_ordered(trimmed) {
            if open_list != Some("ol") {
                close_md_list(&mut out, &mut open_list);
                out.push_str("<ol>");
                open_list = Some("ol");
            }
            out.push_str(&format!("<li>{}</li>", md_inline(content)));
            index += 1;
            continue;
        }
        close_md_list(&mut out, &mut open_list);
        let mut paragraph = String::new();
        while index < lines.len() {
            let current = lines[index].trim();
            if current.is_empty() || md_block_start(current) { break; }
            if !paragraph.is_empty() { paragraph.push('\n'); }
            paragraph.push_str(current);
            index += 1;
        }
        out.push_str(&format!("<p>{}</p>", md_inline(&paragraph)));
    }
    close_md_list(&mut out, &mut open_list);
    format!("<div class=\"md-body\">{}</div>", out)
}

#[cfg(test)]
fn markdown_html(text: &str) -> String {
    format!("<div class=\"edc-section\"><div class=\"edc-body\">{}</div></div>", markdown_body_html(text))
}

/// Android AnkiAudio media name: `easydict-` + MD5(word + audio.tag) + ext.
fn anki_audio_hash(word: &str, tag: &str) -> String {
    format!("easydict-{}", md5_hex(&format!("{}{}", word, tag)))
}

fn md5_hex(input: &str) -> String {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
        5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
        4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
        6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    let k: Vec<u32> = (1..=64)
        .map(|i| ((i as f64).sin().abs() * 4294967296.0).floor() as u32)
        .collect();
    let msg = input.as_bytes();
    let bit_len = (msg.len() as u64).wrapping_mul(8);
    let mut data = msg.to_vec();
    data.push(0x80);
    while data.len() % 64 != 56 { data.push(0); }
    data.extend_from_slice(&bit_len.to_le_bytes());
    let mut a0 = 0x67452301u32;
    let mut b0 = 0xefcdab89u32;
    let mut c0 = 0x98badcfeu32;
    let mut d0 = 0x10325476u32;
    for chunk in data.chunks_exact(64) {
        let mut m = [0u32; 16];
        for i in 0..16 {
            m[i] = u32::from_le_bytes([chunk[i * 4], chunk[i * 4 + 1], chunk[i * 4 + 2], chunk[i * 4 + 3]]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | (!b & d), i),
                16..=31 => ((d & b) | (!d & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | !d), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            let sum = a.wrapping_add(f).wrapping_add(k[i]).wrapping_add(m[g]);
            b = b.wrapping_add(sum.rotate_left(S[i]));
            a = temp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut bytes = Vec::with_capacity(16);
    for word in [a0, b0, c0, d0] {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

fn pick_save_path(parent: *mut c_void, default_name: &str) -> Option<PathBuf> {
    let mut buf: Vec<u16> = default_name.encode_utf16().collect();
    buf.push(0);
    buf.resize(1024, 0);
    let filter: Vec<u16> = "JSON 文件\0*.json\0所有文件\0*.*\0\0".encode_utf16().collect();
    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = parent as _;
    ofn.lpstrFilter = filter.as_ptr();
    ofn.lpstrFile = buf.as_mut_ptr();
    ofn.nMaxFile = buf.len() as u32;
    ofn.Flags = OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
    let ok = unsafe { GetSaveFileNameW(&mut ofn) };
    if ok == 0 { return None; }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(0);
    if end == 0 { return None; }
    Some(PathBuf::from(String::from_utf16_lossy(&buf[..end])))
}

fn pick_open_path(parent: *mut c_void) -> Option<PathBuf> {
    let mut buf = vec![0u16; 1024];
    let filter: Vec<u16> = "JSON 文件\0*.json\0所有文件\0*.*\0\0".encode_utf16().collect();
    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = parent as _;
    ofn.lpstrFilter = filter.as_ptr();
    ofn.lpstrFile = buf.as_mut_ptr();
    ofn.nMaxFile = buf.len() as u32;
    ofn.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR;
    let ok = unsafe { GetOpenFileNameW(&mut ofn) };
    if ok == 0 { return None; }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(0);
    if end == 0 { return None; }
    Some(PathBuf::from(String::from_utf16_lossy(&buf[..end])))
}

fn query_thread(
    rx: Receiver<QueryRequest>,
    tx: Sender<QueryResult>,
    suggest_tx: Sender<SuggestResult>,
    pick_tx: Sender<PickResult>,
) {
    let mut set: Option<Arc<dict_core::DictionarySet>> = None;
    let mut titles: Vec<(u32, String)> = Vec::new();
    // Bounded LRU for suggestions (same eviction idea as dict-core's 24-entry
    // result cache): drop the least-recently-used entry instead of clearing
    // the whole cache when full.
    let mut suggest_cache: std::collections::VecDeque<(String, Vec<String>)> = std::collections::VecDeque::new();
    // Sudachi is deliberately not loaded at startup: it is opened on the first
    // Japanese lookup/lemma/sentence-pick request that actually needs it.
    let mut tokenizer: Option<Arc<jp_tokenizer::JpTokenizer>> = None;
    let mut tokenizer_load_attempted = false;
    let mut pending_queries: std::collections::VecDeque<QueryRequest> = std::collections::VecDeque::new();
    loop {
        let req = match pending_queries.pop_front() {
            Some(r) => r,
            None => match rx.recv() { Ok(r) => r, Err(_) => break },
        };
        while let Ok(next) = rx.try_recv() { pending_queries.push_back(next); }
        // Skip work that has already been superseded by a newer queued request.
        let superseded = match &req {
            QueryRequest::Lookup { id, .. } => pending_queries.iter().any(|r| match r {
                QueryRequest::Lookup { id: n, .. } => n > id,
                QueryRequest::Rebuild { .. } | QueryRequest::ReloadTokenizer => true,
                _ => false,
            }),
            QueryRequest::Suggest { id, .. } => pending_queries.iter().any(|r| matches!(r, QueryRequest::Suggest { id: n, .. } if n > id)),
            QueryRequest::SentencePicks { id, .. } => pending_queries.iter().any(|r| match r {
                QueryRequest::SentencePicks { id: n, .. } => n > id,
                QueryRequest::ReloadTokenizer => true,
                _ => false,
            }),
            _ => false,
        };
        if superseded { continue; }
        match req {
            QueryRequest::Rebuild { set: next, titles: next_titles } => {
                set = Some(next);
                titles = next_titles;
                suggest_cache.clear();
            }
            QueryRequest::ReloadTokenizer => {
                // Do not read the dictionary here: invalidate the cached
                // tokenizer and let the next kana operation load it on demand.
                tokenizer = None;
                tokenizer_load_attempted = false;
                suggest_cache.clear();
                tracing::info!("Sudachi tokenizer invalidated; reloading lazily on demand");
            }
            QueryRequest::Suggest { id, text } => {
                let trimmed = text.trim().to_string();
                let key = trimmed.to_lowercase();
                let items = if let Some(pos) = suggest_cache.iter().position(|(k, _)| *k == key) {
                    let entry = suggest_cache.remove(pos).unwrap();
                    let items = entry.1.clone();
                    suggest_cache.push_back(entry);
                    items
                } else {
                    let items = match &set {
                        Some(s) => {
                            // Android suggestWithLemmas: lemmatize only when the
                            // exact input is not itself a dictionary headword
                            // (prefix suggestions existing does not skip it).
                            let needs_jp = trimmed.chars().any(|c| ('\u{3040}'..='\u{30ff}').contains(&c))
                                && !s.contains_word(&trimmed);
                            if needs_jp {
                                ensure_tokenizer(&mut tokenizer, &mut tokenizer_load_attempted);
                            }
                            let jp = |w: &str| tokenizer.as_ref().map(|t| t.lemmas(w)).unwrap_or_default();
                            s.suggest_with_lemmas(&trimmed, 30, jp)
                        }
                        None => Vec::new(),
                    };
                    if suggest_cache.len() >= 128 {
                        suggest_cache.pop_front();
                    }
                    suggest_cache.push_back((key, items.clone()));
                    items
                };
                let _ = suggest_tx.send(SuggestResult { id, text: trimmed, items });
                win_shell::wake();
            }
            QueryRequest::SentencePicks { id, text, inline } => {
                let sentence = text.trim().to_string();
                let mut picks: Vec<PickItem> = Vec::new();
                let set_ref = set.as_deref();
                let has_kana = sentence.chars().any(|c| ('\u{3040}'..='\u{30ff}').contains(&c));
                let mut need_sudachi = false;
                if !has_kana {
                    // Android Deinflector.words(sentence): alphabetic tokens,
                    // deduplicated case-insensitively, original word first.
                    let mut seen = std::collections::HashSet::new();
                    let mut words: Vec<String> = Vec::new();
                    let mut current = String::new();
                    for ch in sentence.chars() {
                        if ch.is_alphabetic() || ch == '\'' || ch == '\u{2019}' || ch == '-' {
                            current.push(ch);
                        } else if !current.is_empty() {
                            let w = current.trim_matches(|c| c == '\'' || c == '-' || c == '\u{2019}').to_string();
                            current.clear();
                            if !w.is_empty() && seen.insert(w.to_lowercase()) { words.push(w); }
                        }
                    }
                    if !current.is_empty() {
                        let w = current.trim_matches(|c| c == '\'' || c == '-' || c == '\u{2019}').to_string();
                        if !w.is_empty() && seen.insert(w.to_lowercase()) { words.push(w); }
                    }
                    for word in words {
                        let contains = |w: &str| set_ref.map(|s| s.contains_word(w)).unwrap_or(false);
                        if contains(&word) {
                            picks.push(PickItem {
                                word: word.clone(), surface: word, found: true,
                                reading: String::new(), pos: String::new(),
                            });
                        } else {
                            let lemma = dict_core::deinflect_lemmas(&word).into_iter().find(|l| contains(l));
                            match lemma {
                                Some(l) => picks.push(PickItem {
                                    word: l, surface: word, found: true,
                                    reading: String::new(), pos: String::new(),
                                }),
                                None => picks.push(PickItem {
                                    word: word.clone(), surface: word, found: false,
                                    reading: String::new(), pos: String::new(),
                                }),
                            }
                        }
                    }
                } else {
                    // A Japanese sentence picker needs Sudachi: load it lazily
                    // now; if it is not installed surface the download prompt.
                    if !ensure_tokenizer(&mut tokenizer, &mut tokenizer_load_attempted) {
                        need_sudachi = true;
                    } else if let (Some(tok), Some(s)) = (tokenizer.as_ref(), set_ref) {
                        // analyze.py uses SplitMode.C (longest units) and shows
                        // reading_form + part_of_speech for each token.
                        if let Ok(tokens) = tok.tokenize_c(&sentence) {
                            for m in tokens {
                                let surface = m.surface.trim().to_string();
                                if surface.is_empty() { continue; }
                                if m.pos.first().map(|p| p == "補助記号").unwrap_or(false) { continue; }
                                let base = if m.dictionary_form.trim().is_empty() { surface.clone() } else { m.dictionary_form.trim().to_string() };
                                let normalized = m.normalized_form.trim().to_string();
                                let mut word = base.clone();
                                let mut found = s.contains_word(&base);
                                if !found && surface != base && s.contains_word(&surface) {
                                    word = surface.clone();
                                    found = true;
                                }
                                if !found && !normalized.is_empty() && normalized != base && s.contains_word(&normalized) {
                                    word = normalized;
                                    found = true;
                                }
                                let reading = m.reading_form.trim().to_string();
                                let pos = m.pos.iter().filter(|p| !p.is_empty()).cloned().collect::<Vec<_>>().join(" ");
                                picks.push(PickItem { word, surface, found, reading, pos });
                            }
                        }
                    } else {
                        // Tokenizer exists but no enabled dictionary set: still
                        // tokenize so the picker can show tokens; lookups will be
                        // empty and show the not-found placeholder.
                        if let Some(tok) = tokenizer.as_ref() {
                            if let Ok(tokens) = tok.tokenize_c(&sentence) {
                                for m in tokens {
                                    let surface = m.surface.trim().to_string();
                                    if surface.is_empty() { continue; }
                                    if m.pos.first().map(|p| p == "補助記号").unwrap_or(false) { continue; }
                                    let word = if m.dictionary_form.trim().is_empty() { surface.clone() } else { m.dictionary_form.trim().to_string() };
                                    let reading = m.reading_form.trim().to_string();
                                    let pos = m.pos.iter().filter(|p| !p.is_empty()).cloned().collect::<Vec<_>>().join(" ");
                                    picks.push(PickItem { word, surface, found: false, reading, pos });
                                }
                            }
                        }
                    }
                }
                let _ = pick_tx.send(PickResult { id, sentence, picks, need_sudachi, inline });
                win_shell::wake();
            }
            QueryRequest::Lookup { id, text, active_dict, replay } => {
                let trimmed = text.trim().to_string();
                let direct = |word: &str| -> Vec<dict_core::EntryHit> {
                    match &set {
                        Some(s) => match s.lookup(word) {
                            Ok(h) => h,
                            Err(e) => { tracing::warn!(%e, "dictionary lookup failed"); Vec::new() }
                        },
                        None => Vec::new(),
                    }
                };
                // Port of `DictionaryManager.resolveQuery`, in this exact order:
                // 1. the original word itself;
                // 2. word-form restorations (Sudachi for kana input, Yomitan
                //    English rules otherwise), followed by prefix suggestions;
                // 3. pure-kana reading fallback (`词头【读音】`).
                // There is deliberately no sentence/headword truncation: a
                // full sentence that has no entry must fall through to the
                // "在线翻译" state instead of matching an unrelated prefix.
                let mut resolve = |word: &str| -> (String, Vec<dict_core::EntryHit>) {
                    let hits = direct(word);
                    if !hits.is_empty() {
                        return (word.to_string(), hits);
                    }
                    let mut candidates: Vec<String> = Vec::new();
                    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
                    let push = |candidate: String, out: &mut Vec<String>, seen: &mut std::collections::HashSet<String>| {
                        if !candidate.is_empty() && seen.insert(candidate.to_lowercase()) {
                            out.push(candidate);
                        }
                    };
                    if word.chars().any(|c| ('\u{3040}'..='\u{30ff}').contains(&c)) {
                        if ensure_tokenizer(&mut tokenizer, &mut tokenizer_load_attempted) {
                            if let Some(tok) = tokenizer.as_ref() {
                                for lemma in tok.lemmas(word) {
                                    push(lemma, &mut candidates, &mut seen);
                                }
                            }
                        }
                    } else {
                        for lemma in dict_core::deinflect_lemmas(word) {
                            push(lemma, &mut candidates, &mut seen);
                        }
                    }
                    if let Some(s) = &set {
                        for candidate in s.suggest(word, 8) {
                            push(candidate, &mut candidates, &mut seen);
                        }
                    }
                    for candidate in candidates {
                        let hits = direct(&candidate);
                        if !hits.is_empty() {
                            return (candidate, hits);
                        }
                    }
                    (word.to_string(), Vec::new())
                };
                let (mut word, mut hits) = resolve(&trimmed);
                if hits.is_empty() {
                    if let Some(s) = &set {
                        if let Ok(Some((key, reading_hits))) = s.lookup_by_reading(&trimmed) {
                            word = key;
                            hits = reading_hits;
                        }
                    }
                }
                let display_word = hits.iter()
                    .find(|h| active_dict.is_none_or(|d| d == h.dict_id))
                    .map(|h| if h.key.trim().is_empty() { word.clone() } else { h.key.trim().to_string() })
                    .unwrap_or_else(|| word.clone());
                let mut sections: Vec<Section> = Vec::new();
                for hit in hits {
                    if active_dict.is_some_and(|d| d != hit.dict_id) { continue; }
                    let title = titles.iter().find(|t| t.0 == hit.dict_id).map(|t| t.1.clone())
                        .unwrap_or_else(|| hit.dict_id.to_string());
                    if let Some(section) = sections.iter_mut().find(|s| s.dict_id == hit.dict_id) {
                        section.entries.push(hit.html);
                    } else {
                        sections.push(Section {
                            dict_id: hit.dict_id, title, entries: vec![hit.html], plain_text: false,
                        });
                    }
                }
                let _ = tx.send(QueryResult { id, word: display_word, replay, sections });
                win_shell::wake();
            }
        }
    }
}

fn translate_thread(rx: Receiver<TranslateRequest>, tx: Sender<TranslateResult>, locale: String) {
    // Each translation runs on its own short-lived thread so a slow/stalled
    // request (blocking HTTP, up to the read timeout) never delays a newer
    // request; stale results are discarded on the UI thread by id.
    while let Ok(mut req) = rx.recv() {
        while let Ok(newer) = rx.try_recv() { req = newer; }
        let tx = tx.clone();
        let locale = locale.clone();
        std::thread::spawn(move || {
            let translator = extras::online::Translator::new(req.proxy.as_deref());
            let result = match req.engine.as_ref() {
                Some(engine) => match translator.translate(engine, &req.text, &locale) {
                    Ok(text) => TranslateResult {
                        id: req.id, text: Some(text), engine: Some(engine.name.clone()), error: None,
                    },
                    Err(e) => {
                        tracing::warn!(%e, "online translation failed");
                        TranslateResult {
                            id: req.id, text: None, engine: None, error: Some(e.to_string()),
                        }
                    }
                },
                None => TranslateResult {
                    id: req.id, text: None, engine: None,
                    error: Some("no online translation engine is enabled".into()),
                },
            };
            let _ = tx.send(result);
            // Wake strictly after publishing the result: a wake before send
            // lets the UI loop drain an empty channel and then sleep. With no
            // periodic timer that would strand the result until another event.
            win_shell::wake();
        });
    }
}

/// Android checks OnlineEngines.firstEnabled before offering the link.
fn online_engine_enabled(locale: &str) -> bool {
    let path = storage::data_dir().join("online_engines.json");
    extras::online::EngineStore::open(&path, locale)
        .map(|s| s.first_enabled().is_some())
        .unwrap_or(false)
}

/// Settings -> Network edits the engine list in OnlineEngineSettingsActivity;
/// the old single-checkbox helper is gone. This remains for startup detection
/// of whether any online engine is enabled.

/// The release binary is a GUI subsystem application: there is no console
/// attached, so `tracing` has to write to a file. Falls back to stderr (a
/// no-op for the GUI subsystem, harmless) when the log file cannot be opened.
fn init_logging() {
    let path = storage::data_dir().join("app.log");
    match std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        Ok(file) => {
            tracing_subscriber::fmt()
                .with_max_level(tracing::Level::INFO)
                .with_writer(std::sync::Mutex::new(file))
                .init();
        }
        Err(e) => {
            tracing_subscriber::fmt().with_max_level(tracing::Level::INFO).init();
            tracing::warn!(%e, path = %path.display(), "app.log unavailable");
        }
    }
}

fn main() -> anyhow::Result<()> {
    if std::env::args().any(|arg| arg == "--ul-renderer-child") {
        std::process::exit(ul_child_host::run_child());
    }
    storage::ensure_data_dir()?;
    init_logging();
    let (config, db) = storage::open_default()?;
    win_shell::set_double_click_window_ms(config.double_click_window_ms);
    if let Err(e) = win_shell::sync_autostart(config.autostart) {
        tracing::warn!(%e, enabled = config.autostart, "sync autostart registry failed");
    }

    let (query_tx, query_rx) = unbounded::<QueryRequest>();
    let (result_tx, result_rx) = unbounded::<QueryResult>();
    let (suggest_tx, suggest_rx) = unbounded::<SuggestResult>();
    let (pick_tx, pick_rx) = unbounded::<PickResult>();
    let (translate_tx, translate_rx) = unbounded::<TranslateRequest>();
    let (translate_result_tx, translate_result_rx) = unbounded::<TranslateResult>();
    let (ocr_req_tx, ocr_req_rx) = unbounded::<OcrRequest>();
    let (ocr_res_tx, ocr_res_rx) = unbounded::<OcrResult>();
    let url_rx = ul_child_host::subscribe_urls();
    let sound_rx = ul_child_host::subscribe_sounds();
    let selection_rx = ul_child_host::subscribe_selections();
    // Child broker callbacks (navigation, dictionary JS audio, context-menu
    // selection) enqueue into these channels; post WM_APP_WAKE after each
    // enqueue so the event-driven loop drains them.
    ul_child_host::set_wake_hook(win_shell::wake);

    let docs = db.list()?;
    let set = Arc::new(dict_core::open_docs(&docs).unwrap_or_else(|e| {
        tracing::warn!(%e, "no dictionaries opened");
        dict_core::open_docs(&[]).expect("empty dictionary set")
    }));
    let titles = set.titles();
    let dicts = Arc::new(RwLock::new(Arc::clone(&set)));

    let query_sender = query_tx.clone();
    std::thread::spawn(move || query_thread(query_rx, result_tx, suggest_tx, pick_tx));
    std::thread::spawn(move || ocr_thread(ocr_req_rx, ocr_res_tx));
    let locale = match win_shell::system_lang() {
        win_shell::Lang::ZhCn => "zh".to_string(),
        win_shell::Lang::En => "en".to_string(),
    };
    let online_engines: Vec<extras::online::Engine> =
        extras::online::EngineStore::open(storage::data_dir().join("online_engines.json"), &locale)
            .map(|store| store.list().to_vec())
            .unwrap_or_default();
    let has_online_engine = online_engines.iter().any(|e| e.enabled);
    let local_voices: Arc<Mutex<Vec<win_shell::LocalVoiceOption>>> = Arc::new(Mutex::new(Vec::new()));
    {
        let slot = Arc::clone(&local_voices);
        std::thread::spawn(move || {
            let list: Vec<win_shell::LocalVoiceOption> = extras::tts::LocalTts::voices()
                .into_iter()
                .map(|v| win_shell::LocalVoiceOption { name: v.name, culture: v.culture })
                .collect();
            if let Ok(mut guard) = slot.lock() { *guard = list; }
        });
    }
    let thread_locale = locale.clone();
    std::thread::spawn(move || translate_thread(translate_rx, translate_result_tx, thread_locale));
    let _ = query_sender.send(QueryRequest::Rebuild { set, titles: titles.clone() });

    let mut history = db.history_recent(50).unwrap_or_default();
    history.reverse(); // back/forward stack is oldest -> newest
    let history_index = history.len().saturating_sub(1);
    let saved_size = (config.window_width, config.window_height);
    let saved_main_size = (config.main_window_width, config.main_window_height);
    let initial_theme = Theme::from_mode(&config.theme_mode);
    let quick_hotkey = config.quick_hotkey.clone();
    let main_hotkey = config.main_hotkey.clone();
    let ocr_hotkey = config.ocr_hotkey.clone();
    let sink = AppSink {
        query_tx, result_rx, suggest_rx, pick_rx, translate_tx, translate_rx: translate_result_rx, url_rx, sound_rx, selection_rx,
        ocr_req_tx, ocr_res_rx, next_ocr_id: 0, latest_ocr_id: 0,
        next_id: 0, latest_id: 0, next_suggest_id: 0, latest_suggest_id: 0,
        next_pick_id: 0, latest_pick_id: 0,
        next_inline_id: 0, latest_inline_id: 0,
        pending_suggest: None, theme: initial_theme,
        pronouncer: Arc::new(build_pronouncer(&config)),
        anki_client: extras::anki::Client::new(&config.anki.endpoint, None),
        config, db, dicts, titles,
        host: None, in_event: false, pending_events: std::collections::VecDeque::new(), dpi: 96,
        current_word: String::new(), current_sections: Vec::new(), result_released: false, online_text: None,
        online_engine: None,
        online_phase: OnlinePhase::Idle, has_online_engine, online_engines,
        local_voices, closed_to_tray: false, tray_view_destroy_deadline: None,
        web_hidden_at: None, web_purged: false,
        notifications: Arc::new(Mutex::new(Vec::new())),
        sidebar_cache_tab: None, sidebar_cache: Vec::new(),
        sidebar_history_count: 0, sidebar_favorite_count: 0,
        sidebar_cache_dirty: true,
        dict_temp_ids: std::collections::HashMap::new(),
        settings_queue: Arc::new(Mutex::new(Vec::new())),
        locale: locale.clone(),
        history, history_index, main_mode: false, main_tab: MainTab::History,
        picker: None, synthetic_suggest: Vec::new(), pending_anki_context: None,
        active_dict: None,
        force_full_paint: true, popup_visible: false,
        last_url: String::new(), last_url_at: Instant::now(),
        doc_url: String::new(), suppress_url_echo: None,
        sidebar_scroll: 0, sidebar_hover_row: None, sidebar_hover_tab: None,
        native_scroll: 0, native_max_scroll: 0, native_link_rect: None, native_scissors_rect: None,
        native_hover: 0,
        inline_token_word: None,
        inline_tokens: Vec::new(),
        inline_token_loading: false,
        inline_token_need_sudachi: false,
        native_token_hover: None,
        native_token_rects: Vec::new(),
        inline_edit: None,
        inline_edit_width: 0,
        native_edit_icon_rect: None,
        native_sentence_rect: None,
        native_edit_text_width: 0,
        native_edit_hover: false,
        web_visible: false,
    };
    let mut shell = match Shell::new(Box::new(sink)) {
        Ok(s) => s,
        Err(win_shell::Error::AlreadyRunning) => {
            let zh = win_shell::system_lang() == win_shell::Lang::ZhCn;
            let text = if zh {
                "EasyDict 已在运行。请从系统托盘图标打开主窗口。"
            } else {
                "EasyDict is already running. Open it from the system tray icon."
            };
            win_shell::show_message(std::ptr::null_mut(), text, win_shell::strings().app_title, false);
            return Err(win_shell::Error::AlreadyRunning.into());
        }
        Err(e) => {
            tracing::warn!(%e, "shell startup failed");
            return Err(e.into());
        }
    };
    // Only the size is persisted; the position always follows the cursor.
    if saved_size.0 > 0 && saved_size.1 > 0 {
        shell.set_popup_size(saved_size.0, saved_size.1);
    }
    if saved_main_size.0 > 0 && saved_main_size.1 > 0 {
        shell.set_main_size(saved_main_size.0, saved_main_size.1);
    }
    shell.set_theme(initial_theme);
    set_hotkeys(&quick_hotkey, &main_hotkey, &ocr_hotkey);
    let _ = HOST_HWND.set(shell.host() as usize);
    let _ = POPUP_HWND.set(shell.popup() as usize);
    shell.run()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_path_strips_virtual_res_root() {
        assert_eq!(resource_path("res/img/spkr_r.png"), "img/spkr_r.png");
        assert_eq!(resource_path("/res/img/spkr_r.png"), "img/spkr_r.png");
        assert_eq!(resource_path("img/spkr_r.png"), "img/spkr_r.png");
        assert_eq!(resource_path("res/img/res/x.png"), "img/res/x.png");
    }

    #[test]
    fn view_metrics_keep_surface_in_physical_pixels() {
        let config = storage::Config::default();
        // Every viewport is inset from the outer 1 px frame (left/right/bottom)
        // so WS_CLIPCHILDREN cannot hide the parent-painted window border.
        let (w, h, scale, top, left) = view_metrics(&config, 96, (920, 600), false);
        assert_eq!((w, h, top, left), (918, 555, 44, 1));
        assert_eq!(scale, 1.0);
        assert_eq!((w as f64 * scale, h as f64 * scale), (918.0, 555.0));

        let (w, h, scale, top, left) = view_metrics(&config, 120, (1150, 750), false);
        assert_eq!((w, h, scale, top, left), (1148, 694, 1.25, 55, 1));

        let (w, h, scale, top, left) = view_metrics(&config, 192, (1840, 1200), false);
        assert_eq!((w, h, scale, top, left), (1838, 1111, 2.0, 88, 1));

        // 150% scaling as observed on the test machine: the surface must
        // match the physical client area, not be divided by device_scale.
        let (w, h, scale, top, left) = view_metrics(&config, 144, (1096, 936), false);
        assert_eq!((w, h, scale, top, left), (1094, 869, 1.5, 66, 1));

        // Main mode reserves the self-drawn sidebar and splitter on the left,
        // and the same outer border on the right/bottom.
        let (w, h, scale, top, left) = view_metrics(&config, 96, (1200, 600), true);
        assert_eq!((w, h, scale, top, left), (871, 555, 1.0, 44, 328));
    }

    #[test]
    fn zoom_changes_page_units_not_surface_size() {
        let mut config = storage::Config::default();
        config.zoom_percent = 125;
        let (w, h, scale, _, _) = view_metrics(&config, 96, (920, 600), false);
        assert_eq!((w, h, scale), (918, 555, 1.25));
    }

    #[test]
    fn markdown_html_escapes_and_renders_headings() {
        let html = markdown_html("## Translation\nhello <world>\n\n## Grammar");
        assert!(html.contains("<h3>Translation</h3>"));
        assert!(html.contains("hello &lt;world&gt;"));
        assert!(html.contains("<h3>Grammar</h3>"));
    }

    #[test]
    fn markdown_supports_blocks_and_inline() {
        let html = markdown_html("# 标题\n\n- **粗体** 与 *斜体*\n- `code`\n\n> 引用\n\n| A | B |\n|---|---|\n| 1 | 2 |\n\n[链接](https://example.com)");
        assert!(html.contains("<h2>标题</h2>"));
        assert!(html.contains("<ul><li><strong>粗体</strong> 与 <em>斜体</em></li>"));
        assert!(html.contains("<code>code</code>"));
        assert!(html.contains("<blockquote>引用</blockquote>"));
        assert!(html.contains("<table class=\"md-table\">"));
        assert!(html.contains("<a href=\"https://example.com\">链接</a>"));
    }

    #[test]
    fn md5_matches_reference_vectors() {
        assert_eq!(md5_hex(""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex("abc"), "900150983cd24fb0d6963f7d28e17f72");
    }

    #[test]
    fn doc_rows_only_cover_mdx() {
        let docs = vec![
            storage::DictDoc {
                id: 1, path: PathBuf::from("a.mdx"), title: "A".into(), enabled: true,
                sort_order: 0, kind: storage::DocKind::Mdx, size_bytes: 10,
            },
            storage::DictDoc {
                id: 2, path: PathBuf::from("a.css"), title: "A".into(), enabled: true,
                sort_order: 1, kind: storage::DocKind::Css, size_bytes: 10,
            },
        ];
        let rows = dictionary_rows(&docs);
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].id, rows[0].name.as_str()), (1, "a.mdx"));
    }
}
