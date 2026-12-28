//! Optional modules implemented together with the main app: Anki,
//! online translation and TTS/audio playback.
//!
//! TODO(next pass): `anki` (AnkiConnect), `online` (ureq + Markdown),
//! `tts` (rodio playback of MDD audio and online/local TTS, audio cache).

pub mod anki;
pub mod online;
pub mod tts;
