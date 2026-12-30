//! Dictionary core: `mdictlib` adapter over the user-imported file list.
//!
//! No directory is scanned by default. `DictionarySet::open` takes the
//! documents registered by `storage::Db::import`, groups each `.mdx` with its
//! `.mdd` / `.css` / `.js` siblings by base name (Android DictionaryManager
//! rules), and exposes lookup / prefix / resource over the enabled subset.

mod deinflect;
mod mdict;

use std::collections::{HashMap, VecDeque};

pub use deinflect::lemmas as deinflect_lemmas;
pub use mdict::{DictionarySet, ResourceKey, display_title, normalise_resource_key};

use storage::DictDoc;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("dictionary IO: {0}")]
    Io(String),
    #[error("dictionary format: {0}")]
    Format(String),
    #[error("no enabled dictionary")]
    NoDictionary,
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone)]
pub struct EntryHit {
    pub dict_id: u32,
    pub ordinal: u64,
    pub key: String,
    pub html: String,
    /// `@@@LINK=` target, if the raw record was a redirect.
    pub redirect: Option<String>,
}

/// Dictionary query contract consumed by the query thread.
pub trait DictSource: Send + Sync {
    fn lookup(&self, term: &str) -> Result<Vec<EntryHit>>;
    fn prefix(&self, term: &str, limit: usize) -> Result<Vec<String>>;
    fn resource(&self, key: &str) -> Result<Option<Vec<u8>>>;
}

/// Bounded LRU-ish result cache, matching the Android app's 24-entry
/// `resultCache`. Invalidated whenever the set is rebuilt.
pub(crate) struct ResultCache {
    map: HashMap<String, Vec<EntryHit>>,
    order: VecDeque<String>,
    capacity: usize,
}

impl Default for ResultCache {
    fn default() -> Self { Self { map: HashMap::new(), order: VecDeque::new(), capacity: 24 } }
}

impl ResultCache {
    pub(crate) fn get(&mut self, key: &str) -> Option<Vec<EntryHit>> {
        self.map.get(key).cloned()
    }
    pub(crate) fn put(&mut self, key: String, value: Vec<EntryHit>) {
        if self.map.contains_key(&key) { return; }
        self.map.insert(key.clone(), value);
        self.order.push_back(key);
        while self.order.len() > self.capacity {
            if let Some(old) = self.order.pop_front() { self.map.remove(&old); }
        }
    }
}

/// Build a `DictionarySet` from the imported document list.
pub fn open_docs(docs: &[DictDoc]) -> Result<DictionarySet> {
    DictionarySet::open(docs)
}

/// Rebuild from `docs` reusing MDX instances already opened in `previous`.
/// Used when dictionary order or enabled flags change.
pub fn reopen_docs(previous: &DictionarySet, docs: &[DictDoc]) -> Result<DictionarySet> {
    DictionarySet::reopen(previous, docs)
}

/// Incremental refresh after structural changes: reuses opened MDX instances
/// except the ids that were added, removed or affected by companion changes.
pub fn refresh_docs(
    previous: &DictionarySet,
    docs: &[DictDoc],
    invalidated: &std::collections::HashSet<i64>,
) -> Result<DictionarySet> {
    DictionarySet::refresh(previous, docs, invalidated)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cache_is_bounded() {
        let mut c = ResultCache::default();
        for i in 0..40 { c.put(format!("k{i}"), Vec::new()); }
        assert_eq!(c.map.len(), 24);
        assert!(c.get("k0").is_none());
        assert!(c.get("k39").is_some());
    }
}
