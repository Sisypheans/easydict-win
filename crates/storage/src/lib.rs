//! SQLite history/favorites/imported dictionary list and TOML configuration.
//!
//! Dictionary content is never copied into the app's data directory: only the
//! user-imported paths and parsed metadata are stored, matching the Android
//! app's DictionaryManager.

mod config;
mod db;

use std::path::PathBuf;

pub use config::{AnkiConfig, Config, OnlineConfig, TtsConfig, install_dir, sudachi_dir};
pub use db::{Db, DictDoc, DocKind};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("config: {0}")]
    Config(String),
}

pub fn data_dir() -> PathBuf {
    dirs::data_local_dir().unwrap_or_else(|| PathBuf::from(".")).join("easydict-win")
}

pub fn config_path() -> PathBuf { data_dir().join("config.toml") }

pub fn db_path() -> PathBuf { data_dir().join("easydict.db") }

pub fn ensure_data_dir() -> Result<(), Error> {
    std::fs::create_dir_all(data_dir()).map_err(|e| Error::Config(e.to_string()))
}

/// Open the app's default database, creating the data directory first.
pub fn open_default() -> Result<(Config, Db), Error> {
    ensure_data_dir()?;
    let cfg = Config::load(&config_path())?;
    let db = Db::open(&db_path())?;
    Ok((cfg, db))
}
