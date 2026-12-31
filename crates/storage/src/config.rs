//! TOML settings. The dictionary list is NOT here: dictionaries are imported
//! by the user and their paths live in SQLite (see `db.rs`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::Error;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub double_click_window_ms: u32,
    pub zoom_percent: u32,
    /// Launch EasyDict when the current user signs in (HKCU Run key).
    pub autostart: bool,
    pub renderer_idle_timeout_seconds: u32,
    pub warm_up_renderer: bool,
    pub window_width: i32,
    pub window_height: i32,
    /// Main lookup window size in physical pixels (persisted).
    pub main_window_width: i32,
    pub main_window_height: i32,
    /// Main window history/favorites sidebar width in logical pixels.
    pub main_sidebar_width: u32,
    /// `system` | `light` | `dark`, mirroring Android `AppPrefs.themeMode`.
    pub theme_mode: String,
    /// Global quick-lookup hotkey. Default: double Ctrl+C.
    pub quick_hotkey: String,
    /// Main lookup window hotkey. Default: Ctrl+Alt+Q.
    pub main_hotkey: String,
    /// OCR screen-region capture hotkey. Default: Ctrl+Shift+Q.
    pub ocr_hotkey: String,
    /// Extra directory appended to the imported dictionary directories.
    /// Empty means "no default directory"; the user imports explicitly.
    pub extra_dict_dirs: Vec<PathBuf>,
    /// Proxy used when downloading the Sudachi system dictionary.
    pub sudachi_proxy: String,
    pub anki: AnkiConfig,
    pub online: OnlineConfig,
    pub tts: TtsConfig,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AnkiConfig {
    /// AnkiConnect endpoint (Android app uses the same HTTP JSON protocol).
    pub endpoint: String,
    pub deck: String,
    pub model: String,
    /// Space/comma separated tags, matching `AnkiPrefs.tags`.
    pub tags: String,
    /// Card style switches, matching `AnkiStyle`.
    pub show_phonetic_on_front: bool,
    pub show_sentence_on_front: bool,
    pub speak_on_front: bool,
    /// `SMALL` | `MEDIUM` | `LARGE`, matching `AnkiStyle.FontSize`.
    pub font_size: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OnlineConfig {
    /// Engine id, matching the Android OnlineEngines list.
    pub engine: String,
    pub api_key: String,
    pub target_language: String,
    pub timeout_seconds: u64,
    /// Optional HTTP proxy, e.g. http://127.0.0.1:7893
    pub proxy: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TtsConfig {
    /// Pronounce a resolved headword automatically after a lookup.
    pub auto_pronounce: bool,
    /// Playback volume, 0.0..=1.0.
    pub volume: f32,
    /// Display order of all engines, including disabled ones (Android `engine_order`).
    pub engine_order: Vec<String>,
    /// Engines that participate in pronunciation (Android `engine_enabled`).
    pub enabled_engines: Vec<String>,
    /// Engine currently expanded in the settings page.
    pub selected_engine: String,
    /// Windows SAPI voice name; empty means follow the system default voice.
    pub local_engine: String,
    /// Display name of `local_engine`, kept for parity with `TtsPrefs.localEngineLabel`.
    pub local_engine_label: String,
    pub baidu_api_key: String,
    pub baidu_secret_key: String,
    pub baidu_per: i32,
    /// Enabled language tags per engine key (`local`, `microsoft`, `baidu`).
    pub languages: BTreeMap<String, Vec<String>>,
    /// Per `engine:tag` speech rate (0.5..=2.0), default 1.0.
    pub rate: BTreeMap<String, f32>,
    /// Per `engine:tag` pitch (0.5..=1.5), default 1.0.
    pub pitch: BTreeMap<String, f32>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            double_click_window_ms: 500,
            zoom_percent: 100,
            autostart: true,
            renderer_idle_timeout_seconds: 300,
            warm_up_renderer: false,
            // Physical popup client size, persisted after the user resizes.
            // 0 means "use the DPI-scaled design default" (first run).
            window_width: 0,
            window_height: 0,
            main_window_width: 0,
            main_window_height: 0,
            main_sidebar_width: 300,
            theme_mode: "system".into(),
            quick_hotkey: "Ctrl+Ctrl+C".into(),
            main_hotkey: "Ctrl+Alt+Q".into(),
            ocr_hotkey: "Ctrl+Shift+Q".into(),
            extra_dict_dirs: Vec::new(),
            sudachi_proxy: "http://127.0.0.1:7893".into(),
            anki: AnkiConfig::default(),
            online: OnlineConfig::default(),
            tts: TtsConfig::default(),
        }
    }
}

impl Default for AnkiConfig {
    fn default() -> Self {
        Self {
            endpoint: "http://127.0.0.1:8765".into(),
            deck: "EasyDict".into(),
            model: "EasyDict".into(),
            tags: "easydict".into(),
            show_phonetic_on_front: true,
            show_sentence_on_front: false,
            speak_on_front: false,
            font_size: "MEDIUM".into(),
            enabled: false,
        }
    }
}

