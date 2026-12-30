//! Sudachi V1 system dictionary installation.
//!
//! Mirrors the Android app's `SudachiDicts.kt`: GitHub release / official S3 /
//! ghproxy mirror, `sudachi-dictionary-<version>-<type>.zip`, extract the
//! single `system_*.dic` through a `.part` file and rename, never overwrite
//! an active dictionary in place.
//!
//! Installation root is `<install dir>/sudachi/`, a dedicated folder next to
//! the executable (see `storage::sudachi_dir`).

use std::io::{Read, Write};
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
    /// Compressed download size shown before installation, matching Android.
    pub fn download_mb(self) -> &'static str {
        match self { Self::Small => "40.5", Self::Core => "73.4", Self::Full => "131.1" }
    }
    /// Extracted size shown after installation, matching Android.
    pub fn extracted_mb(self) -> &'static str {
        match self { Self::Small => "110", Self::Core => "193", Self::Full => "350" }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source { Github, Official, Mirror }

impl Source {
    pub fn key(self) -> &'static str {
        match self { Self::Github => "github", Self::Official => "official", Self::Mirror => "mirror" }
    }
    pub fn from_key(s: &str) -> Option<Self> {
        match s { "github" => Some(Self::Github), "official" => Some(Self::Official), "mirror" => Some(Self::Mirror), _ => None }
    }
}

const GITHUB_LATEST: &str = "https://github.com/WorksApplications/SudachiDict/releases/latest";
const GITHUB_DOWNLOAD: &str = "https://github.com/WorksApplications/SudachiDict/releases/download";
const S3_LIST: &str = "https://sudachi.s3.ap-northeast-1.amazonaws.com/?list-type=2&prefix=sudachidict/v1/";
const S3_FILES: &str = "https://sudachi.s3.ap-northeast-1.amazonaws.com/sudachidict/v1";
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

fn version_path(root: &Path, ty: DictType) -> PathBuf {
    root.join(format!("version_{}.txt", ty.key()))
}

/// Installed version recorded at download time, if the dictionary exists.
pub fn installed_version(root: &Path, ty: DictType) -> Option<String> {
    if !dic_path(root, ty).is_file() { return None; }
    std::fs::read_to_string(version_path(root, ty)).ok().map(|s| s.trim().to_string())
}

/// Active dictionary selected in preferences; falls back to the first
/// installed tier when no explicit selection exists (migration for users who
/// installed a dictionary before the preference file existed).
pub fn active(root: &Path, active_key: &str) -> Option<PathBuf> {
    if let Some(ty) = DictType::from_key(active_key.trim()) {
        let path = dic_path(root, ty);
        if path.is_file() { return Some(path); }
    }
    installed(root)
}

/// First installed dictionary, preferring core (the Android default tier).
pub fn installed(root: &Path) -> Option<PathBuf> {
    [DictType::Core, DictType::Small, DictType::Full]
        .iter()
        .map(|t| dic_path(root, *t))
        .find(|p| p.is_file())
}

/// Remote version is newer than the local one; unparsable timestamps fall
/// back to string comparison, matching `SudachiDicts.isNewer`.
pub fn is_newer(remote: &str, local: Option<&str>) -> bool {
    let Some(local) = local.filter(|s| !s.trim().is_empty()) else { return true; };
    match (remote.parse::<u64>(), local.parse::<u64>()) {
        (Ok(r), Ok(l)) => r > l,
        _ => remote > local,
    }
}

/// Delete one installed tier and its version record, matching Android
/// `SudachiDicts.remove`.
pub fn remove(root: &Path, ty: DictType) -> Result<(), Error> {
    let file = dic_path(root, ty);
    if file.is_file() {
        std::fs::remove_file(&file).map_err(|e| Error::Dictionary(e.to_string()))?;
    }
    if let Some(parent) = file.parent() {
        let _ = std::fs::remove_dir(parent);
    }
    let _ = std::fs::remove_file(version_path(root, ty));
    Ok(())
}

/// Latest version string from the selected source, mirroring Android:
/// GitHub / mirror follow `releases/latest` redirect and parse the tag;
/// official source lists the S3 bucket.
pub fn latest_version(source: Source, proxy: Option<&str>) -> Result<String, Error> {
    let attempt = |proxy: Option<&str>| match source {
        Source::Official => latest_from_s3(proxy),
        Source::Github => latest_from_redirect(GITHUB_LATEST, proxy),
        Source::Mirror => latest_from_redirect(&format!("{MIRROR_PREFIX}{GITHUB_LATEST}"), proxy),
    };
    match attempt(proxy) {
        Ok(version) => Ok(version),
        Err(first) => {
            if proxy.is_some_and(|p| !p.trim().is_empty()) {
                tracing::warn!(%first, "Sudachi version lookup via proxy failed, retrying direct");
                attempt(None)
            } else {
                Err(first)
            }
        }
    }
}

