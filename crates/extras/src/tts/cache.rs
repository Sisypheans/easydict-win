//! Seven-day disk cache for online TTS audio, port of `TtsAudioCache.kt`.
//!
//! The key is derived from engine, voice/language, rate, pitch and text;
//! expiry is checked on both get and put, so no background timer is needed.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use sha2::{Digest, Sha256};

use crate::Result;

const TTL: Duration = Duration::from_secs(7 * 24 * 60 * 60);

#[derive(Debug, Clone)]
pub struct AudioCache {
    dir: PathBuf,
}

impl AudioCache {
    /// Cache lives in `<data dir>/tts`.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { dir: root.into().join("tts") }
    }

    pub fn dir(&self) -> &Path { &self.dir }

    pub fn get(&self, parts: &[&str]) -> Option<Vec<u8>> {
        let file = self.file_of(parts);
        let modified = file.metadata().ok()?.modified().ok()?;
        if SystemTime::now().duration_since(modified).unwrap_or(Duration::ZERO) > TTL {
            let _ = std::fs::remove_file(&file);
            return None;
        }
        std::fs::read(&file).ok()
    }

    pub fn put(&self, bytes: &[u8], parts: &[&str]) -> Result<()> {
        if bytes.is_empty() { return Ok(()); }
        std::fs::create_dir_all(&self.dir)?;
        let file = self.file_of(parts);
        let temp = file.with_extension("audio.tmp");
        std::fs::write(&temp, bytes)?;
        if file.is_file() { std::fs::remove_file(&file)?; }
        std::fs::rename(&temp, &file)?;
        self.prune();
        Ok(())
    }

    /// Delete files older than seven days.
    pub fn prune(&self) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else { return; };
        for entry in entries.flatten() {
            let Ok(modified) = entry.metadata().and_then(|m| m.modified()) else { continue; };
            if SystemTime::now().duration_since(modified).unwrap_or(Duration::ZERO) > TTL {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    /// Empty the cache; returns the number of bytes released.
    pub fn clear(&self) -> u64 {
        let Ok(entries) = std::fs::read_dir(&self.dir) else { return 0; };
        let mut freed = 0;
        for entry in entries.flatten() {
            if let Ok(meta) = entry.metadata() {
                if meta.is_file() && std::fs::remove_file(entry.path()).is_ok() {
                    freed += meta.len();
                }
            }
        }
        freed
    }

    fn file_of(&self, parts: &[&str]) -> PathBuf {
        let mut hasher = Sha256::new();
        hasher.update(parts.join("\0"));
        let digest = hasher.finalize();
        let name = digest.iter().map(|b| format!("{b:02x}")).collect::<String>();
        self.dir.join(format!("{name}.audio"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_and_clear() {
        let root = std::env::temp_dir().join(format!("easydict-tts-cache-{}", std::process::id()));
        let cache = AudioCache::new(&root);
        let _ = cache.clear();
        assert!(cache.get(&["v1", "microsoft", "hello"]).is_none());
        cache.put(b"audio-bytes", &["v1", "microsoft", "hello"]).unwrap();
        assert_eq!(cache.get(&["v1", "microsoft", "hello"]).unwrap(), b"audio-bytes");
        assert!(cache.get(&["v1", "microsoft", "world"]).is_none());
        assert!(cache.clear() > 0);
        assert!(cache.get(&["v1", "microsoft", "hello"]).is_none());
        let _ = std::fs::remove_dir_all(&root);
    }
}
