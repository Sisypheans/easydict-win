//! MDX/MDD grouping, lookup, prefix suggestion and resource resolution.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex};

use mdictlib::{MatchMode, MddFile, MdxFile};
use storage::{DictDoc, DocKind};

use crate::{DictSource, EntryHit, Error, Result, ResultCache};

/// A normalised resource key plus the candidate spellings MDD files use.
#[derive(Debug, Clone)]
pub struct ResourceKey {
    pub path: String,
    pub candidates: Vec<String>,
}

/// Turn an `entry://`, `sound://`, `file:///` or raw MDX resource reference
/// into a path and a list of MDD key spellings (Android EntryRenderer's
/// "path candidates and fallback").
pub fn normalise_resource_key(raw: &str) -> ResourceKey {
    let mut s = raw.trim().replace('\\', "/");
    for scheme in ["entry://", "sound://", "file:///", "file://", "http://", "https://"] {
        if let Some(rest) = s.strip_prefix(scheme) {
            // http(s) URLs are external; keep them as-is for the router.
            if scheme.starts_with("http") { s = raw.trim().to_string(); }
            else { s = rest.to_string(); }
            break;
        }
    }
    if let Some(pos) = s.find(['?', '#']) { s.truncate(pos); }
    s = s.trim_start_matches('/').to_string();
    while s.contains("//") { s = s.replace("//", "/"); }
    let mut candidates = Vec::new();
    for prefix in ["", "/", "\\"] {
        let c = format!("{prefix}{s}");
        if !candidates.contains(&c) { candidates.push(c); }
    }
    // MDD keys frequently drop the directory entirely.
    if let Some(name) = s.rsplit('/').next() {
        for prefix in ["", "/", "\\"] {
            let c = format!("{prefix}{name}");
            if !candidates.contains(&c) { candidates.push(c); }
        }
    }
    ResourceKey { path: s, candidates }
}

struct Dictionary {
    id: u32,
    title: String,
    dir: std::path::PathBuf,
    mdx: MdxFile,
    mdds: Vec<MddFile>,
    css: Vec<String>,
    js: Vec<String>,
    /// Lazy `clean reading -> raw headwords` index for kana-only lookups.
    reading_index: std::sync::OnceLock<HashMap<String, Vec<String>>>,
}

impl Dictionary {
    fn open(id: u32, doc: &DictDoc, docs: &[DictDoc]) -> Result<Self> {
        let path = &doc.path;
        let mdx = MdxFile::open(path).map_err(|e| Error::Format(format!("{}: {e}", path.display())))?;
        let title = display_title(mdx.header().title(), &doc.title);
        let stem = base_name(path);
        let dir = path.parent().unwrap_or(Path::new("."));
        let same_dir = |p: &Path| p.parent() == Some(dir);

        let mut mdds = Vec::new();
        let mut css = Vec::new();
        let mut js = Vec::new();
        for other in docs {
            if !same_dir(&other.path) { continue; }
            let ostem = base_name(&other.path);
            match other.kind {
                DocKind::Mdd if ostem == stem || ostem.starts_with(&format!("{stem}.")) => {
                    match MddFile::open(&other.path) {
                        Ok(f) => mdds.push(f),
                        Err(e) => tracing::warn!("mdd {}: {e}", other.path.display()),
                    }
                }
                DocKind::Css if ostem == stem || ostem.contains(&stem) => {
                    if let Ok(text) = std::fs::read_to_string(&other.path) { css.push(text); }
                }
                DocKind::Js if ostem == stem || ostem.contains(&stem) => {
                    if let Ok(text) = std::fs::read_to_string(&other.path) { js.push(text); }
                }
                _ => {}
            }
        }
        tracing::info!(dict = %title, mdd = mdds.len(), css = css.len(), js = js.len(), "dictionary opened");
        Ok(Self { id, title, dir: dir.to_path_buf(), mdx, mdds, css, js, reading_index: std::sync::OnceLock::new() })
    }
}

