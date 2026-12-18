//! `PostProcessDvrRecording` and `DvrPostProcessorService::run()`: what happens once a
//! recording's broadcast ends (and `DvrRecorderService::stop()`, which ends it).
//!
//! - Step 0 (fatal): the HLS manifest and segments downloaded from the proxy, when it has them.
//! - Step 1 (fatal): the segments joined into one file in the setting's format.
//! - Step 1b (non-fatal): comskip's commercial markers, when the recording runs it.
//! - Step 2 (non-fatal): the file's place, size and duration saved.
//! - Step 3: metadata enrichment queued, else the library integration (and NFOs).
//! - Step 4: the capture cleaned up locally and on the proxy, and the recording completed.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::LazyLock;

use laravel::db::{Values, col};
use laravel::storage;
use laravel::time::tz::TimeZone;

use super::comskip;
use super::hls::{self, ManifestPolling};
use super::recording::{Recording, Setting};
use crate::jobs::GenerateDvrNfo;
use crate::notifications::{Notification, existing_user};
use crate::support::lock::RedisLock;
use crate::support::pcre::Pattern;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, numbers, strings};

/// The job's timeout in seconds: long enough for a large ffmpeg join.
const TIMEOUT_SECONDS: u64 = 3600;

/// The recording's post-processing lock, or `None` while another run holds it. It outlives
/// the job's timeout by 5 minutes, so a worker that dies doesn't hold it for good.
pub async fn lock(recording_id: i64) -> laravel::Result<Option<RedisLock>> {
    RedisLock::acquire(format!("dvr-post-process:{recording_id}"), TIMEOUT_SECONDS + 300).await
}

/// What became of a queued post-processing run.
#[derive(Debug, PartialEq, Eq)]
pub enum Handled {
    /// The recording no longer exists: the job fails for good.
    Missing,
    /// Post-processed, skipped or failed (a failed recording is marked so, not retried).
    Done,
}

/// `PostProcessDvrRecording::handle()`: a cancelled recording is skipped (its one-shot rule
/// spent); anything else is post-processed.
pub async fn handle(recording_id: i64, polling: ManifestPolling) -> laravel::Result<Handled> {
    let Some(recording) = Recording::find(recording_id).await? else {
        tracing::warn!("PostProcessDvrRecording: recording {recording_id} not found");
        return Ok(Handled::Missing);
    };

    if recording.status == "cancelled" {
        delete_once_rule(&recording).await?;
        tracing::info!(
            recording_id,
            "PostProcessDvrRecording: recording {recording_id} is Cancelled - skipping post-processing"
        );
        return Ok(Handled::Done);
    }

    let timezone = GeneralSettings::load().await?.timezone();
    run(recording, polling, &timezone).await?;
    Ok(Handled::Done)
}

