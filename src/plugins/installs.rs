//! Installing plugins from an uploaded zip or any GitHub repository's releases, and uninstalling
//! them (`PluginInstallReviewResource`, `stageUploadedArchiveReview()`,
//! `stageGithubReleaseReview()` and `uninstall()`).
//!
//! An archive is checked and kept as a review (`plugin_install_reviews`) that shows an admin what
//! the plugin may do. Nothing of it reaches the `plugins` folder until they approve it, which
//! installs and trusts it. Only a folder the editor installed is ever replaced or deleted.

use std::path::{Path, PathBuf};

use laravel::db::{self, Values, col};
use laravel::time::ToSpan;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::manifest::{self, Checked};
use super::{manager, official};
use crate::models::{ExtensionPlugin, PluginInstallReview};
use crate::support::{safe_zip, storage};

/// `config('plugins.github')`'s archive limits.
pub const MAX_ARCHIVE_BYTES: usize = 50 * 1024 * 1024;
const MAX_FILE_COUNT: usize = 500;
const MAX_EXTRACTED_BYTES: u64 = 100 * 1024 * 1024;

/// How long an approval may take, past the time its request has: one that takes longer was cut
/// short.
const APPROVAL_MINUTES: i64 = 10;

/// Where the archives waiting on a review are kept, on the `local` disk.
const ARCHIVES: &str = "plugin-installs";

/// The sources whose plugin folder the editor made itself.
const MANAGED: &[&str] = &["official", "uploaded_archive", "github_release"];

pub fn is_managed(source: &str) -> bool {
    MANAGED.contains(&source)
}

fn message(text: impl Into<String>) -> laravel::Error {
    laravel::Error::msg(text.into())
}

fn json_column(value: &Value) -> db::Raw {
    let encoded = value.to_string();
    db::raw!("{encoded}::json")
}

fn plugins_root() -> PathBuf {
    crate::support::version::base_path().join("plugins")
}

/// A folder inside `plugins` (so its files can be moved into place), deleted when dropped.
struct Staging(PathBuf);

impl Staging {
    fn new() -> std::io::Result<Self> {
        let path = plugins_root().join(format!(".staging-{}", laravel::str::random(12)));
        std::fs::create_dir_all(&path)?;
        Ok(Self(path))
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// An archive's plugin, unpacked and checked.
pub struct Unpacked {
    staging: Staging,
    root: PathBuf,
    pub checked: Checked,
}

/// The directory a plugin's archive is unpacked into: its `plugin.json` at the archive's root, or
/// under its one top-level folder.
fn plugin_root(extracted: &Path) -> Option<PathBuf> {
    if extracted.join("plugin.json").is_file() {
        return Some(extracted.to_path_buf());
    }
    let mut folders = std::fs::read_dir(extracted)
        .ok()?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_dir() && path.file_name().is_none_or(|name| name != "__MACOSX"));
    let folder = folders.next()?;
    (folders.next().is_none() && folder.join("plugin.json").is_file()).then_some(folder)
}

pub fn too_large() -> &'static str {
    "The archive is larger than a plugin may be (50 MB)."
}

