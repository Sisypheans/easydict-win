//! Language catalogue and headword language resolution, port of
//! `TtsLanguages.kt` and `tts/Lang.kt`.
//!
//! Detection never concludes: pure-Han text yields [zh, ja] and is decided by
//! the enabled languages and the dictionary title hint. When nothing matches
//! the engine must stay silent instead of speaking with a wrong voice.

#[derive(Debug, Clone, Copy)]
pub struct LanguageOption {
    pub tag: &'static str,
    pub voice: &'static str,
    pub sample: &'static str,
}

/// Default: no language is enabled; the user adds them in the settings UI.
pub const LANGUAGES: &[LanguageOption] = &[
    LanguageOption { tag: "en-US", voice: "en-US-AriaNeural", sample: "hello" },
    LanguageOption { tag: "en-GB", voice: "en-GB-SoniaNeural", sample: "hello" },
    LanguageOption { tag: "zh-CN", voice: "zh-CN-XiaoxiaoNeural", sample: "你好" },
    LanguageOption { tag: "zh-TW", voice: "zh-TW-HsiaoChenNeural", sample: "你好" },
    LanguageOption { tag: "ja-JP", voice: "ja-JP-NanamiNeural", sample: "こんにちは" },
    LanguageOption { tag: "ko-KR", voice: "ko-KR-SunHiNeural", sample: "안녕하세요" },
    LanguageOption { tag: "ru-RU", voice: "ru-RU-SvetlanaNeural", sample: "привет" },
    LanguageOption { tag: "fr-FR", voice: "fr-FR-DeniseNeural", sample: "bonjour" },
    LanguageOption { tag: "de-DE", voice: "de-DE-KatjaNeural", sample: "hallo" },
    LanguageOption { tag: "es-ES", voice: "es-ES-ElviraNeural", sample: "hola" },
    LanguageOption { tag: "it-IT", voice: "it-IT-ElsaNeural", sample: "ciao" },
    LanguageOption { tag: "pt-BR", voice: "pt-BR-FranciscaNeural", sample: "olá" },
];

pub fn option(tag: &str) -> Option<&'static LanguageOption> {
    LANGUAGES.iter().find(|o| o.tag.eq_ignore_ascii_case(tag))
}

pub fn voice(tag: &str) -> &'static str { option(tag).map(|o| o.voice).unwrap_or(LANGUAGES[0].voice) }

pub fn sample(tag: &str) -> &'static str { option(tag).map(|o| o.sample).unwrap_or("hello") }

/// Language body (en, zh, ja...) used to match a headword to enabled variants.
pub fn base(tag: &str) -> String { tag.split('-').next().unwrap_or(tag).to_ascii_lowercase() }

/// Candidate languages ordered by likelihood.
pub fn candidates(text: &str) -> Vec<&'static str> {
    let (mut han, mut kana, mut hangul, mut cyrillic, mut latin) = (0, 0, 0, 0, 0);
    for ch in text.chars() {
        let c = ch as u32;
        if (0x3040..=0x30FF).contains(&c) { kana += 1; }
        else if (0xAC00..=0xD7AF).contains(&c) || (0x1100..=0x11FF).contains(&c) || (0x3130..=0x318F).contains(&c) { hangul += 1; }
        else if (0x4E00..=0x9FFF).contains(&c) || (0x3400..=0x4DBF).contains(&c) { han += 1; }
        else if (0x0400..=0x04FF).contains(&c) { cyrillic += 1; }
        else if ch.is_alphabetic() { latin += 1; }
    }
    if kana > 0 { return vec!["ja"]; }
    if hangul > 0 { return vec!["ko"]; }
    if han > 0 { return vec!["zh", "ja"]; }
    if cyrillic > 0 { return vec!["ru"]; }
    let _ = latin;
    vec!["en"]
}

/// Choose one of the user's enabled variants, using the dictionary title to
/// break pure-Han ambiguity. `None` means "do not pronounce".
pub fn resolve(text: &str, configured: &[String], dict_title: Option<&str>) -> Option<String> {
    if configured.is_empty() { return None; }
    let enabled: Vec<String> = configured.iter().map(|t| base(t)).collect();
    let possible: Vec<&str> = candidates(text)
        .into_iter()
        .filter(|c| enabled.iter().any(|e| e == c))
        .collect();
    let chosen = match possible.len() {
        0 => return None,
        1 => possible[0],
        _ => dict_base(dict_title).filter(|b| possible.contains(b)).unwrap_or(possible[0]),
    };
    let matched: Vec<&String> = configured.iter().filter(|t| base(t) == chosen).collect();
    matched.iter().find(|t| t.eq_ignore_ascii_case("en-US"))
        .or_else(|| matched.first())
        .map(|t| (*t).clone())
}

const JA_HINTS: &[&str] = &[
    "日本語", "日语", "和英", "和独", "日日", "日汉", "汉日", "j-j", "j-jp",
    "japanese", "moji", "大辞林", "大辞泉", "广辞苑", "広辞苑",
];
const KO_HINTS: &[&str] = &["한국", "韩国", "韓國", "朝鲜", "朝鮮", "korean", "k-k"];
const ZH_HINTS: &[&str] = &[
    "汉语", "漢語", "中文", "国语", "國語", "新华", "新華", "现代汉语", "chinese", "hanyu",
];

fn dict_base(title: Option<&str>) -> Option<&'static str> {
    let value = title?.to_lowercase();
    if JA_HINTS.iter().any(|h| value.contains(h)) { return Some("ja"); }
    if KO_HINTS.iter().any(|h| value.contains(h)) { return Some("ko"); }
    if ZH_HINTS.iter().any(|h| value.contains(h)) { return Some("zh"); }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tags(values: &[&str]) -> Vec<String> { values.iter().map(|s| s.to_string()).collect() }

    #[test]
    fn candidates_are_ambiguous_for_han_only() {
        assert_eq!(candidates("傷痕"), vec!["zh", "ja"]);
        assert_eq!(candidates("こんにちは"), vec!["ja"]);
        assert_eq!(candidates("hello"), vec!["en"]);
        assert_eq!(candidates("안녕"), vec!["ko"]);
        assert_eq!(candidates("привет"), vec!["ru"]);
    }

    #[test]
    fn resolve_uses_english_us_first_and_dict_hint() {
        let all = tags(&["en-GB", "en-US", "zh-CN", "ja-JP"]);
        assert_eq!(resolve("hello", &all, None).as_deref(), Some("en-US"));
        assert_eq!(resolve("傷痕", &all, None).as_deref(), Some("zh-CN"));
        assert_eq!(resolve("傷痕", &all, Some("大辞林")).as_deref(), Some("ja-JP"));
        assert_eq!(resolve("傷痕", &tags(&["en-US"]), None), None);
        assert_eq!(resolve("hello", &[], None), None);
    }

    #[test]
    fn voice_catalogue_matches_android() {
        assert_eq!(voice("ja-JP"), "ja-JP-NanamiNeural");
        assert_eq!(voice("unknown"), "en-US-AriaNeural");
        assert_eq!(sample("zh-CN"), "你好");
        assert_eq!(base("zh-TW"), "zh");
    }
}