/// Android's `DictionaryManager.displayTitle`: MDX headers sometimes carry
/// placeholder titles such as "Title (No HTML code allowed)" or
/// "MDX Dictionary". Fall back to the file stem in those cases.
pub fn display_title(title: Option<&str>, file_stem: &str) -> String {
    let value = title.unwrap_or("").trim();
    if value.is_empty()
        || value.eq_ignore_ascii_case("MDX Dictionary")
        || value.eq_ignore_ascii_case("Title (No HTML code allowed)")
    {
        file_stem.to_string()
    } else {
        value.to_string()
    }
}

/// `DictionaryManager.readingEquals`: ignore pitch-accent marks, separators
/// and whitespace inside a `【…】` reading, then require exact equality.
fn reading_equals(reading: &str, target: &str) -> bool {
    let mut target_chars = target.chars();
    for ch in reading.chars() {
        if matches!(ch, '\u{2460}'..='\u{2473}' | '\u{3402}'..='\u{3405}' | '-' | '_' | '.' )
            || ch.is_whitespace()
        {
            continue;
        }
        if target_chars.next() != Some(ch) {
            return false;
        }
    }
    target_chars.next().is_none()
}

/// `朗文.1.mdd` -> `朗文`, `新世纪英汉大词典-final.mdx` -> `新世纪英汉大词典-final`
fn base_name(p: &Path) -> String {
    let mut s = p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    // Drop .N.mdd parts (Android's MDD_PART regex), then the extension.
    let lower = s.to_ascii_lowercase();
    if lower.ends_with(".mdd") {
        s.truncate(s.len() - 4);
        let tail = s.rsplit('.').next().unwrap_or("");
        if tail.chars().all(|c| c.is_ascii_digit()) && !tail.is_empty() {
            s.truncate(s.len() - tail.len() - 1);
        }
    } else if let Some(pos) = s.rfind('.') {
        s.truncate(pos);
    }
    s
}

/// Immutable snapshot of the enabled dictionaries. Rebuilt after imports or
/// enable/disable changes, and shared with the query thread through an `Arc`.
pub struct DictionarySet {
    dicts: Vec<Arc<Dictionary>>,
    /// All registered files, including CSS/JS/MDD companions whose stem does
    /// not match the MDX (Android `DictionaryManager.documents()`).
    docs: Vec<DictDoc>,
    /// Opened MDX instances keyed by storage document id, retained across
    /// enable/disable and reorder so those operations do not reopen files.
    loaded: HashMap<i64, Arc<Dictionary>>,
    cache: Mutex<ResultCache>,
}

impl DictionarySet {
    pub fn open(docs: &[DictDoc]) -> Result<Self> {
        let mut loaded: HashMap<i64, Arc<Dictionary>> = HashMap::new();
        let mut dicts = Vec::new();
        for (i, doc) in docs.iter().enumerate() {
            if !doc.enabled || doc.kind != DocKind::Mdx { continue; }
            match Dictionary::open(i as u32, doc, docs) {
                Ok(d) => {
                    let d = Arc::new(d);
                    loaded.insert(doc.id, Arc::clone(&d));
                    dicts.push(d);
                }
                Err(e) => tracing::warn!("skip dictionary {}: {e}", doc.path.display()),
            }
        }
        Ok(Self {
            dicts,
            docs: docs.to_vec(),
            loaded,
            cache: Mutex::new(ResultCache::default()),
        })
    }

    /// Rebuild the enabled, ordered view from an existing snapshot without
    /// reopening MDX files. Used for enable/disable and reorder; import and
    /// remove should call `open` so new or removed companion resources are
    /// picked up.
    pub fn reopen(previous: &DictionarySet, docs: &[DictDoc]) -> Result<Self> {
        let valid: HashSet<i64> = docs.iter().map(|d| d.id).collect();
        let mut loaded: HashMap<i64, Arc<Dictionary>> = previous.loaded.iter()
            .filter(|(id, _)| valid.contains(id))
            .map(|(id, d)| (*id, Arc::clone(d)))
            .collect();
        let mut next_id = loaded.values().map(|d| d.id).max().map(|n| n + 1).unwrap_or(0);
        let mut dicts = Vec::new();
        for doc in docs {
            if !doc.enabled || doc.kind != DocKind::Mdx { continue; }
            if let Some(d) = loaded.get(&doc.id) {
                dicts.push(Arc::clone(d));
                continue;
            }
            match Dictionary::open(next_id, doc, docs) {
                Ok(d) => {
                    let d = Arc::new(d);
                    loaded.insert(doc.id, Arc::clone(&d));
                    dicts.push(d);
                    next_id += 1;
                }
                Err(e) => tracing::warn!("skip dictionary {}: {e}", doc.path.display()),
            }
        }
        Ok(Self {
            dicts,
            docs: docs.to_vec(),
            loaded,
            cache: Mutex::new(ResultCache::default()),
        })
    }

