//! Microsoft Edge read-aloud TTS, port of `tts/MicrosoftTts.kt`.
//!
//! The Edge endpoint upgrades a WebSocket and streams mp3 frames. Microsoft
//! requires the `Sec-MS-GEC` v2 token (see `gec.rs`) plus browser-like
//! handshake headers, otherwise the handshake answers 403. A single blocking
//! socket read loop collects frames until `Path:turn.end`, with a read timeout
//! that widens with the text length.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

use http::Uri;
use tungstenite::{ClientRequestBuilder, Message, client};

use crate::{Error, Result};

use super::cache::AudioCache;
use super::gec::{filetime_ticks, generate_token};
use super::lang::voice;

const HOST: &str = "speech.platform.bing.com";
const TRUSTED_TOKEN: &str = "6A5AA1D4EAFF4E9FB37E23D68491D6F4";
const SEC_MS_GEC_VERSION: &str = "2-143.0.3650.75";
const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36 Edg/143.0.0.0";
const ORIGIN: &str = "chrome-extension://jdiccldimpdaibmpdkjnbmckianbfold";

#[derive(Debug, Clone)]
pub struct EdgeTts {
    cache: AudioCache,
    proxy: Option<String>,
}

impl EdgeTts {
    pub fn new(cache: &AudioCache, proxy: Option<&str>) -> Self {
        Self { cache: cache.clone(), proxy: proxy.map(str::to_string) }
    }

    /// Synthesise a complete mp3. Cache key matches the Android implementation.
    pub fn synthesize(&self, text: &str, tag: &str, rate: f32, pitch: f32) -> Result<Vec<u8>> {
        if text.is_empty() { return Err(Error::Tts("empty text".into())); }
        let name = voice(tag);
        let parts = ["v1", "microsoft", name, &rate.to_string(), &pitch.to_string(), text];
        let owned: Vec<String> = parts.iter().map(|s| s.to_string()).collect();
        let refs: Vec<&str> = owned.iter().map(String::as_str).collect();
        if let Some(bytes) = self.cache.get(&refs) { return Ok(bytes); }
        let bytes = self.stream_audio(text, name, rate, pitch)?;
        if bytes.is_empty() { return Err(Error::Tts("Edge TTS returned no audio".into())); }
        self.cache.put(&bytes, &refs)?;
        Ok(bytes)
    }

