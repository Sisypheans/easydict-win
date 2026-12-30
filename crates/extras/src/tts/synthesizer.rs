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
    local_engine: String,
    edge_client: EdgeTts,
    baidu_client: BaiduTts,
}

impl Synthesizer {
    pub fn new(
        cache: &AudioCache,
        proxy: Option<&str>,
        baidu: BaiduCredentials,
        local_engine: impl Into<String>,
    ) -> Self {
        let local_engine = local_engine.into();
        let edge_client = EdgeTts::new(cache, proxy);
        let baidu_client = BaiduTts::new(
            &baidu.api_key, &baidu.secret_key, baidu.per,
            &baidu.cuid, cache, proxy,
        );
        Self {
            cache: cache.clone(),
            local_engine,
            edge_client,
            baidu_client,
        }
    }

    pub fn synthesize(
        &self, engine: Engine, text: &str, tag: &str, rate: f32, pitch: f32,
    ) -> Result<Audio> {
        let bytes = match engine {
            Engine::Microsoft => {
                self.edge_client.synthesize(text, tag, rate, pitch)?
            }
            Engine::Baidu => {
                self.baidu_client.synthesize(text, tag, rate, pitch)?
            }
            Engine::Local => {
                let rate_s = rate.to_string();
                let pitch_s = pitch.to_string();
                let parts = ["v1", "local", self.local_engine.as_str(), tag, &rate_s, &pitch_s, text];
                if let Some(bytes) = self.cache.get(&parts) {
                    bytes
                } else {
                    let bytes = LocalTts.synthesize(text, tag, rate, pitch, &self.local_engine)?;
                    self.cache.put(&bytes, &parts)?;
                    bytes
                }
            }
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