    /// Incremental refresh: reuse every previously opened MDX that is still
    /// valid and was not invalidated by an import/remove/companion change.
    /// Only newly imported or affected dictionaries are opened again.
    pub fn refresh(previous: &DictionarySet, docs: &[DictDoc], invalidated: &HashSet<i64>) -> Result<Self> {
        let valid: HashSet<i64> = docs.iter().map(|d| d.id).collect();
        let mut loaded: HashMap<i64, Arc<Dictionary>> = previous.loaded.iter()
            .filter(|(id, _)| valid.contains(id) && !invalidated.contains(id))
            .map(|(id, d)| (*id, Arc::clone(d)))
            .collect();
        let mut next_id = loaded.values().map(|d| d.id).max().map(|n| n + 1).unwrap_or(0);
        let mut dicts = Vec::new();
        for doc in docs {
            if !doc.enabled || doc.kind != DocKind::Mdx { continue; }
            if let Some(d) = loaded.get(&doc.id) {
                dicts.push(Arc::clone(d));
                continue;
            }
            match Dictionary::open(next_id, doc, docs) {
                Ok(d) => {
                    let d = Arc::new(d);
                    loaded.insert(doc.id, Arc::clone(&d));
                    dicts.push(d);
                    next_id += 1;
                }
                Err(e) => tracing::warn!("skip dictionary {}: {e}", doc.path.display()),
            }
        }
        Ok(Self {
            dicts,
            docs: docs.to_vec(),
            loaded,
            cache: Mutex::new(ResultCache::default()),
        })
    }

    pub fn is_empty(&self) -> bool { self.dicts.is_empty() }
    pub fn len(&self) -> usize { self.dicts.len() }
    pub fn titles(&self) -> Vec<(u32, String)> {
        self.dicts.iter().map(|d| (d.id, d.title.clone())).collect()
    }
    /// Android's `DictionaryManager.asset(stylesheet, dictId, href)`:
    /// look up a registered external .css/.js by its **file name** first
    /// (the stem need not match the MDX), then fall back to MDD resources.
    pub fn stylesheet(&self, dict_id: u32, href: &str) -> Option<String> {
        self.asset(dict_id, href, DocKind::Css)
    }
    pub fn script(&self, dict_id: u32, href: &str) -> Option<String> {
        self.asset(dict_id, href, DocKind::Js)
    }
    fn asset(&self, dict_id: u32, href: &str, kind: DocKind) -> Option<String> {
        let name = href.rsplit(['/', '\\']).next()?
            .split(['?', '#']).next()?.trim();
        if name.is_empty() { return None; }
        let dict = self.dicts.iter().find(|d| d.id == dict_id);
        // Prefer a stylesheet/script registered beside the requesting MDX;
        // only fall back to a same-named file elsewhere when the dictionary
        // directory has none (Android's asset lookup is keyed by file name).
        let mut docs: Vec<&DictDoc> = self.docs.iter().filter(|d| {
            d.kind == kind && d.path.file_name()
                .map(|f| f.to_string_lossy().eq_ignore_ascii_case(name))
                .unwrap_or(false)
        }).collect();
        if let Some(dict) = dict {
            docs.sort_by_key(|d| d.path.parent() != Some(dict.dir.as_path()));
        }
        if let Some(doc) = docs.first() {
            if let Ok(text) = std::fs::read_to_string(&doc.path) {
                return Some(text);
            }
        }
        let key = normalise_resource_key(href);
        let name_key = normalise_resource_key(name);
        if let Some(dict) = dict {
            for mdd in &dict.mdds {
                for candidate_key in [&key, &name_key] {
                    for candidate in &candidate_key.candidates {
                        if let Ok(Some(res)) = mdd.lookup(candidate) {
                            return String::from_utf8(res.bytes().to_vec()).ok();
                        }
                    }
                }
            }
            return None;
        }
        let bytes = self.find_resource(&key).or_else(|| self.find_resource(&name_key))?;
        String::from_utf8(bytes).ok()
    }
    pub fn styles(&self, dict_id: u32) -> Vec<String> {
        self.dicts.iter().find(|d| d.id == dict_id).map(|d| d.css.clone()).unwrap_or_default()
    }
    pub fn scripts(&self, dict_id: u32) -> Vec<String> {
        self.dicts.iter().find(|d| d.id == dict_id).map(|d| d.js.clone()).unwrap_or_default()
    }
    pub fn title(&self, dict_id: u32) -> String {
        self.dicts.iter().find(|d| d.id == dict_id).map(|d| d.title.clone()).unwrap_or_default()
    }

