//! `DvrRetentionService::runAll()`: each enabled DVR setting's retention policies (ghost rows
//! purged, keep-last per series, age, then the disk quota with missing-file tracking), with
//! the same queries, file checks and deletes the PHP service makes on the setting's local
//! disk. The editor sends the "recordings missing" notifications.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use laravel::config::filesystems::{DiskConfig, Filesystems};
use laravel::model::update;
use laravel::time::civil::DateTime;
use laravel::time::tz::TimeZone;
use laravel::time::{Span, Timestamp, ZonedDateTime};
use serde::{Deserialize, Serialize};

use crate::models::{DvrRecording, DvrRecordingRule, DvrSetting};
use crate::notifications::Notification;
use crate::support::{app_time, lang};

const COMPLETED: &str = "completed";
const PURGED: &str = "purged";

/// `MISSING_FILE_GRACE_DAYS`.
const MISSING_FILE_GRACE_DAYS: i64 = 7;

/// What the editor queued.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Options {
    /// `config('dvr.storage_disk')`, for settings without a disk of their own.
    pub default_disk: String,
    /// Each local disk the enabled settings use, by name: its root directory.
    pub disks: HashMap<String, PathBuf>,
    /// The moment to run at (RFC 3339), standing in for `now()`. Only the parity harness
    /// sends it.
    #[serde(default)]
    pub now: Option<String>,
}

/// A setting whose files newly went missing, for the editor's notification.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MissingFiles {
    pub setting_id: i64,
    pub count: usize,
}

/// `DvrRetentionService::notifyFilesMissing()`, for each setting whose files newly went missing.
pub async fn notify_files_missing(missing: &[MissingFiles]) -> laravel::Result<()> {
    for files in missing {
        let Some(setting) = DvrSetting::find(files.setting_id).await? else {
            continue;
        };
        let Some(user_id) = crate::notifications::existing_user(Some(setting.user_id)).await? else {
            continue;
        };
        Notification::warning()
            .title(lang::get("DVR recordings missing from storage"))
            .body(lang::trans(
                "Files for :count recordings are missing from DVR storage. If storage is unavailable, the disk quota may be paused until it returns. Recordings removed on purpose leave the library after :days days.",
                &[("count", &files.count), ("days", &MISSING_FILE_GRACE_DAYS)],
            ))
            .send_to(user_id)
            .await?;
    }
    Ok(())
}

/// One library file, as `libraryFiles()` lists it.
struct LibraryFile {
    path: String,
    bytes: i64,
    on_disk: bool,
    missing_since: Option<i64>,
    recording_ids: Vec<i64>,
}

struct Run<'a> {
    options: &'a Options,
    timezone: &'a TimeZone,
    now: ZonedDateTime,
    /// Every setting's disk name, for `fileIsSharedWithOtherRecordings()`.
    setting_disks: HashMap<i64, String>,
    missing: Vec<MissingFiles>,
}

/// `DvrRetentionService::localDisks()`: each local disk the enabled settings use (and the
/// default), by name, with its root. Other disks are skipped with a warning.
pub async fn local_disks() -> laravel::Result<HashMap<String, PathBuf>> {
    let default_disk = super::files::default_disk();
    let mut names: Vec<String> = DvrSetting::query()
        .filter(DvrSetting::enabled.eq(true))
        .pluck(DvrSetting::storage_disk)
        .await?
        .into_iter()
        .map(|disk: String| if disk.is_empty() { default_disk.clone() } else { disk })
        .collect();
    names.push(default_disk);

    let filesystems = laravel::config().section::<Filesystems>().clone();
    let mut disks = HashMap::new();
    for name in names {
        if disks.contains_key(&name) {
            continue;
        }
        match filesystems.disks.get(&name) {
            Some(DiskConfig::Local(disk)) => {
                let root = disk.root.to_string_lossy().trim_end_matches('/').to_string();
                disks.insert(name, PathBuf::from(root));
            }
            _ => tracing::warn!("DVR retention: skipping the recordings on disk [{name}], which isn't a local disk"),
        }
    }
    Ok(disks)
}

/// `OptionalQueueSupervisors::dvrInUse()`: an enabled DVR setting, or any recording.
pub async fn dvr_in_use() -> laravel::Result<bool> {
    Ok(DvrSetting::query()
        .filter(DvrSetting::enabled.eq(true))
        .exists()
        .await?
        || DvrRecording::query().exists().await?)
}

