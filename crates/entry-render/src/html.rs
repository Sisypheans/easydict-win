//! Full HTML assembly: one collapsible section per dictionary, inlined
//! dictionary CSS/JS, deduplicated styles, resource URL rewrite.
//! Mirrors `EntryRenderer.buildHtml` / `cleanContent`.

use std::collections::HashSet;

use crate::style::{BASE_CSS, EMPTY_STATE_CSS, TOGGLE_SCRIPT};
use crate::url::{attr_value, rewrite_resources_scoped, strip_empty_anchors};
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

/// Simple Icons `anki` logo (CC0-1.0), inlined so the entry HTML needs no
/// network request or extra resource lookup. `fill` is set via BASE_CSS.
const ANKI_ICON_SVG: &str = r#"<svg viewBox="0 0 24 24" aria-hidden="true" focusable="false"><path d="m15.845 22.627-.169.131-.182.091c-.109.042-.23.069-.362.079-.27.021-.611-.036-.989-.16-.686-.223-1.537-.67-2.256-.973-.343-.145-.633-.281-.829-.254-.197.027-.44.236-.73.467-.611.486-1.311 1.145-1.91 1.546-.331.22-.644.368-.91.42-.13.026-.255.032-.37.021l-.201-.038-.196-.082-.177-.119-.143-.145a1.3 1.3 0 0 1-.187-.32c-.104-.25-.154-.593-.154-.99.001-.721.164-1.669.23-2.447.031-.37.07-.687-.016-.866-.087-.178-.359-.345-.67-.55-.65-.431-1.494-.893-2.06-1.34-.312-.246-.548-.498-.681-.735a1.3 1.3 0 0 1-.134-.345l-.025-.202.016-.213.059-.205.094-.18c.064-.097.145-.191.246-.277.207-.175.517-.33.895-.452.685-.222 1.637-.361 2.397-.539.362-.084.676-.145.819-.281.144-.138.217-.45.316-.808.209-.752.387-1.696.638-2.373.138-.373.305-.676.489-.874.091-.098.187-.176.286-.235l.185-.086.207-.051.214-.006.2.033c.113.03.226.079.339.148.231.143.473.389.706.711.424.584.85 1.446 1.253 2.114.192.318.347.598.522.692.174.094.494.068.865.052.78-.034 1.734-.157 2.455-.128.397.017.736.081.983.195.12.055.223.123.31.201l.14.148.112.181.072.201.03.202c.007.115-.005.238-.036.368-.063.263-.223.57-.457.891-.425.583-1.113 1.254-1.623 1.845-.244.281-.463.514-.498.71-.035.194.089.49.219.838.273.731.684 1.601.879 2.295.108.382.151.725.119.995-.015.131-.049.252-.095.358l-.098.179zm-1.54-18.929c-.018-.057-.07-.226-.122-.346-.17-.387-.418-.846-.544-1.216-.166-.483-.099-.88.102-1.096.201-.214.592-.308 1.086-.177.377.1.851.316 1.249.458.125.044.297.084.354.096.047-.032.193-.134.291-.221.316-.282.675-.659.988-.894.408-.305.807-.366 1.074-.241.266.124.476.468.504.977.021.391-.037.909-.049 1.331-.004.132.011.309.017.366.046.035.187.142.301.209.365.213.835.438 1.155.662.417.294.597.655.56.947-.035.293-.296.599-.773.782-.365.141-.875.246-1.28.364-.126.037-.29.106-.343.129-.019.056-.077.223-.105.351-.091.413-.159.93-.274 1.304-.151.487-.438.77-.727.826s-.661-.098-.983-.494c-.246-.303-.504-.756-.742-1.105-.074-.11-.19-.243-.229-.287-.058-.001-.235-.004-.366.009-.421.042-.933.135-1.324.141-.51.008-.867-.177-1.011-.435-.142-.257-.11-.659.167-1.088.212-.328.563-.713.822-1.047.08-.104.171-.256.202-.305"/></svg>"#;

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
            // Per-dictionary Anki button: a custom link avoids needing a JS
            // bridge and carries the section index. The Anki logo path comes
            // from Simple Icons (`simple-icons:anki`, CC0-1.0).
            body.push_str("<a class=\"edc-add\" href=\"app://anki?dict=");
            body.push_str(&i.to_string());
            body.push_str("\" onclick=\"event.stopPropagation()\" aria-label=\"Add to Anki\">");
            body.push_str(ANKI_ICON_SVG);
            body.push_str("</a>");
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
                styles.push_str(&rewrite_css_urls(&css, section.dict_id));
                styles.push_str("</style>");
            }
            _ => {}
        }
        String::new()
    }).into_owned();

    rewrite_resources_scoped(&content, section.dict_id)
}

/// CSS `url()` inside an inlined dictionary stylesheet: only rewrite local
/// references, leaving http(s)/data alone.
fn rewrite_css_urls(css: &str, dict_id: u32) -> String {
    let (_, _, _, _, css_url) = regexes();
    css_url.replace_all(css, |c: &regex::Captures| {
        let quote = &c[1];
        match crate::url::resolve_resource_scoped_for(&c[2], dict_id) {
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
        assert!(html.contains("url('file:///res/1/img/a.png')") || html.contains("url(file:///res/1/img/a.png)"));
        assert!(html.contains("file:///res/1/img/b.png"));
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