/// `DvrPostProcessorService::run()`: the full pipeline for a recording in post-processing.
pub async fn run(mut recording: Recording, polling: ManifestPolling, timezone: &TimeZone) -> laravel::Result<()> {
    tracing::info!(
        recording_id = recording.id,
        title = %recording.title,
        status = %recording.status,
        "DVR post-processing started for recording {}",
        recording.id
    );
    if recording.status != "post_processing" {
        tracing::warn!(
            recording_id = recording.id,
            status = %recording.status,
            "DVR post-processor: recording {} not in POST_PROCESSING state - skipping",
            recording.id
        );
        return Ok(());
    }

    let Some(setting) = Setting::find(recording.dvr_setting_id).await? else {
        return mark_failed(
            &recording,
            None,
            "DvrSetting not found during post-processing",
            timezone,
        )
        .await;
    };
    let disk = setting.disk();
    let live_path = format!("live/{}", recording.uuid);

    // Step 0: the proxy keeps the capture in its own container, so it's fetched over HTTP. A
    // recording without a broadcast id looks for one already on the disk.
    let network_id = recording.proxy_network_id.clone().filter(|id| !strings::falsy(id));
    let mut manifest = if network_id.is_some() {
        recording
            .set_step(Some("Downloading HLS segments from proxy"), timezone)
            .await?;
        match hls::download(&recording, &full_path(&disk, &live_path), polling).await {
            Ok(manifest) => {
                tracing::info!(
                    recording_id = recording.id,
                    manifest_path = %manifest.display(),
                    "DVR post-processing step 0 complete: HLS downloaded"
                );
                manifest
            }
            Err(error) => {
                let reason = format!("HLS download failed: {error}");
                return mark_failed(&recording, Some(&setting), &reason, timezone).await;
            }
        }
    } else {
        full_path(&disk, &format!("{live_path}/live.m3u8"))
    };
    tracing::debug!(
        recording_id = recording.id,
        disk,
        manifest_path = %manifest.display(),
        "DVR post-processing: locating HLS manifest"
    );

    if !manifest.exists() {
        // The proxy may still be writing the last segment: its in-progress manifest
        let manifest_text = manifest.to_string_lossy().into_owned();
        let tmp = PathBuf::from(
            M3U8_EXTENSION
                .replace_all(&manifest_text, ".m3u8.tmp")
                .unwrap_or_else(|| manifest_text.clone()),
        );
        if tmp.exists() {
            tracing::warn!(
                recording_id = recording.id,
                tmp_path = %tmp.display(),
                "DVR post-processing: finalized .m3u8 not found - falling back to .m3u8.tmp"
            );
            manifest = tmp;
        } else {
            let reason = format!("HLS manifest not found at {manifest_text}");
            return mark_failed(&recording, Some(&setting), &reason, timezone).await;
        }
    }

    // Step 1: the segments joined into one file
    let previous_path = recording.file_path.clone();
    let output_path = match reserve_output_path(&recording, &setting, &disk, timezone).await {
        Ok(path) => path,
        Err(error) => return mark_failed(&recording, Some(&setting), &error, timezone).await,
    };
    recording.file_path = Some(output_path.clone());
    let output_full_path = full_path(&disk, &output_path);
    let format = setting.output_format().to_owned();
    recording
        .set_step(
            Some(&format!("Concatenating HLS segments to {}", format.to_uppercase())),
            timezone,
        )
        .await?;

    let segment_count = count_segments(&manifest).await;
    tracing::info!(
        recording_id = recording.id,
        segment_count,
        output_path,
        "DVR post-processing step 1: concatenating HLS segments"
    );
    let ffmpeg = crate::config::editor().dvr_ffmpeg_path();
    if let Err(error) = concat_hls(&ffmpeg, &manifest, &output_full_path, &format).await {
        match previous_path.as_deref().filter(|previous| !strings::falsy(previous)) {
            Some(previous) if previous != output_path => {
                restore_previous_output(&recording, &disk, previous, &output_path, timezone).await?;
            }
            _ => release_empty_reservation(&recording, &disk, timezone).await?,
        }
        let reason = format!("HLS concat failed: {error}");
        return mark_failed(&recording, Some(&setting), &reason, timezone).await;
    }

    let file_size = tokio::fs::metadata(&output_full_path)
        .await
        .ok()
        .map(|metadata| metadata.len() as i64);
    // The segments' own durations, so a cancelled recording reflects what was captured
    let duration = match duration_from_manifest(&manifest).await {
        Some(duration) => Some(duration),
        None => estimate_duration(&recording),
    };
    tracing::info!(
        recording_id = recording.id,
        output_path,
        file_size_bytes = file_size,
        file_size_mb = file_size.map(megabytes),
        duration_seconds = duration,
        "DVR post-processing step 1 complete: {} concatenated",
        format.to_uppercase()
    );

    // Step 1b: commercial markers
    if recording.should_run_comskip(&setting).await? {
        comskip::run(&recording, &setting, &output_full_path, timezone).await?;
    }

    // Step 2: the file's place in the library
    recording.set_step(Some("Saving to library"), timezone).await?;
    let saved = Recording::query()
        .filter(Recording::id.eq(recording.id))
        .update_values(
            Values::new()
                .set("file_path", output_path.clone())
                .set("file_size_bytes", file_size)
                .set("duration_seconds", duration)
                .set("updated_at", app_time::column(app_time::instant(), timezone)),
        )
        .await;
    match saved {
        Ok(_) => tracing::debug!(
            recording_id = recording.id,
            file_path = output_path,
            "DVR post-processing step 2 complete: file_path saved"
        ),
        Err(error) => tracing::warn!(
            recording_id = recording.id,
            "DVR post-processing step 2 failed: could not update file_path: {error}"
        ),
    }
    delete_superseded_output(&recording, &disk, previous_path.as_deref(), &output_path).await;

    // Step 3: enrichment, else straight into the library
    if let Err(error) = queue_next(&recording, &setting, timezone).await {
        tracing::warn!(
            recording_id = recording.id,
            "DVR post-processing step 3: failed to dispatch next job: {error}"
        );
    }

    // Step 4: the capture cleaned up, and the recording completed
    match tokio::fs::remove_dir_all(full_path(&disk, &live_path)).await {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => tracing::warn!(
            recording_id = recording.id,
            "DVR post-processing step 4: could not delete temp dir {live_path}: {error}"
        ),
        _ => tracing::debug!(
            recording_id = recording.id,
            live_path,
            "DVR post-processing step 4: local temp directory cleaned up"
        ),
    }
    if let Some(network_id) = &network_id {
        crate::proxy::client::cleanup_dvr_broadcast(network_id).await;
    }

    Recording::query()
        .filter(Recording::id.eq(recording.id))
        .update_values(
            Values::new()
                .set("status", "completed")
                .set("post_processing_step", None::<String>)
                .set("proxy_network_id", None::<String>)
                .set("updated_at", app_time::column(app_time::instant(), timezone)),
        )
        .await?;
    status_changed(&recording, timezone).await?;
    delete_once_rule(&recording).await?;

    tracing::info!(
        recording_id = recording.id,
        title = %recording.title,
        file_path = output_path,
        file_size_mb = file_size.map(megabytes),
        duration_seconds = duration,
        "DVR post-processing complete"
    );
    if let Some(user_id) = existing_user(Some(recording.user_id)).await? {
        Notification::success()
            .title("Recording Complete")
            .body(recording.title.clone())
            .send_to(user_id)
            .await?;
    }
    recording
        .notify_tv(Some(&setting), "Recording Complete", "success", timezone)
        .await
}

