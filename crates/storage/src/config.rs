//! TOML settings. The dictionary list is NOT here: dictionaries are imported
//! by the user and their paths live in SQLite (see `db.rs`).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::Error;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub double_click_window_ms: u32,
    pub zoom_percent: u32,
    pub renderer_idle_timeout_seconds: u32,
    pub warm_up_renderer: bool,
    pub window_width: i32,
    pub window_height: i32,
    /// Extra directory appended to the imported dictionary directories.
    /// Empty means "no default directory"; the user imports explicitly.
    pub extra_dict_dirs: Vec<PathBuf>,
    /// Proxy used when downloading the Sudachi system dictionary.
    pub sudachi_proxy: String,
    pub anki: AnkiConfig,
    pub online: OnlineConfig,
    pub tts: TtsConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AnkiConfig {
    /// AnkiConnect endpoint (Android app uses the same HTTP JSON protocol).
    pub endpoint: String,
    pub deck: String,
    pub model: String,
    pub field_word: String,
    pub field_definition: String,
    pub field_audio: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct TtsConfig {
    /// Pronounce a resolved headword automatically after a lookup.
    pub auto_pronounce: bool,
    /// "off" | "mdd" | "local" | "online"
    pub source: String,
    pub voice: String,
    pub volume: f32,
    pub online_engine: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            double_click_window_ms: 500,
            zoom_percent: 100,
            renderer_idle_timeout_seconds: 300,
            warm_up_renderer: true,
            // Physical popup client size, persisted after the user resizes.
            // 0 means "use the DPI-scaled design default" (first run).
            window_width: 0,
            window_height: 0,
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
            model: "Basic".into(),
            field_word: "Front".into(),
            field_definition: "Back".into(),
            field_audio: "Audio".into(),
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
            source: "mdd".into(),
            voice: String::new(),
            volume: 1.0,
            online_engine: "microsoft".into(),
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Self, Error> {
        if !path.is_file() { return Ok(Self::default()); }
        let raw = std::fs::read_to_string(path).map_err(|e| Error::Config(e.to_string()))?;
        toml::from_str(&raw).map_err(|e| Error::Config(e.to_string()))
    }

    pub fn save(&self, path: &Path) -> Result<(), Error> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| Error::Config(e.to_string()))?;
        }
        let raw = toml::to_string_pretty(self).map_err(|e| Error::Config(e.to_string()))?;
        std::fs::write(path, raw).map_err(|e| Error::Config(e.to_string()))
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
