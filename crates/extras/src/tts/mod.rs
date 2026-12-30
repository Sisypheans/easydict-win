//! TTS and audio: `rodio` playback for MDD `sound://` resources, plus the
//! online/local synthesizers with a seven-day disk cache.
//!
//! `Pronouncer` mirrors `Pronouncer.kt`: auto-pronunciation uses TTS only,
//! dictionary audio is played only when the user clicks a `sound://` link,
//! and engines are tried in the user's order with a silent fallback.

mod audio;
mod baidu;
mod cache;
mod edge;
mod gec;
mod lang;
mod local;
mod synthesizer;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static SPEAK_GENERATION: AtomicU64 = AtomicU64::new(0);

pub use audio::{SoundPlayer, play_bytes, stop};
pub use cache::AudioCache;
pub use gec::{filetime_ticks, generate_token};
pub use lang::{LANGUAGES, LanguageOption, base, candidates, option, resolve, sample, voice};
pub use local::{LocalTts, LocalVoice};
pub use synthesizer::{Audio, BaiduCredentials, Engine, Synthesizer};

#[derive(Debug, Clone)]
pub struct TtsSettings {
    /// Automatically pronounce a resolved headword after a lookup.
    pub auto_pronounce: bool,
    /// Full display order (including disabled engines).
    pub engine_order: Vec<Engine>,
    /// Engines that participate in pronunciation; first run uses local only.
    pub enabled_engines: Vec<Engine>,
    /// Enabled language tags per engine; empty means "never pronounce".
    pub languages: HashMap<Engine, Vec<String>>,
    /// Per `engine:tag` rate/pitch overrides, defaulting to 1.0.
    pub rate: HashMap<String, f32>,
    pub pitch: HashMap<String, f32>,
    pub proxy: Option<String>,
    pub cache_root: PathBuf,
    pub volume: f32,
    pub baidu: BaiduCredentials,
    /// Selected Windows SAPI voice name; empty means system default.
    pub local_engine: String,
}

impl Default for TtsSettings {
    fn default() -> Self {
        Self {
            auto_pronounce: true,
            engine_order: Engine::ALL.to_vec(),
            enabled_engines: vec![Engine::Local],
            languages: HashMap::new(),
            rate: HashMap::new(),
            pitch: HashMap::new(),
            proxy: None,
            cache_root: std::env::temp_dir().join("easydict"),
            volume: 1.0,
            baidu: BaiduCredentials::default(),
            local_engine: String::new(),
        }
    }
}

