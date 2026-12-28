//! Japanese tokenization via `sudachi.rs` v0.7.0 with V1 dictionaries
//! (SudachiDict >= v202610), matching the Android app's Java 0.8.2 setup.
//!
//! TODO(next pass): modules `sudachi`, `dicts`, `split`.
//! Known constraints to implement against:
//! - JapaneseDictionary is a self-referential mmap structure; add compile-time
//!   `Send + Sync` assertions before sharing it across threads.
//! - StatefulTokenizer methods take `&mut self`; share `Arc<Dictionary>` and
//!   keep one tokenizer per thread (or guard it with a mutex).
//! - `.dic` replacement must use `.part` + rename, never in-place overwrite.
//! - SplitMode.B, surface(), dictionaryForm(), normalizedForm(), POS levels.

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
    pub pos: [String; 6],
}
