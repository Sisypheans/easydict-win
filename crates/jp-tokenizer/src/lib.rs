//! Japanese tokenization via `sudachi.rs` 0.7.0 with V1 dictionaries
//! (SudachiDict >= v202610), matching the Android app's Java 0.8.2 setup.
//!
//! The system dictionary is installed under `<install dir>/sudachi/`; the
//! download/extract rules follow `SudachiDicts.kt` (`.part` + rename).

mod analysis;
mod dicts;
mod split;

pub use analysis::JpTokenizer;
pub use dicts::{
    DictType, Source, active, dic_path, download_url, install, install_with_progress,
    installed, installed_version, is_newer, latest_version, remove,
};
pub use split::{headword, sentences};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("sudachi dictionary: {0}")]
    Dictionary(String),
    #[error("tokenizer not loaded")]
    NotLoaded,
}

#[derive(Debug, Clone)]
pub struct Morpheme {
    pub surface: String,
    pub dictionary_form: String,
    pub normalized_form: String,
    pub reading_form: String,
    pub pos: [String; 6],
}
