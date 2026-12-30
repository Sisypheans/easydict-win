//! Online translation over OpenAI-compatible `chat/completions`.
//! Port of `OnlineTranslator.kt`: Index-Translate disables the thinking chain
//! through `chat_template_kwargs`, DeepSeek through its `thinking` switch;
//! residual `<think>` blocks are stripped from the answer.

use std::time::Duration;

use serde_json::{Value, json};

use crate::{Error, Result, http};

use super::engines::{Engine, EngineStore, ID_DEEPSEEK, default_prompt};

#[derive(Debug, Clone)]
pub struct Translator {
    proxy: Option<String>,
    connect_timeout: Duration,
    read_timeout: Duration,
}

impl Translator {
    pub fn new(proxy: Option<&str>) -> Self {
        Self {
            proxy: proxy.map(str::to_string),
            connect_timeout: Duration::from_secs(15),
            read_timeout: Duration::from_secs(120),
        }
    }

    pub fn with_timeouts(mut self, connect: Duration, read: Duration) -> Self {
        self.connect_timeout = connect;
        self.read_timeout = read;
        self
    }

    /// Build the request body. Kept separate so the exact payload is testable.
    pub fn payload(&self, engine: &Engine, text: &str, locale: &str) -> Value {
        let prompt = build_prompt(
            if engine.prompt.is_empty() { default_prompt(locale) } else { &engine.prompt },
            text,
        );
        let mut payload = json!({
            "model": engine.model,
            "messages": [{ "role": "user", "content": prompt }],
            "max_tokens": engine.max_tokens,
            "stream": false,
        });
        if engine.id == ID_DEEPSEEK {
            payload["thinking"] = json!({ "type": "disabled" });
        } else {
            payload["temperature"] = json!(engine.temperature as f64);
            payload["chat_template_kwargs"] = json!({ "enable_thinking": false });
        }
        payload
    }

    pub fn translate(&self, engine: &Engine, text: &str, locale: &str) -> Result<String> {
        let url = format!("{}/chat/completions", engine.api_base.trim().trim_end_matches('/'));
        let payload = self.payload(engine, text, locale);
        let auth = format!("Bearer {}", engine.api_key.trim());
        let mut active: Vec<(&str, &str)> = vec![("User-Agent", "Index-Translate-Client/1.0")];
        if !engine.api_key.trim().is_empty() {
            active.push(("Authorization", &auth));
        }
        let (status, body) = http::post_json(
            &url, &payload, &active, self.proxy.as_deref(),
            self.connect_timeout, self.read_timeout,
        )?;
        if !(200..300).contains(&status) {
            return Err(Error::Online(format!("HTTP {status} {}", http::json_error_message(&body)).trim().to_string()));
        }
        let reply: Value = serde_json::from_slice(&body)?;
        let content = reply["choices"][0]["message"]["content"].as_str().unwrap_or("");
        let cleaned = strip_think(content);
        if cleaned.is_empty() {
            return Err(Error::Online("empty response".into()));
        }
        Ok(cleaned)
    }

    /// First enabled engine from the store; no engine enabled is an error.
    pub fn translate_first(&self, store: &EngineStore, text: &str, locale: &str) -> Result<String> {
        self.translate_first_named(store, text, locale).map(|(text, _)| text)
    }

    /// Same as `translate_first` but also returns the engine display name,
    /// matching Android EntryActivity.showOnlineResult which renders the
    /// translation inside a dictionary-style section titled `engine.name`.
    pub fn translate_first_named(
        &self, store: &EngineStore, text: &str, locale: &str,
    ) -> Result<(String, String)> {
        let engine = store.first_enabled()
            .ok_or_else(|| Error::Online("no online translation engine is enabled".into()))?;
        let body = self.translate(engine, text, locale)?;
        Ok((body, engine.name.clone()))
    }
}

pub fn build_prompt(template: &str, text: &str) -> String {
    if template.contains("{{text}}") {
        template.replace("{{text}}", text)
    } else {
        format!("{}\n\n{}", template.trim_end(), text)
    }
}

pub fn strip_think(text: &str) -> String {
    let value = match text.find("</think>") {
        Some(pos) => &text[pos + "</think>".len()..],
        None => text,
    };
    value.replace("<think>", "").trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_switches_thinking_off_per_engine() {
        let tr = Translator::new(None);
        let index = tr.payload(&Engine::index("en"), "hello", "en");
        assert_eq!(index["chat_template_kwargs"]["enable_thinking"], false);
        assert_eq!(index["temperature"], 0.0);
        assert!(index.get("thinking").is_none());
        assert!(index["messages"][0]["content"].as_str().unwrap().ends_with("hello"));

        let deep = tr.payload(&Engine::deepseek("en"), "hello", "en");
        assert_eq!(deep["thinking"]["type"], "disabled");
        assert!(deep.get("chat_template_kwargs").is_none());
        assert_eq!(deep["model"], "deepseek-flash");
    }

    #[test]
    fn prompt_falls_back_to_appending_text() {
        assert_eq!(build_prompt("Translate:", "hi"), "Translate:\n\nhi");
        assert_eq!(build_prompt("A {{text}} B", "hi"), "A hi B");
    }

    #[test]
    fn strips_think_blocks() {
        assert_eq!(strip_think("<think>reasoning</think>  answer "), "answer");
        assert_eq!(strip_think("<think>answer"), "answer");
        assert_eq!(strip_think("   "), "");
    }
}
