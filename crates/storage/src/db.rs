//! SQLite persistence: imported dictionary files, lookup history, favorites.
//!
//! One `Mutex<Connection>` serialises writes, matching HistoryDb.kt's
//! single-threaded writer. Reads are cheap and also go through the same lock,
//! which avoids SQLite threading surprises on the query thread.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DocKind {
    Mdx,
    Mdd,
    Css,
    Js,
}

impl DocKind {
    pub fn as_str(self) -> &'static str {
        match self { Self::Mdx => "mdx", Self::Mdd => "mdd", Self::Css => "css", Self::Js => "js" }
    }
    fn from_str(s: &str) -> Self {
        match s { "mdd" => Self::Mdd, "css" => Self::Css, "js" => Self::Js, _ => Self::Mdx }
    }
}

#[derive(Debug, Clone)]
pub struct DictDoc {
    pub id: i64,
    pub path: PathBuf,
    pub title: String,
    pub enabled: bool,
    pub sort_order: i64,
    pub kind: DocKind,
    pub size_bytes: i64,
}

#[derive(Debug, Clone)]
pub struct HistoryEntry {
    pub word: String,
    pub time: i64,
    pub count: i64,
}

#[derive(Debug, Clone)]
pub struct FavoriteEntry {
    pub word: String,
    pub time: i64,
    pub count: i64,
}

pub struct Db {
    conn: Mutex<Connection>,
}

