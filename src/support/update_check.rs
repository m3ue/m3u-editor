//! `app:update-check` (hourly): the latest version published for the build's branch
//! (`VersionServiceProvider::getRemoteVersion(refresh: true)`), and the recent GitHub releases
//! saved for the release logs page (`fetchReleases(15, refresh: true)`).

use std::path::PathBuf;

use laravel::http::client;
use laravel::time::ToSpan;
use serde_json::Value;

use super::{json, php_cache, version};

/// `VersionServiceProvider::$cacheKey`.
const CACHE_KEY: &str = "app.remoteVersion";

const RELEASES_URL: &str = "https://api.github.com/repos/m3ue/m3u-editor/releases";

/// Releases kept per kind (latest, dev, experimental).
pub const PER_BRANCH_LIMIT: usize = 15;

/// Items per page of the releases API.
const PAGE_SIZE: usize = 30;

/// A hard stop: 300 releases at most, however full the kinds are.
const MAX_PAGES: usize = 10;

/// What the check found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateCheck {
    pub installed: String,
    pub remote: String,
    pub releases: usize,
}

impl UpdateCheck {
    /// `updateAvailable()`: the installed version is older than the published one.
    pub fn update_available(&self) -> bool {
        !self.remote.is_empty() && version_compare(&self.installed, &self.remote).is_lt()
    }
}

/// `CompareVersion::handle()`.
pub async fn run() -> UpdateCheck {
    let installed = version::version();
    let remote = remote_version().await;
    let releases = fetch_releases(PER_BRANCH_LIMIT).await.len();
    UpdateCheck {
        installed,
        remote,
        releases,
    }
}

/// `getRemoteVersion(refresh: true)`: the version in the branch's `config/editor.json` on
/// GitHub, cached for five minutes for the editor's pages. Empty when it can't be read.
pub async fn remote_version() -> String {
    let branch = version::branch(&version::base_path()).unwrap_or_else(|| "master".into());
    let url = format!("https://raw.githubusercontent.com/m3ue/m3u-editor/refs/heads/{branch}/config/editor.json");
    let Ok(response) = client::get(url).timeout(10.seconds()).send().await else {
        return String::new();
    };
    if response.status().as_u16() != 200 {
        return String::new();
    }
    let Ok(remote) = serde_json::from_slice::<version::Editor>(response.bytes()) else {
        return String::new();
    };
    let remote = remote.version_for(Some(branch.as_str())).to_owned();
    if remote.is_empty() {
        return String::new();
    }
    php_cache::put(CACHE_KEY, &Value::String(remote.clone()), 5 * 60).await;
    remote
}

/// `getRemoteVersion()`: the cached latest version, fetched when it isn't cached.
pub async fn cached_remote_version() -> String {
    match php_cache::get(CACHE_KEY).await {
        Some(Value::String(remote)) => remote,
        _ => remote_version().await,
    }
}

/// `VersionServiceProvider::$tvCacheKey`.
const TV_CACHE_KEY: &str = "app.tvRemoteVersion";

/// `getRemoteTvVersion()`: the M3U TV app's version, from its `pubspec.yaml` on GitHub, cached
/// for five minutes. Empty when it can't be read.
pub async fn remote_tv_version() -> String {
    if let Some(Value::String(remote)) = php_cache::get(TV_CACHE_KEY).await {
        return remote;
    }
    let repository = version::editor().tv_repo.clone();
    let url = format!("https://raw.githubusercontent.com/{repository}/refs/heads/master/flutter_client/pubspec.yaml");
    let Ok(response) = client::get(url).timeout(10.seconds()).send().await else {
        return String::new();
    };
    if response.status().as_u16() != 200 {
        return String::new();
    }
    let body = String::from_utf8_lossy(response.bytes());
    // `/^version:\s*([0-9]+\.[0-9]+\.[0-9]+)/m`
    let remote = body
        .lines()
        .find_map(|line| line.strip_prefix("version:"))
        .map(|rest| {
            let rest = rest.trim_start();
            let end = rest
                .find(|c: char| !c.is_ascii_digit() && c != '.')
                .unwrap_or(rest.len());
            rest[..end].to_owned()
        })
        .filter(|remote| remote.split('.').filter(|part| !part.is_empty()).count() >= 3);
    let Some(remote) = remote else {
        return String::new();
    };
    php_cache::put(TV_CACHE_KEY, &Value::String(remote.clone()), 5 * 60).await;
    remote
}