/// `DvrRecorderService::stop()`: the proxy's broadcast stopped (a recording without one is
/// taken as stopped already), then the recording into post-processing.
pub async fn stop(recording: &Recording, timezone: &TimeZone) -> laravel::Result<()> {
    match recording.proxy_network_id.as_deref().filter(|id| !strings::falsy(id)) {
        Some(network_id) => {
            tracing::info!(
                recording_id = recording.id,
                proxy_network_id = network_id,
                "DVR: Stopping proxy broadcast"
            );
            crate::proxy::client::stop_dvr_broadcast(network_id).await;
        }
        None => tracing::warn!(
            recording_id = recording.id,
            "DVR stop: no proxy_network_id on recording - assuming already stopped"
        ),
    }
    finalize_stop(recording, timezone).await
}

/// `finalizeStop()`: a stopped recording into post-processing, with post-processing queued a
/// minute on as a safety net. The proxy's callback, once ffmpeg has really stopped, is what
/// normally queues it; by the time this one runs the recording is done and it does nothing.
async fn finalize_stop(recording: &Recording, timezone: &TimeZone) -> laravel::Result<()> {
    if matches!(recording.status.as_str(), "cancelled" | "failed") {
        return Ok(());
    }
    if recording.status != "post_processing" {
        Recording::query()
            .filter(Recording::id.eq(recording.id))
            .update_values(
                Values::new()
                    .set("status", "post_processing")
                    .set("updated_at", app_time::column(app_time::instant(), timezone)),
            )
            .await?;
        super::events::broadcast_status(recording.id, None, timezone).await;
    }
    // The stop is the recording's end. PHP left it to the proxy's callback, so a recording
    // the fallback finished kept no end and age-based retention never expired it
    Recording::query()
        .filter(Recording::id.eq(recording.id) & Recording::actual_end.is_null())
        .update_values(Values::new().set("actual_end", app_time::to_second(app_time::instant())))
        .await?;
    crate::jobs::PostProcessDvrRecording::queue(recording.id, 60).await?;
    tracing::info!(
        recording_id = recording.id,
        proxy_network_id = recording.proxy_network_id,
        "DVR: Post-processing queued (fallback)"
    );
    Ok(())
}

