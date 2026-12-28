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

pub struct Db {
    conn: Mutex<Connection>,
}

impl Db {
    pub fn open(path: &Path) -> Result<Self, Error> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| Error::Config(e.to_string()))?;
        }
        let conn = Connection::open(path)?;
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
             );
             CREATE TABLE IF NOT EXISTS history (
                 id INTEGER PRIMARY KEY,
                 term TEXT NOT NULL,
                 created_at INTEGER NOT NULL
             );
             CREATE INDEX IF NOT EXISTS history_time ON history(created_at DESC);
             CREATE TABLE IF NOT EXISTS favorites (
                 id INTEGER PRIMARY KEY,
                 term TEXT NOT NULL UNIQUE,
                 dict_id INTEGER,
                 html TEXT,
                 created_at INTEGER NOT NULL
             );",
        )?;
        Ok(Self { conn: Mutex::new(conn) })
    }

    /// Import a user-selected `.mdx`/`.mdd` file or a whole directory.
    /// Returns the number of newly registered files. No directory is scanned
    /// by default: this is the only entry point for new dictionaries.
    pub fn import(&self, target: &Path) -> Result<usize, Error> {
        let mut files = Vec::new();
        if target.is_dir() { collect(target, &mut files)?; } else { files.push(target.to_path_buf()); }
        let conn = self.conn.lock().map_err(|_| Error::Config("db lock poisoned".into()))?;
        let mut added = 0;
        for path in files {
            let Some(kind) = kind_of(&path) else { continue; };
            let canon = path.canonicalize().unwrap_or(path);
            let text = canon.to_string_lossy().to_string();
            let size = std::fs::metadata(&canon).map(|m| m.len() as i64).unwrap_or(0);
            let title = canon.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let next: i64 = conn.query_row(
                "SELECT COALESCE(MAX(sort_order), -1) + 1 FROM dictionaries", [], |r| r.get(0),
            )?;
            let rows = conn.execute(
                "INSERT OR IGNORE INTO dictionaries(path,title,enabled,sort_order,kind,size_bytes)
                 VALUES(?1,?2,1,?3,?4,?5)",
                params![text, title, next, kind.as_str(), size],
            )?;
            added += rows;
        }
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
    /// Association mirrors dict_core's `Dictionary::open` and Android's
    /// `mddParts`/`baseName`: same directory, same base name (including
    /// `.N.mdd` parts), or a base name derived from the MDX stem.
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
            let companion = match other_kind.as_str() {
                "mdd" => ostem == stem || ostem.starts_with(&format!("{stem}.")),
                "css" | "js" => ostem == stem || ostem.contains(&stem),
                _ => false,
            };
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

    pub fn history_add(&self, term: &str) -> Result<(), Error> {
        if term.trim().is_empty() { return Ok(()); }
        let conn = self.conn.lock().map_err(|_| Error::Config("db lock poisoned".into()))?;
        let now = now_ms();
        // Avoid consecutive duplicates (Android's history behaviour).
        let last: Option<String> = conn
            .query_row("SELECT term FROM history ORDER BY id DESC LIMIT 1", [], |r| r.get(0))
            .ok();
        if last.as_deref() == Some(term) { return Ok(()); }
        conn.execute("INSERT INTO history(term,created_at) VALUES(?1,?2)", params![term, now])?;
        conn.execute("DELETE FROM history WHERE id NOT IN (SELECT id FROM history ORDER BY id DESC LIMIT 500)", [])?;
        Ok(())
    }

    pub fn history_recent(&self, limit: usize) -> Result<Vec<String>, Error> {
        let conn = self.conn.lock().map_err(|_| Error::Config("db lock poisoned".into()))?;
        let mut stmt = conn.prepare("SELECT term FROM history ORDER BY id DESC LIMIT ?1")?;
        let rows = stmt.query_map([limit as i64], |r| r.get(0))?;
        let mut out = Vec::new();
        for row in rows { out.push(row?); }
        Ok(out)
    }

    pub fn favorite_add(&self, term: &str, dict_id: Option<i64>, html: Option<&str>) -> Result<(), Error> {
        let conn = self.conn.lock().map_err(|_| Error::Config("db lock poisoned".into()))?;
        conn.execute(
            "INSERT OR REPLACE INTO favorites(term,dict_id,html,created_at) VALUES(?1,?2,?3,?4)",
            params![term, dict_id, html, now_ms()],
        )?;
        Ok(())
    }

    pub fn favorite_remove(&self, term: &str) -> Result<(), Error> {
        let conn = self.conn.lock().map_err(|_| Error::Config("db lock poisoned".into()))?;
        conn.execute("DELETE FROM favorites WHERE term=?1", params![term])?;
        Ok(())
    }

    pub fn is_favorite(&self, term: &str) -> bool {
        self.conn.lock().ok().and_then(|c| {
            c.query_row("SELECT 1 FROM favorites WHERE term=?1", params![term], |_| Ok(())).ok()
        }).is_some()
    }

    pub fn favorites(&self, limit: usize) -> Result<Vec<String>, Error> {
        let conn = self.conn.lock().map_err(|_| Error::Config("db lock poisoned".into()))?;
        let mut stmt = conn.prepare("SELECT term FROM favorites ORDER BY id DESC LIMIT ?1")?;
        let rows = stmt.query_map([limit as i64], |r| r.get(0))?;
        let mut out = Vec::new();
        for row in rows { out.push(row?); }
        Ok(out)
    }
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
        assert_eq!(db.remove_with_resources(id).unwrap(), 5);
        assert_eq!(db.list().unwrap().len(), 2);
        let _ = std::fs::remove_file(&p);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
