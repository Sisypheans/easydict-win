//! Baidu cloud short-text TTS, port of `tts/BaiduTts.kt`.
//!
//! API Key / Secret Key are exchanged for an `access_token`, then the text is
//! posted as a form to `text2audio` and the mp3 bytes are returned. Results are
//! cached for seven days. Long text is split at punctuation so a single
//! request never exceeds the service's byte limit.

use std::sync::Mutex;
use std::time::Duration;

use serde_json::Value;

use crate::{Error, Result, http};

use super::cache::AudioCache;

const TOKEN_URL: &str = "https://aip.baidubce.com/oauth/2.0/token";
const SYNTH_URL: &str = "https://tsn.baidu.com/text2audio";
const MAX_BYTES: usize = 900;
const BREAK_CHARS: &[char] = &[
    ' ', ',', '.', ';', ':', '!', '?', '\n', '\t',
    '，', '。', '；', '：', '！', '？',
];

#[derive(Debug, Clone)]
struct Token {
    value: String,
    owner: String,
    expires_at: u64,
}

#[derive(Debug, Clone)]
pub struct BaiduTts {
    api_key: String,
    secret_key: String,
    per: i32,
    cuid: String,
    proxy: Option<String>,
    cache: AudioCache,
    token: std::sync::Arc<Mutex<Option<Token>>>,
}

impl BaiduTts {
    pub fn new(
        api_key: &str, secret_key: &str, per: i32, cuid: &str,
        cache: &AudioCache, proxy: Option<&str>,
    ) -> Self {
        Self {
            api_key: api_key.into(),
            secret_key: secret_key.into(),
            per,
            cuid: cuid.into(),
            proxy: proxy.map(str::to_string),
            cache: cache.clone(),
            token: std::sync::Arc::new(Mutex::new(None)),
        }
    }

    /// Synthesise mp3 bytes. Missing credentials and network/API failures are
    /// reported as errors so the caller can fall back to the next engine.
    pub fn synthesize(&self, text: &str, tag: &str, rate: f32, pitch: f32) -> Result<Vec<u8>> {
        if text.is_empty() { return Err(Error::Tts("empty text".into())); }
        if self.api_key.is_empty() || self.secret_key.is_empty() {
            return Err(Error::Tts("Baidu API key / secret key are not configured".into()));
        }
        let parts = cache_parts(self.per, tag, rate, pitch, text);
        if let Some(bytes) = self.cache.get_owned(&parts) { return Ok(bytes); }
        let bytes = self.synthesize_blocking(text, rate, pitch)?;
        self.cache.put_owned(&bytes, &parts)?;
        Ok(bytes)
    }

