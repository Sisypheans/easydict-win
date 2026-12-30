//! Normalisation of lookup results into the fields of the EasyDict Anki card.
//! Port of `AnkiNote.buildMulti`: each dictionary keeps its own CSS scope and
//! the card stores the original entry HTML (scripts/external styles removed).

use std::collections::{BTreeMap, HashSet};
use std::sync::OnceLock;

use regex::Regex;

pub type NoteFields = BTreeMap<String, String>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Word, Phonetic, RawEntry, Audio, Image, Source, SourceId, Context, Lang,
}

impl Field {
    pub fn name(self) -> &'static str {
        match self {
            Self::Word => "Word",
            Self::Phonetic => "Phonetic",
            Self::RawEntry => "RawEntry",
            Self::Audio => "Audio",
            Self::Image => "Image",
            Self::Source => "Source",
            Self::SourceId => "SourceId",
            Self::Context => "Context",
            Self::Lang => "Lang",
        }
    }
}

/// One dictionary's contribution to a card.
#[derive(Debug, Clone)]
pub struct EntryGroup {
    pub dict_title: String,
    pub dict_id: String,
    pub entries: Vec<String>,
}

/// Resolves a stylesheet `href` for `dict_id` to CSS text (MDD resource).
pub type StyleProvider<'a> = dyn Fn(&str, &str) -> Option<String> + 'a;

pub fn build_multi(
    word: &str,
    results: &[EntryGroup],
    context: &str,
    highlight_word: &str,
    style_provider: Option<&StyleProvider<'_>>,
) -> NoteFields {
    let mut body = String::new();
    let mut styles = String::new();
    let mut head_word = String::new();
    let mut phonetic = String::new();

    for (index, result) in results.iter().enumerate() {
        let raw_html = result.entries.join("<hr>");
        let entry = super::extract::extract(&raw_html);
        if head_word.is_empty() {
            head_word = entry.as_ref().map(|e| e.word.clone()).unwrap_or_default();
        }
        if phonetic.is_empty() {
            phonetic = entry.as_ref().map(|e| e.phonetic.clone())
                .filter(|s| !s.is_empty())
                .or_else(|| phonetic_of(&raw_html))
                .unwrap_or_default();
        }
        let cleaned = clean_raw(&raw_html);
        if cleaned.trim().is_empty() { continue; }

        let root = format!("ed-dict-{index}");
        if let Some(provider) = style_provider {
            let css = collect_style(&raw_html, &result.dict_id, provider, &format!(".{root}"));
            if !css.is_empty() { styles.push_str(&css); styles.push('\n'); }
        }
        body.push_str("<div class=\"ed-def-page\" data-dict=\"");
        body.push_str(&escape_attr(&result.dict_title));
        body.push_str("\"><div class=\"");
        body.push_str(&root);
        body.push_str("\">");
        body.push_str(&cleaned);
        body.push_str("</div></div>");
    }

    let raw = if styles.is_empty() {
        body
    } else {
        format!("<style>{styles}</style>{body}")
    };
    fields(
        if head_word.is_empty() { word } else { &head_word },
        &phonetic,
        &raw,
        &results.iter().map(|r| r.dict_title.as_str()).collect::<Vec<_>>().join(" / "),
        &results.iter().map(|r| r.dict_id.as_str()).collect::<Vec<_>>().join(","),
        context,
        highlight_word,
        word,
    )
}

fn fields(
    word: &str, phonetic: &str, raw: &str, source: &str, source_id: &str,
    context: &str, highlight_word: &str, lang_source: &str,
) -> NoteFields {
    let mut out = NoteFields::new();
    for (key, value) in [
        (Field::Word, word), (Field::Phonetic, phonetic), (Field::RawEntry, raw),
        (Field::Audio, ""), (Field::Image, ""), (Field::Source, source),
        (Field::SourceId, source_id), (Field::Context, &highlight_context(context, highlight_word)),
        (Field::Lang, detect_lang(lang_source)),
    ] {
        out.insert(key.name().to_string(), value.to_string());
    }
    out
}

pub fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn escape_attr(text: &str) -> String {
    escape_html(text).replace('"', "&quot;")
}

/// Bold every occurrence of the queried word, escaping the remaining text.
pub fn highlight_context(context: &str, word: &str) -> String {
    if context.is_empty() || word.is_empty() { return escape_html(context); }
    // `regex` has no look-around, so ASCII word boundaries are checked on the
    // surrounding bytes (the Android implementation uses look-behind/ahead).
    let ascii_word = word.chars().all(|c| c.is_ascii_alphabetic() || c == '\'' || c == '-');
    let regex = match Regex::new(&format!(r"(?i){}", regex::escape(word))) {
        Ok(r) => r,
        Err(_) => return escape_html(context),
    };
    let mut out = String::new();
    let mut last = 0;
    for m in regex.find_iter(context) {
        let before = context[..m.start()].chars().next_back();
        let after = context[m.end()..].chars().next();
        let boundary = !ascii_word
            || (!before.is_some_and(|c| c.is_ascii_alphabetic())
                && !after.is_some_and(|c| c.is_ascii_alphabetic()));
        if !boundary { continue; }
        out.push_str(&escape_html(&context[last..m.start()]));
        out.push_str("<b class=\"ed-query\">");
        out.push_str(&escape_html(m.as_str()));
        out.push_str("</b>");
        last = m.end();
    }
    out.push_str(&escape_html(&context[last..]));
    out
}

