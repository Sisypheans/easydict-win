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
        self.tokenize_mode(text, false)
    }

    /// Longest-unit segmentation (`SplitMode.C` in SudachiPy), used by the
    /// word-picker view to match the reference Sudachi analyzer output.
    pub fn tokenize_c(&self, text: &str) -> Result<Vec<Morpheme>, Error> {
        self.tokenize_mode(text, true)
    }

    fn tokenize_mode(&self, text: &str, mode_c: bool) -> Result<Vec<Morpheme>, Error> {
        if text.trim().is_empty() { return Ok(Vec::new()); }
        let mut local;
        let mut tok: std::sync::MutexGuard<'_, StatefulTokenizer<Arc<JapaneseDictionary>>>;
        let tok_ref: &mut StatefulTokenizer<Arc<JapaneseDictionary>> = if mode_c {
            local = StatefulTokenizer::new(Arc::clone(&self.dict), Mode::C);
            &mut local
        } else {
            tok = self.tok.lock().map_err(|_| Error::Dictionary("tokenizer lock poisoned".into()))?;
            &mut *tok
        };
        tok_ref.reset().push_str(text);
        tok_ref.do_tokenize().map_err(|e| Error::Dictionary(e.to_string()))?;
        let mut list: MorphemeList<Arc<JapaneseDictionary>> = MorphemeList::empty(Arc::clone(&self.dict));
        list.collect_results(tok_ref).map_err(|e| Error::Dictionary(e.to_string()))?;
        let mut out = Vec::with_capacity(list.len());
        for m in list.iter() {
            let pos = m.part_of_speech();
            let mut fields = [String::new(), String::new(), String::new(), String::new(), String::new(), String::new()];
            for (dst, src) in fields.iter_mut().zip(pos.iter()) { *dst = src.clone(); }
            out.push(Morpheme {
                surface: m.surface().to_string(),
                dictionary_form: m.dictionary_form().to_string(),
                normalized_form: m.normalized_form().to_string(),
                reading_form: m.reading_form().to_string(),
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

    /// Lemma candidates only, port of Android `SudachiTokenizer.lemmas`:
    /// single words always yield their dictionary/normalized form; multi-token
    /// input only yields a lemma when it is one inflectable word followed by
    /// auxiliaries / conjunctive particles / non-independent helpers
    /// (`食べて`, `巻き込まれたらしい`). Whole sentences are rejected so they
    /// cannot turn into misleading lookup candidates.
    pub fn lemmas(&self, text: &str) -> Vec<String> {
        let Ok(ms) = self.tokenize(text) else { return Vec::new(); };
        let parts: Vec<&Morpheme> = ms.iter().filter(|m| !m.surface.trim().is_empty()).collect();
        if parts.is_empty() { return Vec::new(); }
        let original = text.trim();
        let mut out = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let add_forms = |m: &Morpheme, out: &mut Vec<String>, seen: &mut std::collections::HashSet<String>| {
            let base = m.dictionary_form.trim();
            let normalized = m.normalized_form.trim();
            if !base.is_empty() && base != original && seen.insert(base.to_string()) {
                out.push(base.to_string());
            }
            if !normalized.is_empty() && normalized != original && normalized != base
                && seen.insert(normalized.to_string())
            {
                out.push(normalized.to_string());
            }
        };
        if parts.len() == 1 {
            add_forms(parts[0], &mut out, &mut seen);
            return out;
        }
        if parts.len() > 5 { return Vec::new(); }
        let inflectable = matches!(parts[0].pos.first().map(String::as_str), Some("動詞" | "形容詞" | "形状詞"));
        if !inflectable { return Vec::new(); }
        for part in &parts[1..] {
            let head = part.pos.first().map(String::as_str).unwrap_or("");
            let sub = part.pos.get(1).map(String::as_str).unwrap_or("");
            let suffix = head == "助動詞"
                || (head == "助詞" && sub == "接続助詞")
                || (head == "動詞" && sub == "非自立可能")
                || (head == "形容詞" && sub == "非自立可能");
            if !suffix { return Vec::new(); }
        }
        add_forms(parts[0], &mut out, &mut seen);
        out
    }
}