    /// Whether any enabled dictionary has an entry for `word`
    /// (`DictionaryManager.containsWord`: index/headword exact match). Only
    /// probes the key index; never decodes entry HTML like `lookup` would.
    pub fn contains_word(&self, word: &str) -> bool {
        for dict in &self.dicts {
            for candidate in key_candidates(word) {
                match dict.mdx.locate_with_mode(&candidate, MatchMode::IncludeCaseVariants) {
                    Ok(Some(matches)) if !matches.is_empty() => return true,
                    Ok(_) => {}
                    Err(e) => { tracing::warn!(%e, dict = %dict.title, "contains probe failed"); break; }
                }
            }
        }
        false
    }

    /// Pure-kana last-resort lookup by the reading inside `词头【读音】`
    /// keys, port of `DictionaryManager.lookupByReading`. Only called after
    /// exact, lemma and prefix candidates all failed, and only for input made
    /// entirely of kana.
    pub fn lookup_by_reading(&self, word: &str) -> Result<Option<(String, Vec<EntryHit>)>> {
        let target = word.trim();
        if target.is_empty()
            || !target.chars().all(|c| ('\u{3040}'..='\u{30FF}').contains(&c))
        {
            return Ok(None);
        }
        for dict in &self.dicts {
            let index = dict.reading_index.get_or_init(|| {
                let mut map: HashMap<String, Vec<String>> = HashMap::new();
                let mut inserted = 0usize;
                for key in dict.mdx.keys() {
                    let raw = match key {
                        Ok(k) => k.key().to_string(),
                        Err(e) => {
                            tracing::warn!(%e, dict = %dict.title, "reading index build stopped");
                            break;
                        }
                    };
                    let mut rest = raw.as_str();
                    while let Some(open) = rest.find('【') {
                        let after_open = &rest[open + '【'.len_utf8()..];
                        let Some(close) = after_open.find('】') else { break; };
                        let cleaned: String = after_open[..close].chars()
                            .filter(|&ch| !(matches!(ch, '\u{2460}'..='\u{2473}' | '\u{3402}'..='\u{3405}' | '-' | '_' | '.') || ch.is_whitespace()))
                            .collect();
                        if !cleaned.is_empty() {
                            map.entry(cleaned).or_default().push(raw.clone());
                            inserted += 1;
                            if inserted >= 250_000 { break; }
                        }
                        rest = &after_open[close + '】'.len_utf8()..];
                    }
                    if inserted >= 250_000 { break; }
                }
                map
            });
            if let Some(raws) = index.get(target) {
                for raw in raws {
                    let hits = self.lookup(raw)?;
                    if !hits.is_empty() {
                        return Ok(Some((raw.clone(), hits)));
                    }
                }
            }
        }
        Ok(None)
    }

    /// Prefix suggestions over the enabled dictionaries, port of
    /// `DictionaryManager.suggest/computeSuggest`: try the original word,
    /// lowercase, capitalized and uppercase variants, de-duplicated
    /// case-insensitively and capped at `limit`.
    pub fn suggest(&self, prefix: &str, limit: usize) -> Vec<String> {
        let word = prefix.trim();
        if word.is_empty() || limit == 0 {
            return Vec::new();
        }
        let variants = lookup_variants(word);
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for dict in &self.dicts {
            for variant in &variants {
                let keys = match dict.mdx.prefix_keys(variant, limit) {
                    Ok(keys) => keys,
                    Err(e) => {
                        tracing::warn!(%e, dict = %dict.title, "prefix lookup failed");
                        Vec::new()
                    }
                };
                for key in keys {
                    let key = key.key().to_string();
                    if seen.insert(key.to_lowercase()) {
                        out.push(key);
                        if out.len() >= limit {
                            return out;
                        }
                    }
                }
            }
        }
        out
    }