/// Remove scripts, inline styles, external stylesheets and images.
pub fn clean_raw(html: &str) -> String {
    let r = regexes();
    let mut out = r.script.replace_all(html, "").to_string();
    out = r.style.replace_all(&out, "").to_string();
    out = r.link.replace_all(&out, "").to_string();
    out = r.img.replace_all(&out, "").to_string();
    out.trim().to_string()
}

fn collect_style(
    html: &str, dict_id: &str, provider: &StyleProvider<'_>, root: &str,
) -> String {
    let r = regexes();
    let mut seen = HashSet::new();
    let mut css = String::new();
    for cap in r.link_tag.captures_iter(html) {
        let tag = &cap[0];
        if !tag.to_ascii_lowercase().contains("stylesheet") { continue; }
        let href = match r.href_attr.captures(tag).map(|c| c[1].to_string()) { Some(h) => h, None => continue };
        if !seen.insert(href.clone()) { continue; }
        if let Some(text) = provider(dict_id, &href).filter(|s| !s.is_empty()) {
            css.push_str(&text);
            css.push('\n');
        }
    }
    if css.is_empty() { String::new() } else { scope_css(&css, root) }
}

/// Port of Android `CssScope.kt`: scope dictionary CSS under `root`, keep
/// nested at-rules (`@media`, `@supports`, `@document`, `@layer`,
/// `@container`), handle comments and map `html/body/:root` to the root.
fn scope_css(css: &str, root: &str) -> String {
    fn strip_comments(input: &str) -> String {
        let mut out = String::with_capacity(input.len());
        let mut rest = input;
        while let Some(start) = rest.find("/*") {
            out.push_str(&rest[..start]);
            match rest[start + 2..].find("*/") {
                Some(end) => rest = &rest[start + 2 + end + 2..],
                None => { rest = ""; break; }
            }
        }
        out.push_str(rest);
        out
    }
    fn match_brace(css: &str, open: usize) -> Option<usize> {
        let bytes = css.as_bytes();
        let mut depth = 0i32;
        for (i, b) in bytes.iter().enumerate().skip(open) {
            match *b {
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 { return Some(i); }
                }
                _ => {}
            }
        }
        None
    }
    fn selector(prelude: &str, root: &str) -> String {
        prelude.split(',').map(|part| {
            let sel = part.trim();
            if sel.is_empty() || sel.starts_with(root) {
                sel.to_string()
            } else if matches!(sel.to_ascii_lowercase().as_str(), "html" | "body" | ":root") {
                root.to_string()
            } else {
                let first = sel.split_whitespace().next().unwrap_or(sel);
                if matches!(first.to_ascii_lowercase().as_str(), "html" | "body" | ":root") {
                    format!("{}{}", root, &sel[first.len()..])
                } else {
                    format!("{} {}", root, sel)
                }
            }
        }).collect::<Vec<_>>().join(",")
    }
    fn scope(css: &str, root: &str) -> String {
        let mut out = String::new();
        let mut index = 0usize;
        while index < css.len() {
            let Some(rel_brace) = css[index..].find('{') else {
                out.push_str(&css[index..]);
                break;
            };
            let brace = index + rel_brace;
            let Some(end) = match_brace(css, brace) else {
                out.push_str(&css[index..]);
                break;
            };
            let prelude = css[index..brace].trim();
            let body = &css[brace + 1..end];
            let nested = ["@media", "@supports", "@document", "@layer", "@container"]
                .iter().any(|p| prelude.to_ascii_lowercase().starts_with(p));
            if nested {
                out.push_str(prelude);
                out.push('{');
                out.push_str(&scope(body, root));
                out.push('}');
            } else if prelude.starts_with('@') {
                out.push_str(prelude);
                out.push('{');
                out.push_str(body);
                out.push('}');
            } else if prelude.is_empty() {
                out.push('{');
                out.push_str(body);
                out.push('}');
            } else {
                out.push_str(&selector(prelude, root));
                out.push('{');
                out.push_str(body);
                out.push('}');
            }
            index = end + 1;
        }
        out
    }
    scope(&strip_comments(css), root).trim().to_string()
}

