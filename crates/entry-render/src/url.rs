//! Resource URL rewrite, ported from `EntryRenderer.kt:154-190` and
//! `DictResources.kt`. Our ULFileSystem serves `file:///res/...` from MDD;
//! `entry://` / `sound://` are left for the app's navigation router.

use regex::{Captures, Regex};
use std::sync::OnceLock;

pub const RES_PREFIX: &str = "file:///res/";

pub(crate) fn regexes() -> &'static (Regex, Regex, Regex, Regex, Regex) {
    static R: OnceLock<(Regex, Regex, Regex, Regex, Regex)> = OnceLock::new();
    R.get_or_init(|| {
        (
            Regex::new(r#"(?i)<a\b[^>]*\bname\s*=\s*("[^"]*"|'[^']*')[^>]*>\s*</a>"#).unwrap(),
            Regex::new(r#"(?is)<script\b([^>]*)>(.*?)</script\s*>"#).unwrap(),
            Regex::new(r#"(?i)<link\b[^>]*>"#).unwrap(),
            Regex::new(r#"(?i)\b(src|href|poster)\s*=\s*("[^"]*"|'[^']*')"#).unwrap(),
            Regex::new(r#"(?i)url\(\s*(['"]?)([^)'"]*)['"]?\s*\)"#).unwrap(),
        )
    })
}

/// Quote a path segment for a URL while keeping `/` readable.
pub fn encode_path(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.as_bytes() {
        let c = *b as char;
        if c.is_ascii_alphanumeric() || matches!(c, '/' | '.' | '-' | '_' | '~') {
            out.push(c);
        } else {
            // Percent-encode UTF-8 bytes individually; the FileSystem
            // callback decodes them back into the original resource name.
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Decode `%XX` UTF-8 escapes back into text (Android `Uri.decode`).
/// Invalid escapes are kept verbatim.
pub fn decode_path(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = |b: u8| -> Option<u8> {
                match b {
                    b'0'..=b'9' => Some(b - b'0'),
                    b'a'..=b'f' => Some(b - b'a' + 10),
                    b'A'..=b'F' => Some(b - b'A' + 10),
                    _ => None,
                }
            };
            if let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Resolve a raw dictionary resource reference to something our host can
/// serve. Returns `None` for links that must not be rewritten.
pub fn resolve_resource(raw: &str) -> Option<String> {
    resolve_resource_scoped(raw, None)
}

fn resolve_resource_scoped(raw: &str, dict_id: Option<u32>) -> Option<String> {
    let value = raw.trim();
    if value.is_empty() { return None; }
    let lower = value.to_ascii_lowercase();
    if lower.starts_with("data:") || lower.starts_with("javascript:")
        || lower.starts_with("about:") || lower.starts_with('#')
        || lower.starts_with("entry://") || lower.starts_with("sound://")
        || lower.starts_with("http://") || lower.starts_with("https://")
    {
        return None;
    }
    let path = if lower.starts_with("file://") {
        value[7..].trim_start_matches(['/', '\\']).to_string()
    } else {
        value.trim_start_matches(['/', '\\']).to_string()
    };
    if path.is_empty() { return None; }
    let encoded = encode_path(&path.replace('\\', "/"));
    match dict_id {
        Some(id) => Some(format!("{RES_PREFIX}{id}/{encoded}")),
        None => Some(format!("{RES_PREFIX}{encoded}")),
    }
}

pub(crate) fn resolve_resource_scoped_for(raw: &str, dict_id: u32) -> Option<String> {
    resolve_resource_scoped(raw, Some(dict_id))
}

/// Rewrite resource URLs scoped to one dictionary (`file:///res/<dict_id>/...`)
/// so two dictionaries with identically named MDD assets cannot shadow each other.
pub fn rewrite_resources_scoped(text: &str, dict_id: u32) -> String {
    let (_, _, _, attr, css_url) = regexes();
    let with_attrs = attr.replace_all(text, |c: &Captures| {
        let name = &c[1];
        let quoted = &c[2];
        let quote = quoted.chars().next().unwrap_or('"');
        let value = &quoted[1..quoted.len() - 1];
        match resolve_resource_scoped(value, Some(dict_id)) {
            Some(url) => format!("{name}={quote}{url}{quote}"),
            None => c[0].to_string(),
        }
    });
    css_url.replace_all(&with_attrs, |c: &Captures| {
        let quote = &c[1];
        let value = &c[2];
        match resolve_resource_scoped(value, Some(dict_id)) {
            Some(url) => format!("url({quote}{url}{quote})"),
            None => c[0].to_string(),
        }
    }).into_owned()
}

/// Rewrite `src`/`href`/`poster` attributes and CSS `url(...)`.
pub fn rewrite_resources(text: &str) -> String {
    let (_, _, _, attr, css_url) = regexes();
    let with_attrs = attr.replace_all(text, |c: &Captures| {
        let name = &c[1];
        let quoted = &c[2];
        let quote = quoted.chars().next().unwrap_or('"');
        let value = &quoted[1..quoted.len() - 1];
        match resolve_resource(value) {
            Some(url) => format!("{name}={quote}{url}{quote}"),
            None => c[0].to_string(),
        }
    });
    css_url.replace_all(&with_attrs, |c: &Captures| {
        let quote = &c[1];
        let value = &c[2];
        match resolve_resource(value) {
            Some(url) => format!("url({quote}{url}{quote})"),
            None => c[0].to_string(),
        }
    }).into_owned()
}

/// Strip empty named anchors (they occupy a line and paint a hover underline).
pub fn strip_empty_anchors(html: &str) -> String {
    regexes().0.replace_all(html, "").into_owned()
}

/// Extract an attribute value from a tag's attribute string (double or single
/// quoted), matching `EntryRenderer.attrValue`.
pub fn attr_value(attrs: &str, name: &str) -> Option<String> {
    let re = Regex::new(&format!(r#"(?i)\b{name}\s*=\s*("([^"]*)"|'([^']*)')"#)).ok()?;
    let c = re.captures(attrs)?;
    let v = if !c[2].is_empty() || c[1].starts_with('"') { &c[2] } else { &c[3] };
    Some(v.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resolves_mdd_paths() {
        assert_eq!(resolve_resource("\\img\\a b.png"), Some("file:///res/img/a%20b.png".into()));
        assert_eq!(resolve_resource("file:///css/x.css"), Some("file:///res/css/x.css".into()));
        assert_eq!(resolve_resource("https://a/b.png"), None);
        assert_eq!(resolve_resource("entry://word"), None);
        assert_eq!(resolve_resource("sound://hwd/hello.mp3"), None);
    }
    #[test]
    fn rewrites_attributes_and_css() {
        let out = rewrite_resources(r#"<img src="\img\a.png"><div style="background:url('img/b.png')"></div>"#);
        assert!(out.contains("file:///res/img/a.png"));
        assert!(out.contains("url('file:///res/img/b.png')"));
    }
    #[test]
    fn decodes_percent_escapes() {
        assert_eq!(decode_path("idle%20away"), "idle away");
        assert_eq!(decode_path("%E6%97%A5%E6%9C%AC%E8%AA%9E"), "日本語");
        assert_eq!(decode_path("100%"), "100%");
        assert_eq!(decode_path("a%zzb"), "a%zzb");
    }
    #[test]
    fn attribute_extraction() {
        assert_eq!(attr_value(" type='text/css' href=\"a.css\"", "href").as_deref(), Some("a.css"));
    }
}