    /// Prefix suggestions plus lemmas that would actually resolve on Enter,
    /// port of `DictionaryManager.suggestWithLemmas` (`食べて` -> `食べる`).
    pub fn suggest_with_lemmas(
        &self,
        prefix: &str,
        limit: usize,
        jp_lemmas: impl Fn(&str) -> Vec<String>,
    ) -> Vec<String> {
        let word = prefix.trim();
        if word.is_empty() || limit == 0 {
            return Vec::new();
        }
        let mut direct = self.suggest(prefix, limit);
        let mut seen: std::collections::HashSet<String> =
            direct.iter().map(|s| s.to_lowercase()).collect();
        if !self.contains_word(word) {
            let lemmas = if word.chars().any(|c| ('\u{3040}'..='\u{30ff}').contains(&c)) {
                jp_lemmas(word)
            } else {
                crate::deinflect_lemmas(word)
            };
            for lemma in lemmas {
                if self.contains_word(&lemma) && seen.insert(lemma.to_lowercase()) {
                    direct.push(lemma);
                    if direct.len() >= limit {
                        break;
                    }
                }
            }
        }
        direct
    }

    fn locate_raw(&self, dict: &Dictionary, term: &str) -> Result<Vec<EntryHit>> {
        let matches = dict.mdx
            .locate_with_mode(term, MatchMode::IncludeCaseVariants)
            .map_err(|e| Error::Format(e.to_string()))?;
        let Some(matches) = matches else { return Ok(Vec::new()); };
        let mut hits = Vec::new();
        // Duplicate keys are legitimate in MDX; cap the work per dictionary.
        for ordinal in matches.iter().take(16) {
            if let Some(entry) = dict.mdx.entry_at(ordinal).map_err(|e| Error::Format(e.to_string()))? {
                let text = entry.text().to_string();
                let (html, redirect) = resolve_redirect(&text);
                hits.push(EntryHit {
                    dict_id: dict.id,
                    ordinal: ordinal.get(),
                    key: entry.key().to_string(),
                    // Android `resolveLink` keeps the current raw HTML (which
                    // may still be `@@@LINK=...`) as fallback when a redirect
                    // target cannot be resolved. Preserve it for that case.
                    html: if redirect.is_some() { text } else { html },
                    redirect,
                });
            }
        }
        Ok(hits)
    }

    /// Read one redirect target within the same dictionary. Mirrors Android
    /// `DictionaryManager.readLinkedArticle`: try `key_candidates`, take the
    /// first article, and skip candidates whose content equals the current
    /// page (case-variant redirects can loop back to themselves).
    fn read_linked_article(
        &self,
        dict: &Dictionary,
        target: &str,
        current_html: &str,
    ) -> Result<Option<EntryHit>> {
        for candidate in key_candidates(target) {
            let Some(entry) = self.locate_raw(dict, &candidate)?.into_iter().next() else {
                continue;
            };
            if entry.html != current_html {
                return Ok(Some(entry));
            }
        }
        Ok(None)
    }

    /// `DictionaryManager.indexEntries`: try original/case variants first,
    /// then variants with spaces/hyphens/apostrophes stripped; stop at the
    /// first candidate that has entries in this dictionary.
    fn locate(&self, dict: &Dictionary, term: &str) -> Result<Vec<EntryHit>> {
        for candidate in key_candidates(term) {
            let hits = self.locate_raw(dict, &candidate)?;
            if !hits.is_empty() { return Ok(hits); }
        }
        Ok(Vec::new())
    }