/// First slash/bracket fragment containing IPA characters.
pub fn phonetic_of(html: &str) -> Option<String> {
    let text = html_to_text(html);
    let r = regexes();
    for regex in [&r.slash, &r.bracket] {
        for cap in regex.captures_iter(&text) {
            let body = cap[1].trim();
            if body.chars().any(|c| IPA_CHARS.contains(c)) { return Some(body.to_string()); }
        }
    }
    None
}

pub fn detect_lang(text: &str) -> &'static str {
    if text.chars().any(|c| ('\u{3040}'..='\u{30ff}').contains(&c)) { return "ja"; }
    if text.chars().any(|c| ('\u{ac00}'..='\u{d7af}').contains(&c)) { return "ko"; }
    if text.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)) { return "zh"; }
    "en"
}

fn html_to_text(html: &str) -> String {
    let stripped = regexes().tag.replace_all(html, " ");
    unescape(&stripped).split_whitespace().collect::<Vec<_>>().join(" ")
}

fn unescape(text: &str) -> String {
    text.replace("&nbsp;", " ").replace("&amp;", "&")
        .replace("&lt;", "<").replace("&gt;", ">").replace("&quot;", "\"")
}

const IPA_CHARS: &str = "ːˈˌəɜɔæʌθðʃʒŋɡɪʊ";

struct Regexes {
    script: Regex, style: Regex, link: Regex, link_tag: Regex, img: Regex,
    href_attr: Regex,
    slash: Regex, bracket: Regex, tag: Regex,
}

fn regexes() -> &'static Regexes {
    static REGEXES: OnceLock<Regexes> = OnceLock::new();
    REGEXES.get_or_init(|| Regexes {
        script: Regex::new(r"(?is)<script\b[^>]*>.*?</script>").unwrap(),
        style: Regex::new(r"(?is)<style\b[^>]*>.*?</style>").unwrap(),
        link: Regex::new(r"(?i)<link\b[^>]*>").unwrap(),
        link_tag: Regex::new(r"(?i)<link\b[^>]*>").unwrap(),
        img: Regex::new(r"(?i)<img\b[^>]*>").unwrap(),
        href_attr: Regex::new(r#"(?i)href\s*=\s*["']([^"']+)["']"#).unwrap(),
        slash: Regex::new(r"/([^/\n]{1,40})/").unwrap(),
        bracket: Regex::new(r"\[([^\]\n]{1,40})\]").unwrap(),
        tag: Regex::new(r"(?s)<[^>]+>").unwrap(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn highlights_ascii_word_with_word_boundaries() {
        assert_eq!(
            highlight_context("Hello, hello world & <b>", "hello"),
            "<b class=\"ed-query\">Hello</b>, <b class=\"ed-query\">hello</b> world &amp; &lt;b&gt;"
        );
        assert_eq!(highlight_context("ahello", "hello"), "ahello");
    }

    #[test]
    fn cleans_raw_entry() {
        let html = r#"<link rel="stylesheet" href="a.css"><script>x()</script><img src="x.png"><div>body</div>"#;
        assert_eq!(clean_raw(html), "<div>body</div>");
    }

    #[test]
    fn detects_language_by_unicode_range() {
        // Same priority as AnkiNote.detectLang: kana > hangul > han > en.
        assert_eq!(detect_lang("こんにちは"), "ja");
        assert_eq!(detect_lang("日本語"), "zh");
        assert_eq!(detect_lang("안녕"), "ko");
        assert_eq!(detect_lang("中文"), "zh");
        assert_eq!(detect_lang("hello"), "en");
    }

    #[test]
    fn finds_ipa_phonetic() {
        assert_eq!(phonetic_of("<div>/həˈloʊ/</div>"), Some("həˈloʊ".into()));
    }

    #[test]
    fn builds_multi_dictionary_fields() {
        let results = vec![
            EntryGroup { dict_title: "Oxford".into(), dict_id: "1".into(), entries: vec!["<link rel=\"stylesheet\" href=\"a.css\"><div>one</div>".into()] },
            EntryGroup { dict_title: "朗文".into(), dict_id: "2".into(), entries: vec!["<div>two</div>".into()] },
        ];
        let provider = |_: &str, _: &str| Some("p { color: red; }".to_string());
        let fields = build_multi("hello", &results, "say hello", "hello", Some(&provider));
        assert_eq!(fields["Source"], "Oxford / 朗文");
        assert_eq!(fields["SourceId"], "1,2");
        assert_eq!(fields["Word"], "hello");
        assert_eq!(fields["Lang"], "en");
        assert!(fields["RawEntry"].contains("ed-dict-0"));
        assert!(fields["RawEntry"].contains("ed-dict-1"));
        assert!(fields["RawEntry"].contains(".ed-dict-0 p"));
        assert_eq!(fields["Context"], "say <b class=\"ed-query\">hello</b>");
    }
}
