use laravel::console::{Console, command};

use crate::dvr::recording::{Recording, Setting};
use crate::jobs::GenerateDvrNfo;

/// Backfill .nfo sidecar files for existing DVR recordings: the completed recordings with a
/// file whose DVR setting has NFO generation on.
#[command("dvr:generate-nfos")]
pub async fn generate_nfos(
    /// Generate NFO for a single recording ID.
    #[arg(long)]
    recording: Option<i64>,
    /// Limit to recordings on this playlist ID.
    #[arg(long)]
    playlist: Option<i64>,
    /// Process all recordings across every playlist (generate_nfo_files must still be enabled).
    #[arg(long)]
    all: bool,
    /// Run the job synchronously instead of dispatching to the queue.
    #[arg(long)]
    sync: bool,
    console: &mut Console,
) -> laravel::Result<()> {
    // Every eligible recording is the default; --all only says so
    let _ = all;
    let mut settings = Setting::query().filter(Setting::generate_nfo_files.eq(true));
    if let Some(playlist_id) = playlist.filter(|id| *id != 0) {
        settings = settings.filter(Setting::playlist_id.eq(playlist_id));
    }
    let setting_ids = settings.pluck(Setting::id).await?;

    let mut query = Recording::query()
        .filter(Recording::status.eq("completed"))
        .filter(Recording::file_path.is_not_null())
        .filter(Recording::dvr_setting_id.is_in(setting_ids))
        .order_by(Recording::id.asc());
    if let Some(recording_id) = recording.filter(|id| *id != 0) {
        query = query.filter(Recording::id.eq(recording_id));
    }
    let recordings = query.get().await?;

    if recordings.is_empty() {
        console.success("No recordings match - nothing to do.");
        return Ok(());
    }

    console.success(format!(
        "{} NFO generation for {} recording(s)...",
        if sync { "Running" } else { "Dispatching" },
        recordings.len()
    ));
    for recording in recordings {
        let label = format!("[{}] {}", recording.id, recording.title);
        if sync {
            match crate::dvr::nfo::generate(recording.id).await {
                Ok(()) => console.line(format!("  ✓ {label}")),
                Err(error) => console.error(format!("  ✗ {label}: {error}")),
            }
        } else {
            GenerateDvrNfo {
                recording_id: recording.id,
            }
            .dispatch()
            .await?;
            console.line(format!("  → queued {label}"));
        }
    }
    Ok(())
}
