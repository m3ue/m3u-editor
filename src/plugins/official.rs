//! Official plugins and GitHub release installs (`plugins:sync-official`,
//! `stageGithubReleaseReview()` and `PluginUpdateChecker`): the plugins the M3U Editor org
//! publishes, listed so an admin can install them, each installed or updated from its newest
//! GitHub release built for this host's plugin API.
//!
//! A release is `<id>-<tag>.zip` with `plugin.json` at its root, beside `<id>-<tag>.zip.sha256`.
//! Its files are checked against that checksum, unpacked with `safe_zip`, and must pass the
//! manifest's checks under the plugin's own id before they replace anything. A release from a
//! trusted org's repository is trusted on install (`PLUGIN_AUTO_TRUST_OFFICIAL`): the trust
//! rests on where the files were downloaded from, never on the repository a manifest claims.

use std::path::{Path, PathBuf};

use laravel::db::{self, Values, col};
use laravel::http::client;
use laravel::time::ToSpan;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{manager, manifest};
use crate::models::ExtensionPlugin;
use crate::support::safe_zip;

/// `config('plugins.trusted_orgs')`: the GitHub orgs whose releases are trusted on install.
const TRUSTED_ORGS: &[&str] = &["m3ue"];

/// A plugin the M3U Editor org publishes (`config('plugins.official_plugins')`).
pub struct Official {
    pub id: &'static str,
    pub repository: &'static str,
    pub name: &'static str,
    pub description: &'static str,
}

pub const OFFICIAL: &[Official] = &[
    Official {
        id: "tv-logos",
        repository: "m3ue/tv-logos-plugin",
        name: "TV Logos",
        description: "Automatically enriches channel logos from the open-source tv-logo/tv-logos repository via the jsDelivr CDN.",
    },
    Official {
        id: "channels-dvr",
        repository: "m3ue/channels-dvr-plugin",
        name: "Channels DVR",
        description: "Maps Gracenote station IDs from a local Channels DVR install to your playlist channels via the DVR guide stations API.",
    },
    Official {
        id: "youtubearr",
        repository: "m3ue/youtubearr-plugin",
        name: "YouTubearr",
        description: "Monitors YouTube channels for active livestreams and automatically creates or removes custom channels. Zero API quota, uses yt-dlp.",
    },
];

/// `config('plugins.github')`'s archive limits.
const MAX_ARCHIVE_BYTES: usize = 50 * 1024 * 1024;
const MAX_FILE_COUNT: usize = 500;
const MAX_EXTRACTED_BYTES: u64 = 100 * 1024 * 1024;

/// How many of a repository's newest releases the update check looks through.
const RELEASES_SCANNED: usize = 30;

/// `isFromTrustedOrg()`.
pub fn is_from_trusted_org(repository: &str) -> bool {
    repository
        .trim_start_matches('/')
        .split_once('/')
        .is_some_and(|(org, name)| !name.is_empty() && TRUSTED_ORGS.contains(&org))
}

/// The official plugin a record is, by its id.
pub fn official(plugin_id: &str) -> Option<&'static Official> {
    OFFICIAL.iter().find(|official| official.id == plugin_id)
}

/// `plugins:sync-official`: a record for each official plugin the editor doesn't have yet, so
/// it's listed as installable. A plugin already recorded (installed, or found on disk) is left
/// alone.
pub async fn seed() -> laravel::Result<usize> {
    let now = laravel::now();
    let mut seeded = 0;
    for official in OFFICIAL {
        if !is_from_trusted_org(official.repository) {
            continue;
        }
        let exists = ExtensionPlugin::query()
            .filter(ExtensionPlugin::plugin_id.eq(official.id))
            .first()
            .await?
            .is_some();
        if exists {
            continue;
        }
        db::table("extension_plugins")
            .insert(
                Values::new()
                    .set("plugin_id", official.id)
                    .set("name", official.name)
                    .set("description", official.description)
                    .set("source_type", "official")
                    .set("repository", official.repository)
                    .set("path", Option::<String>::None)
                    .set("available", false)
                    .set("enabled", false)
                    .set("installation_status", "uninstalled")
                    .set("trust_state", "pending_review")
                    .set("created_at", now.clone())
                    .set("updated_at", now.clone()),
            )
            .await?;
        seeded += 1;
    }
    Ok(seeded)
}