/// `runAll()`: the settings whose files newly went missing.
pub async fn run_all(options: &Options, timezone: &TimeZone) -> laravel::Result<Vec<MissingFiles>> {
    let now = match &options.now {
        Some(now) => now
            .parse::<Timestamp>()
            .map_err(|error| laravel::Error::msg(error.to_string()))?,
        None => app_time::instant(),
    };
    let setting_disks = DvrSetting::query()
        .get()
        .await?
        .into_iter()
        .map(|setting| (setting.id, setting.storage_disk))
        .collect();
    let mut run = Run {
        options,
        timezone,
        now: now.to_zoned_datetime(timezone.clone()),
        setting_disks,
        missing: Vec::new(),
    };

    let settings = DvrSetting::query().filter(DvrSetting::enabled.eq(true)).get().await?;
    for setting in &settings {
        if let Err(error) = run.run_for_setting(setting).await {
            tracing::error!("DVR retention failed for setting {}: {error}", setting.id);
        }
    }

    Ok(run.missing)
}

impl Run<'_> {
    /// `runForSetting()`.
    async fn run_for_setting(&mut self, setting: &DvrSetting) -> laravel::Result<()> {
        self.purge_ghost_rows(setting).await?;
        self.enforce_keep_last(setting).await?;
        if setting.retention_days.unwrap_or(0) > 0 {
            self.enforce_retention_days(setting).await?;
        }
        if setting.global_disk_quota_gb.unwrap_or(0) > 0 {
            self.enforce_disk_quota(setting).await?;
        }
        Ok(())
    }

    /// `purgeGhostRows()`: completed rows with no file.
    async fn purge_ghost_rows(&self, setting: &DvrSetting) -> laravel::Result<()> {
        let deleted = DvrRecording::query()
            .filter(
                DvrRecording::dvr_setting_id.eq(setting.id)
                    & DvrRecording::status.eq(COMPLETED)
                    & DvrRecording::file_path.is_null(),
            )
            .delete()
            .await?;
        if deleted > 0 {
            tracing::info!(
                "DVR retention: purged {deleted} ghost recording row(s) for setting {}",
                setting.id
            );
        }
        Ok(())
    }

    /// `enforceKeepLast()`: per series key the most generous rule wins (an unlimited one
    /// protects everything); rules without a key trim their own recordings.
    async fn enforce_keep_last(&self, setting: &DvrSetting) -> laravel::Result<()> {
        let rules = DvrRecordingRule::query()
            .filter(DvrRecordingRule::dvr_setting_id.eq(setting.id))
            .get()
            .await?;
        if rules.is_empty() {
            return Ok(());
        }

        // Insertion-ordered, as PHP's arrays are
        let mut keep_by_key: Vec<(String, i64)> = Vec::new();
        let mut unlimited_keys: HashSet<String> = HashSet::new();
        let mut rules_without_key = Vec::new();
        for rule in &rules {
            let keep = i64::from(rule.keep_last.unwrap_or(0));
            let key = rule.series_key.as_deref().unwrap_or_default();
            // empty(): "" and "0" too
            if key.is_empty() || key == "0" {
                if keep > 0 {
                    rules_without_key.push(rule);
                }
                continue;
            }
            if keep == 0 {
                unlimited_keys.insert(key.to_string());
            } else if let Some((_, largest)) = keep_by_key.iter_mut().find(|(existing, _)| existing == key) {
                *largest = (*largest).max(keep);
            } else {
                keep_by_key.push((key.to_string(), keep));
            }
        }

        for (series_key, keep) in &keep_by_key {
            if unlimited_keys.contains(series_key) {
                continue;
            }
            let completed = DvrRecording::query()
                .filter(
                    DvrRecording::dvr_setting_id.eq(setting.id)
                        & DvrRecording::series_key.eq(series_key.as_str())
                        & DvrRecording::status.eq(COMPLETED),
                )
                .order_by(DvrRecording::scheduled_start.desc())
                .get()
                .await?;
            self.trim_group(completed, *keep, setting, &format!("series_key={series_key}"))
                .await?;
        }

        for rule in rules_without_key {
            let completed = DvrRecording::query()
                .filter(DvrRecording::dvr_recording_rule_id.eq(rule.id) & DvrRecording::status.eq(COMPLETED))
                .order_by(DvrRecording::scheduled_start.desc())
                .get()
                .await?;
            let keep = i64::from(rule.keep_last.unwrap_or(0));
            self.trim_group(completed, keep, setting, &format!("rule_id={}", rule.id))
                .await?;
        }
        Ok(())
    }

    /// `trimGroup()`: everything past the newest `keep`.
    async fn trim_group(
        &self,
        completed: Vec<DvrRecording>,
        keep: i64,
        setting: &DvrSetting,
        group: &str,
    ) -> laravel::Result<()> {
        let keep = usize::try_from(keep).unwrap_or(0);
        if completed.len() <= keep {
            return Ok(());
        }
        for recording in &completed[keep..] {
            if self.delete_recording_file(recording, setting, &[]).await? {
                tracing::info!(
                    "DVR retention: keepLast deleted recording {} ({}) [group {group}, keep={keep}]",
                    recording.id,
                    recording.title.as_deref().unwrap_or_default()
                );
            }
        }
        Ok(())
    }

    /// `enforceRetentionDays()`.
    async fn enforce_retention_days(&self, setting: &DvrSetting) -> laravel::Result<()> {
        let days = i64::from(setting.retention_days.unwrap_or(0));
        let cutoff = self.now.checked_sub(Span::new().days(days))?.timestamp();
        let old = DvrRecording::query()
            .filter(
                DvrRecording::dvr_setting_id.eq(setting.id)
                    & DvrRecording::status.eq(COMPLETED)
                    & DvrRecording::actual_end.lt(cutoff),
            )
            .get()
            .await?;
        for recording in &old {
            if self.delete_recording_file(recording, setting, &[]).await? {
                tracing::info!(
                    "DVR retention: age-based deleted recording {} ({})",
                    recording.id,
                    recording.title.as_deref().unwrap_or_default()
                );
            }
        }
        Ok(())
    }

    /// `enforceDiskQuota()`: oldest files first until under quota, unless half or more of the
    /// library looks missing (storage probably not mounted).
    async fn enforce_disk_quota(&mut self, setting: &DvrSetting) -> laravel::Result<()> {
        let quota_bytes = i64::from(setting.global_disk_quota_gb.unwrap_or(0)) * 1024 * 1024 * 1024;
        let listed = self.library_files(setting).await?;
        let files = self.reconcile_missing_files(setting, listed).await?;

        let present: Vec<&LibraryFile> = files.iter().filter(|file| file.on_disk).collect();
        let mut used_bytes: i64 = present.iter().map(|file| file.bytes).sum();
        if used_bytes <= quota_bytes {
            return Ok(());
        }

        let missing = files.len() - present.len();
        if missing > 0 && missing * 2 >= files.len() {
            tracing::warn!(
                setting_id = setting.id,
                "DVR retention: {missing} of {} library files are not on disk - storage may be unavailable, skipping quota enforcement",
                files.len()
            );
            return Ok(());
        }

        tracing::info!(
            setting_id = setting.id,
            used_bytes,
            quota_bytes,
            "DVR retention: quota exceeded for setting {}",
            setting.id
        );

        for file in present {
            if used_bytes <= quota_bytes {
                break;
            }
            let recording = DvrRecording::find(file.recording_ids[0]).await?;
            let freed = match &recording {
                Some(recording) => {
                    self.delete_recording_file(recording, setting, &file.recording_ids)
                        .await?
                }
                None => false,
            };
            let ids = file
                .recording_ids
                .iter()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(", ");
            if freed {
                tracing::info!("DVR retention: quota-based deleted {} (recordings {ids})", file.path);
            } else {
                tracing::warn!("DVR retention: could not free {} - file deletion failed", file.path);
            }
            // Freed or stuck, this run can't reclaim the file's space any more
            used_bytes -= file.bytes;
        }
        Ok(())
    }

    /// `reconcileMissingFiles()`: rows marked when their file first goes missing (and the
    /// owner told), cleared when it returns, purged once missing past the grace period while
    /// other files prove the storage is there. The files still in the library.
    async fn reconcile_missing_files(
        &mut self,
        setting: &DvrSetting,
        files: Vec<LibraryFile>,
    ) -> laravel::Result<Vec<LibraryFile>> {
        let any_present = files.iter().any(|file| file.on_disk);
        let grace_cutoff = self
            .now
            .checked_sub(Span::new().days(MISSING_FILE_GRACE_DAYS))?
            .timestamp()
            .as_second();
        let mut library = Vec::new();
        let mut newly_missing: Vec<i64> = Vec::new();
        let mut returned: Vec<i64> = Vec::new();
        let mut gone: Vec<i64> = Vec::new();

        for file in files {
            if file.on_disk {
                if file.missing_since.is_some() {
                    returned.extend(&file.recording_ids);
                }
            } else if let Some(since) = file.missing_since {
                if any_present && since <= grace_cutoff {
                    gone.extend(&file.recording_ids);
                    continue;
                }
            } else {
                newly_missing.extend(&file.recording_ids);
            }
            library.push(file);
        }

        let stamp = app_time::wall_clock(self.now.timestamp(), self.timezone);
        if !returned.is_empty() {
            update!(DvrRecording::query().filter(DvrRecording::id.is_in(returned)) {
                file_missing_since: None,
                updated_at: Some(app_time::to_second(stamp)),
            })
            .await?;
        }
        if !newly_missing.is_empty() {
            let count = newly_missing.len();
            update!(DvrRecording::query().filter(DvrRecording::id.is_in(newly_missing)) {
                file_missing_since: Some(utc_wall_clock(self.now.timestamp())),
                updated_at: Some(app_time::to_second(stamp)),
            })
            .await?;
            self.missing.push(MissingFiles {
                setting_id: setting.id,
                count,
            });
        }
        if !gone.is_empty() {
            let count = gone.len();
            self.purge_recordings(&gone).await?;
            tracing::warn!(
                recording_ids = ?gone,
                "DVR retention: purged {count} recording(s) whose files stayed missing for {MISSING_FILE_GRACE_DAYS} days [setting {}]",
                setting.id
            );
        }

        Ok(library)
    }

    /// `libraryFiles()`: each file once (its rows grouped), oldest content first, with its
    /// size on disk (else the largest size a row recorded).
    async fn library_files(&self, setting: &DvrSetting) -> laravel::Result<Vec<LibraryFile>> {
        let root = self.root(&setting.storage_disk)?;
        let recordings = DvrRecording::query()
            .filter(
                DvrRecording::dvr_setting_id.eq(setting.id)
                    & DvrRecording::status.eq(COMPLETED)
                    & DvrRecording::file_path.is_not_null(),
            )
            .order_by(DvrRecording::id.asc())
            .get()
            .await?;

        struct Grouped {
            path: String,
            recorded: i64,
            newest_end: i64,
            missing_since: Option<i64>,
            recording_ids: Vec<i64>,
        }
        let mut grouped: Vec<Grouped> = Vec::new();
        let mut index: HashMap<String, usize> = HashMap::new();
        for recording in recordings {
            let path = recording.file_path.clone().unwrap_or_default();
            let at = *index.entry(path.clone()).or_insert_with(|| {
                grouped.push(Grouped {
                    path,
                    recorded: 0,
                    newest_end: 0,
                    missing_since: None,
                    recording_ids: Vec::new(),
                });
                grouped.len() - 1
            });
            let file = &mut grouped[at];
            file.recorded = file.recorded.max(recording.file_size_bytes.unwrap_or(0));
            // A recording with no end time has an unknown age: don't evict it first
            let end = recording.actual_end.map_or(i64::MAX, |end| end.as_second());
            file.newest_end = file.newest_end.max(end);
            if let Some(since) = recording.file_missing_since {
                let since = self.read_missing_since(since)?;
                file.missing_since = Some(file.missing_since.unwrap_or(i64::MAX).min(since));
            }
            file.recording_ids.push(recording.id);
        }
        // usort() is stable
        grouped.sort_by_key(|file| file.newest_end);

        grouped
            .into_iter()
            .map(|file| {
                let full = disk_path(&root, &file.path)?;
                let on_disk = full.exists();
                let mut bytes = file.recorded;
                if on_disk
                    && let Ok(metadata) = std::fs::metadata(&full)
                    && metadata.is_file()
                {
                    bytes = metadata.len() as i64;
                }
                Ok(LibraryFile {
                    path: file.path,
                    bytes,
                    on_disk,
                    missing_since: file.missing_since,
                    recording_ids: file.recording_ids,
                })
            })
            .collect()
    }

    /// `deleteRecordingFile()`: the file deleted (unless another recording still uses it),
    /// then the rows marked purged. False when the file couldn't be deleted.
    async fn delete_recording_file(
        &self,
        recording: &DvrRecording,
        setting: &DvrSetting,
        recording_ids: &[i64],
    ) -> laravel::Result<bool> {
        let file_path = recording.file_path.as_deref().unwrap_or_default();
        if file_path.is_empty() || file_path == "0" {
            return Ok(true);
        }

        let outcome: laravel::Result<bool> = async {
            let root = self.root(&setting.storage_disk)?;
            if self.file_is_shared(recording, recording_ids).await? {
                tracing::info!(
                    recording_id = recording.id,
                    "DVR retention: keeping {file_path}, another recording still uses it"
                );
            } else {
                let full = disk_path(&root, file_path)?;
                if full.exists() {
                    let _ = std::fs::remove_file(&full);
                    // A failed delete only returns false on the editor's disk ('throw' => false)
                    if full.exists() {
                        tracing::warn!(
                            "DVR retention: could not delete {file_path}; keeping recording {}",
                            recording.id
                        );
                        return Ok(false);
                    }
                }
            }
            let ids = if recording_ids.is_empty() {
                vec![recording.id]
            } else {
                recording_ids.to_vec()
            };
            self.purge_recordings(&ids).await?;
            Ok(true)
        }
        .await;

        Ok(outcome.unwrap_or_else(|error| {
            tracing::warn!("DVR retention: failed to delete file {file_path}: {error}");
            false
        }))
    }

    /// `DvrRecording::fileIsSharedWithOtherRecordings()`: another live recording on the same
    /// disk points at the file.
    async fn file_is_shared(&self, recording: &DvrRecording, except: &[i64]) -> laravel::Result<bool> {
        let Some(file_path) = recording
            .file_path
            .as_deref()
            .filter(|path| !path.is_empty() && *path != "0")
        else {
            return Ok(false);
        };
        let mut excluded = vec![recording.id];
        excluded.extend_from_slice(except);
        let others = DvrRecording::query()
            .filter(
                DvrRecording::file_path.eq(file_path)
                    & DvrRecording::id.is_not_in(excluded)
                    & DvrRecording::status.is_not_in(["failed", "cancelled"]),
            )
            .get()
            .await?;
        let disk = self.resolve_disk(recording.dvr_setting_id);
        Ok(others
            .iter()
            .any(|other| self.resolve_disk(other.dvr_setting_id) == disk))
    }

    /// `resolveStorageDisk()`.
    fn resolve_disk(&self, setting_id: i64) -> &str {
        self.setting_disks
            .get(&setting_id)
            .map(String::as_str)
            .filter(|disk| !disk.is_empty() && *disk != "0")
            .unwrap_or(&self.options.default_disk)
    }

    /// `purgeRecordings()`: kept as dedup sentinels.
    async fn purge_recordings(&self, ids: &[i64]) -> laravel::Result<()> {
        let stamp = app_time::wall_clock(self.now.timestamp(), self.timezone);
        update!(DvrRecording::query().filter(DvrRecording::id.is_in(ids.iter().copied())) {
            status: PURGED.to_string(),
            file_path: None,
            file_missing_since: None,
            updated_at: Some(app_time::to_second(stamp)),
        })
        .await?;
        Ok(())
    }

    /// A setting's disk root (`$setting->storage_disk ?: config('dvr.storage_disk')`).
    fn root(&self, storage_disk: &str) -> laravel::Result<PathBuf> {
        let disk = if storage_disk.is_empty() || storage_disk == "0" {
            self.options.default_disk.as_str()
        } else {
            storage_disk
        };
        self.options
            .disks
            .get(disk)
            .cloned()
            .ok_or_else(|| laravel::Error::msg(format!("Disk [{disk}] is not a local disk the worker was given.")))
    }

    /// `file_missing_since` as the `UtcDateTime` cast reads it: `Carbon::parse()` of the
    /// stored wall-clock (written in UTC) in the app's timezone.
    fn read_missing_since(&self, since: DateTime) -> laravel::Result<i64> {
        Ok(since.to_zoned_datetime(self.timezone.clone())?.timestamp().as_second())
    }
}

