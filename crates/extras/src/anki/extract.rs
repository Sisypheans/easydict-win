//! Structural dictionary extraction, ported from Android `anki/*Extractor.kt`.
//!
//! The note builder only consumes `Word` and `Phonetic`; extractors still use
//! the same required/optional structural fingerprints and priority order as
//! Android so the selected entry matches the Android card.

use std::sync::OnceLock;

use regex::Regex;
use scraper::{Html, Selector};

#[derive(Debug, Clone, Default)]
pub struct DictEntry {
    pub word: String,
    pub phonetic: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind { Longman, Xinshiji, Xsjrih, Moji, PlainText }

struct Fingerprint {
    kind: Kind,
    required: &'static [&'static str],
    optional: &'static [&'static str],
    min_score: usize,
}

const REGISTRY: &[Fingerprint] = &[
    Fingerprint {
        kind: Kind::Longman,
        required: &[r#"class="[^"]*\blm6\b"#],
        optional: &[
            r#"class="[^"]*\bhwd\b"#, r#"class="[^"]*\bpron\b"#,
            r#"class="[^"]*\bsense\b"#, r#"class="[^"]*\bdefcn\b"#,
        ],
        min_score: 2,
    },
    Fingerprint {
        kind: Kind::Xinshiji,
        required: &[r#"class="[^"]*\bncecd_con\b"#, r#"class="[^"]*\bbrief_ex\b"#],
        optional: &[r#"class="[^"]*\bheader\b"#, r#"class="[^"]*\bzh\b"#],
        min_score: 1,
    },
    Fingerprint {
        kind: Kind::Xsjrih,
        required: &[r#"class="[^"]*ncdata-sense"#, r#"class="[^"]*ncdata-sense-wrap"#],
        optional: &[
            r#"class="[^"]*\bword\b"#, r#"class="[^"]*\bsense-cat\b"#,
            r#"class="[^"]*\bunit-example\b"#,
        ],
        min_score: 1,
    },
    Fingerprint {
        kind: Kind::Moji,
        required: &[r#"class="[^"]*\bcixing\b"#],
        optional: &[
            r#"class="[^"]*\bentry_name\b"#, r#"class="[^"]*\bexplanation\b"#,
            r#"class="[^"]*\bsentence_o\b"#,
        ],
        min_score: 1,
    },
];

struct Compiled {
    regexes: Vec<regex::Regex>,
}

fn compiled() -> &'static [Vec<Compiled>] {
    static COMPILED: OnceLock<Vec<Vec<Compiled>>> = OnceLock::new();
    COMPILED.get_or_init(|| {
        REGISTRY.iter().map(|fp| {
            fp.required.iter().chain(fp.optional.iter())
                .map(|pat| Compiled { regexes: vec![Regex::new(pat).expect("extractor regex")] })
                .collect()
        }).collect()
    })
}

fn matches(ctx: &Compiled, html: &str) -> bool {
    ctx.regexes.iter().any(|r| r.is_match(html))
}

fn candidate_kinds(html: &str) -> Vec<Kind> {
    let compiled = compiled();
    let mut rows: Vec<(Kind, usize, usize)> = Vec::new();
    for (fp, ctxs) in REGISTRY.iter().zip(compiled.iter()) {
        let required_count = fp.required.len();
        let all_required = ctxs.iter().take(required_count).all(|c| matches(c, html));
        if !all_required { continue; }
        let score = ctxs.iter().skip(required_count).filter(|c| matches(c, html)).count();
        if score < fp.min_score { continue; }
        rows.push((fp.kind, score, rows.len()));
    }
    rows.sort_by(|a, b| b.1.cmp(&a.1).then(a.2.cmp(&b.2)));
    rows.into_iter().map(|r| r.0).collect()
}

fn norm(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn sel(css: &str) -> Selector {
    Selector::parse(css).expect("extractor selector")
}

fn select_text(doc: &Html, css: &str) -> String {
    let selector = sel(css);
    doc.select(&selector).next()
        .map(|el| norm(&el.text().collect::<Vec<_>>().join(" ")))
        .unwrap_or_default()
}

fn parse_bracket(text: &str) -> Option<(String, String)> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"^(.+?)【(.+?)】\s*$").unwrap());
    re.captures(text).map(|c| (c[1].trim().to_string(), c[2].trim().to_string()))
}

/// Extract Word/Phonetic from entry HTML. Returns the fallback plain-text
/// entry with empty fields when only the plain-text extractor applies.
pub fn extract(html: &str) -> Option<DictEntry> {
    let kinds = candidate_kinds(html);
    if kinds.is_empty() {
        // PlainTextExtractor: everything becomes senses, word/phonetic empty.
        let text = strip_text(html);
        if text.is_empty() { return None; }
        return Some(DictEntry::default());
    }
    for kind in kinds {
        let doc = Html::parse_document(html);
        let entry = match kind {
            Kind::Longman => {
                DictEntry {
                    word: select_text(&doc, ".entryhead .hwd"),
                    phonetic: select_text(&doc, ".proncodes .pron").replace(' ', ""),
                }
            }
            Kind::Xinshiji => DictEntry {
                word: select_text(&doc, "h2.header"),
                phonetic: select_text(&doc, "pron"),
            },
            Kind::Xsjrih => {
                let mut headers: Vec<String> = Vec::new();
                let header_sel = sel(".ncdata-header h1");
                for block in doc.select(&sel(".wrap-switch")) {
                    if let Some(h) = block.select(&header_sel).next() {
                        headers.push(norm(&h.text().collect::<Vec<_>>().join("")));
                    }
                }
                let parsed: Vec<(String, String)> = headers.iter()
                    .map(|h| parse_bracket(h).unwrap_or_else(|| (h.trim().to_string(), String::new())))
                    .collect();
                let word = parsed.iter().find(|(_, mark)| !mark.is_empty())
                    .map(|(_, mark)| mark.clone())
                    .or_else(|| parsed.first().map(|(kana, _)| kana.clone()))
                    .unwrap_or_default();
                let mut seen = Vec::new();
                for (kana, _) in &parsed {
                    if !kana.is_empty() && !seen.contains(kana) { seen.push(kana.clone()); }
                }
                DictEntry { word, phonetic: seen.join(" / ") }
            }
            Kind::Moji => {
                if html.trim_start().starts_with("@@@LINK=") { return None; }
                let raw = select_text(&doc, ".entry_name");
                if raw.is_empty() { return None; }
                match parse_bracket(&raw) {
                    Some((word, phonetic)) => DictEntry { word, phonetic },
                    None => DictEntry { word: raw, phonetic: String::new() },
                }
            }
            Kind::PlainText => DictEntry::default(),
        };
        if kind == Kind::PlainText || !entry.word.is_empty() || !entry.phonetic.is_empty() {
            return Some(entry);
        }
    }
    let text = strip_text(html);
    if text.is_empty() { None } else { Some(DictEntry::default()) }
}

fn strip_text(html: &str) -> String {
    static TAGS: OnceLock<Regex> = OnceLock::new();
    let tags = TAGS.get_or_init(|| Regex::new(r"(?s)<[^>]+>").unwrap());
    let text = tags.replace_all(html, " ");
    norm(&text.replace("&nbsp;", " ").replace("&amp;", "&"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn longman_extracts_headword_and_pronunciation() {
        let html = r#"<div class="lm6"><span class="entryhead"><span class="hwd">hello</span></span>
            <span class="proncodes"><span class="pron">həˈləʊ</span></span>
            <span class="sense"><span class="def">greeting</span></span></div>"#;
        let entry = extract(html).unwrap();
        assert_eq!(entry.word, "hello");
        assert_eq!(entry.phonetic, "həˈləʊ");
    }

    #[test]
    fn moji_splits_entry_name() {
        let html = r#"<div class="cixing"><div><span class="entry_name">傷痕【しょうこん①】</span>
            <span class="explanation">きずあと</span></div></div>"#;
        let entry = extract(html).unwrap();
        assert_eq!(entry.word, "傷痕");
        assert_eq!(entry.phonetic, "しょうこん①");
    }

    #[test]
    fn no_known_structure_falls_back_to_plain_text() {
        let entry = extract("<div>just text</div>").unwrap();
        assert!(entry.word.is_empty());
        assert!(entry.phonetic.is_empty());
    }
}