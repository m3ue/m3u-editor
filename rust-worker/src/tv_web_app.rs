//! `M3uTvWebAppService`: installs and serves the M3U TV web app (the Flutter build behind
//! `/m3u-tv/`) independently of M3U Editor releases.
//!
//! Each M3U TV GitHub release carries `m3u-tv-v<version>-web.zip` and a
//! `m3u-tv-v<version>-web.json` manifest (version, build number, the zip's sha256 and the
//! oldest supported editor version). Installing downloads the zip only from the configured
//! repository's releases, checks its size, sha256 and the editor version, extracts it with the
//! zip guards (`SafeZipExtractor`), and switches over in one step, keeping the previous build
//! for rollback. Builds live under `storage/app/m3u-tv-web`: `releases/<version>+<build>/`,
//! and `state.json` naming the current and previous release directories.

use std::io::Read;
use std::path::{Path, PathBuf};

use laravel::http::client;
use laravel::time::ToSpan;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::support::{json as php, php_cache, php_version, storage};

pub const LATEST_CACHE_KEY: &str = "m3u-tv-web.latest-release";

/// Caps on the downloaded archive and on what it may extract to.
const MAX_ARCHIVE_BYTES: u64 = 100 * 1024 * 1024;
const MAX_EXTRACTED_BYTES: u64 = 300 * 1024 * 1024;
const MAX_FILE_COUNT: usize = 2000;

/// The installed build.
#[derive(Clone, Debug)]
pub struct Installed {
    pub version: String,
    pub build_number: String,
    pub installed_at: String,
    pub path: PathBuf,
    pub has_previous: bool,
}

/// The newest release with a web build.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Release {
    pub version: String,
    pub build_number: String,
    pub min_editor_version: String,
    pub archive_url: String,
    pub archive_sha256: String,
    pub release_url: String,
    pub compatible: bool,
}

/// `rootPath()`: `storage/app/m3u-tv-web`.
pub fn root_path() -> PathBuf {
    storage::local_disk()
        .parent()
        .map_or_else(|| PathBuf::from("storage/app"), Path::to_path_buf)
        .join("m3u-tv-web")
}

fn releases_path() -> PathBuf {
    root_path().join("releases")
}

