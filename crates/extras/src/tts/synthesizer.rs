//! Engine dispatch for TTS synthesis, port of `TtsSynthesizer.kt`.
//!
//! Returns audio bytes instead of blocking on a media player, so the same
//! synthesis path serves both pronunciation and Anki media upload.

use crate::Result;

use super::baidu::BaiduTts;
use super::cache::AudioCache;
use super::edge::EdgeTts;
use super::local::LocalTts;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Engine {
    Local,
    Microsoft,
    Baidu,
}

impl Engine {
    pub const ALL: [Engine; 3] = [Engine::Local, Engine::Microsoft, Engine::Baidu];

    pub fn key(self) -> &'static str {
        match self { Self::Local => "local", Self::Microsoft => "microsoft", Self::Baidu => "baidu" }
    }

    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|e| e.key() == key)
    }
}

#[derive(Debug, Clone)]
pub struct Audio {
    pub bytes: Vec<u8>,
    pub extension: &'static str,
    pub tag: String,
}

#[derive(Debug, Clone)]
pub struct BaiduCredentials {
    pub api_key: String,
    pub secret_key: String,
    pub per: i32,
    pub cuid: String,
}

impl Default for BaiduCredentials {
    fn default() -> Self {
        Self { api_key: String::new(), secret_key: String::new(), per: 4119, cuid: "easydict-win".into() }
    }
}

#[derive(Debug, Clone)]
pub struct Synthesizer {
    cache: AudioCache,
    proxy: Option<String>,
    baidu: BaiduCredentials,
}

impl Synthesizer {
    pub fn new(cache: &AudioCache, proxy: Option<&str>, baidu: BaiduCredentials) -> Self {
        Self { cache: cache.clone(), proxy: proxy.map(str::to_string), baidu }
    }

    pub fn synthesize(
        &self, engine: Engine, text: &str, tag: &str, rate: f32, pitch: f32,
    ) -> Result<Audio> {
        let bytes = match engine {
            Engine::Microsoft => {
                EdgeTts::new(&self.cache, self.proxy.as_deref()).synthesize(text, tag, rate, pitch)?
            }
            Engine::Baidu => {
                BaiduTts::new(
                    &self.baidu.api_key, &self.baidu.secret_key, self.baidu.per,
                    &self.baidu.cuid, &self.cache, self.proxy.as_deref(),
                ).synthesize(text, tag, rate, pitch)?
            }
            Engine::Local => LocalTts.synthesize(text, tag, rate)?,
        };
        let extension = match engine { Engine::Local => "wav", _ => "mp3" };
        Ok(Audio { bytes, extension, tag: tag.into() })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_keys_match_android_prefs() {
        assert_eq!(Engine::ALL.map(Engine::key), ["local", "microsoft", "baidu"]);
        assert_eq!(Engine::from_key("baidu"), Some(Engine::Baidu));
        assert_eq!(Engine::from_key("unknown"), None);
    }

    #[test]
    fn baidu_defaults_match_android() {
        assert_eq!(BaiduCredentials::default().per, 4119);
    }
}