/// The m3u-proxy's latest version: `VERSION` in its `src/config.py` on GitHub, cached for five
/// minutes. Empty when it can't be read.
pub async fn remote_proxy_version() -> String {
    const PROXY_CACHE_KEY: &str = "app.proxyRemoteVersion";
    if let Some(Value::String(remote)) = php_cache::get(PROXY_CACHE_KEY).await {
        return remote;
    }
    // The proxy's dev and experimental builds follow the editor's
    let branch = match version::branch(&version::base_path()).as_deref() {
        Some(branch @ ("dev" | "experimental")) => branch.to_owned(),
        _ => "master".to_owned(),
    };
    let url = format!("https://raw.githubusercontent.com/m3ue/m3u-proxy/refs/heads/{branch}/src/config.py");
    let Ok(response) = client::get(url).timeout(10.seconds()).send().await else {
        return String::new();
    };
    if response.status().as_u16() != 200 {
        return String::new();
    }
    let body = String::from_utf8_lossy(response.bytes());
    // `VERSION = "0.5.3"`
    let Some(remote) = body.lines().find_map(|line| {
        let value = line.strip_prefix("VERSION")?.trim_start().strip_prefix('=')?.trim();
        Some(value.trim_matches(|c| c == '"' || c == '\'').to_owned())
    }) else {
        return String::new();
    };
    php_cache::put(PROXY_CACHE_KEY, &Value::String(remote.clone()), 5 * 60).await;
    remote
}

/// `storage_path(VersionServiceProvider::$releasesFile)`.
pub fn releases_path() -> PathBuf {
    let local = super::storage::local_disk();
    local
        .parent()
        .map_or_else(|| local.clone(), PathBuf::from)
        .join("m3u_releases.json")
}

/// The branch a release's tag was published from: `experimental` is the alpha channel
/// (`1.0.0-alpha.4`, or an older `-exp` tag), `dev` the beta channel (`1.0.0-beta.1`, or an
/// older `-dev` tag), and every other tag is a `master` release.
pub fn release_branch(tag: &str) -> &'static str {
    let tag = tag.trim().trim_start_matches(['v', 'V']).to_ascii_lowercase();
    if tag.ends_with("-exp") || tag.contains("-alpha") {
        "experimental"
    } else if tag.ends_with("-dev") || tag.contains("-beta") {
        "dev"
    } else {
        "master"
    }
}

/// `fetchReleases($perBranchLimit, refresh: true)`: pages of releases until each kind has
/// `per_kind` of them, saved to the releases file. Falls back to the saved file when GitHub
/// has none to give.
pub async fn fetch_releases(per_kind: usize) -> Vec<Value> {
    let mut kinds: [Vec<Value>; 3] = Default::default();
    let full = |kinds: &[Vec<Value>; 3]| kinds.iter().all(|kind| kind.len() >= per_kind);
    let mut page = 1;
    while !full(&kinds) && page <= MAX_PAGES {
        let response = client::get(RELEASES_URL)
            .header("Accept", "application/vnd.github.v3+json")
            .user_agent("m3u-editor")
            .timeout(15.seconds())
            .query([("per_page", PAGE_SIZE), ("page", page)])
            .send()
            .await;
        let Ok(response) = response else { break };
        if response.status().as_u16() != 200 {
            break;
        }
        let results = match serde_json::from_slice::<Value>(response.bytes()) {
            Ok(Value::Array(results)) if !results.is_empty() => results,
            _ => break,
        };
        let count = results.len();
        for release in results {
            let tag = release.get("tag_name").and_then(Value::as_str).unwrap_or_default();
            let kind = match release_branch(tag) {
                "dev" => 1,
                "experimental" => 2,
                _ => 0,
            };
            if kinds[kind].len() < per_kind {
                kinds[kind].push(release);
            }
        }
        if count < PAGE_SIZE {
            break;
        }
        page += 1;
    }
    let releases: Vec<Value> = kinds.into_iter().flatten().collect();
    let path = releases_path();
    if !releases.is_empty() {
        if let Some(directory) = path.parent() {
            let _ = std::fs::create_dir_all(directory);
        }
        if let Err(error) = std::fs::write(&path, json::json_encode_ascii(&releases)) {
            tracing::warn!("update check: the releases file couldn't be written: {error}");
        }
        return releases;
    }
    stored_releases()
}

/// `getStoredReleases()`: the saved releases, none when there's no readable file.
pub fn stored_releases() -> Vec<Value> {
    std::fs::read(releases_path())
        .ok()
        .and_then(|contents| serde_json::from_slice::<Value>(&contents).ok())
        .and_then(|value| match value {
            Value::Array(releases) => Some(releases),
            _ => None,
        })
        .unwrap_or_default()
}