/// Step 3: `EnrichDvrMetadata` when the setting enriches recordings, else NFOs (when it writes
/// them) and `IntegrateDvrRecordingToVod`.
async fn queue_next(recording: &Recording, setting: &Setting, timezone: &TimeZone) -> laravel::Result<()> {
    if setting.enable_metadata_enrichment {
        recording
            .set_step(Some("Queuing metadata enrichment"), timezone)
            .await?;
        tracing::info!(
            recording_id = recording.id,
            "DVR post-processing step 3: dispatching metadata enrichment"
        );
        return crate::jobs::EnrichDvrMetadata::queue(recording.id).await;
    }

    recording.set_step(Some("Queuing VOD integration"), timezone).await?;
    tracing::info!(
        recording_id = recording.id,
        "DVR post-processing step 3: metadata enrichment disabled - dispatching VOD integration directly"
    );
    if setting.generate_nfo_files {
        tracing::info!(
            recording_id = recording.id,
            "DVR post-processing step 3: dispatching NFO generation (no enrichment)"
        );
        GenerateDvrNfo {
            recording_id: recording.id,
        }
        .dispatch()
        .await?;
    }
    crate::jobs::IntegrateDvrRecordingToVod::queue(recording.id).await
}

/// The model's `updated` hook for a recording that just completed or failed: its status
/// broadcast, and its spent once or manual rule deleted.
pub(crate) async fn status_changed(recording: &Recording, timezone: &TimeZone) -> laravel::Result<()> {
    super::events::broadcast_status(recording.id, None, timezone).await;
    if let Some(rule_id) = recording.dvr_recording_rule_id {
        let spent = crate::models::DvrRecordingRule::query()
            .filter(crate::models::DvrRecordingRule::id.eq(rule_id) & col("type").is_in(["once", "manual"]))
            .exists()
            .await?;
        if spent {
            super::actions::delete_rule(rule_id).await?;
        }
    }
    Ok(())
}

/// A one-shot rule is spent once its recording finishes or is cancelled.
async fn delete_once_rule(recording: &Recording) -> laravel::Result<()> {
    let Some(rule_id) = recording.dvr_recording_rule_id else {
        return Ok(());
    };
    let once = crate::models::DvrRecordingRule::query()
        .filter(crate::models::DvrRecordingRule::id.eq(rule_id) & col("type").eq("once"))
        .exists()
        .await?;
    if once {
        super::actions::delete_rule(rule_id).await?;
        tracing::debug!(
            recording_id = recording.id,
            rule_id,
            "DVR post-processing: deleted once-rule after successful recording"
        );
    }
    Ok(())
}

/// `markFailed()`: the recording failed with `reason`, and its owner told.
async fn mark_failed(
    recording: &Recording,
    setting: Option<&Setting>,
    reason: &str,
    timezone: &TimeZone,
) -> laravel::Result<()> {
    tracing::error!(
        recording_id = recording.id,
        title = %recording.title,
        "DVR post-processing FAILED for recording {}: {reason}",
        recording.id
    );
    Recording::query()
        .filter(Recording::id.eq(recording.id))
        .update_values(
            Values::new()
                .set("status", "failed")
                .set("error_message", reason.to_owned())
                .set("post_processing_step", None::<String>)
                .set("updated_at", app_time::column(app_time::instant(), timezone)),
        )
        .await?;
    status_changed(recording, timezone).await?;

    if let Some(user_id) = existing_user(Some(recording.user_id)).await? {
        Notification::danger()
            .title("Recording Failed")
            .body(recording.title.clone())
            .send_to(user_id)
            .await?;
    }
    recording
        .notify_tv(setting, "Recording Failed", "danger", timezone)
        .await
}

/// `Storage::disk($disk)->path($path)`.
fn full_path(disk: &str, path: &str) -> PathBuf {
    comskip::full_path(disk, path)
}

/// `buildOutputPath()`: `library/{year}/{title}/{title} - SxxEyy.{ext}` for an episode, else
/// `... - {Y-m-d}.{ext}`, dated by the programme's start (else the scheduled one) in the app
/// timezone.
pub fn build_output_path(recording: &Recording, setting: &Setting, timezone: &TimeZone) -> String {
    let title = sanitize_file_name(&recording.title);
    let started = recording
        .programme_start
        .unwrap_or(recording.scheduled_start)
        .to_zoned_datetime(timezone.clone());
    let year = started.strftime("%Y").to_string();
    let ext = setting.output_format();
    let name = match (recording.season, recording.episode) {
        (Some(season), Some(episode)) => format!("{title} - S{season:02}E{episode:02}"),
        _ => format!("{title} - {}", started.strftime("%Y-%m-%d")),
    };
    format!("library/{year}/{title}/{name}.{ext}")
}