    /// Follow `@@@LINK=` redirects up to 3 hops, exactly as Android
    /// `DictionaryManager.lookupIn` + `resolveLink` do:
    /// - the original matched key stays the visible headword (for example
    ///   `憧れる`, not the redirect target `憧れる【あこがれる◎】`) so history,
    ///   favorites and the result-page word all agree with the query;
    /// - only the article HTML is replaced by the redirect target.
    fn lookup_uncached(&self, term: &str) -> Result<Vec<EntryHit>> {
        if self.dicts.is_empty() { return Err(Error::NoDictionary); }
        let mut out = Vec::new();
        for dict in &self.dicts {
            for hit in self.locate(dict, term)? {
                let resolved = resolve_redirect_chain(hit, |target, current_html| {
                    self.read_linked_article(dict, target, current_html)
                })?;
                out.push(resolved);
            }
        }
        Ok(out)
    }

    /// Resource lookup shared by the entry renderer and the audio player.
    pub fn find_resource(&self, key: &ResourceKey) -> Option<Vec<u8>> {
        for dict in &self.dicts {
            for mdd in &dict.mdds {
                for candidate in &key.candidates {
                    if let Ok(Some(res)) = mdd.lookup(candidate) {
                        return Some(res.bytes().to_vec());
                    }
                }
            }
        }
        None
    }
}

/// Resolve one initial hit's redirect chain while preserving the original
/// matched key, mirroring Android `EntryActivity.beginLookup` +
/// `DictionaryManager.resolveLink`.
fn resolve_redirect_chain(
    hit: EntryHit,
    mut read_linked: impl FnMut(&str, &str) -> Result<Option<EntryHit>>,
) -> Result<EntryHit> {
    let EntryHit { dict_id, ordinal, key, mut html, mut redirect } = hit;
    for _ in 0..3 {
        let Some(target) = redirect.take() else { break; };
        let Some(next) = read_linked(&target, &html)? else { break; };
        html = next.html;
        redirect = next.redirect;
    }
    Ok(EntryHit { dict_id, ordinal, key, html, redirect: None })
}

/// Android `DictionaryManager.keyCandidates`: `lookup_variants(word)` plus
/// the same case variants of the word with whitespace, `-`, `_`, `.`, `'`,
/// `’` removed.
fn key_candidates(word: &str) -> Vec<String> {
    let mut candidates = lookup_variants(word);
    let stripped: String = word.chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '-' | '_' | '.' | '\'' | '’'))
        .collect();
    if !stripped.is_empty() && stripped != word {
        for variant in lookup_variants(&stripped) {
            if !candidates.contains(&variant) {
                candidates.push(variant);
            }
        }
    }
    candidates
}

/// Android `DictionaryManager.lookupVariants`: original, lowercase,
/// capitalized first letter and uppercase.
fn lookup_variants(word: &str) -> Vec<String> {
    let mut variants = Vec::new();
    let mut push = |value: String| {
        if !variants.contains(&value) {
            variants.push(value);
        }
    };
    push(word.to_string());
    push(word.to_lowercase());
    if let Some(first) = word.chars().next() {
        let mut capitalized = first.to_uppercase().to_string();
        capitalized.push_str(&word[first.len_utf8()..]);
        push(capitalized);
    }
    push(word.to_uppercase());
    variants
}

fn resolve_redirect(text: &str) -> (String, Option<String>) {
    let trimmed = text.trim().trim_start_matches('\u{feff}');
    if let Some(rest) = trimmed.strip_prefix("@@@LINK=") {
        let target = rest.trim().trim_end_matches('\0').trim();
        if !target.is_empty() {
            return (String::new(), Some(target.to_string()));
        }
    }
    (text.to_string(), None)
}

impl DictSource for DictionarySet {
    fn lookup(&self, term: &str) -> Result<Vec<EntryHit>> {
        let term = term.trim();
        if term.is_empty() { return Ok(Vec::new()); }
        if let Ok(mut cache) = self.cache.lock() {
            if let Some(hits) = cache.get(term) { return Ok(hits); }
        }
        let hits = self.lookup_uncached(term)?;
        if let Ok(mut cache) = self.cache.lock() { cache.put(term.to_string(), hits.clone()); }
        Ok(hits)
    }

    fn prefix(&self, term: &str, limit: usize) -> Result<Vec<String>> {
        if term.trim().is_empty() || limit == 0 { return Ok(Vec::new()); }
        let mut seen = std::collections::HashSet::new();
        let mut out = Vec::new();
        for dict in &self.dicts {
            let keys = dict.mdx.prefix_keys(term, limit * 2)
                .map_err(|e| Error::Format(e.to_string()))?;
            for k in keys {
                let key = k.key().to_string();
                if seen.insert(key.clone()) { out.push(key); }
                if out.len() >= limit { return Ok(out); }
            }
        }
        Ok(out)
    }

