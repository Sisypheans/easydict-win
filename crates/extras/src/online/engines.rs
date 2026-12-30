//! Online translation engine configuration, ported from `OnlineEngines.kt`.
//!
//! Index-Translate and DeepSeek are built in; both use OpenAI-compatible
//! `chat/completions` but keep independent api base, key and model. The list is
//! stored as JSON in the data directory; on first run the two defaults are
//! written, and deleting all engines leaves an empty list (no defaults return).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::{Error, Result};

pub const ID_INDEX: &str = "index-translate";
pub const ID_DEEPSEEK: &str = "deepseek";

pub const MODEL_35B: &str = "Index-Translate-35B-A3B";
pub const MODEL_9B: &str = "Index-Translate-9B";
pub const MODEL_2B: &str = "Index-Translate-2B";
pub const MODEL_NAILONG: &str = "Index-Nailong-9B";
pub const DEEPSEEK_FLASH: &str = "deepseek-flash";
pub const DEEPSEEK_PRO: &str = "deepseek-v4-pro";

pub const INDEX_MODELS: &[&str] = &[MODEL_9B, MODEL_35B, MODEL_2B, MODEL_NAILONG];
pub const DEEPSEEK_MODELS: &[&str] = &[DEEPSEEK_FLASH, DEEPSEEK_PRO];

pub const DEFAULT_API_BASE: &str = "https://index-translate.bilibili.com/v1";
pub const DEEPSEEK_API_BASE: &str = "https://api.deepseek.com";

/// Prompt copied from `values/strings.xml` (`online_default_prompt`).
pub const DEFAULT_PROMPT_EN: &str = r#"You are a dictionary assistant. Translate the following content into English and output strictly in the following Markdown structure:

## Translation
Give a complete, natural English translation.

## Grammar Analysis
Explain parts of speech, sentence structure, and grammar points sentence by sentence.

## Word Definitions
List each word with its part of speech and meaning; include phonetic transcription when available.

## Idioms and Set Phrases
Note and explain idioms, slang, set phrases, and other non-literal usages; write "None" if there are none.

Content to process:
{{text}}"#;

/// Prompt copied from `values-zh/strings.xml` (`online_default_prompt`).
pub const DEFAULT_PROMPT_ZH: &str = r#"你是词典助手。请把下面的内容翻译成中文，并严格按以下 Markdown 结构输出：

## 翻译
给出完整、自然的中文译文。

## 语法分析
逐句说明词性、句子成分与语法要点。

## 单词释义
逐词列出：单词、词性、释义；有音标时附上音标。

## 惯用语与俗语
标注惯用语、俗语、俚语、固定搭配等非常规用法并解释；没有则写"无"。

待处理内容：
{{text}}"#;

/// The prompt follows the UI language, like `defaultPrompt(context)`.
pub fn default_prompt(locale: &str) -> &'static str {
    if locale.to_ascii_lowercase().starts_with("zh") { DEFAULT_PROMPT_ZH } else { DEFAULT_PROMPT_EN }
}

pub fn models_for(id: &str) -> &'static [&'static str] {
    if id == ID_DEEPSEEK { DEEPSEEK_MODELS } else { INDEX_MODELS }
}

pub fn default_model_for(id: &str) -> &'static str {
    if id == ID_DEEPSEEK { DEEPSEEK_FLASH } else { MODEL_9B }
}

pub fn default_api_base_for(id: &str) -> &'static str {
    if id == ID_DEEPSEEK { DEEPSEEK_API_BASE } else { DEFAULT_API_BASE }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Engine {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub api_base: String,
    pub api_key: String,
    pub model: String,
    pub temperature: f32,
    pub max_tokens: u32,
    pub prompt: String,
}

impl Engine {
    pub fn index(locale: &str) -> Self { Self::default_engine(ID_INDEX, locale) }
    pub fn deepseek(locale: &str) -> Self { Self::default_engine(ID_DEEPSEEK, locale) }

    fn default_engine(id: &str, locale: &str) -> Self {
        let deepseek = id == ID_DEEPSEEK;
        Self {
            id: id.to_string(),
            name: if deepseek { "DeepSeek" } else { "Index-Translate" }.into(),
            enabled: !deepseek,
            api_base: default_api_base_for(id).into(),
            api_key: String::new(),
            model: default_model_for(id).into(),
            temperature: 0.0,
            max_tokens: 4096,
            prompt: default_prompt(locale).into(),
        }
    }

    /// Legacy model/prompt fixups matching Android `fromJson`/`list`.
    pub fn fixup(&mut self, locale: &str) {
        if self.id == ID_INDEX && (self.model == "Index-Homura-9B" || self.model == MODEL_35B) {
            self.model = MODEL_9B.into();
        }
        if self.prompt.is_empty() { self.prompt = default_prompt(locale).into(); }
    }
}

impl Default for Engine {
    fn default() -> Self { Self::index("en") }
}

#[derive(Debug, Clone)]
pub struct EngineStore {
    path: PathBuf,
    engines: Vec<Engine>,
    locale: String,
}

impl EngineStore {
    /// Load the engine list, creating the defaults file on first use.
    pub fn open(path: impl Into<PathBuf>, locale: &str) -> Result<Self> {
        let mut store = Self { path: path.into(), engines: Vec::new(), locale: locale.into() };
        if store.path.is_file() {
            store.reload()?;
        } else {
            store.engines = vec![Engine::index(locale), Engine::deepseek(locale)];
            store.save()?;
        }
        Ok(store)
    }