/// `reserveOutputPath()`: a library path no other recording uses, claimed by creating it
/// exclusively (atomic even when several runs race) and saved to the recording at once so a
/// retry reuses it. The first recording keeps the plain name; later ones get ` (2)`, ` (3)`,
/// and so on before the extension.
pub async fn reserve_output_path(
    recording: &Recording,
    setting: &Setting,
    disk: &str,
    timezone: &TimeZone,
) -> Result<String, String> {
    // A previous attempt's own claim, unless another row shares it (a legacy file from before
    // names were unique) or the output format has changed since
    let format = setting.output_format().to_lowercase();
    if let Some(path) = recording.file_path.as_deref().filter(|path| !strings::falsy(path))
        && path.starts_with("library/")
        && extension(path).to_lowercase() == format
        && !used_by_another(recording, path).await
    {
        create_parent(&full_path(disk, path)).await?;
        return Ok(path.to_owned());
    }

    let base = build_output_path(recording, setting, timezone);
    create_parent(&full_path(disk, &base)).await?;
    for n in 1..=999 {
        let candidate = if n == 1 {
            base.clone()
        } else {
            NUMBERED
                .replace_all(&base, &format!(" ({n})$1"))
                .unwrap_or_else(|| base.clone())
        };
        // Another row's, even with its file missing right now
        if used_by_another(recording, &candidate).await {
            continue;
        }
        // Taken on disk: another recording, a racing run, or a stray file
        let claimed = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(full_path(disk, &candidate));
        if claimed.is_err() {
            continue;
        }

        Recording::query()
            .filter(Recording::id.eq(recording.id))
            .update_values(
                Values::new()
                    .set("file_path", candidate.clone())
                    .set("updated_at", app_time::column(app_time::instant(), timezone)),
            )
            .await
            .map_err(|error| error.to_string())?;
        if n > 1 {
            tracing::info!(
                recording_id = recording.id,
                wanted = base,
                file_path = candidate,
                "DVR post-processing: output name already in use, using a numbered name"
            );
        }
        return Ok(candidate);
    }
    Err(format!("Could not reserve a free output file name for {base}"))
}

/// Whether a recording other than this one points at `path`.
async fn used_by_another(recording: &Recording, path: &str) -> bool {
    Recording::query()
        .filter(col("file_path").eq(path.to_owned()) & Recording::id.ne(recording.id))
        .exists()
        .await
        .unwrap_or(false)
}

async fn create_parent(path: &Path) -> Result<(), String> {
    let dir = path.parent().unwrap_or(Path::new("."));
    tokio::fs::create_dir_all(dir)
        .await
        .map_err(|_| format!("Could not create output directory: {}", dir.display()))
}

/// `pathinfo($path, PATHINFO_EXTENSION)`: after the base name's last dot, else empty.
fn extension(path: &str) -> &str {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.rsplit_once('.').map_or("", |(_, extension)| extension)
}

/// `deleteSupersededOutput()`: once a re-run under a new name is saved, the file the
/// recording pointed at before goes, unless another recording still uses it.
async fn delete_superseded_output(recording: &Recording, disk: &str, previous: Option<&str>, output: &str) {
    let Some(previous) = previous.filter(|previous| !strings::falsy(previous) && *previous != output) else {
        return;
    };
    if used_by_another(recording, previous).await {
        return;
    }
    let deleted = async {
        let storage = storage::disk(disk)?;
        if storage.exists(previous).await? {
            storage.delete(previous).await?;
            return Ok(true);
        }
        Ok::<_, laravel::Error>(false)
    }
    .await;
    match deleted {
        Ok(true) => tracing::info!(
            recording_id = recording.id,
            removed = previous,
            file_path = output,
            "DVR post-processing: removed previous output replaced by a re-run"
        ),
        Ok(false) => {}
        Err(error) => tracing::warn!(
            recording_id = recording.id,
            "DVR post-processing: could not remove previous output {previous}: {error}"
        ),
    }
}

