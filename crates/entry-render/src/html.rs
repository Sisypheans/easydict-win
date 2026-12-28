//! Full HTML assembly: one collapsible section per dictionary, inlined
//! dictionary CSS/JS, deduplicated styles, resource URL rewrite.
//! Mirrors `EntryRenderer.buildHtml` / `cleanContent`.

use std::collections::HashSet;

use crate::style::{BASE_CSS, EMPTY_STATE_CSS, TOGGLE_SCRIPT};
use crate::url::{attr_value, resolve_resource, rewrite_resources, strip_empty_anchors};
use crate::url::regexes;

#[derive(Debug, Clone)]
pub struct Section {
    pub dict_id: u32,
    pub title: String,
    /// Raw MDX records (already redirect-resolved by dict-core).
    pub entries: Vec<String>,
    /// "Text" dictionaries are escaped instead of rendered as HTML.
    pub plain_text: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct RenderOptions {
    pub show_anki_button: bool,
}

impl Default for RenderOptions {
    fn default() -> Self { Self { show_anki_button: false } }
}

pub struct Providers<'a> {
    pub css: &'a dyn Fn(u32, &str) -> Option<String>,
    pub js: &'a dyn Fn(u32, &str) -> Option<String>,
}

impl Default for Providers<'_> {
    fn default() -> Self {
        fn none(_: u32, _: &str) -> Option<String> { None }
        // These are fn pointers coerced to trait objects with 'static life.
        static CSS: fn(u32, &str) -> Option<String> = none;
        static JS: fn(u32, &str) -> Option<String> = none;
        Self { css: &CSS, js: &JS }
    }
}

pub fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
    out
}

/// Assemble the whole page. An empty result renders a neutral empty state,
/// never a blank white flash.
pub fn render(sections: &[Section], providers: &Providers<'_>, opts: RenderOptions) -> String {
    let mut styles = String::new();
    let mut loaded_styles: HashSet<String> = HashSet::new();
    let mut body = String::new();
    for (i, section) in sections.iter().enumerate() {
        if section.entries.is_empty() { continue; }
        body.push_str("<div class=\"edc-section\"><div class=\"edc-head\" onclick=\"edcToggle(this)\">");
        body.push_str("<span class=\"edc-title\">");
        body.push_str(&escape_html(&section.title));
        body.push_str("</span>");
        if opts.show_anki_button {
            // Android EntryRenderer's per-dictionary "+" button: a custom
            // link avoids needing a JS bridge and carries the section index.
            body.push_str("<a class=\"edc-add\" href=\"app://anki?dict=");
            body.push_str(&i.to_string());
            body.push_str("\" onclick=\"event.stopPropagation()\">+</a>");
        }
        body.push_str("<span class=\"edc-chev\"></span></div><div class=\"edc-body\">");
        for entry in &section.entries {
            body.push_str(&clean_content(entry, section, providers, &mut styles, &mut loaded_styles));
        }
        body.push_str("</div></div>");
    }
    if body.is_empty() {
        body.push_str("<div class=\"edc-empty\">No dictionaries imported yet.</div>");
        styles.push_str("<style>");
        styles.push_str(EMPTY_STATE_CSS);
        styles.push_str("</style>");
    }
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
         {styles}<style>{BASE_CSS}</style></head><body>{body}\
         <script>{TOGGLE_SCRIPT}</script></body></html>"
    )
}

fn clean_content(
    html: &str,
    section: &Section,
    providers: &Providers<'_>,
    styles: &mut String,
    loaded_styles: &mut HashSet<String>,
) -> String {
    if section.plain_text {
        return format!("<pre>{}</pre>", escape_html(html));
    }
    let (_, script_re, link_re, _, _) = regexes();
    let mut content = strip_empty_anchors(html);

    // Inline external scripts, preserving document order.
    content = script_re.replace_all(&content, |c: &regex::Captures| {
        let attrs = &c[1];
        if !attrs.to_ascii_lowercase().contains("src") { return c[0].to_string(); }
        let Some(src) = attr_value(attrs, "src") else { return String::new(); };
        match (providers.js)(section.dict_id, &src) {
            Some(js) if !js.is_empty() => format!("<script>{js}</script>"),
            _ => String::new(),
        }
    }).into_owned();

    // Stylesheets are moved into <head>, once per (dict, href).
    content = link_re.replace_all(&content, |c: &regex::Captures| {
        let tag = &c[0];
        if !tag.to_ascii_lowercase().contains("stylesheet") { return String::new(); }
        let Some(href) = attr_value(tag, "href") else { return String::new(); };
        let key = format!("{}|{href}", section.dict_id);
        if !loaded_styles.insert(key) { return String::new(); }
        match (providers.css)(section.dict_id, &href) {
            Some(css) if !css.trim().is_empty() => {
                styles.push_str("<style>");
                styles.push_str(&rewrite_css_urls(&css));
                styles.push_str("</style>");
            }
            _ => {}
        }
        String::new()
    }).into_owned();

    rewrite_resources(&content)
}

/// CSS `url()` inside an inlined dictionary stylesheet: only rewrite local
/// references, leaving http(s)/data alone.
fn rewrite_css_urls(css: &str) -> String {
    let (_, _, _, _, css_url) = regexes();
    css_url.replace_all(css, |c: &regex::Captures| {
        let quote = &c[1];
        match resolve_resource(&c[2]) {
            Some(url) => format!("url({quote}{url}{quote})"),
            None => c[0].to_string(),
        }
    }).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    fn providers() -> Providers<'static> {
        fn css(_: u32, _: &str) -> Option<String> { Some("body{background:url(img/a.png)}".into()) }
        fn js(_: u32, _: &str) -> Option<String> { Some("window.x=1;".into()) }
        static CSS: fn(u32, &str) -> Option<String> = css;
        static JS: fn(u32, &str) -> Option<String> = js;
        Providers { css: &CSS, js: &JS }
    }
    #[test]
    fn assembles_sections_and_inlines() {
        let p = providers();
        let s = Section {
            dict_id: 1,
            title: "A&B".into(),
            plain_text: false,
            entries: vec![
                r#"<a name="x"></a><link rel="stylesheet" href="a.css"><script src="a.js"></script><img src="\img\b.png">"#.into(),
            ],
        };
        let html = render(&[s], &p, RenderOptions::default());
        assert!(html.contains("A&amp;B"));
        assert!(html.contains("window.x=1;"));
        assert!(html.contains("url('file:///res/img/a.png')") || html.contains("url(file:///res/img/a.png)"));
        assert!(html.contains("file:///res/img/b.png"));
        assert!(!html.contains("<a name="));
        assert_eq!(html.matches("window.x=1").count(), 1);
    }
    #[test]
    fn anki_button_carries_section_index() {
        let p = providers();
        let s = Section { dict_id: 1, title: "A".into(), plain_text: false, entries: vec!["<b>x</b>".into()] };
        let html = render(&[s], &p, RenderOptions { show_anki_button: true });
        assert!(html.contains("class=\"edc-add\" href=\"app://anki?dict=0\""));
    }
    #[test]
    fn plain_text_and_empty() {
        let p = Providers::default();
        assert!(render(&[], &p, RenderOptions::default()).contains("edc-empty"));
        let s = Section { dict_id: 0, title: "T".into(), plain_text: true, entries: vec!["<b>x</b>".into()] };
        assert!(render(&[s], &p, RenderOptions::default()).contains("&lt;b&gt;x&lt;/b&gt;"));
    }
}
