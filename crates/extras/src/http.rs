//! Shared synchronous HTTP plumbing for AnkiConnect, online translation and
//! the HTTP-based TTS engine.
//!
//! Every request can go through an optional proxy (`http://127.0.0.1:7893` on
//! this machine). HTTP status is deliberately not treated as a transport
//! error so callers can read the error body, matching the Android client's
//! `errorStream` handling.

use std::io::Read;
use std::time::Duration;

use serde_json::Value;

use crate::{Error, Result};

pub(crate) fn agent(
    proxy: Option<&str>,
    connect_timeout: Duration,
    read_timeout: Duration,
) -> Result<ureq::Agent> {
    let mut builder = ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_connect(Some(connect_timeout))
        .timeout_recv_response(Some(read_timeout))
        .timeout_recv_body(Some(read_timeout));
    if let Some(p) = proxy.map(str::trim).filter(|p| !p.is_empty()) {
        let proxy = ureq::Proxy::new(p).map_err(|e| Error::Http(e.to_string()))?;
        builder = builder.proxy(Some(proxy));
    }
    Ok(builder.build().new_agent())
}

pub(crate) fn read_body(resp: &mut ureq::http::Response<ureq::Body>) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    resp.body_mut()
        .as_reader()
        .read_to_end(&mut out)
        .map_err(|e| Error::Http(e.to_string()))?;
    Ok(out)
}

/// POST a JSON document and return `(status, body)` for any HTTP status.
pub(crate) fn post_json(
    url: &str,
    payload: &Value,
    headers: &[(&str, &str)],
    proxy: Option<&str>,
    connect_timeout: Duration,
    read_timeout: Duration,
) -> Result<(u16, Vec<u8>)> {
    let body = serde_json::to_vec(payload)?;
    let mut req = agent(proxy, connect_timeout, read_timeout)?
        .post(url)
        .header("Content-Type", "application/json");
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let mut resp = req.send(&body[..]).map_err(|e| Error::Http(format!("{url}: {e}")))?;
    let status = resp.status().as_u16();
    Ok((status, read_body(&mut resp)?))
}

/// POST a pre-encoded body (used by Baidu's double-urlencoded form).
pub(crate) fn post_raw(
    url: &str,
    content_type: &str,
    body: &[u8],
    proxy: Option<&str>,
    connect_timeout: Duration,
    read_timeout: Duration,
) -> Result<(u16, Vec<u8>, String)> {
    let mut resp = agent(proxy, connect_timeout, read_timeout)?
        .post(url)
        .header("Content-Type", content_type)
        .send(body)
        .map_err(|e| Error::Http(format!("{url}: {e}")))?;
    let status = resp.status().as_u16();
    let content = resp
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    Ok((status, read_body(&mut resp)?, content))
}

pub(crate) fn get_bytes(
    url: &str,
    proxy: Option<&str>,
    connect_timeout: Duration,
    read_timeout: Duration,
) -> Result<(u16, Vec<u8>)> {
    let mut resp = agent(proxy, connect_timeout, read_timeout)?
        .get(url)
        .call()
        .map_err(|e| Error::Http(format!("{url}: {e}")))?;
    let status = resp.status().as_u16();
    Ok((status, read_body(&mut resp)?))
}

/// Percent-encode a byte string for `application/x-www-form-urlencoded`.
pub(crate) fn url_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        match *byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Extract `error.message` from an OpenAI-compatible error body.
pub(crate) fn json_error_message(body: &[u8]) -> String {
    serde_json::from_slice::<Value>(body)
        .ok()
        .and_then(|v| v["error"]["message"].as_str().map(str::to_string))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| String::from_utf8_lossy(body).chars().take(160).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_form_values() {
        assert_eq!(url_encode("hello world&a=1"), "hello%20world%26a%3D1");
        assert_eq!(url_encode("こんにちは"), "%E3%81%93%E3%82%93%E3%81%AB%E3%81%A1%E3%81%AF");
    }
}