/// Unpacks a plugin's zip and checks its manifest, whose problems are in `checked`.
pub async fn unpack(bytes: Vec<u8>) -> laravel::Result<Unpacked> {
    if bytes.len() > MAX_ARCHIVE_BYTES {
        return Err(message(too_large()));
    }
    laravel::task::spawn_blocking(move || {
        let staging = Staging::new()?;
        let archive = staging.0.join("plugin.zip");
        std::fs::write(&archive, bytes)?;
        let extracted = staging.0.join("extracted");
        std::fs::create_dir_all(&extracted)?;
        safe_zip::extract(
            &archive,
            &extracted,
            &safe_zip::Limits {
                label: "Plugin archive",
                invalid: "The plugin archive is not a valid zip file.",
                max_files: MAX_FILE_COUNT,
                max_bytes: MAX_EXTRACTED_BYTES,
            },
        )?;
        let root = plugin_root(&extracted).ok_or_else(|| message("The archive has no plugin.json at its root."))?;
        let checked = manifest::check(&root);
        Ok(Unpacked { staging, root, checked })
    })
    .await?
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

/// Whether the record's files are ones the editor put there, which it may replace or delete.
fn owns_files(plugin: &ExtensionPlugin) -> bool {
    let destination = plugins_root().join(&plugin.plugin_id);
    is_managed(&plugin.source_type)
        && plugin.path.as_deref().map(Path::new) == Some(destination.as_path())
        && !destination.join(".git").exists()
}

/// Why `plugin_id` can't be installed: its folder was put there by hand, or it's loaded from
/// somewhere else.
pub fn blocked(plugin_id: &str, existing: Option<&ExtensionPlugin>) -> Option<String> {
    let destination = plugins_root().join(plugin_id);
    if let Some(path) = existing.and_then(|plugin| plugin.path.as_deref())
        && Path::new(path) != destination
        && Path::new(path).is_dir()
    {
        return Some(format!(
            "This plugin is already loaded from {path}. Remove that folder to install it here."
        ));
    }
    (destination.exists() && !existing.is_some_and(owns_files) && !legacy_copy(&destination, plugin_id)).then(|| {
        format!(
            "A plugin folder already exists at {}. Remove it to install this plugin.",
            destination.display()
        )
    })
}

pub async fn existing(plugin_id: &str) -> laravel::Result<Option<ExtensionPlugin>> {
    ExtensionPlugin::query()
        .filter(ExtensionPlugin::plugin_id.eq(plugin_id))
        .first()
        .await
}

/// Where an installed plugin came from.
pub struct Origin<'a> {
    pub source: &'a str,
    /// The repository its files were downloaded from. An upload keeps its manifest's.
    pub repository: Option<&'a str>,
}

/// Moves an unpacked plugin into the `plugins` folder and records it, trusted with `reason` when
/// there's one.
pub async fn place(
    unpacked: Unpacked,
    origin: &Origin<'_>,
    trust: Option<(i64, String)>,
) -> laravel::Result<ExtensionPlugin> {
    if !unpacked.checked.valid() {
        return Err(message(format!(
            "The plugin doesn't pass validation: {}",
            unpacked.checked.errors.join(" ")
        )));
    }
    let plugin_id = unpacked.checked.plugin_id.clone().unwrap_or_default();
    if let Some(reason) = blocked(&plugin_id, existing(&plugin_id).await?.as_ref()) {
        return Err(message(reason));
    }

    // The old files aside until the new ones are in place
    let destination = plugins_root().join(&plugin_id);
    let previous = unpacked.staging.0.join("previous");
    if destination.exists() {
        std::fs::rename(&destination, &previous)?;
    }
    if let Err(error) = std::fs::rename(&unpacked.root, &destination) {
        if previous.exists() {
            let _ = std::fs::rename(&previous, &destination);
        }
        return Err(message(format!("The plugin couldn't be moved into place: {error}")));
    }
    drop(unpacked);

    let plugin = manager::register(&destination, origin.source).await?;
    let mut values = Values::new()
        .set("source_type", origin.source)
        .set("updated_at", laravel::now());
    if let Some(repository) = origin.repository {
        values = values.set("repository", repository);
    }
    let row = || db::table("extension_plugins").filter(col("id").eq(plugin.id));
    row().update(values).await?;
    let mut plugin = manager::reload(plugin.id).await?;
    if let Some((user_id, reason)) = trust {
        plugin = manager::trust(&plugin, user_id, Some(reason)).await.map_err(message)?;
    }
    if !plugin.has_update_available() {
        row().update(no_update()).await?;
        plugin = manager::reload(plugin.id).await?;
    }
    Ok(plugin)
}

/// Nothing newer to offer.
pub fn no_update() -> Values {
    Values::new()
        .set("latest_version", Option::<String>::None)
        .set("latest_release_url", Option::<String>::None)
        .set("latest_release_sha256", Option::<String>::None)
        .set("latest_release_metadata", Option::<String>::None)
}