/// `UtcDateTime::forQuery(now())` into a plain `timestamp` column: the UTC wall-clock time.
fn utc_wall_clock(at: Timestamp) -> DateTime {
    let wall = at.to_zoned_datetime(TimeZone::UTC).datetime();
    wall.with().subsec_nanosecond(0).build().unwrap_or(wall)
}

/// A path on a local Flysystem disk: rooted, with `.` and `..` resolved, and a path that
/// climbs out of the root refused as Flysystem refuses it.
fn disk_path(root: &Path, path: &str) -> laravel::Result<PathBuf> {
    let mut parts: Vec<String> = Vec::new();
    for component in Path::new(&path.replace('\\', "/")).components() {
        match component {
            Component::Normal(part) => parts.push(part.to_string_lossy().into_owned()),
            Component::ParentDir if parts.pop().is_none() => {
                return Err(laravel::Error::msg(format!("Path traversal detected: {path}")));
            }
            _ => {}
        }
    }
    Ok(parts.iter().fold(root.to_path_buf(), |full, part| full.join(part)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_paths_inside_the_disk() {
        let root = Path::new("/dvr");
        assert_eq!(disk_path(root, "Shows/a.ts").unwrap(), Path::new("/dvr/Shows/a.ts"));
        assert_eq!(
            disk_path(root, "/Shows/./x/../a.ts").unwrap(),
            Path::new("/dvr/Shows/a.ts")
        );
        assert!(disk_path(root, "../etc/passwd").is_err());
    }
}