fn read_state() -> serde_json::Map<String, Value> {
    std::fs::read_to_string(root_path().join("state.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|state| state.as_object().cloned())
        .unwrap_or_default()
}

/// `writeState()`: written beside, then moved over, so a reader never sees half of it.
fn write_state(state: &Value) -> laravel::Result<()> {
    std::fs::create_dir_all(root_path())?;
    let path = root_path().join("state.json");
    let temp = root_path().join(format!("state.json.{}", laravel::str::random(8)));
    std::fs::write(&temp, serde_json::to_string_pretty(state)?)?;
    std::fs::rename(temp, path)?;
    Ok(())
}

/// The release directory a state entry names, when it's still on disk.
fn release_dir(entry: Option<&Value>) -> Option<PathBuf> {
    let directory = entry?.get("directory").filter(|directory| !directory.is_null())?;
    let path = releases_path().join(php::to_string(directory));
    path.is_dir().then_some(path)
}

/// `installed()`.
pub fn installed() -> Option<Installed> {
    let state = read_state();
    let current = state.get("current").filter(|current| current.is_object())?;
    let path = release_dir(Some(current))?;
    let text = |key: &str| current.get(key).map(php::to_string).unwrap_or_default();
    Some(Installed {
        version: text("version"),
        build_number: text("build_number"),
        installed_at: text("installed_at"),
        path,
        has_previous: release_dir(state.get("previous")).is_some(),
    })
}

/// `servingRoot()`: the installed build, else one copied into `public/m3u-tv` by hand.
pub fn serving_root() -> Option<PathBuf> {
    if let Some(installed) = installed()
        && installed.path.join("index.html").is_file()
    {
        return Some(installed.path);
    }
    let manual = crate::support::version::base_path().join("public").join("m3u-tv");
    manual.join("index.html").is_file().then_some(manual)
}

/// `latestRelease()`: cached for 30 minutes (a miss for 10, so an install without internet
/// doesn't wait on GitHub on every page).
pub async fn latest_release(refresh: bool) -> Option<Release> {
    if !refresh {
        match php_cache::get(LATEST_CACHE_KEY).await {
            Some(Value::Bool(false)) => return None,
            Some(cached @ Value::Object(_)) => {
                if let Ok(release) = serde_json::from_value(cached) {
                    return Some(release);
                }
            }
            _ => {}
        }
    }
    let release = fetch_latest_release().await;
    let (value, seconds) = match &release {
        Some(release) => (serde_json::to_value(release).unwrap_or(Value::Bool(false)), 30 * 60),
        None => (Value::Bool(false), 10 * 60),
    };
    php_cache::put(LATEST_CACHE_KEY, &value, seconds).await;
    release
}

/// `updateAvailable()`.
pub async fn update_available() -> bool {
    let Some(latest) = latest_release(false).await.filter(|latest| latest.compatible) else {
        return false;
    };
    installed().is_none_or(|installed| is_newer(&latest, &installed))
}

fn is_newer(latest: &Release, installed: &Installed) -> bool {
    match php_version::version_compare(&latest.version, &installed.version) {
        std::cmp::Ordering::Greater => true,
        std::cmp::Ordering::Equal => {
            crate::support::numbers::int(&latest.build_number) > crate::support::numbers::int(&installed.build_number)
        }
        std::cmp::Ordering::Less => false,
    }
}

/// Only the configured repository's release downloads are fetched.
fn is_release_download_url(url: &str, repository: &str) -> bool {
    url.starts_with(&format!("https://github.com/{repository}/releases/download/"))
}

fn repository() -> String {
    crate::support::version::dev_config("tv_repo").unwrap_or_else(|| "m3ue/m3u-tv".into())
}

/// `fetchLatestRelease()`: the latest GitHub release's web manifest and archive.
async fn fetch_latest_release() -> Option<Release> {
    let repository = repository();
    let response = client::get(format!("https://api.github.com/repos/{repository}/releases/latest"))
        .accept_json()
        .timeout(8.seconds())
        .await
        .ok()?;
    if response.status().as_u16() != 200 {
        return None;
    }
    let body = response.json::<Value>().ok()?;
    let assets: Vec<Value> = body
        .get("assets")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let manifest_pattern = regex::Regex::new(r"^m3u-tv-v(\d+\.\d+\.\d+)-web\.json$").expect("a valid pattern");
    let manifest_asset = assets.iter().find(|asset| {
        asset.is_object() && manifest_pattern.is_match(&asset.get("name").map(php::to_string).unwrap_or_default())
    })?;
    let manifest_url = manifest_asset
        .get("browser_download_url")
        .map(php::to_string)
        .unwrap_or_default();
    if !is_release_download_url(&manifest_url, &repository) {
        return None;
    }
    let manifest = client::get(manifest_url)
        .timeout(8.seconds())
        .await
        .ok()?
        .json::<Value>()
        .ok()?;
    let text = |key: &str| manifest.get(key).map(php::to_string).unwrap_or_default();
    let version = text("version");
    let sha256 = text("archive_sha256");
    let version_ok = regex::Regex::new(r"^\d+\.\d+\.\d+$")
        .expect("a valid pattern")
        .is_match(&version);
    let sha_ok = regex::Regex::new(r"(?i)^[a-f0-9]{64}$")
        .expect("a valid pattern")
        .is_match(&sha256);
    if !manifest.is_object() || !version_ok || !sha_ok {
        return None;
    }
    let archive_name = text("archive");
    let archive_url = assets
        .iter()
        .find(|asset| asset.get("name").and_then(Value::as_str) == Some(archive_name.as_str()))
        .and_then(|asset| asset.get("browser_download_url"))
        .map(php::to_string)
        .unwrap_or_default();
    if archive_name.is_empty() || !is_release_download_url(&archive_url, &repository) {
        return None;
    }
    let min_editor_version = manifest
        .get("min_editor_version")
        .map_or_else(|| "0.0.0".to_owned(), php::to_string);
    let compatible = php_version::version_compare(&crate::support::version::version(), &min_editor_version)
        != std::cmp::Ordering::Less;
    Some(Release {
        version,
        build_number: text("build_number"),
        min_editor_version,
        archive_url,
        archive_sha256: sha256.to_lowercase(),
        release_url: body.get("html_url").map(php::to_string).unwrap_or_default(),
        compatible,
    })
}

/// `installLatest()`: downloads, verifies and switches to the latest compatible build.
pub async fn install_latest() -> laravel::Result<Release> {
    let Some(release) = latest_release(true).await else {
        return Err(laravel::Error::msg("No M3U TV release with a web build was found."));
    };
    if !release.compatible {
        return Err(laravel::Error::msg(format!(
            "M3U TV {} needs M3U Editor {} or newer.",
            release.version, release.min_editor_version
        )));
    }
    let temp = root_path().join("tmp").join(laravel::str::random(12));
    std::fs::create_dir_all(&temp)?;
    let installed = install_into(&release, &temp).await;
    let _ = std::fs::remove_dir_all(&temp);
    installed.map(|()| release)
}

async fn install_into(release: &Release, temp: &Path) -> laravel::Result<()> {
    let archive = temp.join("web.zip");
    download(&release.archive_url, &archive).await?;
    let actual = hex::encode(Sha256::digest(std::fs::read(&archive)?));
    if actual != release.archive_sha256.to_lowercase() {
        return Err(laravel::Error::msg(
            "The downloaded M3U TV web build failed its checksum check.",
        ));
    }
    let extract_path = temp.join("extract");
    std::fs::create_dir_all(&extract_path)?;
    let (archive_copy, extract_copy) = (archive.clone(), extract_path.clone());
    laravel::task::spawn_blocking(move || extract(&archive_copy, &extract_copy)).await??;
    assert_build_matches(&extract_path, release)?;

    let build: String = release.build_number.chars().filter(char::is_ascii_digit).collect();
    let directory = format!(
        "{}+{}",
        release.version,
        if build.is_empty() { "0".to_owned() } else { build }
    );
    let destination = releases_path().join(&directory);
    let _ = std::fs::remove_dir_all(&destination);
    std::fs::create_dir_all(releases_path())?;
    std::fs::rename(&extract_path, &destination)
        .map_err(|_| laravel::Error::msg("Unable to move the M3U TV web build into place."))?;
    switch_to(json!({
        "directory": directory,
        "version": release.version,
        "build_number": release.build_number,
        "installed_at": laravel::now().strftime("%Y-%m-%dT%H:%M:%S%:z").to_string(),
    }))
}

async fn download(url: &str, destination: &Path) -> laravel::Result<()> {
    let response = client::get(url).timeout(300.seconds()).await;
    let response = match response {
        Ok(response) if response.successful() => response,
        Ok(response) => return Err(download_failed(response.status().as_u16())),
        Err(client::Error::Status(response)) => return Err(download_failed(response.status().as_u16())),
        Err(error) => return Err(error.into()),
    };
    if response.bytes().len() as u64 > MAX_ARCHIVE_BYTES {
        return Err(laravel::Error::msg("The M3U TV web build is larger than expected."));
    }
    std::fs::write(destination, response.bytes())?;
    Ok(())
}

fn download_failed(status: u16) -> laravel::Error {
    laravel::Error::msg(format!("Downloading the M3U TV web build failed (HTTP {status})."))
}

/// `SafeZipExtractor::extract()`: every entry under the root (no absolute or `..` paths, no
/// symlinks), within the file count and extracted size budget.
fn extract(archive: &Path, root: &Path) -> laravel::Result<()> {
    let label = "M3U TV web archive";
    let name = archive.file_name().and_then(|name| name.to_str()).unwrap_or("web.zip");
    let mut zip = zip::ZipArchive::new(std::fs::File::open(archive)?)
        .map_err(|_| laravel::Error::msg("The M3U TV web build is not a valid zip file."))?;
    let (mut files, mut bytes) = (0usize, 0u64);
    for index in 0..zip.len() {
        let mut entry = zip
            .by_index(index)
            .map_err(|_| laravel::Error::msg(format!("{label} [{name}] contains an unreadable zip entry.")))?;
        let raw = entry
            .name()
            .map_err(|_| laravel::Error::msg(format!("{label} [{name}] contains an unreadable zip entry.")))?
            .into_owned();
        let path = normalize_entry_path(&raw)
            .map_err(|problem| laravel::Error::msg(format!("{label} [{name}] contains {problem} [{raw}].")))?;
        if entry.unix_mode().is_some_and(|mode| mode & 0o170000 == 0o120000) {
            return Err(laravel::Error::msg(format!(
                "{label} [{name}] contains a symlink entry [{raw}], which is not allowed."
            )));
        }
        let destination = root.join(&path);
        if raw.ends_with('/') {
            std::fs::create_dir_all(&destination)?;
            continue;
        }
        files += 1;
        bytes += entry.size();
        if files > MAX_FILE_COUNT {
            return Err(laravel::Error::msg(format!(
                "{label} [{name}] contains too many files."
            )));
        }
        if bytes > MAX_EXTRACTED_BYTES {
            return Err(laravel::Error::msg(format!(
                "{label} [{name}] exceeds the maximum extracted payload size."
            )));
        }
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut output = std::fs::File::create(&destination)?;
        // Never more than the entry claims, whatever the stream holds
        let size = entry.size();
        std::io::copy(&mut (&mut entry).take(size), &mut output)?;
    }
    Ok(())
}

/// `normalizeEntryPath()`: the entry's path, or what's wrong with it.
fn normalize_entry_path(entry: &str) -> Result<String, &'static str> {
    let mut normalized = entry.trim().replace('\\', "/");
    while normalized.contains("//") {
        normalized = normalized.replace("//", "/");
    }
    while let Some(rest) = normalized.strip_prefix("./") {
        normalized = rest.to_owned();
    }
    let trimmed = normalized.trim_matches('/');
    if trimmed.is_empty() {
        return Err("an empty entry name");
    }
    let drive = trimmed.len() >= 3 && trimmed.as_bytes()[0].is_ascii_alphabetic() && &trimmed[1..3] == ":/";
    if trimmed.contains('\0') || drive || normalized.starts_with('/') {
        return Err("an absolute path entry");
    }
    if trimmed
        .split('/')
        .any(|segment| segment.is_empty() || segment == "." || segment == "..")
    {
        return Err("an unsafe path entry");
    }
    Ok(trimmed.to_owned())
}

/// `assertBuildMatches()`: an `index.html`, and a manifest naming the release's version.
fn assert_build_matches(path: &Path, release: &Release) -> laravel::Result<()> {
    let manifest = std::fs::read_to_string(path.join("m3u-tv-web.json"))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    let version = manifest
        .as_ref()
        .and_then(|manifest| manifest.get("version"))
        .and_then(Value::as_str);
    if !path.join("index.html").is_file() || version != Some(release.version.as_str()) {
        return Err(laravel::Error::msg("The M3U TV web build does not match its release."));
    }
    Ok(())
}

/// `switchTo()`: the new build current, the one it replaces kept as the previous, and every
/// other build removed.
fn switch_to(release: Value) -> laravel::Result<()> {
    let state = read_state();
    let current = state.get("current").filter(|current| current.is_object()).cloned();
    let replaces_another = current
        .as_ref()
        .is_some_and(|current| current.get("directory") != release.get("directory"));
    let previous = if replaces_another {
        current
    } else {
        state.get("previous").cloned()
    };
    write_state(&json!({"current": release, "previous": previous}))?;

    let keep: Vec<String> = [Some(&release), previous.as_ref()]
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.get("directory").and_then(Value::as_str).map(str::to_owned))
        .collect();
    for directory in std::fs::read_dir(releases_path())?.flatten() {
        let name = directory.file_name().to_string_lossy().into_owned();
        if directory.path().is_dir() && !keep.contains(&name) {
            let _ = std::fs::remove_dir_all(directory.path());
        }
    }
    Ok(())
}

/// `rollback()`: back to the previously installed build.
pub fn rollback() -> laravel::Result<()> {
    let state = read_state();
    if release_dir(state.get("previous")).is_none() {
        return Err(laravel::Error::msg(
            "There is no previous M3U TV web build to roll back to.",
        ));
    }
    write_state(&json!({
        "current": state.get("previous"),
        "previous": state.get("current"),
    }))
}

/// `remove()`: every installed build; `/m3u-tv/` stops being served.
pub fn remove() -> laravel::Result<()> {
    match std::fs::remove_dir_all(root_path()) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entry_paths_stay_under_the_root() {
        assert_eq!(
            normalize_entry_path("./assets//main.js"),
            Ok("assets/main.js".to_owned())
        );
        assert_eq!(normalize_entry_path("dir\\file.txt"), Ok("dir/file.txt".to_owned()));
        assert_eq!(normalize_entry_path("/etc/passwd"), Err("an absolute path entry"));
        assert_eq!(normalize_entry_path("C:/x"), Err("an absolute path entry"));
        assert_eq!(normalize_entry_path("a/../../b"), Err("an unsafe path entry"));
        assert_eq!(normalize_entry_path("/"), Err("an empty entry name"));
    }
}
