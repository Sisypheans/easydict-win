//! Port of `EntryRenderer.kt`: HTML/CSS/JS inlining and resource URL rewrite.
//!
//! - `html.rs` assembles full HTML plus dictionary CSS/JS, de-duplicates
//!   styles, folds sections and strips empty anchors.
//! - `url.rs` rewrites resource URLs with path candidates and fallback.
//! - `sanitize_selection` matches the Android selection cleanup.
//! No global `!important` font sizes or body background overrides: the
//! container must not inject covering styles into dictionary HTML.

mod html;
mod style;
pub mod url;

pub use html::{Providers, RenderOptions, Section, escape_html, render};
pub use style::{BASE_CSS, EMPTY_STATE_CSS, TOGGLE_SCRIPT};
pub use url::{RES_PREFIX, decode_path, encode_path, resolve_resource, rewrite_resources};

/// Clean a clipboard selection: collapse whitespace, trim punctuation on both
/// ends (same character set as `EntryRenderer.sanitizeSelection`).
pub fn sanitize_selection(text: &str) -> String {
    let collapsed: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    collapsed
        .trim_matches(|c: char| {
            c.is_whitespace() || "“”\"'‘’()（）[]【】<>《》.,;:!?，。；：！？、".contains(c)
        })
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sanitize() {
        assert_eq!(sanitize_selection("  «hello,\n world»  "), "«hello, world»");
        assert_eq!(sanitize_selection("  「日本語」  "), "「日本語」");
    }
}