impl Db {
    pub fn open(path: &Path) -> Result<Self, Error> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| Error::Config(e.to_string()))?;
        }
        let mut conn = Connection::open(path)?;
        conn.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             CREATE TABLE IF NOT EXISTS dictionaries (
                 id INTEGER PRIMARY KEY,
                 path TEXT NOT NULL UNIQUE,
                 title TEXT NOT NULL DEFAULT '',
                 enabled INTEGER NOT NULL DEFAULT 1,
                 sort_order INTEGER NOT NULL DEFAULT 0,
                 kind TEXT NOT NULL DEFAULT 'mdx',
                 size_bytes INTEGER NOT NULL DEFAULT 0
             );",
        )?;
        migrate_history_and_favorites(&mut conn)?;
        Ok(Self { conn: Mutex::new(conn) })
    }

    /// Import a user-selected `.mdx`/`.mdd` file or a whole directory.
    /// Returns the number of newly registered files. No directory is scanned
    /// by default: this is the only entry point for new dictionaries.
    pub fn import(&self, target: &Path) -> Result<usize, Error> {
        let mut files = Vec::new();
        if target.is_dir() { collect(target, &mut files)?; } else { files.push(target.to_path_buf()); }
        let mut entries = Vec::new();
        for path in files {
            let Some(kind) = kind_of(&path) else { continue; };
            let canon = path.canonicalize().unwrap_or(path);
            let text = canon.to_string_lossy().to_string();
            let size = std::fs::metadata(&canon).map(|m| m.len() as i64).unwrap_or(0);
            let title = canon.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            entries.push((text, title, kind, size));
        }
        let mut conn = self.conn.lock().map_err(|_| Error::Config("db lock poisoned".into()))?;
        let tx = conn.transaction()?;
        let mut next: i64 = tx.query_row(
            "SELECT COALESCE(MAX(sort_order), -1) + 1 FROM dictionaries", [], |r| r.get(0),
        )?;
        let mut added = 0usize;
        {
            let mut stmt = tx.prepare(
                "INSERT OR IGNORE INTO dictionaries(path,title,enabled,sort_order,kind,size_bytes)
                 VALUES(?1,?2,1,?3,?4,?5)",
            )?;
            for (text, title, kind, size) in entries {
                let rows = stmt.execute(params![text, title, next, kind.as_str(), size])?;
                if rows > 0 {
                    added += rows;
                    next += 1;
                }
            }
        }
        tx.commit()?;
        Ok(added)
    }

    pub fn list(&self) -> Result<Vec<DictDoc>, Error> {
        let conn = self.conn.lock().map_err(|_| Error::Config("db lock poisoned".into()))?;
        let mut stmt = conn.prepare(
            "SELECT id,path,title,enabled,sort_order,kind,size_bytes
             FROM dictionaries ORDER BY sort_order, id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(DictDoc {
                id: r.get(0)?,
                path: PathBuf::from(r.get::<_, String>(1)?),
                title: r.get(2)?,
                enabled: r.get::<_, i64>(3)? != 0,
                sort_order: r.get(4)?,
                kind: DocKind::from_str(&r.get::<_, String>(5)?),
                size_bytes: r.get(6)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows { out.push(row?); }
        Ok(out)
    }

    pub fn set_enabled(&self, id: i64, enabled: bool) -> Result<(), Error> {
        let conn = self.conn.lock().map_err(|_| Error::Config("db lock poisoned".into()))?;
        conn.execute("UPDATE dictionaries SET enabled=?2 WHERE id=?1", params![id, enabled as i64])?;
        Ok(())
    }

    pub fn remove(&self, id: i64) -> Result<(), Error> {
        let conn = self.conn.lock().map_err(|_| Error::Config("db lock poisoned".into()))?;
        conn.execute("DELETE FROM dictionaries WHERE id=?1", params![id])?;
        Ok(())
    }

    /// Remove an MDX dictionary together with its companion resource rows.
    /// Association mirrors Android's `mddParts`: same directory and same base
    /// name (including `.N.mdd` parts) of the MDX stem. Standalone `.css` and
    /// `.js` documents are independent entries and stay registered, matching
    /// Android `DictionaryManager.delete`.
    pub fn remove_with_resources(&self, id: i64) -> Result<usize, Error> {
        let conn = self.conn.lock().map_err(|_| Error::Config("db lock poisoned".into()))?;
        let main: Option<(String, String)> = conn
            .query_row("SELECT path,kind FROM dictionaries WHERE id=?1", [id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .ok();
        let Some((main_path, kind)) = main else { return Ok(0); };
        if kind != "mdx" {
            return Ok(conn.execute("DELETE FROM dictionaries WHERE id=?1", [id])?);
        }
        let path = PathBuf::from(&main_path);
        let stem = base_name(&path);
        let dir = path.parent().map(Path::to_path_buf);
        let mut stmt = conn.prepare("SELECT id,path,kind FROM dictionaries")?;
        let others: Vec<(i64, String, String)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
            .filter_map(Result::ok)
            .collect();
        drop(stmt);
        let mut ids = vec![id];
        for (oid, other_path, other_kind) in others {
            if oid == id { continue; }
            let other = PathBuf::from(&other_path);
            if other.parent().map(Path::to_path_buf) != dir { continue; }
            let ostem = base_name(&other);
            let companion = other_kind == "mdd"
                && (ostem == stem || ostem.starts_with(&format!("{stem}.")));
            if companion { ids.push(oid); }
        }
        let mut removed = 0;
        for oid in ids {
            removed += conn.execute("DELETE FROM dictionaries WHERE id=?1", [oid])?;
        }
        Ok(removed)
    }

    /// Reorder after a drag in the dictionary manager.
    pub fn reorder(&self, ids: &[i64]) -> Result<(), Error> {
        let mut conn = self.conn.lock().map_err(|_| Error::Config("db lock poisoned".into()))?;
        let tx = conn.transaction()?;
        for (i, id) in ids.iter().enumerate() {
            tx.execute("UPDATE dictionaries SET sort_order=?2 WHERE id=?1", params![id, i as i64])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Android `HistoryDb.recordHistory`: case-insensitive unique word,
    /// refresh `time`, increment `count`, keep the newest 300 rows.
    pub fn history_record(&self, term: &str) -> Result<(), Error> {
        let term = term.trim();
        if term.is_empty() { return Ok(()); }
        let conn = self.conn.lock().map_err(|_| Error::Config("db lock poisoned".into()))?;
        let now = now_ms();
        conn.execute(
            "INSERT INTO history(word,time,count) VALUES(?1,?2,1)
             ON CONFLICT(word) DO UPDATE SET time=excluded.time, count=history.count+1",
            params![term, now],
        )?;
        conn.execute(
            "DELETE FROM history WHERE word NOT IN
             (SELECT word FROM history ORDER BY time DESC LIMIT 300)",
            [],
        )?;
        Ok(())
    }

    /// Backward-compatible alias used by older callers/tests.
    pub fn history_add(&self, term: &str) -> Result<(), Error> {
        self.history_record(term)
    }

    pub fn history_recent(&self, limit: usize) -> Result<Vec<String>, Error> {
        let conn = self.conn.lock().map_err(|_| Error::Config("db lock poisoned".into()))?;
        let mut stmt = conn.prepare("SELECT word FROM history ORDER BY time DESC LIMIT ?1")?;
        let rows = stmt.query_map([limit as i64], |r| r.get(0))?;
        let mut out = Vec::new();
        for row in rows { out.push(row?); }
        Ok(out)
    }

    pub fn history_entries(&self, limit: usize) -> Result<Vec<HistoryEntry>, Error> {
        let conn = self.conn.lock().map_err(|_| Error::Config("db lock poisoned".into()))?;
        let mut stmt = conn.prepare(
            "SELECT word, time, count FROM history ORDER BY time DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit as i64], |r| {
            Ok(HistoryEntry { word: r.get(0)?, time: r.get(1)?, count: r.get(2)? })
        })?;
        let mut out = Vec::new();
        for row in rows { out.push(row?); }
        Ok(out)
    }

    pub fn history_delete(&self, term: &str) -> Result<(), Error> {
        let conn = self.conn.lock().map_err(|_| Error::Config("db lock poisoned".into()))?;
        conn.execute("DELETE FROM history WHERE word=?1", params![term])?;
        Ok(())
    }

    pub fn history_clear(&self) -> Result<(), Error> {
        let conn = self.conn.lock().map_err(|_| Error::Config("db lock poisoned".into()))?;
        conn.execute("DELETE FROM history", [])?;
        Ok(())
    }

    /// Import-conflict behaviour: existing favorites keep their original time.
    pub fn favorite_add(&self, term: &str, _dict_id: Option<i64>, _html: Option<&str>) -> Result<(), Error> {
        self.favorite_add_at(term, now_ms())
    }

    pub fn favorite_add_at(&self, term: &str, time: i64) -> Result<(), Error> {
        let term = term.trim();
        if term.is_empty() { return Ok(()); }
        let conn = self.conn.lock().map_err(|_| Error::Config("db lock poisoned".into()))?;
        conn.execute(
            "INSERT OR IGNORE INTO favorites(word,time) VALUES(?1,?2)",
            params![term, time],
        )?;
        Ok(())
    }

    /// Android `HistoryDb.toggleFavorite`; returns the new favorite state.
    pub fn favorite_toggle(&self, term: &str) -> Result<bool, Error> {
        let term = term.trim();
        if term.is_empty() { return Ok(false); }
        let conn = self.conn.lock().map_err(|_| Error::Config("db lock poisoned".into()))?;
        let exists: bool = conn
            .query_row("SELECT 1 FROM favorites WHERE word=?1", params![term], |_| Ok(true))
            .ok()
            .unwrap_or(false);
        if exists {
            conn.execute("DELETE FROM favorites WHERE word=?1", params![term])?;
            Ok(false)
        } else {
            conn.execute(
                "INSERT OR IGNORE INTO favorites(word,time) VALUES(?1,?2)",
                params![term, now_ms()],
            )?;
            Ok(true)
        }
    }

    pub fn favorite_remove(&self, term: &str) -> Result<(), Error> {
        let conn = self.conn.lock().map_err(|_| Error::Config("db lock poisoned".into()))?;
        conn.execute("DELETE FROM favorites WHERE word=?1", params![term])?;
        Ok(())
    }

    pub fn favorite_clear(&self) -> Result<(), Error> {
        let conn = self.conn.lock().map_err(|_| Error::Config("db lock poisoned".into()))?;
        conn.execute("DELETE FROM favorites", [])?;
        Ok(())
    }

    pub fn is_favorite(&self, term: &str) -> bool {
        let term = term.trim();
        if term.is_empty() { return false; }
        self.conn.lock().ok().and_then(|c| {
            c.query_row("SELECT 1 FROM favorites WHERE word=?1", params![term], |_| Ok(())).ok()
        }).is_some()
    }

    pub fn favorites(&self, limit: usize) -> Result<Vec<String>, Error> {
        let conn = self.conn.lock().map_err(|_| Error::Config("db lock poisoned".into()))?;
        let mut stmt = conn.prepare("SELECT word FROM favorites ORDER BY time DESC LIMIT ?1")?;
        let rows = stmt.query_map([limit as i64], |r| r.get(0))?;
        let mut out = Vec::new();
        for row in rows { out.push(row?); }
        Ok(out)
    }

    pub fn favorite_entries(&self, limit: usize) -> Result<Vec<FavoriteEntry>, Error> {
        let conn = self.conn.lock().map_err(|_| Error::Config("db lock poisoned".into()))?;
        let mut stmt = conn.prepare(
            "SELECT f.word, f.time, COALESCE(h.count, 0)
             FROM favorites f LEFT JOIN history h ON h.word=f.word
             ORDER BY f.time DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit as i64], |r| {
            Ok(FavoriteEntry { word: r.get(0)?, time: r.get(1)?, count: r.get(2)? })
        })?;
        let mut out = Vec::new();
        for row in rows { out.push(row?); }
        Ok(out)
    }
}

/// Create the Android-aligned tables on a fresh database and migrate the
/// legacy `(id,term,created_at)` history / `(id,term,...,created_at)` favorites
/// tables without losing user data.
fn migrate_history_and_favorites(conn: &mut Connection) -> Result<(), Error> {
    let tx = conn.transaction()?;
    let table_exists = |tx: &rusqlite::Transaction<'_>, name: &str| -> Result<bool, rusqlite::Error> {
        let n: i64 = tx.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
            [name], |r| r.get(0),
        )?;
        Ok(n > 0)
    };
    let has_column = |tx: &rusqlite::Transaction<'_>, table: &str, col: &str| -> Result<bool, rusqlite::Error> {
        let mut stmt = tx.prepare(&format!("PRAGMA table_info({table})"))?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(1))?;
        for row in rows { if row? == col { return Ok(true); } }
        Ok(false)
    };
    let history_new = table_exists(&tx, "history")? && has_column(&tx, "history", "count")?;
    if !history_new {
        if table_exists(&tx, "history")? {
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS history_v2 (
                     word TEXT PRIMARY KEY COLLATE NOCASE,
                     time INTEGER NOT NULL,
                     count INTEGER NOT NULL DEFAULT 1
                 );
                 INSERT OR IGNORE INTO history_v2(word,time,count)
                     SELECT term, created_at, 1 FROM history ORDER BY created_at DESC;
                 DROP TABLE history;",
            )?;
        } else {
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS history_v2 (
                     word TEXT PRIMARY KEY COLLATE NOCASE,
                     time INTEGER NOT NULL,
                     count INTEGER NOT NULL DEFAULT 1
                 );",
            )?;
        }
        tx.execute_batch(
            "ALTER TABLE history_v2 RENAME TO history;
             CREATE INDEX IF NOT EXISTS history_time ON history(time DESC);",
        )?;
    } else if !table_exists(&tx, "history_time")? {
        tx.execute_batch("CREATE INDEX IF NOT EXISTS history_time ON history(time DESC);")?;
    }

    let fav_new = table_exists(&tx, "favorites")? && has_column(&tx, "favorites", "word")?;
    if !fav_new {
        if table_exists(&tx, "favorites")? {
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS favorites_v2 (
                     word TEXT PRIMARY KEY COLLATE NOCASE,
                     time INTEGER NOT NULL
                 );
                 INSERT OR IGNORE INTO favorites_v2(word,time)
                     SELECT term, created_at FROM favorites ORDER BY created_at DESC;
                 DROP TABLE favorites;",
            )?;
        } else {
            tx.execute_batch(
                "CREATE TABLE IF NOT EXISTS favorites_v2 (
                     word TEXT PRIMARY KEY COLLATE NOCASE,
                     time INTEGER NOT NULL
                 );",
            )?;
        }
        tx.execute_batch("ALTER TABLE favorites_v2 RENAME TO favorites;")?;
    }
    tx.commit()?;
    Ok(())
}

