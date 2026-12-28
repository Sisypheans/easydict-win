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
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant};

use crossbeam_channel::{Receiver, Sender, unbounded};
use dict_core::DictSource;
use entry_render::{Providers, RenderOptions, Section, escape_html, render};
use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::Graphics::Gdi::InvalidateRect;
use windows_sys::Win32::UI::WindowsAndMessaging::{GetClientRect, SW_SHOWNORMAL};
use win_shell::{
    DictRow, DictionaryOp, EventSink, SettingsValues, Shell, ShellEvent,
    Theme, TopbarAction, set_search_text, show_settings,
};

static HOST_HWND: OnceLock<usize> = OnceLock::new();
static POPUP_HWND: OnceLock<usize> = OnceLock::new();

fn host_hwnd() -> *mut c_void { HOST_HWND.get().copied().unwrap_or(0) as *mut c_void }
fn popup_hwnd() -> *mut c_void { POPUP_HWND.get().copied().unwrap_or(0) as *mut c_void }

/// Virtual `file:///res/...` namespace served by the imported dictionaries.
struct DictBacking {
    dicts: Arc<RwLock<Arc<dict_core::DictionarySet>>>,
}

impl ul_host::ResourceBacking for DictBacking {
    fn exists(&self, path: &str) -> bool { self.read(path).is_some() }
    fn read(&self, path: &str) -> Option<Vec<u8>> {
        let set = self.dicts.read().ok()?;
        set.resource(path).ok().flatten()
    }
}

enum QueryRequest {
    Lookup { id: u64, text: String, active_dict: Option<u32> },
    Rebuild { set: Arc<dict_core::DictionarySet>, titles: Vec<(u32, String)> },
}

#[derive(Debug)]
struct QueryResult {
    id: u64,
    word: String,
    sections: Vec<Section>,
}

#[derive(Debug)]
struct TranslateRequest { id: u64, text: String }

#[derive(Debug)]
struct TranslateResult { id: u64, text: Option<String>, error: Option<String> }

/// Android's EntryActivity empty states: not-found link, translating spinner
/// text, and failure text that keeps the link available for a retry.
#[derive(Debug, Clone, PartialEq, Eq)]
enum OnlinePhase {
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
    let mut settings = TtsSettings::default();
    settings.auto_pronounce = config.tts.auto_pronounce;
    settings.volume = config.tts.volume;
    settings.proxy = if config.online.proxy.is_empty() { None } else { Some(config.online.proxy.clone()) };
    settings.cache_root = storage::data_dir();
    let mut languages = std::collections::HashMap::new();
    let tags = if config.tts.voice.is_empty() { vec!["en-US".to_string()] } else { vec![config.tts.voice.clone()] };
    for engine in Engine::ALL { languages.insert(engine, tags.clone()); }
    let order = match config.tts.online_engine.as_str() {
        "microsoft" => vec![Engine::Microsoft, Engine::Local, Engine::Baidu],
        "baidu" => vec![Engine::Baidu, Engine::Microsoft, Engine::Local],
        "local" => vec![Engine::Local, Engine::Microsoft, Engine::Baidu],
        _ => Engine::ALL.to_vec(),
    };
    settings.engine_order = order.clone();
    settings.enabled_engines = order;
    settings.languages = languages;
    settings.baidu = BaiduCredentials::default();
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
    (46.0 * (dpi.max(48) as f64 / 96.0)).round() as i32
}

fn view_metrics(config: &storage::Config, dpi: u32, client: (u32, u32)) -> (u32, u32, f64, i32) {
    let zoom = (config.zoom_percent as f64 / 100.0).max(0.5);
    let dpi_scale = dpi.max(48) as f64 / 96.0;
    // Ultralight's CPU surface (BitmapSurface or our DIBSurface) has exactly
    // the width/height passed to ulCreateView / ulViewResizeWithScale;
    // device_scale only converts page units into those surface pixels.
    // Passing physical client pixels makes the surface cover the whole
    // viewport below the native top bar at any DPI or zoom.
    let scale = (dpi_scale * zoom).max(0.5);
    let top = topbar_height(dpi);
    let width = client.0.max(1);
    let height = (client.1 as i32 - top).max(1) as u32;
    (width, height, scale, top)
}

