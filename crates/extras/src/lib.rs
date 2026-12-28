//! Optional modules implemented together with the main app: Anki note creation,
//! online translation and TTS/audio playback.
//!
//! The desktop port keeps the Android app's semantics but uses synchronous
//! `ureq` (no tokio runtime), `rodio` for native audio, and AnkiConnect's
//! HTTP JSON protocol instead of the AnkiDroid content provider.

pub(crate) mod http;
pub mod anki;
pub mod online;
pub mod tts;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("http: {0}")]
    Http(String),
    #[error("anki: {0}")]
    Anki(String),
    #[error("online translation: {0}")]
    Online(String),
    #[error("tts: {0}")]
    Tts(String),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T> = std::result::Result<T, Error>;
