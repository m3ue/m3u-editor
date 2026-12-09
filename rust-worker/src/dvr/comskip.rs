//! Comskip commercial detection (`DvrPostProcessorService::runComskip()`): an `.edl` sidecar
//! next to a finished recording, which players use to skip the commercials it marks. It is
//! never fatal: a missing binary, a failed run or a timeout is logged and the recording stays
//! as it is.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::LazyLock;
use std::time::Duration;

use laravel::storage;
use laravel::time::tz::TimeZone;

use super::recording::{Recording, Setting};
use crate::notifications::{Notification, existing_user};
use crate::support::pcre::Pattern;
use crate::support::settings::GeneralSettings;
use crate::support::storage::disk_root;

/// `ProcessComskipOnRecording::handle()`: commercial detection run again on a finished
/// recording (the "Reprocess Comskip" action), then its owner told it's done.
pub async fn reprocess(recording_id: i64) -> laravel::Result<()> {
    let Some(recording) = Recording::find(recording_id).await? else {
        tracing::warn!("ProcessComskipOnRecording: recording {recording_id} not found");
        return Ok(());
    };
    let timezone = GeneralSettings::load().await?.timezone();

    run_on_recording(&recording, &timezone).await?;

    if let Some(user_id) = existing_user(Some(recording.user_id)).await? {
        Notification::success()
            .title("Comskip reprocessing complete")
            .body(recording.display_title())
            .send_to(user_id)
            .await?;
    }
    Ok(())
}

/// `ProcessComskipOnRecording::failed()`: the owner told the reprocessing failed.
pub async fn reprocess_failed(recording_id: i64, error: &laravel::Error) -> laravel::Result<()> {
    tracing::error!(
        exception = %error,
        "ProcessComskipOnRecording: all retries exhausted for recording {recording_id}"
    );
    let Some(recording) = Recording::find(recording_id).await? else {
        return Ok(());
    };
    if let Some(user_id) = existing_user(Some(recording.user_id)).await? {
        Notification::danger()
            .title("Comskip reprocessing failed")
            .body(recording.display_title())
            .send_to(user_id)
            .await?;
    }
    Ok(())
}

/// `runComskipOnRecording()`: comskip forced over a completed recording's file, then its
/// post-processing step cleared.
pub async fn run_on_recording(recording: &Recording, timezone: &TimeZone) -> laravel::Result<()> {
    let Some(setting) = Setting::find(recording.dvr_setting_id).await? else {
        tracing::warn!(
            recording_id = recording.id,
            "runComskipOnRecording: no DvrSetting for recording"
        );
        return Ok(());
    };
    if !recording.has_file_path() {
        tracing::warn!(
            recording_id = recording.id,
            "runComskipOnRecording: recording has no file path"
        );
        return Ok(());
    }

    let file_path = recording.file_path.as_deref().unwrap_or_default();
    let full_path = full_path(&setting.disk(), file_path);
    if !full_path.exists() {
        tracing::warn!(
            recording_id = recording.id,
            expected_path = %full_path.display(),
            "runComskipOnRecording: file not found on disk"
        );
        return Ok(());
    }

    run(recording, &setting, &full_path, timezone).await?;
    recording.set_step(None, timezone).await
}

/// `Storage::disk($disk)->path($path)`: the file under a local disk's root (the path itself on
/// a disk without one, where it never exists).
pub(crate) fn full_path(disk: &str, path: &str) -> PathBuf {
    match disk_root(disk) {
        Some(root) => root.join(path),
        None => PathBuf::from(path),
    }
}

/// `runComskip()`: comskip over the output file with the setting's ini, writing its `.edl`
/// beside it. Failures are logged, never returned.
pub async fn run(
    recording: &Recording,
    setting: &Setting,
    full_path: &Path,
    timezone: &TimeZone,
) -> laravel::Result<()> {
    recording
        .set_step(Some("Running commercial detection"), timezone)
        .await?;

    let editor = crate::config::editor();
    let comskip_path = editor.comskip_path();
    let ini_path = ini_path(setting).await;
    let full = full_path.to_string_lossy();
    let edl_path = EXTENSION.replace_all(&full, ".edl").unwrap_or_else(|| full.to_string());
    let output_dir = full_path.parent().unwrap_or(Path::new("."));

    tracing::info!(
        recording_id = recording.id,
        comskip_path,
        ini_path,
        output_dir = %output_dir.display(),
        "DVR post-processing step 1b: running comskip"
    );

    let child = tokio::process::Command::new(&comskip_path)
        .arg(format!("--ini={ini_path}"))
        .arg(format!("--output={}", output_dir.display()))
        .arg(full_path)
        .stdin(Stdio::null())
        .kill_on_drop(true)
        .output();
    // The cap is opt-in: a full-length recording needs an hour or more, and a tighter one
    // silently truncates the analysis with no .edl
    let timeout = editor.comskip_timeout_seconds();
    let output = if timeout > 0 {
        match laravel::task::timeout(Duration::from_secs(timeout as u64), child).await {
            Ok(output) => output,
            Err(_) => {
                tracing::warn!(
                    recording_id = recording.id,
                    "Comskip binary error (non-fatal): The process exceeded the timeout of {timeout} seconds."
                );
                return Ok(());
            }
        }
    } else {
        child.await
    };
    let output = match output {
        Ok(output) => output,
        Err(error) => {
            tracing::warn!(recording_id = recording.id, "Comskip binary error (non-fatal): {error}");
            return Ok(());
        }
    };

    let exit_code = exit_code(output.status);
    if Path::new(&edl_path).exists() {
        tracing::info!(
            recording_id = recording.id,
            edl_path,
            exit_code,
            "Comskip complete - .edl generated"
        );
    } else if exit_code == 0 {
        tracing::info!(
            recording_id = recording.id,
            exit_code,
            "Comskip ran but found no commercials - no .edl produced"
        );
    } else {
        let stdout = &output.stdout[..output.stdout.len().min(500)];
        tracing::warn!(
            recording_id = recording.id,
            exit_code,
            stderr = %String::from_utf8_lossy(&output.stderr),
            stdout = %String::from_utf8_lossy(stdout),
            "Comskip exited with code {exit_code} - no .edl produced"
        );
    }
    Ok(())
}

static EXTENSION: LazyLock<Pattern> = LazyLock::new(|| Pattern::compile(r"/\.[^.]+$/").expect("valid pattern"));

/// `DvrRecording::resolveComskipIniPath()`: the setting's own ini when it's on the setting's
/// disk, else the bundled default.
pub async fn ini_path(setting: &Setting) -> String {
    if let Some(custom) = setting.comskip_ini_path.as_deref().filter(|path| !path.is_empty()) {
        let disk = setting.disk();
        let exists = match storage::disk(&disk) {
            Ok(storage) => storage.exists(custom).await.unwrap_or(false),
            Err(_) => false,
        };
        if exists {
            return full_path(&disk, custom).to_string_lossy().into_owned();
        }
    }
    default_ini()
}

/// `config('dvr.comskip_default_ini')`: the bundled ini.
pub fn default_ini() -> String {
    crate::config::editor().comskip_default_ini()
}

/// Symfony's `getExitCode()`: 128 plus the signal for a killed process.
pub(crate) fn exit_code(status: std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    status.code().unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
}
