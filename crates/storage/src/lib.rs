//! SQLite history/favorites/dictionary list and TOML configuration.
//!
//! TODO(next pass): modules `db`, `config`, `migrate`.
//! `HistoryDb.kt:20-23` uses a single-threaded serial writer; this crate
//! keeps that shape with one dedicated writer thread in the app crate.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("config: {0}")]
    Config(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    pub double_click_window_ms: u32,
    pub zoom_percent: u32,
    pub renderer_idle_timeout_seconds: u32,
    pub warm_up_renderer: bool,
    pub window_width: i32,
    pub window_height: i32,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            double_click_window_ms: 500,
            zoom_percent: 100,
            renderer_idle_timeout_seconds: 300,
            warm_up_renderer: true,
            window_width: 920,
            window_height: 600,
        }
    }
}

pub fn data_dir() -> PathBuf {
    dirs::data_local_dir().unwrap_or_else(|| PathBuf::from(".")).join("easydict-win")
}

pub fn config_path() -> PathBuf {
    data_dir().join("config.toml")
}

pub fn db_path() -> PathBuf {
    data_dir().join("easydict.db")
}

pub fn ensure_data_dir() -> Result<(), Error> {
    let dir: &Path = &data_dir();
    std::fs::create_dir_all(dir).map_err(|e| Error::Config(e.to_string()))
}