/// `owner/repo` from what an admin typed: that, or the repository's GitHub URL.
pub fn parse_repository(input: &str) -> Option<String> {
    let input = input.trim();
    let path = [
        "https://github.com/",
        "http://github.com/",
        "https://www.github.com/",
        "github.com/",
    ]
    .iter()
    .find_map(|prefix| input.strip_prefix(prefix))
    .unwrap_or(input);
    let mut parts = path.trim_matches('/').split('/');
    let (owner, name) = (parts.next()?, parts.next()?);
    let name = name.strip_suffix(".git").unwrap_or(name);
    // Only a URL may go on past the repository (its releases page, say)
    if path == input && parts.next().is_some() {
        return None;
    }
    let valid = |part: &str| {
        !part.is_empty()
            && !part.chars().all(|c| c == '.')
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    (valid(owner) && valid(name)).then(|| format!("{owner}/{name}"))
}

struct Archive {
    bytes: Vec<u8>,
    filename: String,
    source: &'static str,
    origin: Option<String>,
    metadata: Value,
}

/// Keeps an archive for review, in place of an earlier one of the same plugin still waiting.
async fn stage(archive: Archive, plugin_id: Option<&str>, user_id: i64) -> laravel::Result<i64> {
    let sha256 = hex::encode(Sha256::digest(&archive.bytes));
    let checked = unpack(archive.bytes.clone()).await?.checked;
    if let Some(expected) = plugin_id
        && checked.plugin_id.as_deref() != Some(expected)
    {
        return Err(message(format!(
            "The release is for plugin [{}], not [{expected}].",
            checked.plugin_id.as_deref().unwrap_or("unknown")
        )));
    }
    let path = format!("{ARCHIVES}/{}.zip", laravel::str::random(32));
    let disk = laravel::storage::disk("local")?;
    disk.put(&path, archive.bytes).await?;
    let now = laravel::now();
    let saved = db::table("plugin_install_reviews")
        .insert_get_id(
            Values::new()
                .set("plugin_id", checked.plugin_id.clone())
                .set("plugin_name", checked.column("name"))
                .set("plugin_version", checked.column("version"))
                .set("api_version", checked.column("api_version"))
                .set("source_type", archive.source)
                .set("source_origin", archive.origin)
                .set("source_metadata", json_column(&archive.metadata))
                .set("archive_filename", archive.filename)
                .set("archive_path", path.clone())
                .set("archive_sha256", sha256)
                .set("status", "review_ready")
                .set("validation_status", if checked.valid() { "valid" } else { "invalid" })
                .set("validation_errors", json_column(&json!(checked.errors)))
                .set("scan_status", "skipped")
                .set("capabilities", json_column(&checked.list("capabilities")))
                .set("hooks", json_column(&checked.list("hooks")))
                .set("permissions", json_column(&checked.list("permissions")))
                .set("manifest_snapshot", json_column(&checked.data))
                .set("created_by_user_id", user_id)
                .set("created_at", now.clone())
                .set("updated_at", now),
            "id",
        )
        .await;
    let id: i64 = match saved {
        Ok(id) => id,
        Err(error) => {
            let _ = disk.delete(&path).await;
            tracing::error!(%error, "A plugin's review couldn't be saved");
            return Err(message("The plugin couldn't be saved for review."));
        }
    };
    if let Some(plugin_id) = &checked.plugin_id {
        let earlier = PluginInstallReview::query()
            .filter(PluginInstallReview::plugin_id.eq(plugin_id) & PluginInstallReview::status.eq("review_ready"))
            .filter(PluginInstallReview::id.lt(id))
            .get()
            .await?;
        for review in earlier {
            discard(&review, user_id).await?;
        }
    }
    Ok(id)
}

pub async fn stage_upload(bytes: Vec<u8>, filename: &str, user_id: i64) -> laravel::Result<i64> {
    let filename: String = filename.chars().filter(|c| !c.is_control()).take(255).collect();
    stage(
        Archive {
            bytes,
            filename,
            source: "uploaded_archive",
            origin: None,
            metadata: json!({}),
        },
        None,
        user_id,
    )
    .await
}

/// Downloads a repository's newest release for this plugin API for review: any plugin's, or only
/// `plugin_id`'s (an update).
pub async fn stage_release(repository: &str, plugin_id: Option<&str>, user_id: i64) -> laravel::Result<i64> {
    let release = official::latest_release(repository, plugin_id).await?.ok_or_else(|| {
        message(format!(
            "{repository} has no release built for plugin API {}.",
            manifest::API_VERSION
        ))
    })?;
    let bytes = official::download(&release).await?;
    stage(
        Archive {
            bytes,
            filename: release.asset_name.clone(),
            source: "github_release",
            origin: Some(release.repository.clone()),
            metadata: json!({"tag": release.tag, "html_url": release.html_url, "prerelease": release.prerelease}),
        },
        plugin_id,
        user_id,
    )
    .await
}

fn waiting(id: i64) -> db::Condition {
    col("id").eq(id) & col("status").eq("review_ready")
}

/// Puts the reviews whose approval was cut short (the app stopped) back to waiting: their archive
/// is still there, to install again or discard.
pub async fn recover_interrupted() -> laravel::Result<()> {
    db::table("plugin_install_reviews")
        .filter(col("status").eq("approved") & col("updated_at").lt(laravel::now() - APPROVAL_MINUTES.minutes()))
        .update(
            Values::new()
                .set("status", "review_ready")
                .set("updated_at", laravel::now()),
        )
        .await?;
    Ok(())
}

/// Installs a reviewed archive, trusted by the admin who approved it.
pub async fn approve(review: &PluginInstallReview, user_id: i64, enable: bool) -> laravel::Result<ExtensionPlugin> {
    // Taken first, so approving twice installs once
    let taken = db::table("plugin_install_reviews")
        .filter(waiting(review.id))
        .filter(col("validation_status").eq("valid"))
        .update(
            Values::new()
                .set("status", "approved")
                .set("updated_at", laravel::now()),
        )
        .await?;
    if taken == 0 {
        return Err(message("This plugin isn't waiting on a review any more."));
    }
    let installed = install_review(review, user_id, enable).await;
    let now = laravel::now();
    let values = match &installed {
        Ok(plugin) => Values::new()
            .set("status", "installed")
            .set("installed_path", plugin.path.clone())
            .set("extension_plugin_id", plugin.id)
            .set("approved_by_user_id", user_id)
            .set("approved_at", now.clone())
            .set("installed_at", now.clone())
            .set("archive_path", Option::<String>::None),
        Err(_) => Values::new().set("status", "review_ready"),
    };
    db::table("plugin_install_reviews")
        .filter(col("id").eq(review.id))
        .update(values.set("updated_at", now))
        .await?;
    if installed.is_ok() {
        delete_archive(review).await?;
    }
    installed
}

async fn install_review(review: &PluginInstallReview, user_id: i64, enable: bool) -> laravel::Result<ExtensionPlugin> {
    let path = review
        .archive_path
        .as_deref()
        .ok_or_else(|| message("The plugin's archive is gone."))?;
    let bytes = laravel::storage::disk("local")?.get(path).await?.to_vec();
    // The archive the admin reviewed, not one swapped in since
    if Some(hex::encode(Sha256::digest(&bytes))) != review.archive_sha256 {
        return Err(message("The plugin's archive changed since it was reviewed."));
    }
    let unpacked = unpack(bytes).await?;
    let reason = match &review.source_origin {
        Some(repository) => format!("Approved from {repository}@{}.", review.tag().unwrap_or_default()),
        None => format!(
            "Approved from the uploaded {}.",
            review.archive_filename.as_deref().unwrap_or("archive")
        ),
    };
    let plugin = place(
        unpacked,
        &Origin {
            source: &review.source_type,
            repository: review.source_origin.as_deref(),
        },
        Some((user_id, reason)),
    )
    .await?;
    // Off too: installed over an enabled plugin's same files, it's still on
    manager::set_enabled(&plugin, enable).await.map_err(message)
}

async fn delete_archive(review: &PluginInstallReview) -> laravel::Result<()> {
    if let Some(path) = &review.archive_path {
        let disk = laravel::storage::disk("local")?;
        if disk.exists(path).await? {
            disk.delete(path).await?;
        }
    }
    Ok(())
}

/// Turns a review down and deletes its archive.
pub async fn discard(review: &PluginInstallReview, user_id: i64) -> laravel::Result<()> {
    let now = laravel::now();
    let discarded = db::table("plugin_install_reviews")
        .filter(waiting(review.id))
        .update(
            Values::new()
                .set("status", "discarded")
                .set("archive_path", Option::<String>::None)
                .set("rejected_by_user_id", user_id)
                .set("rejected_at", now.clone())
                .set("updated_at", now),
        )
        .await?;
    if discarded > 0 {
        delete_archive(review).await?;
    }
    Ok(())
}

/// Whether the plugin can be uninstalled: the editor installed its files, they're gone, or only
/// its data is left. A folder put there by hand is the admin's to remove.
pub fn can_uninstall(plugin: &ExtensionPlugin) -> bool {
    match &plugin.path {
        Some(path) => owns_files(plugin) || !Path::new(path).exists(),
        None => official::official(&plugin.plugin_id).is_none(),
    }
}

/// `PluginManager::uninstall()`: deletes the plugin's files. Its settings, runs, saved state and
/// `plugin-data` stay for a later install unless `purge`. The channels and guides it added are the
/// user's records, and always stay.
pub async fn uninstall(plugin: &ExtensionPlugin, purge: bool) -> laravel::Result<()> {
    if !can_uninstall(plugin) {
        return Err(message(
            "This plugin's folder was added by hand. Remove the folder to uninstall it.",
        ));
    }
    let row = || db::table("extension_plugins").filter(col("id").eq(plugin.id));
    // Off first, so nothing new starts while its files go
    row().update(Values::new().set("enabled", false)).await?;
    let runs = || db::table("extension_plugin_runs").filter(col("extension_plugin_id").eq(plugin.id));
    if runs().filter(col("status").eq("running")).exists().await? {
        return Err(message(
            "One of the plugin's runs is still going. The plugin is disabled now: cancel the run or wait for it, then try again.",
        ));
    }
    let now = laravel::now();
    if purge
        && db::table("extension_plugin_channel_holds")
            .filter(col("extension_plugin_id").eq(plugin.id))
            .exists()
            .await?
    {
        return Err(message(laravel::lang::get!(
            "This plugin still holds live channels. Release the holds or use Disable Merge on those channels before deleting plugin data."
        )));
    }
    runs()
        .filter(col("status").eq("pending"))
        .update(
            Values::new()
                .set("status", "cancelled")
                .set("summary", "The plugin was uninstalled.")
                .set("cancelled_at", now.clone())
                .set("finished_at", now.clone())
                .set("updated_at", now.clone()),
        )
        .await?;
    if owns_files(plugin) {
        let folder = plugins_root().join(&plugin.plugin_id);
        if folder.exists() {
            std::fs::remove_dir_all(folder)?;
        }
    }

    let listed = official::official(&plugin.plugin_id);
    if purge {
        let data = storage::local_disk().join("plugin-data").join(&plugin.plugin_id);
        if manifest::valid_id(&plugin.plugin_id) && data.is_dir() {
            std::fs::remove_dir_all(data)?;
        }
        // Its runs, state, entries and locks go with it
        row().delete().await?;
        if listed.is_some() {
            official::seed().await?;
        }
        return Ok(());
    }
    if listed.is_some() {
        manager::retire(plugin).await?;
        row()
            .update(no_update().set("trust_reason", Option::<String>::None))
            .await?;
    } else {
        row()
            .update(
                no_update()
                    .set("path", Option::<String>::None)
                    .set("available", false)
                    .set("installation_status", "uninstalled")
                    .set("validation_status", "pending")
                    .set("validation_errors", json_column(&json!([])))
                    .set("trust_state", "pending_review")
                    .set("trust_reason", Option::<String>::None)
                    .set("trusted_hashes", Option::<String>::None)
                    .set("integrity_status", "unknown"),
            )
            .await?;
    }
    row()
        .update(
            Values::new()
                .set("last_cleanup_mode", "preserve")
                .set("uninstalled_at", now.clone())
                .set("updated_at", now),
        )
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_repository_is_its_name_or_its_github_url() {
        for input in [
            "owner/my.plugin",
            " owner/my.plugin ",
            "https://github.com/owner/my.plugin",
            "https://github.com/owner/my.plugin.git",
            "https://github.com/owner/my.plugin/releases/tag/v1",
        ] {
            assert_eq!(parse_repository(input).as_deref(), Some("owner/my.plugin"), "{input}");
        }
        for input in [
            "",
            "owner",
            "owner/",
            "a/b/c",
            "../..",
            "owner/re po",
            "https://gitlab.com/a/b",
        ] {
            assert_eq!(parse_repository(input), None, "{input}");
        }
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
        std::fs::create_dir_all(nested.join("__MACOSX")).unwrap();
        std::fs::write(nested.join("tv-logos/plugin.json"), "{}").unwrap();
        assert_eq!(plugin_root(&nested), Some(nested.join("tv-logos")));

        std::fs::create_dir_all(nested.join("other")).unwrap();
        assert_eq!(plugin_root(&nested), None);
    }
}
