//! Sudachi V1 system dictionary installation.
//!
//! Mirrors the Android app's `SudachiDicts.kt`: GitHub release / official S3 /
//! ghproxy mirror, `sudachi-dictionary-<version>-<type>.zip`, extract the
//! single `system_*.dic` through a `.part` file and rename, never overwrite
//! an active dictionary in place.
//!
//! Installation root is `<install dir>/sudachi/`, a dedicated folder next to
//! the executable (see `storage::sudachi_dir`).

use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

use crate::Error;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DictType { Small, Core, Full }

impl DictType {
    pub fn key(self) -> &'static str {
        match self { Self::Small => "small", Self::Core => "core", Self::Full => "full" }
    }
    pub fn from_key(s: &str) -> Option<Self> {
        match s { "small" => Some(Self::Small), "core" => Some(Self::Core), "full" => Some(Self::Full), _ => None }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source { Github, Official, Mirror }

const GITHUB_DOWNLOAD: &str = "https://github.com/WorksApplications/SudachiDict/releases/download";
const S3_FILES: &str = "https://sudachi.s3.ap-northeast-1.amazonaws.com/sudachidict/v1";
const S3_LIST: &str = "https://sudachi.s3.ap-northeast-1.amazonaws.com/?list-type=2&prefix=sudachidict/v1/";
const MIRROR_PREFIX: &str = "https://ghproxy.net/";

pub fn download_url(ty: DictType, version: &str, source: Source) -> String {
    let file = format!("sudachi-dictionary-{}-{}.zip", version, ty.key());
    match source {
        Source::Github => format!("{GITHUB_DOWNLOAD}/v{version}/{file}"),
        Source::Mirror => format!("{MIRROR_PREFIX}{GITHUB_DOWNLOAD}/v{version}/{file}"),
        Source::Official => format!("{S3_FILES}/{file}"),
    }
}

/// Path of an installed system dictionary.
pub fn dic_path(root: &Path, ty: DictType) -> PathBuf {
    root.join(ty.key()).join(format!("system_{}.dic", ty.key()))
}

/// First installed dictionary, preferring core (the Android default tier).
pub fn installed(root: &Path) -> Option<PathBuf> {
    [DictType::Core, DictType::Small, DictType::Full]
        .iter()
        .map(|t| dic_path(root, *t))
        .find(|p| p.is_file())
}

/// Latest version string from the official S3 listing (numeric YYYYMMDD).
pub fn latest_version(proxy: Option<&str>) -> Result<String, Error> {
    let body = http_text(S3_LIST, proxy)?;
    let mut versions: Vec<u64> = Vec::new();
    // Keys look like sudachidict/v1/sudachi-dictionary-20260101-core.zip
    let mut rest = body.as_str();
    while let Some(pos) = rest.find("sudachi-dictionary-") {
        rest = &rest[pos + "sudachi-dictionary-".len()..];
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if let Ok(v) = digits.parse::<u64>() { versions.push(v); }
    }
    versions.sort_unstable();
    versions.dedup();
    versions.last().map(|v| v.to_string())
        .ok_or_else(|| Error::Dictionary("no dictionary listed on S3".into()))
}

/// Download and install one dictionary. `proxy` is optional (e.g.
/// `http://127.0.0.1:7893`). Returns the installed `.dic` path.
pub fn install(root: &Path, ty: DictType, version: &str, source: Source, proxy: Option<&str>)
    -> Result<PathBuf, Error>
{
    let url = download_url(ty, version, source);
    tracing::info!(%url, "downloading Sudachi dictionary");
    let bytes = http_bytes(&url, proxy)?;
    let target = dic_path(root, ty);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|e| Error::Dictionary(e.to_string()))?;
    }
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes))
        .map_err(|e| Error::Dictionary(format!("invalid dictionary archive: {e}")))?;
    let partial = target.with_extension("dic.part");
    let mut found = false;
    {
        use std::io::Write;
        let mut out = std::io::BufWriter::new(
            std::fs::File::create(&partial).map_err(|e| Error::Dictionary(e.to_string()))?,
        );
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i).map_err(|e| Error::Dictionary(e.to_string()))?;
            let name = entry.name().map_err(|e| Error::Dictionary(e.to_string()))?.to_string();
            let base = name.rsplit('/').next().unwrap_or(&name);
            if !entry.is_dir() && name.ends_with(".dic") && base.starts_with("system_") {
                std::io::copy(&mut entry, &mut out)
                    .map_err(|e| Error::Dictionary(e.to_string()))?;
                found = true;
                break;
            }
        }
        out.flush().map_err(|e| Error::Dictionary(e.to_string()))?;
    }
    if !found || partial.metadata().map(|m| m.len()).unwrap_or(0) < 1024 {
        let _ = std::fs::remove_file(&partial);
        return Err(Error::Dictionary("archive has no system_*.dic".into()));
    }
    // .part + rename: an existing dictionary stays valid until the swap.
    if target.is_file() {
        std::fs::remove_file(&target).map_err(|e| Error::Dictionary(e.to_string()))?;
    }
    std::fs::rename(&partial, &target).map_err(|e| Error::Dictionary(e.to_string()))?;
    let _ = std::fs::write(root.join(format!("version_{}.txt", ty.key())), version);
    Ok(target)
}

fn agent(proxy: Option<&str>) -> Result<ureq::Agent, Error> {
    let mut builder = ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(300)));
    if let Some(p) = proxy {
        if !p.trim().is_empty() {
            let proxy = ureq::Proxy::new(p).map_err(|e| Error::Dictionary(e.to_string()))?;
            builder = builder.proxy(Some(proxy));
        }
    }
    Ok(builder.build().new_agent())
}

fn http_bytes(url: &str, proxy: Option<&str>) -> Result<Vec<u8>, Error> {
    let mut resp = agent(proxy)?.get(url).call()
        .map_err(|e| Error::Dictionary(format!("{url}: {e}")))?;
    let mut out = Vec::new();
    resp.body_mut().as_reader().read_to_end(&mut out)
        .map_err(|e| Error::Dictionary(e.to_string()))?;
    Ok(out)
}

fn http_text(url: &str, proxy: Option<&str>) -> Result<String, Error> {
    Ok(String::from_utf8_lossy(&http_bytes(url, proxy)?).into_owned())
}
