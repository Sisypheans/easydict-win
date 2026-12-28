//! Sudachi analysis wrapper. `JapaneseDictionary` is a self-referential mmap
//! structure that is read-only and safe to share, so it lives behind an `Arc`;
//! `StatefulTokenizer::do_tokenize` needs `&mut self`, so one tokenizer is
//! kept behind a `Mutex` (one per query thread would also work).

use std::path::Path;
use std::sync::{Arc, Mutex};

use sudachi::analysis::Mode;
use sudachi::analysis::mlist::MorphemeList;
use sudachi::analysis::stateful_tokenizer::StatefulTokenizer;
use sudachi::config::Config;
use sudachi::dic::dictionary::JapaneseDictionary;

use crate::{Error, Morpheme};

pub struct JpTokenizer {
    dict: Arc<JapaneseDictionary>,
    tok: Mutex<StatefulTokenizer<Arc<JapaneseDictionary>>>,
}

// Compile-time guard: the upstream dictionary is documented as safe to share
// because its mmap-backed pointers stay stable when the struct is moved.
fn _assert_send_sync<T: Send + Sync>() {}
#[allow(dead_code)]
fn assert_shareable() { _assert_send_sync::<Arc<JapaneseDictionary>>(); }

impl JpTokenizer {
    /// Load a V1 `system_*.dic`. The embedded Sudachi resources (char.def,
    /// sudachi.json) are used, so only the .dic file needs to be installed.
    pub fn open(dic: &Path) -> Result<Self, Error> {
        if !dic.is_file() {
            return Err(Error::Dictionary(format!("system dictionary missing: {}", dic.display())));
        }
        let cfg = Config::new(None, None, Some(dic.to_path_buf()))
            .map_err(|e| Error::Dictionary(e.to_string()))?;
        let dict = Arc::new(
            JapaneseDictionary::from_cfg(&cfg).map_err(|e| Error::Dictionary(e.to_string()))?,
        );
        let tok = StatefulTokenizer::new(Arc::clone(&dict), Mode::B);
        tracing::info!(path = %dic.display(), "Sudachi dictionary loaded");
        Ok(Self { dict, tok: Mutex::new(tok) })
    }

    pub fn tokenize(&self, text: &str) -> Result<Vec<Morpheme>, Error> {
        if text.trim().is_empty() { return Ok(Vec::new()); }
        let mut tok = self.tok.lock().map_err(|_| Error::Dictionary("tokenizer lock poisoned".into()))?;
        tok.reset().push_str(text);
        tok.do_tokenize().map_err(|e| Error::Dictionary(e.to_string()))?;
        let mut list: MorphemeList<Arc<JapaneseDictionary>> = MorphemeList::empty(Arc::clone(&self.dict));
        list.collect_results(&mut *tok).map_err(|e| Error::Dictionary(e.to_string()))?;
        let mut out = Vec::with_capacity(list.len());
        for m in list.iter() {
            let pos = m.part_of_speech();
            let mut fields = [String::new(), String::new(), String::new(), String::new(), String::new(), String::new()];
            for (dst, src) in fields.iter_mut().zip(pos.iter()) { *dst = src.clone(); }
            out.push(Morpheme {
                surface: m.surface().to_string(),
                dictionary_form: m.dictionary_form().to_string(),
                normalized_form: m.normalized_form().to_string(),
                pos: fields,
            });
        }
        Ok(out)
    }

    /// Candidate headwords for dictionary lookup fallback: the original text
    /// plus each morpheme's lemma / normalized form, content words first.
    pub fn lookup_candidates(&self, text: &str) -> Vec<String> {
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let push = |s: &str, out: &mut Vec<String>, seen: &mut std::collections::HashSet<String>| {
            let t = s.trim();
            if !t.is_empty() && seen.insert(t.to_string()) { out.push(t.to_string()); }
        };
        push(text, &mut out, &mut seen);
        if let Ok(ms) = self.tokenize(text) {
            for m in &ms {
                push(&m.dictionary_form, &mut out, &mut seen);
                push(&m.normalized_form, &mut out, &mut seen);
            }
            for m in &ms { push(&m.surface, &mut out, &mut seen); }
        }
        out
    }
}