    pub fn reload(&mut self) -> Result<()> {
        let raw = std::fs::read_to_string(&self.path)?;
        let mut engines: Vec<Engine> = serde_json::from_str(&raw)?;
        // Android `OnlineEngines.list` one-time migration: Index-Translate
        // 35B becomes 9B and older configs without DeepSeek gain a disabled
        // DeepSeek entry (an empty list stays empty).
        let legacy_index = engines.iter().any(|e| e.id == ID_INDEX && e.model == MODEL_35B);
        let locale = self.locale.clone();
        for engine in &mut engines { engine.fixup(&locale); }
        let mut changed = legacy_index;
        if legacy_index && !engines.is_empty() && !engines.iter().any(|e| e.id == ID_DEEPSEEK) {
            engines.push(Engine::deepseek(&locale));
            changed = true;
        }
        self.engines = engines;
        if changed {
            let _ = self.save();
        }
        Ok(())
    }

    pub fn list(&self) -> &[Engine] { &self.engines }

    pub fn first_enabled(&self) -> Option<&Engine> { self.engines.iter().find(|e| e.enabled) }

    pub fn save(&self) -> Result<()> { save_json(&self.path, &self.engines) }

    /// Replace the whole engine list (settings editor save) and persist it.
    pub fn replace_all(&mut self, engines: Vec<Engine>) -> Result<()> {
        self.engines = engines;
        let locale = self.locale.clone();
        for engine in &mut self.engines {
            engine.fixup(&locale);
        }
        self.save()
    }

    pub fn update(&mut self, engine: Engine) -> Result<()> {
        if let Some(slot) = self.engines.iter_mut().find(|e| e.id == engine.id) {
            *slot = engine;
        } else {
            self.engines.push(engine);
        }
        self.save()
    }

    pub fn set_enabled(&mut self, id: &str, enabled: bool) -> Result<()> {
        for engine in &mut self.engines {
            if engine.id == id { engine.enabled = enabled; }
        }
        self.save()
    }

    pub fn remove(&mut self, id: &str) -> Result<()> {
        self.engines.retain(|e| e.id != id);
        self.save()
    }

    /// Re-add a built-in engine from the "Add" list.
    pub fn add_default(&mut self, id: &str) -> Result<()> {
        if self.engines.iter().any(|e| e.id == id) { return Ok(()); }
        let default = if id == ID_DEEPSEEK {
            Engine::deepseek(&self.locale)
        } else {
            Engine::index(&self.locale)
        };
        self.engines.push(default);
        self.save()
    }
}

fn save_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = path.parent() { std::fs::create_dir_all(parent)?; }
    let raw = serde_json::to_string_pretty(value)?;
    let temp = path.with_extension("json.tmp");
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&temp)?;
        f.write_all(raw.as_bytes())?;
        f.sync_all()?;
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
        };
        let from: Vec<u16> = temp.as_os_str().encode_wide().chain(Some(0)).collect();
        let to: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
        let ok = unsafe {
            MoveFileExW(from.as_ptr(), to.as_ptr(), MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)
        };
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            let _ = std::fs::remove_file(&temp);
            return Err(Error::Online(err.to_string()));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        std::fs::rename(&temp, path).map_err(|e| Error::Online(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_android() {
        let index = Engine::index("en");
        assert!(index.enabled);
        assert_eq!(index.model, MODEL_9B);
        assert_eq!(index.api_base, DEFAULT_API_BASE);
        assert_eq!(index.max_tokens, 4096);
        assert!(index.prompt.contains("{{text}}"));
        let deep = Engine::deepseek("zh");
        assert!(!deep.enabled);
        assert_eq!(deep.model, DEEPSEEK_FLASH);
        assert_eq!(deep.api_base, DEEPSEEK_API_BASE);
        assert!(deep.prompt.contains("待处理内容"));
    }

    #[test]
    fn store_keeps_empty_list_and_readds_defaults() {
        let dir = std::env::temp_dir().join(format!("easydict-online-{}", std::process::id()));
        let path = dir.join("engines.json");
        let _ = std::fs::remove_file(&path);
        let mut store = EngineStore::open(&path, "en").unwrap();
        assert_eq!(store.list().len(), 2);
        assert_eq!(store.first_enabled().unwrap().id, ID_INDEX);
        store.set_enabled(ID_INDEX, false).unwrap();
        assert!(store.first_enabled().is_none());
        store.remove(ID_INDEX).unwrap();
        store.remove(ID_DEEPSEEK).unwrap();
        assert!(EngineStore::open(&path, "en").unwrap().list().is_empty());
        store.add_default(ID_DEEPSEEK).unwrap();
        assert_eq!(store.list()[0].id, ID_DEEPSEEK);
        let _ = std::fs::remove_file(&path);
        let _ = std::fs::remove_dir(&dir);
    }

    #[test]
    fn json_uses_android_field_names() {
        let value = serde_json::to_value(Engine::index("en")).unwrap();
        assert_eq!(value["apiBase"], DEFAULT_API_BASE);
        assert_eq!(value["maxTokens"], 4096);
    }
}