fn latest_from_redirect(url: &str, proxy: Option<&str>) -> Result<String, Error> {
    // Android uses a non-redirect-following client and reads `Location`.
    let agent = agent_with(proxy, 0, false)?;
    let resp = agent.get(url).header("User-Agent", "EasyDict").call()
        .map_err(|e| Error::Dictionary(format!("{url}: {e}")))?;
    let location = resp.headers().get("location")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    let re = regex::Regex::new(r"/releases/tag/v?([0-9][0-9A-Za-z._-]*)")
        .map_err(|e| Error::Dictionary(e.to_string()))?;
    re.captures(&location).and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
        .filter(|v| !v.is_empty())
        .ok_or_else(|| Error::Dictionary(format!("HTTP {} ({location})", resp.status())))
}

fn latest_from_s3(proxy: Option<&str>) -> Result<String, Error> {
    let body = http_text(S3_LIST, proxy)?;
    let re = regex::Regex::new(r"sudachi-dictionary-(\d{8})-")
        .map_err(|e| Error::Dictionary(e.to_string()))?;
    let latest = re.captures_iter(&body)
        .filter_map(|c| c.get(1))
        .map(|m| m.as_str().to_string())
        .max_by_key(|v| v.parse::<u64>().unwrap_or(0));
    latest.ok_or_else(|| Error::Dictionary("no dictionary listed on S3".into()))
}

/// Download and install one dictionary without progress callbacks.
pub fn install(root: &Path, ty: DictType, version: &str, source: Source, proxy: Option<&str>)
    -> Result<PathBuf, Error>
{
    install_with_progress(root, ty, version, source, proxy, |_, _| {}, || {})
}

/// Download and install one dictionary. `proxy` is optional (e.g.
/// `http://127.0.0.1:7893`). `on_progress` receives downloaded byte count
/// and total length when known; `on_extracting` fires after download before
/// unzip. Returns the installed `.dic` path.
pub fn install_with_progress<F, E>(
    root: &Path,
    ty: DictType,
    version: &str,
    source: Source,
    proxy: Option<&str>,
    mut on_progress: F,
    on_extracting: E,
) -> Result<PathBuf, Error>
where
    F: FnMut(u64, Option<u64>),
    E: FnOnce(),
{
    let url = download_url(ty, version, source);
    tracing::info!(%url, "downloading Sudachi dictionary");
    std::fs::create_dir_all(root).map_err(|e| Error::Dictionary(e.to_string()))?;
    let temp = root.join(format!(".sudachi-download-{}.zip", ty.key()));

    let result = (|| -> Result<PathBuf, Error> {
        let proxies: Vec<Option<&str>> = match proxy.filter(|p| !p.trim().is_empty()) {
            Some(p) => vec![Some(p), None],
            None => vec![None],
        };
        let mut last_error: Option<Error> = None;
        for p in proxies {
            match download_to_file(&url, p, &temp, &mut on_progress) {
                Ok(()) => {
                    last_error = None;
                    break;
                }
                Err(e) => {
                    tracing::warn!(%e, proxy = ?p, "Sudachi download attempt failed; partial file kept for resume");
                    last_error = Some(e);
                }
            }
        }
        if let Some(e) = last_error { return Err(e); }

        on_extracting();
        extract(root, ty, &temp)
    })();

    let target = result?;
    let _ = std::fs::remove_file(&temp);
    let _ = std::fs::write(version_path(root, ty), version);
    Ok(target)
}

