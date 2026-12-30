//! Anki card template and user style transforms, port of `AnkiTemplate.kt`
//! and `AnkiStyle.kt`.
//!
//! The base template is the `EasyDict` model extracted from the Android app's
//! bundled `EasyDict.apkg`; this file only applies the user's switches and
//! font-size variable on top, never hand-writes card templates.

use std::sync::OnceLock;

use serde::Deserialize;

const TEMPLATE_JSON: &str = include_str!("easydict_template.json");

#[derive(Debug, Deserialize)]
struct RawTemplate {
    #[serde(default = "default_card_name")]
    name: String,
    qfmt: String,
    afmt: String,
    #[serde(default)]
    css: String,
}

fn default_card_name() -> String {
    "Card 1".into()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Template {
    pub name: String,
    pub qfmt: String,
    pub afmt: String,
    pub css: String,
}

pub fn base_template() -> &'static Template {
    static BASE: OnceLock<Template> = OnceLock::new();
    BASE.get_or_init(|| {
        let raw: RawTemplate =
            serde_json::from_str(TEMPLATE_JSON).expect("bundled easydict_template.json is valid");
        Template {
            name: raw.name,
            qfmt: raw.qfmt,
            afmt: raw.afmt,
            css: raw.css,
        }
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontSize {
    Small,
    Medium,
    Large,
}

impl FontSize {
    pub fn key(self) -> &'static str {
        match self {
            Self::Small => "SMALL",
            Self::Medium => "MEDIUM",
            Self::Large => "LARGE",
        }
    }

    pub fn from_key(key: &str) -> Self {
        match key.trim().to_ascii_uppercase().as_str() {
            "SMALL" => Self::Small,
            "LARGE" => Self::Large,
            _ => Self::Medium,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnkiStyle {
    pub show_phonetic_on_front: bool,
    pub show_sentence_on_front: bool,
    pub speak_on_front: bool,
    pub font_size: FontSize,
}

impl Default for AnkiStyle {
    fn default() -> Self {
        Self {
            show_phonetic_on_front: true,
            show_sentence_on_front: false,
            speak_on_front: false,
            font_size: FontSize::Medium,
        }
    }
}

impl AnkiStyle {
    /// Port of `AnkiStyle.apply`: toggle the front phonetic block, optionally
    /// append the sentence/audio blocks before `</main>`, and append the
    /// font-size + audio CSS overrides.
    pub fn apply(&self, template: &Template) -> Template {
        const FRONT_PHONETIC: &str = "{{#Phonetic}}<div class=\"front-phonetic\">{{Phonetic}}</div>{{/Phonetic}}";
        const FRONT_AUDIO: &str = "<div class=\"front-audio\">{{Audio}}</div>";
        const FRONT_SENTENCE: &str = "{{#Context}}<div class=\"front-sentence\">{{Context}}</div>{{/Context}}";
        const FRONT_AUDIO_CSS: &str = "\n.front-audio { font-size: 0; margin-top: 8px; }";

        let mut qfmt = template.qfmt.clone();
        if !self.show_phonetic_on_front {
            qfmt = qfmt.replace(FRONT_PHONETIC, "");
        }
        if self.show_sentence_on_front {
            qfmt = qfmt.replace("</main>", &format!("{FRONT_SENTENCE}\n</main>"));
        }
        if self.speak_on_front {
            qfmt = qfmt.replace("</main>", &format!("{FRONT_AUDIO}\n</main>"));
        }
        let font_css = match self.font_size {
            FontSize::Small => ":root { --pc-main-def-size: 18px; --mobile-main-def-size: 15px; }",
            FontSize::Medium => "",
            FontSize::Large => ":root { --pc-main-def-size: 23px; --mobile-main-def-size: 18px; }",
        };
        let css = format!("{}\n{}{}", template.css, font_css, FRONT_AUDIO_CSS);
        Template {
            name: template.name.clone(),
            qfmt,
            afmt: template.afmt.clone(),
            css,
        }
    }

    pub fn template(&self) -> Template {
        self.apply(base_template())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_template_comes_from_android_apkg() {
        let template = base_template();
        assert!(template.qfmt.contains("front-vocab"));
        assert!(template.afmt.contains("ed-def-page"));
        assert!(template.css.contains("--pc-main-def-size"));
        assert_eq!(template.name, "Card 1");
    }

    #[test]
    fn style_switches_rewrite_front_and_css() {
        let base = base_template();
        let default = AnkiStyle::default().apply(base);
        assert!(default.qfmt.contains("front-phonetic"));
        assert_eq!(default.afmt, base.afmt);
        assert!(default.css.ends_with("\n\n.front-audio { font-size: 0; margin-top: 8px; }"));

        let custom = AnkiStyle {
            show_phonetic_on_front: false,
            show_sentence_on_front: true,
            speak_on_front: true,
            font_size: FontSize::Large,
        }
        .apply(base);
        assert!(!custom.qfmt.contains("front-phonetic"));
        assert!(custom.qfmt.contains("front-sentence"));
        assert!(custom.qfmt.contains("front-audio"));
        assert!(custom.qfmt.contains("{{#Context}}<div class=\"front-sentence\">{{Context}}</div>{{/Context}}\n"));
        assert!(custom.qfmt.contains("<div class=\"front-audio\">{{Audio}}</div>\n</main>"));
        assert!(custom.css.contains("--pc-main-def-size: 23px"));
    }
}