/// A GitHub release of a plugin, built for this host's plugin API.
#[derive(Clone, Debug)]
pub struct Release {
    pub repository: String,
    pub tag: String,
    /// The tag without its `v`.
    pub version: String,
    pub asset_name: String,
    pub asset_url: String,
    pub sha256: String,
    pub html_url: Option<String>,
    pub prerelease: bool,
}

fn github(url: impl Into<String>) -> client::PendingRequest {
    let request = client::get(url.into())
        .header("Accept", "application/vnd.github.v3+json")
        .user_agent("m3u-editor-plugin-updater")
        .timeout(15.seconds());
    match crate::config::editor().plugin_github_token() {
        Some(token) => request.header("Authorization", format!("Bearer {token}")),
        None => request,
    }
}

/// The `api_version` a release's `plugin.json` declares, read at its tag.
async fn release_api_version(repository: &str, tag: &str) -> Option<String> {
    let response = github(format!(
        "https://raw.githubusercontent.com/{repository}/{tag}/plugin.json"
    ))
    .send()
    .await
    .ok()?;
    if !response.successful() {
        return None;
    }
    let manifest = serde_json::from_slice::<Value>(response.bytes()).ok()?;
    manifest.get("api_version").and_then(Value::as_str).map(str::to_owned)
}

/// A release's checksum: its `.sha256` asset, else the digest GitHub records for the zip.
async fn release_sha256(assets: &[Value], asset: &Value, asset_name: &str) -> Option<String> {
    let valid = |text: &str| {
        let hash = text.split_whitespace().next().unwrap_or_default().to_lowercase();
        (hash.len() == 64 && hash.chars().all(|c| c.is_ascii_hexdigit())).then_some(hash)
    };
    let checksum_name = format!("{asset_name}.sha256");
    if let Some(url) = assets
        .iter()
        .find(|asset| asset.get("name").and_then(Value::as_str) == Some(checksum_name.as_str()))
        .and_then(|asset| asset.get("browser_download_url"))
        .and_then(Value::as_str)
    {
        let response = github(url).send().await.ok()?;
        if response.successful() {
            return valid(&String::from_utf8_lossy(response.bytes()));
        }
    }
    asset
        .get("digest")
        .and_then(Value::as_str)
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .and_then(valid)
}

/// The newest release of `repository` (pre-releases included, drafts not) whose `plugin.json`
/// targets this host's plugin API and that has the plugin's zip, or `None` when there's none.
/// A pre-release counts: a new plugin API's first releases are published as pre-releases so
/// older editors, which only read a repository's latest release, never see them.
pub async fn latest_release(repository: &str, plugin_id: &str) -> laravel::Result<Option<Release>> {
    let response = github(format!("https://api.github.com/repos/{repository}/releases"))
        .query([("per_page", RELEASES_SCANNED)])
        .send()
        .await
        .map_err(|error| laravel::Error::msg(format!("GitHub couldn't be reached: {error}")))?;
    if !response.successful() {
        return Err(laravel::Error::msg(format!(
            "GitHub answered HTTP {} for {repository}'s releases.",
            response.status().as_u16()
        )));
    }
    let releases = serde_json::from_slice::<Vec<Value>>(response.bytes()).unwrap_or_default();
    let download_prefix = format!("https://github.com/{repository}/releases/download/");
    for release in releases {
        if release.get("draft").and_then(Value::as_bool).unwrap_or(false) {
            continue;
        }
        let Some(tag) = release
            .get("tag_name")
            .and_then(Value::as_str)
            .filter(|tag| !tag.is_empty())
        else {
            continue;
        };
        let assets = release
            .get("assets")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let named = format!("{plugin_id}-{tag}.zip");
        let zips: Vec<&Value> = assets
            .iter()
            .filter(|asset| {
                asset
                    .get("name")
                    .and_then(Value::as_str)
                    .is_some_and(|name| name.ends_with(".zip"))
            })
            .collect();
        // The plugin's own zip, else the release's only one
        let asset = zips
            .iter()
            .find(|asset| asset.get("name").and_then(Value::as_str) == Some(named.as_str()))
            .or_else(|| (zips.len() == 1).then(|| &zips[0]));
        let Some(asset) = asset else { continue };
        let asset_name = asset.get("name").and_then(Value::as_str).unwrap_or_default().to_owned();
        let Some(asset_url) = asset
            .get("browser_download_url")
            .and_then(Value::as_str)
            .filter(|url| url.starts_with(&download_prefix))
        else {
            continue;
        };
        let Some(api_version) = release_api_version(repository, tag).await else {
            continue;
        };
        if !manifest::api_compatible(&api_version) {
            continue;
        }
        let Some(sha256) = release_sha256(&assets, asset, &asset_name).await else {
            continue;
        };
        return Ok(Some(Release {
            repository: repository.to_owned(),
            tag: tag.to_owned(),
            version: tag.trim_start_matches(['v', 'V']).to_owned(),
            asset_name,
            asset_url: asset_url.to_owned(),
            sha256,
            html_url: release.get("html_url").and_then(Value::as_str).map(str::to_owned),
            prerelease: release.get("prerelease").and_then(Value::as_bool).unwrap_or(false),
        }));
    }
    Ok(None)
}