    fn resource(&self, key: &str) -> Result<Option<Vec<u8>>> {
        Ok(self.find_resource(&normalise_resource_key(key)))
    }
}

impl DictionarySet {
    /// Resource lookup restricted to one dictionary's own MDD files.
    pub fn resource_for(&self, dict_id: u32, key: &str) -> Result<Option<Vec<u8>>> {
        let Some(dict) = self.dicts.iter().find(|d| d.id == dict_id) else { return Ok(None); };
        let key = normalise_resource_key(key);
        for mdd in &dict.mdds {
            for candidate in &key.candidates {
                if let Ok(Some(res)) = mdd.lookup(candidate) {
                    return Ok(Some(res.bytes().to_vec()));
                }
            }
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resource_key_candidates() {
        let k = normalise_resource_key("sound://\\audio\\a b.mp3?v=1");
        assert_eq!(k.path, "audio/a b.mp3");
        assert!(k.candidates.contains(&"/audio/a b.mp3".to_string()));
        assert!(k.candidates.contains(&"\\audio/a b.mp3".to_string()));
    }
    #[test]
    fn base_name_parts() {
        assert_eq!(base_name(Path::new("C:/d/朗文.1.mdd")), "朗文");
        assert_eq!(base_name(Path::new("C:/d/新世纪.mdx")), "新世纪");
    }
    #[test]
    fn placeholder_titles_use_file_stem() {
        assert_eq!(display_title(Some("Title (No HTML code allowed)"), "新世纪英汉大词典-final"), "新世纪英汉大词典-final");
        assert_eq!(display_title(Some("MDX Dictionary"), "朗文"), "朗文");
        assert_eq!(display_title(Some("朗文当代高级英语词典6th"), "朗文"), "朗文当代高级英语词典6th");
    }
    #[test]
    fn reading_equals_ignores_accent_and_noise() {
        assert!(reading_equals("しょうこん①", "しょうこん"));
        assert!(reading_equals("しょう こん", "しょうこん"));
        assert!(reading_equals("しょうこんー", "しょうこん") == false);
        assert!(reading_equals("かきまぜ-る", "かきまぜる"));
        assert!(!reading_equals("しょうこん", "しょうこん①"));
        assert!(!reading_equals("しょうこ", "しょうこん"));
    }

    #[test]
    fn redirect_detection() {
        let (html, r) = resolve_redirect("@@@LINK=running");
        assert!(html.is_empty());
        assert_eq!(r.as_deref(), Some("running"));
        assert_eq!(resolve_redirect("<b>x</b>").1, None);
    }

    #[test]
    fn redirect_keeps_original_key_for_favorites_and_title() {
        let hit = EntryHit {
            dict_id: 2,
            ordinal: 7,
            key: "憧れる".into(),
            html: "@@@LINK=憧れる【あこがれる◎】".into(),
            redirect: Some("憧れる【あこがれる◎】".into()),
        };
        let out = resolve_redirect_chain(hit, |target, current| {
            assert_eq!(target, "憧れる【あこがれる◎】");
            assert_eq!(current, "@@@LINK=憧れる【あこがれる◎】");
            Ok(Some(EntryHit {
                dict_id: 2,
                ordinal: 99,
                key: target.into(),
                html: "<b>article</b>".into(),
                redirect: None,
            }))
        })
        .unwrap();
        assert_eq!(out.key, "憧れる");
        assert_eq!(out.html, "<b>article</b>");
        assert!(out.redirect.is_none());
    }

    #[test]
    fn missing_redirect_target_keeps_original_key_and_raw_link() {
        let hit = EntryHit {
            dict_id: 2,
            ordinal: 7,
            key: "憧れる".into(),
            html: "@@@LINK=不存在".into(),
            redirect: Some("不存在".into()),
        };
        let out = resolve_redirect_chain(hit, |_, _| Ok(None)).unwrap();
        assert_eq!(out.key, "憧れる");
        assert_eq!(out.html, "@@@LINK=不存在");
        assert!(out.redirect.is_none());
    }
}