/// Keep the Ultralight view in sync with the real popup client rect.
fn apply_view_metrics(host: &mut ul_host::UlHost, config: &storage::Config, dpi: u32) {
    let client = popup_client_size();
    let (w, h, scale, top) = view_metrics(config, dpi, client);
    host.resize(w, h, scale);
    host.set_viewport_top(top);
    tracing::info!(
        dpi, client_w = client.0, client_h = client.1,
        view_w = w, view_h = h, scale, top, "view metrics"
    );
}

struct AppSink {
    query_tx: Sender<QueryRequest>,
    result_rx: Receiver<QueryResult>,
    translate_tx: Sender<TranslateRequest>,
    translate_rx: Receiver<TranslateResult>,
    url_rx: Receiver<String>,
    next_id: u64,
    latest_id: u64,
    theme: Theme,
    config: storage::Config,
    db: storage::Db,
    dicts: Arc<RwLock<Arc<dict_core::DictionarySet>>>,
    titles: Vec<(u32, String)>,
    host: Option<ul_host::UlHost>,
    dpi: u32,
    pronouncer: Arc<extras::tts::Pronouncer>,
    anki_client: extras::anki::Client,
    current_word: String,
    current_sections: Vec<Section>,
    online_text: Option<String>,
    online_phase: OnlinePhase,
    has_online_engine: bool,
    locale: String,
    history: Vec<String>,
    history_index: usize,
    active_dict: Option<u32>,
    warmup_pending: bool,
    /// Next WM_PAINT must blit the whole surface: incremental dirty rects
    /// assume the previous frame is still on screen after a resize.
    force_full_paint: bool,
    /// Mirrors the shell's popup visibility so Tick does not drive the CPU
    /// renderer at 60 Hz while the popup is hidden.
    popup_visible: bool,
    last_purge: Instant,
    last_url: String,
    last_url_at: Instant,
}

impl AppSink {
    fn submit(&mut self, text: String) {
        let cleaned = entry_render::sanitize_selection(&text);
        if cleaned.is_empty() { return; }
        self.next_id += 1;
        self.latest_id = self.next_id;
        self.online_text = None;
        self.online_phase = OnlinePhase::Idle;
        self.current_word = cleaned.clone();
        set_search_text(&cleaned);
        let _ = self.query_tx.send(QueryRequest::Lookup {
            id: self.next_id, text: cleaned, active_dict: self.active_dict,
        });
    }

    fn ensure_host(&mut self) {
        if self.host.is_some() { return; }
        let (width, height, scale, top) = view_metrics(&self.config, self.dpi, popup_client_size());
        let mut cfg = ul_host::UlConfig {
            sdk_dir: sdk_dir(),
            cache_dir: storage::data_dir().join("cache"),
            log_path: storage::data_dir().join("ultralight.log"),
            width, height, device_scale: scale, viewport_top: top,
            ..Default::default()
        };
        cfg.max_fps = 60;
        match ul_host::UlHost::new(cfg) {
            Ok(host) => {
                ul_host::set_resource_backing(Arc::new(DictBacking { dicts: Arc::clone(&self.dicts) }));
                tracing::info!(version = %host.sdk().version(), "Ultralight host ready");
                self.host = Some(host);
                self.force_full_paint = true;
                self.render_current();
            }
            Err(e) => tracing::error!(%e, "Ultralight host unavailable"),
        }
    }