    fn synthesize_blocking(&self, text: &str, rate: f32, pitch: f32) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        for chunk in split_text(text) {
            out.extend(self.request_chunk(&chunk, rate, pitch)?);
        }
        if out.is_empty() { return Err(Error::Tts("synthesised audio is empty".into())); }
        Ok(out)
    }

    fn request_chunk(&self, chunk: &str, rate: f32, pitch: f32) -> Result<Vec<u8>> {
        for attempt in 0..2 {
            let token = self.token()?;
            let outcome = self.call_synthesis(&token, chunk, rate, pitch)?;
            if let Some(bytes) = outcome.bytes { return Ok(bytes); }
            if outcome.invalid_token && attempt == 0 {
                if let Ok(mut guard) = self.token.lock() { *guard = None; }
                continue;
            }
            return Err(Error::Tts(outcome.error));
        }
        Err(Error::Tts("synthesis failed".into()))
    }

    fn call_synthesis(&self, token: &str, text: &str, rate: f32, pitch: f32) -> Result<Outcome> {
        let spd = (((rate - 0.5) / 1.5 * 15.0).round() as i32).clamp(0, 15);
        let pit = ((5.0 + (pitch - 1.0) * 10.0).round() as i32).clamp(0, 15);
        // The documentation recommends double URL-encoding `tex`.
        let tex = http::url_encode(&http::url_encode(text));
        let body = format!(
            "tex={tex}&lan=zh&cuid={}&ctp=1&aue=3&tok={}&spd={spd}&pit={pit}&vol=5&per={}",
            http::url_encode(&self.cuid), http::url_encode(token), self.per,
        );
        let (status, bytes, content_type) = http::post_raw(
            SYNTH_URL,
            "application/x-www-form-urlencoded; charset=utf-8",
            body.as_bytes(),
            self.proxy.as_deref(),
            Duration::from_secs(10),
            Duration::from_secs(30),
        )?;
        if (200..300).contains(&status) && content_type.to_ascii_lowercase().starts_with("audio") {
            if bytes.is_empty() {
                return Ok(Outcome { bytes: None, invalid_token: false, error: "audio is empty".into() });
            }
            return Ok(Outcome { bytes: Some(bytes), invalid_token: false, error: String::new() });
        }
        let message = String::from_utf8_lossy(&bytes);
        let json: Option<Value> = serde_json::from_slice(&bytes).ok();
        let code = json.as_ref().and_then(|v| v["err_no"].as_i64()).unwrap_or(-1);
        let detail = json.as_ref().and_then(|v| v["err_msg"].as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or(&message[..message.len().min(120)])
            .to_string();
        Ok(Outcome {
            bytes: None,
            invalid_token: code == 110 || code == 111,
            error: format!("Baidu error {code}: {detail}"),
        })
    }

    fn token(&self) -> Result<String> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if let Ok(guard) = self.token.lock() {
            if let Some(t) = guard.as_ref() {
                if t.owner == self.api_key && t.expires_at > now { return Ok(t.value.clone()); }
            }
        }
        let url = format!(
            "{TOKEN_URL}?grant_type=client_credentials&client_id={}&client_secret={}",
            http::url_encode(&self.api_key), http::url_encode(&self.secret_key),
        );
        let (status, body) = http::get_bytes(
            &url, self.proxy.as_deref(), Duration::from_secs(10), Duration::from_secs(30),
        )?;
        if !(200..300).contains(&status) {
            return Err(Error::Tts(format!("token HTTP {status}")));
        }
        let json: Value = serde_json::from_slice(&body)?;
        let value = json["access_token"].as_str().unwrap_or("").to_string();
        if value.is_empty() {
            let detail = json["error_description"].as_str().unwrap_or("no access_token");
            return Err(Error::Tts(format!("token request failed: {detail}")));
        }
        let expires_in = json["expires_in"].as_u64().unwrap_or(2_592_000);
        let token = Token { value: value.clone(), owner: self.api_key.clone(), expires_at: now + expires_in.saturating_sub(60) };
        if let Ok(mut guard) = self.token.lock() { *guard = Some(token); }
        Ok(value)
    }
}

struct Outcome {
    bytes: Option<Vec<u8>>,
    invalid_token: bool,
    error: String,
}

fn cache_parts(per: i32, tag: &str, rate: f32, pitch: f32, text: &str) -> Vec<String> {
    vec!["v1".into(), "baidu".into(), per.to_string(), tag.into(), rate.to_string(), pitch.to_string(), text.into()]
}

impl AudioCache {
    /// Convenience for the Baidu cache key which is built from owned strings.
    fn get_owned(&self, parts: &[String]) -> Option<Vec<u8>> {
        let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
        self.get(&refs)
    }
    fn put_owned(&self, bytes: &[u8], parts: &[String]) -> Result<()> {
        let refs: Vec<&str> = parts.iter().map(String::as_str).collect();
        self.put(bytes, &refs)
    }
}

/// Split at punctuation to keep each request under `MAX_BYTES`.
/// Android measures GBK bytes; UTF-8 byte length is a conservative upper bound
/// for the same text (3 bytes per Han character vs 2 in GBK).
pub fn split_text(text: &str) -> Vec<String> {
    if text.len() <= MAX_BYTES { return vec![text.to_string()]; }
    let chars: Vec<char> = text.chars().collect();
    let mut chunks = Vec::new();
    let mut start = 0;
    while start < chars.len() {
        let mut end = start;
        let mut bytes = 0;
        while end < chars.len() {
            let size = chars[end].len_utf8();
            if bytes + size > MAX_BYTES { break; }
            bytes += size;
            end += 1;
        }
        if end == start { end = start + 1; }
        if end < chars.len() {
            if let Some(cut) = chars[start..end].iter().rposition(|c| BREAK_CHARS.contains(c)) {
                if start + cut > start { end = start + cut + 1; }
            }
        }
        chunks.push(chars[start..end].iter().collect());
        start = end;
    }
    chunks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_long_text_at_punctuation() {
        let text = "これは長い文章です。".repeat(200);
        let chunks = split_text(&text);
        assert!(chunks.len() > 1);
        assert!(chunks.iter().all(|c| c.len() <= MAX_BYTES));
        assert_eq!(chunks.concat(), text);
    }

    #[test]
    fn short_text_stays_whole() {
        assert_eq!(split_text("你好"), vec!["你好"]);
    }
}
