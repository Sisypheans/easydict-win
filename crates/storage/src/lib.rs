//! SQLite history/favorites/imported dictionary list and TOML configuration.
//!
//! Dictionary content is never copied into the app's data directory: only the
//! user-imported paths and parsed metadata are stored, matching the Android
//! app's DictionaryManager.

mod config;
mod db;

use std::path::PathBuf;

pub use config::{
    AnkiConfig, Config, OnlineConfig, SudachiPrefs, TtsConfig, install_dir, load_sudachi_prefs,
    save_sudachi_prefs, sudachi_dir, sudachi_prefs_path, ocr_dir,
};
pub use db::{Db, DictDoc, DocKind, FavoriteEntry, HistoryEntry};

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

/// Write a file through a same-directory temporary file and an atomic replace.
pub fn atomic_write(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut tmp_name = path.as_os_str().to_os_string();
    tmp_name.push(".tmp");
    let temp = PathBuf::from(tmp_name);
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&temp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
        };
        let from: Vec<u16> = temp.as_os_str().encode_wide().chain(Some(0)).collect();
        let to: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let ok = unsafe {
            MoveFileExW(
                from.as_ptr(),
                to.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            let _ = std::fs::remove_file(&temp);
            return Err(err);
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        std::fs::rename(&temp, path)
    }
}

/// Open the app's default database, creating the data directory first.
pub fn open_default() -> Result<(Config, Db), Error> {
    ensure_data_dir()?;
    let cfg = Config::load(&config_path())?;
    let db = Db::open(&db_path())?;
    Ok((cfg, db))
}
