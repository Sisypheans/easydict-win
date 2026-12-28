//! Sentence splitting and selection cleanup, matching the Android app's
//! `split` boundary (whitespace, punctuation, Japanese brackets).

/// Split a clipboard selection into candidate sentences/terms.
pub fn sentences(text: &str) -> Vec<String> {
    text.split(|c: char| {
        c.is_control() || matches!(c, '。' | '！' | '？' | '、' | '；' | ':' | ';' | '!' | '?')
    })
    .map(str::trim)
    .filter(|s| !s.is_empty())
    .map(str::to_string)
    .collect()
}

/// Keep only characters that can plausibly be a headword. Used before the
/// tokenizer so a whole paragraph does not become one lattice.
pub fn headword(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_whitespace() || c.is_control() { break; }
        if "「」『』【】（）()[]{}<>\"'.,;:!?、。，；：！？".contains(c) { break; }
        out.push(c);
    }
    let mut out = out.trim().to_string();
    if out.chars().count() > 80 { out = out.chars().take(80).collect(); }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn headword_and_sentences() {
        assert_eq!(headword("日本語を勉強します。次の文"), "日本語を勉強します");
        assert_eq!(sentences("a。b！c"), vec!["a", "b", "c"]);
    }
}