/// PHP's `version_compare()` for the editor's versions: numeric parts compared as numbers, a
/// pre-release suffix (`-dev`, `-exp`, `-beta`) sorting before the release it precedes.
pub fn version_compare(left: &str, right: &str) -> std::cmp::Ordering {
    let parts = |version: &str| -> Vec<Part> {
        let version = version.trim().trim_start_matches(['v', 'V']);
        let mut parts = Vec::new();
        for chunk in version.split(['.', '-', '_', '+']).filter(|chunk| !chunk.is_empty()) {
            // `1.2rc1` is `1.2.rc.1`, as PHP splits digits from letters
            let mut rest = chunk;
            while !rest.is_empty() {
                let digits = rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len());
                if digits > 0 {
                    parts.push(Part::Number(rest[..digits].parse().unwrap_or(u64::MAX)));
                    rest = &rest[digits..];
                } else {
                    let letters = rest.find(|c: char| c.is_ascii_digit()).unwrap_or(rest.len());
                    parts.push(Part::Special(special_rank(&rest[..letters])));
                    rest = &rest[letters..];
                }
            }
        }
        parts
    };
    let (left, right) = (parts(left), parts(right));
    for index in 0..left.len().max(right.len()) {
        let ordering = match (left.get(index), right.get(index)) {
            (Some(left), Some(right)) => left.cmp(right),
            // A missing part against a number: the longer version is newer; against a
            // pre-release word: the shorter one (the release) is newer
            (Some(Part::Number(_)), None) => std::cmp::Ordering::Greater,
            (None, Some(Part::Number(_))) => std::cmp::Ordering::Less,
            (Some(Part::Special(rank)), None) => rank.cmp(&RELEASE),
            (None, Some(Part::Special(rank))) => RELEASE.cmp(rank),
            (None, None) => std::cmp::Ordering::Equal,
        };
        if ordering.is_ne() {
            return ordering;
        }
    }
    std::cmp::Ordering::Equal
}

/// Where a version with nothing after it sorts among PHP's special forms (`#` in its table).
const RELEASE: u8 = 5;

#[derive(Debug, PartialEq, Eq)]
enum Part {
    Special(u8),
    Number(u64),
}

impl PartialOrd for Part {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for Part {
    // PHP ranks any number above any special form
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        match (self, other) {
            (Part::Number(left), Part::Number(right)) => left.cmp(right),
            (Part::Special(left), Part::Special(right)) => left.cmp(right),
            (Part::Number(_), Part::Special(_)) => std::cmp::Ordering::Greater,
            (Part::Special(_), Part::Number(_)) => std::cmp::Ordering::Less,
        }
    }
}

/// PHP's special forms: `dev < alpha = a < beta = b < RC = rc < # < pl = p`; any other word
/// ranks below `dev`.
fn special_rank(word: &str) -> u8 {
    match word.to_ascii_lowercase().as_str() {
        "dev" => 1,
        "alpha" | "a" => 2,
        "beta" | "b" => 3,
        "rc" => 4,
        "#" => RELEASE,
        "pl" | "p" => 6,
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use std::cmp::Ordering::{Equal, Greater, Less};

    use super::{release_branch, version_compare};

    #[test]
    fn compares_versions_as_php_does() {
        assert_eq!(version_compare("0.14.5", "0.14.6"), Less);
        assert_eq!(version_compare("0.14.10", "0.14.9"), Greater);
        assert_eq!(version_compare("0.14.5", "0.14.5"), Equal);
        assert_eq!(version_compare("0.14.5-dev", "0.14.5"), Less);
        assert_eq!(version_compare("0.14.6-dev", "0.14.5"), Greater);
        assert_eq!(version_compare("0.14.5-dev", "0.14.6-dev"), Less);
        assert_eq!(version_compare("1.0", "1.0.0"), Less);
        assert_eq!(version_compare("1.0.0-beta", "1.0.0-rc1"), Less);
        assert_eq!(version_compare("1.0.0-exp", "1.0.0-dev"), Less);
        // The channels: alpha, then beta, then the release
        assert_eq!(version_compare("1.0.0-alpha.4", "1.0.0-beta.1"), Less);
        assert_eq!(version_compare("1.0.0-beta.1", "1.0.0"), Less);
        assert_eq!(version_compare("1.0.0-alpha.3", "1.0.0-alpha.4"), Less);
        assert_eq!(version_compare("1.0.0-alpha.3-exp", "1.0.0-alpha.4"), Less);
    }

    #[test]
    fn a_release_belongs_to_the_branch_of_its_channel() {
        for (tag, branch) in [
            ("v1.0.0-alpha.4", "experimental"),
            ("v1.0.0-alpha.3-exp", "experimental"),
            ("0.15.0-exp", "experimental"),
            ("v1.0.0-beta.1", "dev"),
            ("v0.14.10-dev", "dev"),
            ("v1.0.0", "master"),
            ("v0.14.10", "master"),
            ("v1.0.0-rc1", "master"),
        ] {
            assert_eq!(release_branch(tag), branch, "{tag}");
        }
    }
}
