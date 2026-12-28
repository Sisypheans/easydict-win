//! Dictionary core: `mdictlib` 0.2.8 adapter, persistent key index,
//! lookup/redirect/link resolution, deinflection and resource lookup.
//!
//! TODO(next pass): implement modules `mdict`, `cache`, `lookup`,
//! `resource`, `deinflect`, `suggest`.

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
    pub redirect: Option<String>,
}

/// Dictionary query contract consumed by the query thread.
pub trait DictSource: Send + Sync {
    fn lookup(&self, term: &str) -> Result<Vec<EntryHit>>;
    fn prefix(&self, term: &str, limit: usize) -> Result<Vec<String>>;
    fn resource(&self, key: &str) -> Result<Option<Vec<u8>>>;
}