impl Default for OnlineConfig {
    fn default() -> Self {
        Self {
            engine: "google".into(),
            api_key: String::new(),
            target_language: "zh-CN".into(),
            timeout_seconds: 10,
            proxy: String::new(),
        }
    }
}

impl Default for TtsConfig {
    fn default() -> Self {
        Self {
            auto_pronounce: true,
            volume: 1.0,
            engine_order: vec!["local".into(), "microsoft".into(), "baidu".into()],
            enabled_engines: vec!["local".into()],
            selected_engine: "local".into(),
            local_engine: String::new(),
            local_engine_label: String::new(),
            baidu_api_key: String::new(),
            baidu_secret_key: String::new(),
            baidu_per: 4119,
            languages: BTreeMap::new(),
            rate: BTreeMap::new(),
            pitch: BTreeMap::new(),
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, Error> {
        if !path.is_file() { return Ok(Self::default()); }
        let raw = std::fs::read_to_string(path).map_err(|e| Error::Config(e.to_string()))?;
        let legacy_tts = raw.contains("online_engine");
        let mut config: Self = toml::from_str(&raw).map_err(|e| Error::Config(e.to_string()))?;
        // The old desktop config never used `anki.model` (the note type was
        // hard-coded to EasyDict); "Basic" was just its placeholder default.
        if config.anki.model.trim() == "Basic" {
            config.anki.model = "EasyDict".into();
        }
        // Migrate the old flat TTS config (`source`/`voice`/`online_engine`)
        // to Android's per-engine model so existing users keep en-US speech.
        if legacy_tts {
            let old_bytes = &raw;
            let online = old_bytes
                .lines()
                .find_map(|line| {
                    let rest = line.trim().strip_prefix("online_engine")?.trim();
                    let rest = rest.strip_prefix('=')?.trim().trim_matches('"');
                    Some(rest.to_string())
                })
                .unwrap_or_else(|| "local".into());
            let order = match online.as_str() {
                "microsoft" => vec!["microsoft".to_string(), "local".into(), "baidu".into()],
                "baidu" => vec!["baidu".to_string(), "microsoft".into(), "local".into()],
                _ => vec!["local".to_string(), "microsoft".into(), "baidu".into()],
            };
            config.tts.engine_order = order;
            config.tts.enabled_engines = config.tts.engine_order.clone();
            let voice = raw
                .lines()
                .find_map(|line| {
                    let rest = line.trim().strip_prefix("voice")?.trim();
                    let rest = rest.strip_prefix('=')?.trim().trim_matches('"');
                    Some(rest.to_string())
                })
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| "en-US".into());
            for engine in ["local", "microsoft", "baidu"] {
                config.tts.languages.entry(engine.into()).or_insert_with(|| vec![voice.clone()]);
            }
        }
        Ok(config)
    }

    pub fn save(&self, path: &Path) -> Result<(), Error> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| Error::Config(e.to_string()))?;
        }
        let raw = toml::to_string_pretty(self).map_err(|e| Error::Config(e.to_string()))?;
        crate::atomic_write(path, raw.as_bytes()).map_err(|e| Error::Config(e.to_string()))
    }

    /// DPI scale multiplied by the user zoom preference.
    pub fn view_scale(&self, dpi: u32) -> f64 {
        (dpi as f64 / 96.0) * (self.zoom_percent as f64 / 100.0)
    }
}

/// Directory containing the running executable (the "install directory").
pub fn install_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Sudachi system dictionary lives in its own folder next to the executable,
/// as requested: `<install dir>/sudachi/`.
pub fn sudachi_dir() -> PathBuf {
    install_dir().join("sudachi")
}

/// OCR recognition model files live next to the executable in
/// `<install dir>/ocr/`, downloaded on demand by the user.
pub fn ocr_dir() -> PathBuf {
    install_dir().join("ocr")
}

/// Android `SudachiDicts` preferences: selected active tier and download
/// source. Stored separately from `config.toml`, mirroring Android's separate
/// `easydict_sudachi` SharedPreferences file.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct SudachiPrefs {
    pub source: String,
    pub active_type: String,
}

impl Default for SudachiPrefs {
    fn default() -> Self {
        Self { source: "github".into(), active_type: String::new() }
    }
}

pub fn sudachi_prefs_path() -> PathBuf {
    crate::data_dir().join("sudachi.json")
}

pub fn load_sudachi_prefs() -> SudachiPrefs {
    let path = sudachi_prefs_path();
    std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

pub fn save_sudachi_prefs(prefs: &SudachiPrefs) -> Result<(), Error> {
    let path = sudachi_prefs_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| Error::Config(e.to_string()))?;
    }
    let raw = serde_json::to_string_pretty(prefs).map_err(|e| Error::Config(e.to_string()))?;
    crate::atomic_write(&path, raw.as_bytes()).map_err(|e| Error::Config(e.to_string()))
}