    /// Rebuild the page on the UI thread from the current sections.
    fn render_current(&mut self) {
        // Build the page from immutable state first; only the final
        // load_html needs the exclusive borrow of the Ultralight host.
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
        let mut html = render(&self.current_sections, &providers, RenderOptions {
            show_anki_button: self.config.anki.enabled,
        });
        if self.current_sections.is_empty() {
            // Android's EntryActivity.showNotFound / showOnlineResult replace
            // the whole entry view; there is no second "empty" message.
            let replacement = if self.online_text.is_some() {
                String::new()
            } else {
                self.online_state_html()
            };
            html = html.replace(EMPTY_STATE_MARKUP, &replacement);
        }
        let mut extra = String::new();
        if let Some(text) = &self.online_text {
            extra.push_str(&markdown_html(text));
        }
        if !extra.is_empty() {
            html = html.replace("</body>", &format!("{extra}</body>"));
        }
        if let Some(host) = self.host.as_mut() {
            host.load_html(&html);
        }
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
            OnlinePhase::Idle => {
                out.push_str(&format!("<p>{}</p>", escape_html(&fill(t.online_not_found, &word))));
                if self.has_online_engine {
                    out.push_str(&link());
                } else {
                    out.push_str(&format!("<p>{}</p>", escape_html(t.online_no_engine)));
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

    fn poll_results(&mut self) {
        while let Ok(result) = self.result_rx.try_recv() {
            if result.id != self.latest_id { continue; }
            self.current_sections = result.sections;
            self.render_current();
            if self.current_word.is_empty() { continue; }
            let _ = self.db.history_add(&result.word);
            // Navigation re-selects an existing entry instead of appending,
            // so back/forward stay consistent with the SQLite history.
            if let Some(pos) = self.history.iter().rposition(|w| w == &result.word) {
                self.history_index = pos;
            } else {
                self.history.push(result.word.clone());
                self.history_index = self.history.len() - 1;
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
            match (result.text, result.error) {
                (Some(text), _) => {
                    self.online_text = Some(text);
                    self.online_phase = OnlinePhase::Idle;
                }
                (None, Some(error)) => {
                    self.online_phase = OnlinePhase::Failed(error);
                }
                _ => {}
            }
            self.render_current();
        }
    }

    fn poll_urls(&mut self) {
        while let Ok(url) = self.url_rx.try_recv() {
            // OnChangeURL and BeginLoading can both report the same link.
            if url == self.last_url && self.last_url_at.elapsed() < Duration::from_millis(300) {
                continue;
            }
            self.last_url = url.clone();
            self.last_url_at = Instant::now();
            let lower = url.to_ascii_lowercase();
            if let Some(key) = url.strip_prefix("sound://").or_else(|| url.strip_prefix("entry://")) {
                if lower.starts_with("sound://") {
                    let key = key.trim();
                    if let Ok(set) = self.dicts.read() {
                        if let Ok(Some(bytes)) = set.resource(key) {
                            self.pronouncer.play_mdd(&bytes);
                        } else {
                            tracing::debug!(%key, "dictionary audio not found");
                        }
                    }
                } else {
                    self.submit(key.to_string());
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
            } else if lower.starts_with("app://translate") {
                let id = self.latest_id;
                let text = self.current_word.clone();
                if !text.is_empty() && self.online_phase != OnlinePhase::Translating {
                    self.online_text = None;
                    self.online_phase = OnlinePhase::Translating;
                    self.render_current();
                    let _ = self.translate_tx.send(TranslateRequest { id, text });
                }
            }
        }
    }

    /// Pronunciation and Anki media upload must never block the UI thread.
    fn speak_async(&self, word: String, title: Option<String>, auto: bool) {
        let pronouncer = Arc::clone(&self.pronouncer);
        std::thread::spawn(move || {
            let outcome = if auto {
                pronouncer.auto_speak(&word, title.as_deref())
            } else {
                pronouncer.speak_text(&word, title.as_deref())
            };
            tracing::debug!(?outcome, "pronounce finished");
        });
    }

    /// Android's `AnkiBridge.edAnki(index)`: add only the chosen dictionary's
    /// entries, keeping that dictionary's stylesheet in the card.
    fn add_anki_note(&mut self, section_index: Option<usize>) {
        let chosen: Vec<&Section> = match section_index.and_then(|i| self.current_sections.get(i)) {
            Some(section) => vec![section],
            None => self.current_sections.iter().collect(),
        };
        let groups: Vec<extras::anki::EntryGroup> = chosen.iter().map(|s| {
            extras::anki::EntryGroup {
                dict_title: s.title.clone(), dict_id: s.dict_id.to_string(), entries: s.entries.clone(),
            }
        }).collect();
        let set = self.dicts.read().ok().map(|g| Arc::clone(&g));
        let style_provider = move |dict_id: &str, href: &str| -> Option<String> {
            let set = set.as_ref()?;
            set.stylesheet(dict_id.parse().unwrap_or(0), href)
        };
        let fields = extras::anki::build_multi(
            &self.current_word, &groups, "", &self.current_word, Some(&style_provider),
        );
        let word = self.current_word.clone();
        let client = self.anki_client.clone();
        let pronouncer = Arc::clone(&self.pronouncer);
        std::thread::spawn(move || {
            let audio = pronouncer.synthesize_for_anki(&word, None);
            let owned = audio.map(|a| (format!("easydict-{}.{}", a.tag, a.extension), a.bytes));
            let attachment = owned.as_ref().map(|(n, b)| (n.as_str(), b.as_slice()));
            let tags = vec!["easydict".to_string()];
            match client.add_easydict_note(fields, &tags, attachment) {
                Ok(id) => tracing::info!(id, "Anki note added"),
                Err(e) => tracing::warn!(%e, "Anki note failed"),
            }
        });
    }

    fn rebuild_dicts(&mut self) {
        let docs = match self.db.list() { Ok(d) => d, Err(e) => { tracing::warn!(%e, "list dictionaries failed"); return; } };
        match dict_core::open_docs(&docs) {
            Ok(set) => {
                let set = Arc::new(set);
                self.titles = set.titles();
                if let Ok(mut guard) = self.dicts.write() { *guard = Arc::clone(&set); }
                let _ = self.query_tx.send(QueryRequest::Rebuild { set, titles: self.titles.clone() });
                ul_host::set_resource_backing(Arc::new(DictBacking { dicts: Arc::clone(&self.dicts) }));
            }
            Err(e) => tracing::warn!(%e, "open dictionaries failed"),
        }
    }

    fn open_settings(&mut self) {
        let config = &self.config;
        let values = SettingsValues {
            double_click_window_ms: config.double_click_window_ms,
            zoom_percent: config.zoom_percent,
            renderer_idle_timeout_seconds: config.renderer_idle_timeout_seconds,
            warm_up_renderer: config.warm_up_renderer,
            proxy: config.online.proxy.clone(),
            anki_endpoint: config.anki.endpoint.clone(),
            anki_deck: config.anki.deck.clone(),
            anki_model: config.anki.model.clone(),
            anki_enabled: config.anki.enabled,
            volume_percent: (config.tts.volume * 100.0).round() as u32,
            auto_pronounce: config.tts.auto_pronounce,
            online_engine_enabled: self.has_online_engine,
        };
        // Android's DictionaryManager.list() filters out resources,
        // stylesheets and scripts: one row in the manager is one MDX, with
        // its .mdd/.css/.js companions attached by base name.
        let rows = dictionary_rows(&self.db.list().unwrap_or_default());
        let result = match show_settings(host_hwnd(), values, rows) {
            Ok(r) => r,
            Err(e) => { tracing::warn!(%e, "settings window failed"); return; }
        };
        if !result.saved { return; }
        let v = result.values;
        let c = &mut self.config;
        c.double_click_window_ms = v.double_click_window_ms;
        c.zoom_percent = v.zoom_percent;
        c.renderer_idle_timeout_seconds = v.renderer_idle_timeout_seconds;
        c.warm_up_renderer = v.warm_up_renderer;
        c.online.proxy = v.proxy.clone();
        c.tts.volume = v.volume_percent as f32 / 100.0;
        c.tts.auto_pronounce = v.auto_pronounce;
        c.anki.endpoint = v.anki_endpoint;
        c.anki.deck = v.anki_deck;
        c.anki.model = v.anki_model;
        c.anki.enabled = v.anki_enabled;
        if let Err(e) = c.save(&storage::config_path()) { tracing::warn!(%e, "save config failed"); }
        if v.online_engine_enabled != self.has_online_engine {
            if set_online_engine_enabled(&self.locale, v.online_engine_enabled) {
                self.has_online_engine = v.online_engine_enabled;
                self.render_current();
            }
        }
        self.anki_client = extras::anki::Client::new(&self.config.anki.endpoint, None);
        self.pronouncer = Arc::new(build_pronouncer(&self.config));
        for op in result.operations {
            let outcome = match op {
                DictionaryOp::Import(path) => self.db.import(&path).map(|_| ()),
                DictionaryOp::Remove(id) => self.db.remove_with_resources(id).map(|_| ()),
                DictionaryOp::SetEnabled(id, enabled) => self.db.set_enabled(id, enabled),
                DictionaryOp::Reorder(ids) => self.db.reorder(&ids),
            };
            if let Err(e) = outcome { tracing::warn!(%e, "dictionary operation failed"); }
        }
        self.rebuild_dicts();
        if let Some(host) = self.host.as_mut() {
            apply_view_metrics(host, &self.config, self.dpi);
        }
        self.force_full_paint = true;
        self.render_current();
    }
}

impl EventSink for AppSink {
    fn on_event(&mut self, event: ShellEvent) {
        match event {
            ShellEvent::DoubleCopy { text, cursor } => {
                tracing::debug!(?cursor, "double Ctrl+C");
                self.ensure_host();
                self.submit(text);
            }
            ShellEvent::Shown { .. } => {
                self.popup_visible = true;
                self.force_full_paint = true;
                set_search_text(&self.current_word);
                self.ensure_host();
            }
            ShellEvent::Hidden => {
                self.popup_visible = false;
                // Do not invalidate latest_id here: a translation started by
                // a click can finish after the popup auto-hides, and the next
                // lookup must still show that result.
                if let Some(host) = self.host.as_mut() {
                    host.unfocus();
                    if self.last_purge.elapsed().as_secs() > self.config.renderer_idle_timeout_seconds as u64 {
                        host.purge_memory();
                        self.last_purge = Instant::now();
                    }
                }
                self.pronouncer.stop();
            }
            ShellEvent::Interactive => { if let Some(host) = self.host.as_mut() { host.focus(); } }
            ShellEvent::ToggleDrawer => self.open_settings(),
            ShellEvent::Topbar(action) => match action {
                TopbarAction::HistoryBack => {
                    if self.history_index > 0 { self.history_index -= 1; }
                    if let Some(word) = self.history.get(self.history_index).cloned() { self.submit(word); }
                }
                TopbarAction::HistoryForward => {
                    if self.history_index + 1 < self.history.len() { self.history_index += 1; }
                    if let Some(word) = self.history.get(self.history_index).cloned() { self.submit(word); }
                }
                TopbarAction::Pronounce => {
                    let word = self.current_word.clone();
                    let title = self.current_sections.first().map(|s| s.title.clone());
                    self.speak_async(word, title, false);
                }
                TopbarAction::Favorite => {
                    let word = self.current_word.clone();
                    if self.db.is_favorite(&word) { let _ = self.db.favorite_remove(&word); }
                    else { let _ = self.db.favorite_add(&word, None, None); }
                }
                // Pin state is owned by the shell (it gates WM_MOUSELEAVE).
                TopbarAction::Pin => tracing::debug!("pin toggled"),
                TopbarAction::Settings => self.open_settings(),
                // Handled by the shell as a popup hide; reaching here means
                // an unexpected path, so log instead of exiting the process.
                TopbarAction::MinimizeToTray | TopbarAction::Close => {
                    tracing::debug!("topbar close/minimize ignored in app sink");
                }
            },
            ShellEvent::SearchSubmit { text } => self.submit(text),
            ShellEvent::Resized { .. } => {
                self.force_full_paint = true;
                if let Some(host) = self.host.as_mut() {
                    // Ultralight reflows the existing page on view resize;
                    // reloading HTML on every WM_SIZE step is expensive and
                    // disturbs the WebCore surface while resizing. WM_PAINT
                    // renders the resized view right before blitting.
                    apply_view_metrics(host, &self.config, self.dpi);
                }
            }
            ShellEvent::SizeCommitted => {
                let (w, h) = popup_client_size();
                self.config.window_width = w as i32;
                self.config.window_height = h as i32;
                if let Err(e) = self.config.save(&storage::config_path()) {
                    tracing::warn!(%e, "save window size failed");
                }
            }
            ShellEvent::DpiChanged { dpi } => {
                self.dpi = dpi;
                self.force_full_paint = true;
                if let Some(host) = self.host.as_mut() {
                    apply_view_metrics(host, &self.config, dpi);
                }
            }
            ShellEvent::Repaint { hdc, viewport } => {
                if viewport {
                    if let Some(host) = self.host.as_mut() {
                        // AppCore's WindowWin::Paint: rasterize Views that need a
                        // frame, then blit the CPU surface. ulUpdate is cheap and
                        // makes freshly queued content (load_html) visible here;
                        // ulRefreshDisplay is driven once per tick so a frame is
                        // rendered at most once, never per wheel message.
                        host.update();
                        host.render();
                        if self.force_full_paint {
                            self.force_full_paint = false;
                            host.paint_full(hdc, popup_hwnd());
                        } else {
                            host.paint(hdc);
                        }
                    }
                }
            }
            ShellEvent::Tick => {
                if self.warmup_pending {
                    self.warmup_pending = false;
                    if self.config.warm_up_renderer { self.ensure_host(); }
                }
                self.poll_results();
                self.poll_translation();
                self.poll_urls();
                if self.popup_visible {
                    if let Some(host) = self.host.as_mut() {
                        host.update();
                        // CAPI_Renderer.h: animations and smooth scrolling
                        // only advance on ulRefreshDisplay. Keep calling it
                        // even when needs_paint is false; ulRender in
                        // WM_PAINT then rasterizes the dirty region once.
                        host.refresh_display();
                        if (host.needs_paint() || host.has_dirty()) && !popup_hwnd().is_null() {
                            // Invalidate only the content viewport: the top
                            // bar has its own paint path and must not be
                            // redrawn on every scroll frame.
                            let (w, h) = popup_client_size();
                            let top = topbar_height(self.dpi).min(h as i32);
                            let rect = RECT {
                                left: 0,
                                top,
                                right: w as i32,
                                bottom: h as i32,
                            };
                            if rect.bottom > rect.top {
                                unsafe { InvalidateRect(popup_hwnd(), &rect, 0) };
                            }
                        }
                    }
                }
            }
            ShellEvent::ThemeChanged => {
                self.theme = if self.theme.is_dark() { Theme::Light } else { Theme::Dark };
                self.render_current();
            }
            ShellEvent::TraySettings => self.open_settings(),
            ShellEvent::TrayExit => tracing::info!("exiting"),
            ShellEvent::Mouse { msg, wparam, lparam } => {
                // Input only queues events; a wheel burst must not render
                // synchronously per message. The 8 ms tick advances smooth
                // scrolling and invalidates once per displayed frame.
                if let Some(host) = self.host.as_mut() {
                    host.on_win32_message(msg, wparam, lparam);
                }
            }
        }
    }
}

/// Rows for the settings dictionary manager: MDX only, in database order.
fn dictionary_rows(docs: &[storage::DictDoc]) -> Vec<DictRow> {
    docs.iter().filter(|d| d.kind == storage::DocKind::Mdx).map(|d| DictRow {
        id: d.id,
        name: d.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| d.title.clone()),
        enabled: d.enabled,
    }).collect()
}

fn to_wide(s: &str) -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() }

/// Must match entry_render::html::render's empty-state markup.
const EMPTY_STATE_MARKUP: &str = "<div class=\"edc-empty\">No dictionaries imported yet.</div>";

fn fill(template: &str, value: &str) -> String { template.replace("{}", value) }

/// Minimal Markdown rendering for online translation results.
fn markdown_html(text: &str) -> String {
    let mut out = String::from("<div class=\"edc-section\"><div class=\"edc-body\">");
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() { continue; }
        if let Some(heading) = trimmed.strip_prefix("## ") {
            out.push_str("<h3>");
            out.push_str(&escape_html(heading));
            out.push_str("</h3>");
        } else {
            out.push_str("<p>");
            out.push_str(&escape_html(trimmed));
            out.push_str("</p>");
        }
    }
    out.push_str("</div></div>");
    out
}

fn query_thread(rx: Receiver<QueryRequest>, tx: Sender<QueryResult>) {
    let mut set: Option<Arc<dict_core::DictionarySet>> = None;
    let mut titles: Vec<(u32, String)> = Vec::new();
    let tokenizer = jp_tokenizer::installed(&storage::sudachi_dir())
        .and_then(|p| jp_tokenizer::JpTokenizer::open(&p).ok());
    if tokenizer.is_some() { tracing::info!("Sudachi tokenizer ready"); }
    while let Ok(req) = rx.recv() {
        match req {
            QueryRequest::Rebuild { set: next, titles: next_titles } => {
                set = Some(next);
                titles = next_titles;
            }
            QueryRequest::Lookup { id, text, active_dict } => {
                let head = jp_tokenizer::headword(&text);
                let word = if head.is_empty() { text.clone() } else { head };
                let hits = match &set {
                    Some(s) => match s.lookup(&word) {
                        Ok(h) if !h.is_empty() => h,
                        Ok(_) => {
                            let mut found = Vec::new();
                            if let Some(tok) = &tokenizer {
                                for candidate in tok.lookup_candidates(&word).into_iter().take(8) {
                                    if let Ok(h) = s.lookup(&candidate) {
                                        if !h.is_empty() { found = h; break; }
                                    }
                                }
                            }
                            found
                        }
                        Err(e) => { tracing::warn!(%e, "dictionary lookup failed"); Vec::new() }
                    },
                    None => Vec::new(),
                };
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
                let _ = tx.send(QueryResult { id, word, sections });
            }
        }
    }
}

fn translate_thread(rx: Receiver<TranslateRequest>, tx: Sender<TranslateResult>, config: storage::OnlineConfig, locale: String) {
    let path = storage::data_dir().join("online_engines.json");
    let store = match extras::online::EngineStore::open(&path, &locale) {
        Ok(s) => s,
        Err(e) => { tracing::warn!(%e, "online engine store unavailable"); return; }
    };
    let translator = extras::online::Translator::new(Some(&config.proxy));
    while let Ok(req) = rx.recv() {
        let result = match translator.translate_first(&store, &req.text, &locale) {
            Ok(text) => TranslateResult { id: req.id, text: Some(text), error: None },
            Err(e) => {
                tracing::warn!(%e, "online translation failed");
                TranslateResult { id: req.id, text: None, error: Some(e.to_string()) }
            }
        };
        let _ = tx.send(result);
    }
}

/// Android checks OnlineEngines.firstEnabled before offering the link.
fn online_engine_enabled(locale: &str) -> bool {
    let path = storage::data_dir().join("online_engines.json");
    extras::online::EngineStore::open(&path, locale)
        .map(|s| s.first_enabled().is_some())
        .unwrap_or(false)
}

/// Settings -> Network toggles the first configured engine, mirroring
/// OnlineEnginesActivity's enable/disable switch.
fn set_online_engine_enabled(locale: &str, enabled: bool) -> bool {
    let path = storage::data_dir().join("online_engines.json");
    let Ok(mut store) = extras::online::EngineStore::open(&path, locale) else { return false; };
    let Some(id) = store.first_enabled().map(|e| e.id.clone())
        .or_else(|| store.list().first().map(|e| e.id.clone())) else { return false; };
    match store.set_enabled(&id, enabled) {
        Ok(()) => true,
        Err(e) => { tracing::warn!(%e, "update online engine failed"); false }
    }
}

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
    storage::ensure_data_dir()?;
    init_logging();
    let (config, db) = storage::open_default()?;
    win_shell::set_double_click_window_ms(config.double_click_window_ms);

    let (query_tx, query_rx) = unbounded::<QueryRequest>();
    let (result_tx, result_rx) = unbounded::<QueryResult>();
    let (translate_tx, translate_rx) = unbounded::<TranslateRequest>();
    let (translate_result_tx, translate_result_rx) = unbounded::<TranslateResult>();
    let url_rx = ul_host::subscribe_urls();

    let docs = db.list()?;
    let set = Arc::new(dict_core::open_docs(&docs).unwrap_or_else(|e| {
        tracing::warn!(%e, "no dictionaries opened");
        dict_core::open_docs(&[]).expect("empty dictionary set")
    }));
    let titles = set.titles();
    let dicts = Arc::new(RwLock::new(Arc::clone(&set)));
    ul_host::set_resource_backing(Arc::new(DictBacking { dicts: Arc::clone(&dicts) }));

    let query_sender = query_tx.clone();
    std::thread::spawn(move || query_thread(query_rx, result_tx));
    let online_config = config.online.clone();
    let locale = match win_shell::system_lang() {
        win_shell::Lang::ZhCn => "zh".to_string(),
        win_shell::Lang::En => "en".to_string(),
    };
    let thread_locale = locale.clone();
    std::thread::spawn(move || translate_thread(translate_rx, translate_result_tx, online_config, thread_locale));
    let _ = query_sender.send(QueryRequest::Rebuild { set, titles: titles.clone() });

    let history = db.history_recent(50).unwrap_or_default();
    let history_index = history.len().saturating_sub(1);
    let saved_size = (config.window_width, config.window_height);
    let sink = AppSink {
        query_tx, result_rx, translate_tx, translate_rx: translate_result_rx, url_rx,
        next_id: 0, latest_id: 0, theme: Theme::Light,
        pronouncer: Arc::new(build_pronouncer(&config)),
        anki_client: extras::anki::Client::new(&config.anki.endpoint, None),
        config, db, dicts, titles,
        host: None, dpi: 96,
        current_word: String::new(), current_sections: Vec::new(), online_text: None,
        online_phase: OnlinePhase::Idle, has_online_engine: online_engine_enabled(&locale),
        locale: locale.clone(),
        history, history_index, active_dict: None,
        warmup_pending: true, force_full_paint: true, popup_visible: false,
        last_purge: Instant::now(),
        last_url: String::new(), last_url_at: Instant::now(),
    };
    let mut shell = match Shell::new(Box::new(sink)) {
        Ok(s) => s,
        Err(e) => {
            tracing::warn!(%e, "shell startup failed (single instance or Win32 error)");
            return Err(e.into());
        }
    };
    // Only the size is persisted; the position always follows the cursor.
    if saved_size.0 > 0 && saved_size.1 > 0 {
        shell.set_popup_size(saved_size.0, saved_size.1);
    }
    let _ = HOST_HWND.set(shell.host() as usize);
    let _ = POPUP_HWND.set(shell.popup() as usize);
    shell.run()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn view_metrics_keep_surface_in_physical_pixels() {
        let config = storage::Config::default();
        let (w, h, scale, top) = view_metrics(&config, 96, (920, 600));
        assert_eq!((w, h, top), (920, 554, 46));
        assert_eq!(scale, 1.0);
        assert_eq!((w as f64 * scale, h as f64 * scale), (920.0, 554.0));

        let (w, h, scale, top) = view_metrics(&config, 120, (1150, 750));
        assert_eq!((w, h, scale, top), (1150, 692, 1.25, 58));

        let (w, h, scale, top) = view_metrics(&config, 192, (1840, 1200));
        assert_eq!((w, h, scale, top), (1840, 1108, 2.0, 92));

        // 150% scaling as observed on the test machine: the surface must
        // match the physical client area, not be divided by device_scale.
        let (w, h, scale, top) = view_metrics(&config, 144, (1096, 936));
        assert_eq!((w, h, scale, top), (1096, 867, 1.5, 69));
    }

    #[test]
    fn zoom_changes_page_units_not_surface_size() {
        let mut config = storage::Config::default();
        config.zoom_percent = 125;
        let (w, h, scale, _) = view_metrics(&config, 96, (920, 600));
        assert_eq!((w, h, scale), (920, 554, 1.25));
    }

    #[test]
    fn markdown_html_escapes_and_renders_headings() {
        let html = markdown_html("## Translation\nhello <world>\n\n## Grammar");
        assert!(html.contains("<h3>Translation</h3>"));
        assert!(html.contains("hello &lt;world&gt;"));
        assert!(html.contains("<h3>Grammar</h3>"));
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