impl TtsSettings {
    pub fn enabled_order(&self) -> Vec<Engine> {
        self.engine_order.iter().copied().filter(|e| self.enabled_engines.contains(e)).collect()
    }
    pub fn languages(&self, engine: Engine) -> &[String] {
        self.languages.get(&engine).map(Vec::as_slice).unwrap_or(&[])
    }
    pub fn rate_for(&self, engine: Engine, tag: &str) -> f32 {
        *self.rate.get(&format!("{}:{tag}", engine.key())).unwrap_or(&1.0)
    }
    pub fn pitch_for(&self, engine: Engine, tag: &str) -> f32 {
        *self.pitch.get(&format!("{}:{tag}", engine.key())).unwrap_or(&1.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpeakOutcome {
    Played { engine: Engine },
    Skipped,
    NoLanguage,
    Failed,
}

pub struct Pronouncer {
    settings: TtsSettings,
    cache: AudioCache,
    synthesizer: Synthesizer,
}

impl Pronouncer {
    pub fn new(settings: TtsSettings) -> Self {
        let cache = AudioCache::new(&settings.cache_root);
        cache.prune();
        let synthesizer = Synthesizer::new(
            &cache,
            settings.proxy.as_deref(),
            settings.baidu.clone(),
            settings.local_engine.clone(),
        );
        Self { settings, cache, synthesizer }
    }

    pub fn settings(&self) -> &TtsSettings { &self.settings }

    /// Called after a lookup. Long sentences are never auto-pronounced.
    pub fn auto_speak(&self, text: &str, dict_title: Option<&str>) -> SpeakOutcome {
        if !self.settings.auto_pronounce || text.is_empty() { return SpeakOutcome::Skipped; }
        if text.chars().count() > 40 && text.chars().any(char::is_whitespace) {
            return SpeakOutcome::Skipped;
        }
        self.speak_text(text, dict_title)
    }

    /// Try each enabled engine in order; the first successful synthesis plays.
    pub fn speak_text(&self, text: &str, dict_title: Option<&str>) -> SpeakOutcome {
        // Dictionary headwords can carry reading/annotation suffixes after a
        // symbol, e.g. `憧れる【あこがれる◎】`. Android's query word usually
        // stays the bare headword; on Windows the dictionary key can include
        // the annotation, so never send the symbol or anything after it to TTS.
        let text = speech_text(text);
        if text.is_empty() { return SpeakOutcome::Skipped; }
        let candidates = self.candidates(text, dict_title);
        if candidates.is_empty() { return SpeakOutcome::NoLanguage; }
        let generation = SPEAK_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
        for (engine, tag) in &candidates {
            match self.synthesize_with(engine, text, tag) {
                Ok(audio) => {
                    if SPEAK_GENERATION.load(Ordering::SeqCst) != generation {
                        return SpeakOutcome::Skipped;
                    }
                    play_bytes(&audio.bytes, self.settings.volume);
                    return SpeakOutcome::Played { engine: *engine };
                }
                Err(e) => tracing::warn!(engine = engine.key(), %e, "TTS engine failed"),
            }
        }
        SpeakOutcome::Failed
    }

    /// Preview button: use exactly the engine/language of the settings card.
    pub fn speak_tag(&self, text: &str, tag: &str, engine: Engine) -> SpeakOutcome {
        if text.is_empty() { return SpeakOutcome::Skipped; }
        let generation = SPEAK_GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
        match self.synthesize_with(&engine, text, tag) {
            Ok(audio) => {
                if SPEAK_GENERATION.load(Ordering::SeqCst) != generation {
                    return SpeakOutcome::Skipped;
                }
                play_bytes(&audio.bytes, self.settings.volume);
                SpeakOutcome::Played { engine }
            }
            Err(e) => {
                tracing::warn!(engine = engine.key(), %e, "TTS engine failed");
                SpeakOutcome::Failed
            }
        }
    }

    /// Synthesise bytes for an Anki card (first matching engine only).
    pub fn synthesize_for_anki(&self, text: &str, dict_title: Option<&str>) -> Option<Audio> {
        let (engine, tag) = self.candidates(text, dict_title).into_iter().next()?;
        self.synthesize_with(&engine, text, &tag).ok()
    }

    /// Play dictionary-owned audio (MDD `sound://` resource).
    pub fn play_mdd(&self, bytes: &[u8]) {
        play_bytes(bytes, self.settings.volume);
    }

    pub fn stop(&self) {
        SPEAK_GENERATION.fetch_add(1, Ordering::SeqCst);
        stop();
    }

    pub fn clear_cache(&self) -> u64 { self.cache.clear() }

    fn candidates(&self, text: &str, dict_title: Option<&str>) -> Vec<(Engine, String)> {
        self.settings.enabled_order().into_iter().filter_map(|engine| {
            resolve(text, self.settings.languages(engine), dict_title).map(|tag| (engine, tag))
        }).collect()
    }

    fn synthesize_with(&self, engine: &Engine, text: &str, tag: &str) -> crate::Result<Audio> {
        self.synthesizer.synthesize(
            *engine, text, tag, self.settings.rate_for(*engine, tag), self.settings.pitch_for(*engine, tag),
        )
    }
}

fn is_combining_mark(ch: char) -> bool {
    matches!(ch as u32, 0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0x3099..=0x309A | 0xFE20..=0xFE2F)
}

/// Speak only the text before the first symbol-like character. Letters, digits,
/// whitespace and combining marks are kept; apostrophes/hyphens inside a word
/// (`don't`, `well-known`) are kept as normal English spelling. Every other
/// symbol (【】（）[]／◎ etc.) ends the spoken headword, dropping it and
/// everything after it.
fn speech_text(text: &str) -> &str {
    let mut end = text.len();
    let mut iter = text.char_indices().peekable();
    while let Some((i, ch)) = iter.next() {
        let keep = if ch.is_alphanumeric() || ch.is_whitespace() || is_combining_mark(ch) {
            true
        } else if ch == '\'' || ch == '’' || ch == '-' {
            let prev = text[..i].chars().next_back();
            let next = iter.peek().map(|&(_, c)| c);
            matches!(prev, Some(p) if p.is_alphanumeric())
                && matches!(next, Some(n) if n.is_alphanumeric())
        } else {
            false
        };
        if !keep {
            end = i;
            break;
        }
    }
    text[..end].trim()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enabled_order_follows_user_order() {
        let mut settings = TtsSettings::default();
        settings.engine_order = vec![Engine::Baidu, Engine::Local, Engine::Microsoft];
        settings.enabled_engines = vec![Engine::Microsoft, Engine::Baidu];
        assert_eq!(settings.enabled_order(), vec![Engine::Baidu, Engine::Microsoft]);
    }

    #[test]
    fn rate_and_pitch_default_to_one() {
        let mut settings = TtsSettings::default();
        assert_eq!(settings.rate_for(Engine::Local, "en-US"), 1.0);
        settings.rate.insert("local:en-US".into(), 1.4);
        assert_eq!(settings.rate_for(Engine::Local, "en-US"), 1.4);
        assert_eq!(settings.pitch_for(Engine::Baidu, "zh-CN"), 1.0);
    }

    #[test]
    fn candidates_use_per_engine_languages() {
        let mut settings = TtsSettings::default();
        settings.enabled_engines = vec![Engine::Local, Engine::Microsoft];
        settings.languages.insert(Engine::Local, vec!["en-US".into()]);
        settings.languages.insert(Engine::Microsoft, vec!["ja-JP".into()]);
        let pronouncer = Pronouncer::new(settings);
        assert_eq!(pronouncer.candidates("hello", None), vec![(Engine::Local, "en-US".into())]);
        assert_eq!(pronouncer.candidates("こんにちは", None), vec![(Engine::Microsoft, "ja-JP".into())]);
        // Cyrillic resolves to "ru", which no engine enabled.
        assert!(pronouncer.candidates("привет", None).is_empty());
        // Pure Han is ambiguous and falls to the only enabled matching variant.
        assert_eq!(pronouncer.candidates("中文", None), vec![(Engine::Microsoft, "ja-JP".into())]);
    }

    #[test]
    fn auto_speak_skips_long_sentences() {
        let mut settings = TtsSettings::default();
        settings.languages.insert(Engine::Local, vec!["en-US".into()]);
        let pronouncer = Pronouncer::new(settings);
        let long = "this is a rather long sentence that should never be auto spoken at all";
        assert_eq!(pronouncer.auto_speak(long, None), SpeakOutcome::Skipped);
    }

    #[test]
    fn speech_text_stops_at_first_symbol() {
        assert_eq!(speech_text("憧れる【あこがれる◎】"), "憧れる");
        assert_eq!(speech_text("hello◎world"), "hello");
        assert_eq!(speech_text("hello/world"), "hello");
        assert_eq!(speech_text("don't stop"), "don't stop");
        assert_eq!(speech_text("well-known"), "well-known");
        assert_eq!(speech_text("【あこがれる】"), "");
    }
}