fn collect(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), Error> {
    let rd = std::fs::read_dir(dir).map_err(|e| Error::Config(e.to_string()))?;
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() { collect(&p, out)?; }
        else if kind_of(&p).is_some() { out.push(p); }
    }
    Ok(())
}

/// `朗文.1.mdd` -> `朗文`, `新世纪英汉大词典-final.mdx` -> `新世纪英汉大词典-final`.
/// Same mechanism as dict_core::mdict::base_name (Android's MDD_PART regex).
pub fn base_name(p: &Path) -> String {
    let mut s = p.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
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

fn kind_of(p: &Path) -> Option<DocKind> {
    let ext = p.extension()?.to_string_lossy().to_ascii_lowercase();
    match ext.as_str() {
        "mdx" => Some(DocKind::Mdx),
        "mdd" => Some(DocKind::Mdd),
        "css" => Some(DocKind::Css),
        "js" => Some(DocKind::Js),
        _ => None,
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn schema_and_crud() {
        let p = std::env::temp_dir().join(format!("ed-test-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&p);
        let db = Db::open(&p).unwrap();
        assert!(db.list().unwrap().is_empty());
        db.history_add("hello").unwrap();
        db.history_add("hello").unwrap();
        assert_eq!(db.history_recent(10).unwrap(), vec!["hello"]);
        db.favorite_add("hello", None, None).unwrap();
        assert!(db.is_favorite("hello"));
        db.favorite_remove("hello").unwrap();
        assert!(!db.is_favorite("hello"));
        let _ = std::fs::remove_file(&p);
    }

    #[test]
    fn base_name_strips_extensions_and_mdd_parts() {
        assert_eq!(base_name(Path::new("朗文.1.mdd")), "朗文");
        assert_eq!(base_name(Path::new("朗文.mdd")), "朗文");
        assert_eq!(base_name(Path::new("新世纪英汉大词典-final.mdx")), "新世纪英汉大词典-final");
        assert_eq!(base_name(Path::new("dict.style.css")), "dict.style");
    }

    #[test]
    fn import_assigns_contiguous_sort_order_and_skips_duplicates() {
        let dir = std::env::temp_dir().join(format!("ed-import-order-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        for name in ["A.mdx", "B.mdx", "C.mdx"] { std::fs::write(dir.join(name), b"x").unwrap(); }
        let db = Db::open(&dir.join("test.db")).unwrap();
        assert_eq!(db.import(&dir.join("A.mdx")).unwrap(), 1);
        assert_eq!(db.import(&dir.join("B.mdx")).unwrap(), 1);
        assert_eq!(db.import(&dir.join("A.mdx")).unwrap(), 0);
        assert_eq!(db.import(&dir.join("C.mdx")).unwrap(), 1);
        let docs = db.list().unwrap();
        assert_eq!(docs.len(), 3);
        assert_eq!(docs.iter().map(|d| d.sort_order).collect::<Vec<_>>(), vec![0, 1, 2]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn removal_clears_companion_resource_rows_only() {
        let dir = std::env::temp_dir().join(format!("ed-import-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        for name in ["A.mdx", "A.mdd", "A.1.mdd", "A.css", "A.js", "B.mdx", "B.css"] {
            let _ = std::fs::write(dir.join(name), b"x");
        }
        let p = dir.join("test.db");
        let _ = std::fs::remove_file(&p);
        let db = Db::open(&p).unwrap();
        for name in ["A.mdx", "A.mdd", "A.1.mdd", "A.css", "A.js", "B.mdx", "B.css"] {
            db.import(&dir.join(name)).unwrap();
        }
        let id = db.list().unwrap().into_iter().find(|d| d.kind == DocKind::Mdx).unwrap().id;
        assert_eq!(db.remove_with_resources(id).unwrap(), 3);
        // Standalone css/js stay registered, matching Android DictionaryManager.delete.
        assert_eq!(db.list().unwrap().len(), 4);
        let _ = std::fs::remove_file(&p);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
