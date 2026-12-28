//! MDX/MDD grouping, lookup, prefix suggestion and resource resolution.

use std::path::Path;
use std::sync::Mutex;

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
    mdx: MdxFile,
    mdds: Vec<MddFile>,
    css: Vec<String>,
    js: Vec<String>,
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
        Ok(Self { id, title, mdx, mdds, css, js })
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
    dicts: Vec<Dictionary>,
    /// All registered files, including CSS/JS/MDD companions whose stem does
    /// not match the MDX (Android `DictionaryManager.documents()`).
    docs: Vec<DictDoc>,
    cache: Mutex<ResultCache>,
}

impl DictionarySet {
    pub fn open(docs: &[DictDoc]) -> Result<Self> {
        let mut dicts = Vec::new();
        for (i, doc) in docs.iter().enumerate() {
            if !doc.enabled || doc.kind != DocKind::Mdx { continue; }
            match Dictionary::open(i as u32, doc, docs) {
                Ok(d) => dicts.push(d),
                Err(e) => tracing::warn!("skip dictionary {}: {e}", doc.path.display()),
            }
        }
        Ok(Self {
            dicts,
            docs: docs.to_vec(),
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
    pub fn stylesheet(&self, _dict_id: u32, href: &str) -> Option<String> {
        self.asset(href, DocKind::Css)
    }
    pub fn script(&self, _dict_id: u32, href: &str) -> Option<String> {
        self.asset(href, DocKind::Js)
    }
    fn asset(&self, href: &str, kind: DocKind) -> Option<String> {
        let name = href.rsplit(['/', '\\']).next()?
            .split(['?', '#']).next()?.trim();
        if name.is_empty() { return None; }
        if let Some(doc) = self.docs.iter().find(|d| {
            d.kind == kind && d.path.file_name()
                .map(|f| f.to_string_lossy().eq_ignore_ascii_case(name))
                .unwrap_or(false)
        }) {
            if let Ok(text) = std::fs::read_to_string(&doc.path) {
                return Some(text);
            }
        }
        let bytes = self.find_resource(&normalise_resource_key(href))
            .or_else(|| self.find_resource(&normalise_resource_key(name)))?;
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

    fn locate(&self, dict: &Dictionary, term: &str) -> Result<Vec<EntryHit>> {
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
                    html,
                    redirect,
                });
            }
        }
        Ok(hits)
    }

    /// Follow `@@@LINK=` redirects up to 4 hops, exactly as the Android
    /// DictionaryManager does when merging dictionaries.
    fn lookup_uncached(&self, term: &str) -> Result<Vec<EntryHit>> {
        if self.dicts.is_empty() { return Err(Error::NoDictionary); }
        let mut out = Vec::new();
        for dict in &self.dicts {
            let mut todo = vec![term.to_string()];
            let mut depth = 0;
            while let Some(word) = todo.pop() {
                if depth >= 4 { break; }
                depth += 1;
                for hit in self.locate(dict, &word)? {
                    if let Some(target) = &hit.redirect {
                        todo.push(clean_link_target(target));
                    } else {
                        out.push(hit);
                    }
                }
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

fn clean_link_target(s: &str) -> String {
    s.trim().trim_end_matches('\0').trim().to_string()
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
    fn redirect_detection() {
        let (html, r) = resolve_redirect("@@@LINK=running");
        assert!(html.is_empty());
        assert_eq!(r.as_deref(), Some("running"));
        assert_eq!(resolve_redirect("<b>x</b>").1, None);
    }
}