/// `restorePreviousOutput()`: a re-run under a new name failed, so its half-written file goes
/// and the recording points at its untouched previous output again.
async fn restore_previous_output(
    recording: &Recording,
    disk: &str,
    previous: &str,
    new_path: &str,
    timezone: &TimeZone,
) -> laravel::Result<()> {
    let _ = tokio::fs::remove_file(full_path(disk, new_path)).await;
    Recording::query()
        .filter(Recording::id.eq(recording.id))
        .update_values(
            Values::new()
                .set("file_path", previous.to_owned())
                .set("updated_at", app_time::column(app_time::instant(), timezone)),
        )
        .await?;
    Ok(())
}

/// `releaseEmptyReservation()`: a failed join that wrote nothing leaves no placeholder file
/// and claims no name.
async fn release_empty_reservation(recording: &Recording, disk: &str, timezone: &TimeZone) -> laravel::Result<()> {
    let Some(path) = recording.file_path.as_deref().filter(|path| !strings::falsy(path)) else {
        return Ok(());
    };
    let full = full_path(disk, path);
    let empty = tokio::fs::metadata(&full)
        .await
        .is_ok_and(|metadata| metadata.len() == 0);
    if empty {
        let _ = tokio::fs::remove_file(&full).await;
        Recording::query()
            .filter(Recording::id.eq(recording.id))
            .update_values(
                Values::new()
                    .set("file_path", None::<String>)
                    .set("updated_at", app_time::column(app_time::instant(), timezone)),
            )
            .await?;
    }
    Ok(())
}

/// `concatHls()`: the manifest's segments joined into `output`. MPEG-TS is a plain binary
/// join; MP4 and MKV go through ffmpeg's concat demuxer with stream copy, from a file list
/// built from the manifest (feeding ffmpeg the manifest stalls on corrupt `#EXTINF`s).
async fn concat_hls(ffmpeg: &str, manifest: &Path, output: &Path, format: &str) -> Result<(), String> {
    let segment_dir = manifest.parent().unwrap_or(Path::new("."));
    let body = tokio::fs::read(manifest)
        .await
        .map_err(|_| format!("Could not read HLS manifest: {}", manifest.display()))?;
    let segments = hls::segment_lines(&String::from_utf8_lossy(&body));
    if segments.is_empty() {
        return Err("No segments found in HLS manifest".into());
    }
    let segment_path = |segment: &str| format!("{}/{segment}", segment_dir.display());

    if format == "ts" {
        let mut out = tokio::fs::File::create(output)
            .await
            .map_err(|_| format!("Could not open output file for writing: {}", output.display()))?;
        for segment in &segments {
            let path = segment_path(segment);
            if !Path::new(&path).exists() {
                return Err(format!("Segment not found: {path}"));
            }
            let mut input = tokio::fs::File::open(&path)
                .await
                .map_err(|_| format!("Could not open segment for reading: {path}"))?;
            tokio::io::copy(&mut input, &mut out)
                .await
                .map_err(|error| error.to_string())?;
        }
        return Ok(());
    }

    let list_path = segment_dir.join("concat-list.txt");
    let log_path = segment_dir.join("ffmpeg-concat.log");
    let list = segments
        .iter()
        .map(|segment| format!("file '{}'", segment_path(segment).replace('\'', "'\\''")))
        .collect::<Vec<_>>()
        .join("\n");
    let _ = tokio::fs::write(&list_path, list).await;

    let mut command = tokio::process::Command::new(ffmpeg);
    command
        .args(["-y", "-f", "concat", "-safe", "0", "-i"])
        .arg(&list_path)
        .args(["-c", "copy"]);
    match format {
        "mkv" => command.args(["-f", "matroska"]),
        _ => command.args(["-movflags", "+faststart"]),
    };
    command.arg(output).stdin(Stdio::null());
    let status = match std::fs::File::create(&log_path).and_then(|log| Ok((log.try_clone()?, log))) {
        Ok((stdout, stderr)) => {
            command.stdout(stdout).stderr(stderr);
            command.status().await
        }
        Err(error) => Err(error),
    };
    let _ = tokio::fs::remove_file(&list_path).await;

    // A binary that can't start fails as the shell's 127 would
    let exit_code = match status {
        Ok(status) => comskip::exit_code(status),
        Err(error) => {
            return Err(format!("ffmpeg concat exited with code 127: {error}"));
        }
    };
    if exit_code != 0 {
        let log = match tokio::fs::read(&log_path).await {
            Ok(log) => {
                let tail = &log[log.len().saturating_sub(500)..];
                String::from_utf8_lossy(tail).into_owned()
            }
            Err(_) => "no log".into(),
        };
        return Err(format!("ffmpeg concat exited with code {exit_code}: {log}"));
    }
    Ok(())
}