/// `PluginUpdateChecker::check()` for one plugin: records the newest compatible release, or
/// clears what an earlier check found once nothing newer is offered.
pub async fn check_for_update(plugin: &ExtensionPlugin) -> laravel::Result<Option<Release>> {
    // An official plugin's releases come from its listed repository, whatever its manifest says
    let Some(repository) = official(&plugin.plugin_id)
        .map(|official| official.repository.to_owned())
        .or_else(|| plugin.repository.clone())
        .filter(|repository| !repository.is_empty())
    else {
        return Ok(None);
    };
    let release = latest_release(&repository, &plugin.plugin_id).await?;
    let now = laravel::now();
    let values = match &release {
        Some(release) => Values::new()
            .set("latest_version", release.version.clone())
            .set("latest_release_url", release.asset_url.clone())
            .set("latest_release_sha256", release.sha256.clone())
            .set(
                "latest_release_metadata",
                json_column(&json!({
                    "tag": release.tag,
                    "html_url": release.html_url,
                    "prerelease": release.prerelease,
                })),
            ),
        None => Values::new()
            .set("latest_version", Option::<String>::None)
            .set("latest_release_url", Option::<String>::None)
            .set("latest_release_sha256", Option::<String>::None)
            .set("latest_release_metadata", Option::<String>::None),
    };
    db::table("extension_plugins")
        .filter(col("id").eq(plugin.id))
        .update(values.set("last_update_check_at", now))
        .await?;
    Ok(release)
}

/// `plugins:check-updates`: every plugin with a repository and the check on. Returns how many
/// have an update, and the repositories that couldn't be checked.
pub async fn check_updates() -> laravel::Result<(usize, Vec<String>)> {
    seed().await?;
    let plugins = ExtensionPlugin::query()
        .filter(col("repository").is_not_null())
        .filter(ExtensionPlugin::update_check_enabled.eq(true))
        .get()
        .await?;
    let (mut updates, mut failed) = (0, Vec::new());
    for plugin in plugins {
        match check_for_update(&plugin).await {
            Ok(_) => {
                if manager::reload(plugin.id).await?.has_update_available() {
                    updates += 1;
                }
            }
            Err(error) => {
                tracing::warn!(plugin = %plugin.plugin_id, %error, "Plugin update check failed");
                failed.push(plugin.repository.clone().unwrap_or_default());
            }
        }
    }
    Ok((updates, failed))
}

fn json_column(value: &Value) -> laravel::db::Raw {
    let encoded = value.to_string();
    db::raw!("{encoded}::json")
}