    fn stream_audio(&self, text: &str, name: &str, rate: f32, pitch: f32) -> Result<Vec<u8>> {
        let timeout = Duration::from_millis((8_000 + text.len() as u64 * 60).min(45_000));
        let stream = open_stream(self.proxy.as_deref(), timeout)?;
        let config = tls_config()?;
        let domain = rustls::pki_types::ServerName::try_from(HOST)
            .map_err(|e| Error::Tts(format!("invalid server name: {e}")))?
            .to_owned();
        let conn = rustls::ClientConnection::new(config, domain)
            .map_err(|e| Error::Tts(format!("TLS setup: {e}")))?;
        let tls = rustls::StreamOwned::new(conn, stream);

        let uri: Uri = ws_url().parse().map_err(|e| Error::Tts(format!("invalid url: {e}")))?;
        let request = ClientRequestBuilder::new(uri)
            .with_header("User-Agent", USER_AGENT)
            .with_header("Origin", ORIGIN)
            .with_header("Pragma", "no-cache")
            .with_header("Cache-Control", "no-cache")
            .with_header("Accept-Language", "en-US,en;q=0.9")
            .with_header("Cookie", format!("muid={};", uuid_hex().to_uppercase()));
        let (mut socket, response) = client(request, tls)
            .map_err(|e| Error::Tts(format!("Edge TTS handshake: {e}")))?;
        tracing::debug!(status = %response.status(), "Edge TTS websocket connected");

        socket.send(Message::text(config_message()))
            .map_err(|e| Error::Tts(format!("send speech.config: {e}")))?;
        socket.send(Message::text(ssml_message(text, name, rate, pitch)))
            .map_err(|e| Error::Tts(format!("send ssml: {e}")))?;
        socket.flush().map_err(|e| Error::Tts(format!("flush: {e}")))?;

        let mut audio = Vec::new();
        let mut ended = false;
        loop {
            let message = match socket.read() {
                Ok(message) => message,
                Err(e) => {
                    tracing::debug!(%e, "Edge TTS socket ended early");
                    return Err(Error::Tts(format!("Edge TTS stream interrupted: {e}")));
                }
            };
            match message {
                Message::Binary(raw) => {
                    if let Some(bytes) = parse_audio(&raw) { audio.extend_from_slice(bytes); }
                }
                Message::Text(text) => {
                    if text.to_ascii_lowercase().contains("path:turn.end") {
                        ended = true;
                        break;
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
        let _ = socket.close(None);
        if !ended {
            return Err(Error::Tts("Edge TTS ended before turn.end".into()));
        }
        Ok(audio)
    }
}

fn tls_config() -> Result<Arc<rustls::ClientConfig>> {
    use std::sync::OnceLock;
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    if let Some(cfg) = CONFIG.get() { return Ok(Arc::clone(cfg)); }
    let mut root_store = rustls::RootCertStore::empty();
    root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let cfg = Arc::new(
        rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| Error::Tts(format!("TLS protocol versions: {e}")))?
            .with_root_certificates(root_store)
            .with_no_client_auth(),
    );
    let _ = CONFIG.set(Arc::clone(&cfg));
    Ok(cfg)
}

/// Open the TCP stream, tunnelling through an HTTP proxy when configured.
fn open_stream(proxy: Option<&str>, timeout: Duration) -> Result<TcpStream> {
    let stream = match proxy.map(str::trim).filter(|p| !p.is_empty()) {
        Some(proxy) => {
            let raw = proxy.strip_prefix("http://").or_else(|| proxy.strip_prefix("https://")).unwrap_or(proxy);
            let raw = raw.trim_end_matches('/').split('/').next().unwrap_or(raw);
            let (host, port) = raw.rsplit_once(':')
                .and_then(|(h, p)| p.parse::<u16>().ok().map(|p| (h, p)))
                .unwrap_or((raw, 7890));
            let mut stream = TcpStream::connect((host, port))?;
            stream.set_read_timeout(Some(timeout))?;
            stream.set_write_timeout(Some(timeout))?;
            write!(stream, "CONNECT {HOST}:443 HTTP/1.1\r\nHost: {HOST}:443\r\n\r\n")?;
            stream.flush()?;
            let mut reader = BufReader::new(stream.try_clone()?);
            let mut line = String::new();
            reader.read_line(&mut line)?;
            if !line.contains(" 200") {
                return Err(Error::Tts(format!("proxy CONNECT failed: {}", line.trim())));
            }
            // Consume the remaining response headers up to the blank line.
            loop {
                line.clear();
                if reader.read_line(&mut line)? == 0 || line == "\r\n" || line == "\n" { break; }
            }
            stream
        }
        None => TcpStream::connect((HOST, 443))?,
    };
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    Ok(stream)
}

fn ws_url() -> String {
    format!(
        "wss://{HOST}/consumer/speech/synthesize/readaloud/edge/v1?TrustedClientToken={TRUSTED_TOKEN}&ConnectionId={}&Sec-MS-GEC={}&Sec-MS-GEC-Version={SEC_MS_GEC_VERSION}",
        uuid_hex(),
        generate_token(filetime_ticks()),
    )
}

fn uuid_hex() -> String {
    let bytes = rand::random::<[u8; 16]>();
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn config_message() -> String {
    format!(
        "X-Timestamp:{}\r\nContent-Type:application/json; charset=utf-8\r\nPath:speech.config\r\n\r\n{}",
        timestamp(),
        r#"{"context":{"synthesis":{"audio":{"metadataoptions":{"sentenceBoundaryEnabled":"false","wordBoundaryEnabled":"false"},"outputFormat":"audio-24khz-48kbitrate-mono-mp3"}}}}"#,
    )
}

pub fn ssml_message(text: &str, name: &str, rate: f32, pitch: f32) -> String {
    let language = name.split('-').take(2).collect::<Vec<_>>().join("-");
    let ssml = format!(
        "<speak version='1.0' xmlns='http://www.w3.org/2001/10/synthesis' xml:lang='{language}'><voice name='{name}'><prosody pitch='{}' rate='{}'>{}</prosody></voice></speak>",
        percent(pitch), percent(rate), escape_xml(text),
    );
    format!(
        "X-RequestId:{}\r\nContent-Type:application/ssml+xml\r\nX-Timestamp:{}\r\nPath:ssml\r\n\r\n{ssml}",
        uuid_hex(), timestamp(),
    )
}

fn percent(value: f32) -> String {
    let pct = ((value - 1.0) * 100.0) as i32;
    if pct >= 0 { format!("+{pct}%") } else { format!("{pct}%") }
}

fn timestamp() -> String {
    use time::OffsetDateTime;
    let format = time::format_description::parse_borrowed::<2>(
        "[weekday repr:short] [month repr:short] [day] [year] [hour]:[minute]:[second] GMT+0000 (Coordinated Universal Time)",
    ).ok();
    match format {
        Some(f) => OffsetDateTime::now_utc().format(&f).unwrap_or_default(),
        None => String::new(),
    }
}

fn escape_xml(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
        .replace('"', "&quot;").replace('\'', "&apos;")
}

/// Binary frame: two-byte header length, `Path:audio` header, then mp3 data.
pub fn parse_audio(raw: &[u8]) -> Option<&[u8]> {
    if raw.len() < 2 { return None; }
    let header_len = ((raw[0] as usize) << 8) | raw[1] as usize;
    let start = 2 + header_len;
    (start < raw.len()).then(|| &raw[start..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_binary_audio_frames() {
        let mut frame = vec![0, 12];
        frame.extend_from_slice(b"Path:audio\r\n");
        frame.extend_from_slice(b"MP3DATA");
        assert_eq!(parse_audio(&frame), Some(&b"MP3DATA"[..]));
        assert_eq!(parse_audio(&[0]), None);
        assert_eq!(parse_audio(&[0, 2, b'a', b'b']), None);
    }

    #[test]
    fn ssml_uses_voice_language_and_prosody() {
        let msg = ssml_message("a & b", "en-US-AriaNeural", 1.2, 0.9);
        assert!(msg.contains("xml:lang='en-US'"));
        assert!(msg.contains("pitch='-10%' rate='+20%'"));
        assert!(msg.contains("a &amp; b"));
        assert!(msg.contains("Path:ssml"));
    }

    #[test]
    fn config_message_uses_mp3_output() {
        assert!(config_message().contains("audio-24khz-48kbitrate-mono-mp3"));
        assert!(config_message().contains("Path:speech.config"));
    }

    #[test]
    fn url_contains_gec_token_and_version() {
        let url = ws_url();
        assert!(url.contains("Sec-MS-GEC="));
        assert!(url.contains("Sec-MS-GEC-Version=2-143.0.3650.75"));
        assert!(url.contains("TrustedClientToken=6A5AA1D4EAFF4E9FB37E23D68491D6F4"));
    }
}