/// `countSegments()`
async fn count_segments(manifest: &Path) -> usize {
    match tokio::fs::read(manifest).await {
        Ok(body) => hls::segment_lines(&String::from_utf8_lossy(&body)).len(),
        Err(_) => 0,
    }
}

/// `durationFromManifest()`: the `#EXTINF` durations summed, the authoritative length of
/// what was captured (wall-clock time over-reports a slow cancel).
pub async fn duration_from_manifest(manifest: &Path) -> Option<i32> {
    let body = tokio::fs::read(manifest).await.ok()?;
    let body = String::from_utf8_lossy(&body);
    let mut total = 0.0;
    let mut found = false;
    for line in body.split('\n') {
        let Some(value) = strings::trim(line).strip_prefix("#EXTINF:") else {
            continue;
        };
        let value = value.split_once(',').map_or(value, |(duration, _)| duration);
        let duration = numbers::float(value);
        if duration > 0.0 {
            total += duration;
            found = true;
        }
    }
    found.then(|| total.round() as i32)
}

/// `estimateDuration()`: the actual times' span, else the scheduled one.
fn estimate_duration(recording: &Recording) -> Option<i32> {
    let (start, end) = match (recording.actual_start, recording.actual_end) {
        (Some(start), Some(end)) => (start, end),
        _ => (recording.scheduled_start, recording.scheduled_end),
    };
    // Carbon's fractional `diffInSeconds()`, truncated by `(int)`
    Some(((end.as_microsecond() - start.as_microsecond()).abs() / 1_000_000) as i32)
}

/// `round($bytes / 1024 / 1024, 1)`
fn megabytes(bytes: i64) -> f64 {
    (bytes as f64 / 1024.0 / 1024.0 * 10.0).round() / 10.0
}

/// `sanitizeFileName()`: characters file systems reject removed, dots and spaces trimmed from
/// the ends; a name left falsy is `Unknown`.
fn sanitize_file_name(name: &str) -> String {
    let name: String = name
        .chars()
        .filter(|character| !matches!(character, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|'))
        .collect();
    let name = name.trim_matches(['.', ' ']);
    if strings::falsy(name) {
        "Unknown".into()
    } else {
        name.to_owned()
    }
}

static M3U8_EXTENSION: LazyLock<Pattern> = LazyLock::new(|| Pattern::compile(r"/\.m3u8$/").expect("valid pattern"));

static NUMBERED: LazyLock<Pattern> = LazyLock::new(|| Pattern::compile(r"/(\.[^.\/]+)$/").expect("valid pattern"));

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitizes_file_names_as_the_editor_does() {
        assert_eq!(
            sanitize_file_name("What? Now: A/B \"Live\" <1|2>*"),
            "What Now AB Live 12"
        );
        assert_eq!(sanitize_file_name(" ..Dots and spaces.. "), "Dots and spaces");
        assert_eq!(sanitize_file_name("0"), "Unknown");
        assert_eq!(sanitize_file_name("?/:"), "Unknown");
    }

    #[test]
    fn reads_the_extension_as_pathinfo_does() {
        assert_eq!(extension("library/2026/Show/Show - 2026-11-03.MKV"), "MKV");
        assert_eq!(extension("library/2026/Show.d/Show"), "");
        assert_eq!(extension("library/a.b/.hidden"), "hidden");
    }

    #[test]
    fn rounds_megabytes_to_one_place() {
        assert_eq!(megabytes(1_572_864), 1.5);
        assert_eq!(megabytes(1_100_000), 1.0);
    }
}
