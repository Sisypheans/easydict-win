//! Port of `EntryRenderer.kt`: HTML/CSS/JS inlining and resource URL rewrite.
//!
//! TODO(next pass): modules `html`, `style`, `url`.
//! Contracts carried over from the Android code:
//! - `EntryRenderer.kt:53-97` assembles full HTML plus dictionary CSS/JS.
//! - `:105-141` inlines scripts, de-duplicates styles, folds sections.
//! - `:154-190` rewrites resource URLs with path candidates and fallback.
//! - `:99-103` sanitises the selected text (whitespace/punctuation).
//! No global `!important` font sizes or body background overrides: the
//! container must not inject covering styles into dictionary HTML.

pub fn sanitize_selection(text: &str) -> String {
    text.trim()
        .trim_matches(|c: char| c.is_whitespace() || ".,;:!?\"'()[]{}<>".contains(c))
        .to_string()
}