/// The directory a downloaded plugin is unpacked into: the plugin's own `plugin.json` at the
/// archive's root, or under its one top-level folder.
fn plugin_root(extracted: &Path) -> Option<PathBuf> {
    if extracted.join("plugin.json").is_file() {
        return Some(extracted.to_path_buf());
    }
    let mut folders = std::fs::read_dir(extracted)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir());
    let folder = folders.next()?;
    (folders.next().is_none() && folder.join("plugin.json").is_file()).then_some(folder)
}

/// The plugin's copy from before M3U Editor 1.0 (built for another plugin API), which its
/// release for this API replaces. Never a checkout someone is working in.
fn legacy_copy(destination: &Path, plugin_id: &str) -> bool {
    if destination.join(".git").exists() {
        return false;
    }
    let checked = manifest::check(destination);
    checked.plugin_id.as_deref() == Some(plugin_id) && manager::built_for_another_api(&checked)
}

/// Downloads, checks and unpacks a release into `staging`, returning the plugin's directory.
async fn stage(release: &Release, plugin_id: &str, staging: &Path) -> laravel::Result<PathBuf> {
    let response = github(release.asset_url.clone())
        .timeout(120.seconds())
        .send()
        .await
        .map_err(|error| laravel::Error::msg(format!("Downloading {} failed: {error}", release.asset_name)))?;
    if !response.successful() {
        return Err(laravel::Error::msg(format!(
            "Downloading {} failed (HTTP {}).",
            release.asset_name,
            response.status().as_u16()
        )));
    }
    let bytes = response.bytes();
    if bytes.len() > MAX_ARCHIVE_BYTES {
        return Err(laravel::Error::msg(format!(
            "{} is larger than a plugin may be.",
            release.asset_name
        )));
    }
    if hex::encode(Sha256::digest(bytes)) != release.sha256 {
        return Err(laravel::Error::msg(format!(
            "GitHub release checksum mismatch for [{}].",
            release.asset_name
        )));
    }
    let archive = staging.join("plugin.zip");
    std::fs::write(&archive, bytes)?;
    let extracted = staging.join("extracted");
    std::fs::create_dir_all(&extracted)?;
    let (archive_path, extract_path) = (archive.clone(), extracted.clone());
    laravel::task::spawn_blocking(move || {
        safe_zip::extract(
            &archive_path,
            &extract_path,
            &safe_zip::Limits {
                label: "Plugin archive",
                invalid: "The plugin release is not a valid zip file.",
                max_files: MAX_FILE_COUNT,
                max_bytes: MAX_EXTRACTED_BYTES,
            },
        )
    })
    .await??;
    let root = plugin_root(&extracted)
        .ok_or_else(|| laravel::Error::msg("The plugin release has no plugin.json at its root."))?;
    let checked = manifest::check(&root);
    if checked.plugin_id.as_deref() != Some(plugin_id) {
        return Err(laravel::Error::msg(format!(
            "The release is for plugin [{}], not [{plugin_id}].",
            checked.plugin_id.as_deref().unwrap_or("unknown")
        )));
    }
    if !checked.valid() {
        return Err(laravel::Error::msg(format!(
            "The release doesn't pass validation: {}",
            checked.errors.join(" ")
        )));
    }
    Ok(root)
}