fn download_to_file<F>(
    url: &str,
    proxy: Option<&str>,
    temp: &Path,
    on_progress: &mut F,
) -> Result<(), Error>
where
    F: FnMut(u64, Option<u64>),
{
    let agent = agent_with(proxy, 10, true)?;
    let existing = temp.metadata().map(|m| m.len()).unwrap_or(0);
    let mut req = agent.get(url).header("User-Agent", "EasyDict");
    if existing > 0 {
        req = req.header("Range", &format!("bytes={existing}-"));
    }
    let mut resp = req.call()
        .map_err(|e| Error::Dictionary(format!("{url}: {e}")))?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(Error::Dictionary(format!("HTTP {status}")));
    }
    let append = existing > 0 && status == 206;
    let total = resp.body_mut().content_length().map(|n| if append { existing + n } else { n });
    let mut reader = resp.body_mut().as_reader();
    let file = if append {
        std::fs::OpenOptions::new().append(true).open(temp)
            .map_err(|e| Error::Dictionary(e.to_string()))?
    } else {
        std::fs::File::create(temp).map_err(|e| Error::Dictionary(e.to_string()))?
    };
    let mut file = std::io::BufWriter::new(file);
    let mut buf = [0u8; 64 * 1024];
    let mut done: u64 = if append { existing } else { 0 };
    loop {
        let n = reader.read(&mut buf).map_err(|e| Error::Dictionary(e.to_string()))?;
        if n == 0 { break; }
        file.write_all(&buf[..n]).map_err(|e| Error::Dictionary(e.to_string()))?;
        done += n as u64;
        on_progress(done, total);
    }
    file.flush().map_err(|e| Error::Dictionary(e.to_string()))?;
    Ok(())
}

fn extract(root: &Path, ty: DictType, zip_path: &Path) -> Result<PathBuf, Error> {
    let target = dic_path(root, ty);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|e| Error::Dictionary(e.to_string()))?;
    }
    let file = std::fs::File::open(zip_path).map_err(|e| Error::Dictionary(e.to_string()))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|e| Error::Dictionary(format!("invalid dictionary archive: {e}")))?;
    let partial = target.with_extension("dic.part");
    let mut found = false;
    {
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
    // .part + atomic replace: an existing dictionary stays valid until the swap.
    replace_file(&partial, &target)?;
    Ok(target)
}

fn replace_file(from: &Path, to: &Path) -> Result<(), Error> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
        };
        let from_w: Vec<u16> = from.as_os_str().encode_wide().chain(Some(0)).collect();
        let to_w: Vec<u16> = to.as_os_str().encode_wide().chain(Some(0)).collect();
        let ok = unsafe {
            MoveFileExW(
                from_w.as_ptr(),
                to_w.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if ok == 0 {
            return Err(Error::Dictionary(format!(
                "rename failed: {}",
                std::io::Error::last_os_error()
            )));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        std::fs::rename(from, to).map_err(|e| Error::Dictionary(format!("rename failed: {e}")))
    }
}

fn agent_with(proxy: Option<&str>, max_redirects: u32, redirects_error: bool)
    -> Result<ureq::Agent, Error>
{
    let mut builder = ureq::Agent::config_builder()
        .timeout_connect(Some(std::time::Duration::from_secs(15)))
        .timeout_global(Some(std::time::Duration::from_secs(300)))
        .max_redirects(max_redirects)
        .max_redirects_will_error(redirects_error);
    if let Some(p) = proxy {
        if !p.trim().is_empty() {
            let proxy = ureq::Proxy::new(p).map_err(|e| Error::Dictionary(e.to_string()))?;
            builder = builder.proxy(Some(proxy));
        }
    }
    Ok(builder.build().new_agent())
}

fn agent(proxy: Option<&str>) -> Result<ureq::Agent, Error> {
    agent_with(proxy, 10, true)
}

fn http_text(url: &str, proxy: Option<&str>) -> Result<String, Error> {
    let resp = agent(proxy)?.get(url).header("User-Agent", "EasyDict").call()
        .map_err(|e| Error::Dictionary(format!("{url}: {e}")))?;
    let mut out = String::new();
    resp.into_body().into_reader().read_to_string(&mut out)
        .map_err(|e| Error::Dictionary(e.to_string()))?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_match_android_sources() {
        assert_eq!(
            download_url(DictType::Core, "20261015", Source::Github),
            "https://github.com/WorksApplications/SudachiDict/releases/download/v20261015/sudachi-dictionary-20261015-core.zip"
        );
        assert_eq!(
            download_url(DictType::Small, "20261015", Source::Official),
            "https://sudachi.s3.ap-northeast-1.amazonaws.com/sudachidict/v1/sudachi-dictionary-20261015-small.zip"
        );
        assert!(download_url(DictType::Full, "20261015", Source::Mirror)
            .starts_with("https://ghproxy.net/https://github.com/"));
    }

    #[test]
    fn newer_compares_numeric_versions() {
        assert!(is_newer("20261015", Some("20260101")));
        assert!(!is_newer("20261015", Some("20261015")));
        assert!(is_newer("20261015", None));
        assert!(is_newer("20261015", Some("")));
    }
}