/// Installs or updates `plugin_id` from `release` into the editor's `plugins` directory, then
/// records it. A trusted org's release is trusted (and stays enabled, when the plugin was), as
/// `PLUGIN_AUTO_TRUST_OFFICIAL` allows; any other waits for an admin's trust.
///
/// Only a directory the editor installed, or the plugin's copy from before 1.0, is replaced: a
/// plugin folder placed there by hand (a checkout being worked on) is left alone, and the
/// install refused.
pub async fn install(plugin_id: &str, release: &Release, user_id: i64) -> laravel::Result<ExtensionPlugin> {
    let existing = ExtensionPlugin::query()
        .filter(ExtensionPlugin::plugin_id.eq(plugin_id))
        .first()
        .await?;
    let plugins_root = crate::support::version::base_path().join("plugins");
    let destination = plugins_root.join(plugin_id);
    let installed_here = existing.as_ref().is_some_and(|plugin| {
        plugin.source_type == "official" && plugin.path.as_deref().map(Path::new) == Some(destination.as_path())
    });
    if destination.exists() && !installed_here && !legacy_copy(&destination, plugin_id) {
        return Err(laravel::Error::msg(format!(
            "A plugin folder already exists at {}. Remove it to install the official release.",
            destination.display()
        )));
    }
    let was_enabled = existing.as_ref().is_some_and(|plugin| plugin.enabled);

    std::fs::create_dir_all(&plugins_root)?;
    let staging = plugins_root.join(format!(".staging-{}", laravel::str::random(12)));
    std::fs::create_dir_all(&staging)?;
    let staged = stage(release, plugin_id, &staging).await;
    let root = match staged {
        Ok(root) => root,
        Err(error) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(error);
        }
    };

    // The old files aside until the new ones are in place
    let previous = staging.join("previous");
    if destination.exists() {
        std::fs::rename(&destination, &previous)?;
    }
    if let Err(error) = std::fs::rename(&root, &destination) {
        if previous.exists() {
            let _ = std::fs::rename(&previous, &destination);
        }
        let _ = std::fs::remove_dir_all(&staging);
        return Err(laravel::Error::msg(format!(
            "The plugin couldn't be moved into place: {error}"
        )));
    }
    let _ = std::fs::remove_dir_all(&staging);

    let plugin = manager::register(&destination, "official").await?;
    db::table("extension_plugins")
        .filter(col("id").eq(plugin.id))
        .update(
            Values::new()
                .set("repository", release.repository.clone())
                .set("updated_at", laravel::now()),
        )
        .await?;

    let mut plugin = manager::reload(plugin.id).await?;
    if is_from_trusted_org(&release.repository) && crate::config::editor().plugin_auto_trust_official() {
        plugin = manager::trust(
            &plugin,
            user_id,
            Some(format!(
                "Official plugin installed from {}@{}.",
                release.repository, release.tag
            )),
        )
        .await
        .map_err(laravel::Error::msg)?;
        if was_enabled {
            plugin = manager::set_enabled(&plugin, true).await.map_err(laravel::Error::msg)?;
        }
    }
    if plugin.has_update_available() {
        return Ok(plugin);
    }
    // Installed what the check found: no update to offer
    db::table("extension_plugins")
        .filter(col("id").eq(plugin.id))
        .update(
            Values::new()
                .set("latest_version", Option::<String>::None)
                .set("latest_release_url", Option::<String>::None)
                .set("latest_release_sha256", Option::<String>::None)
                .set("latest_release_metadata", Option::<String>::None),
        )
        .await?;
    manager::reload(plugin.id).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_trusted_orgs_are_trusted() {
        assert!(is_from_trusted_org("m3ue/tv-logos-plugin"));
        assert!(is_from_trusted_org("/m3ue/tv-logos-plugin"));
        assert!(!is_from_trusted_org("m3ue"));
        assert!(!is_from_trusted_org("m3ue/"));
        assert!(!is_from_trusted_org("m3ue-fork/tv-logos-plugin"));
        assert!(!is_from_trusted_org("someone/m3ue"));
    }

    #[test]
    fn a_release_unpacks_at_its_root_or_one_folder() {
        let temp = tempfile::tempdir().unwrap();
        let flat = temp.path().join("flat");
        std::fs::create_dir_all(&flat).unwrap();
        std::fs::write(flat.join("plugin.json"), "{}").unwrap();
        assert_eq!(plugin_root(&flat), Some(flat.clone()));

        let nested = temp.path().join("nested");
        std::fs::create_dir_all(nested.join("tv-logos")).unwrap();
        std::fs::write(nested.join("tv-logos/plugin.json"), "{}").unwrap();
        assert_eq!(plugin_root(&nested), Some(nested.join("tv-logos")));

        std::fs::create_dir_all(nested.join("other")).unwrap();
        assert_eq!(plugin_root(&nested), None);
    }
}
