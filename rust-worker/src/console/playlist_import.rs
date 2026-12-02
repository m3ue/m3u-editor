use std::path::PathBuf;
use std::time::Instant;

use laravel::console::{Console, command};
use serde_json::json;

use crate::playlist_import::chunks::{self, Finished};
use crate::playlist_import::xtream::{self, Outcome};

/// Run an Xtream playlist import now, without queueing: both Rust phases back to back,
/// skipping the editor-side steps (for local testing and benchmarks). The options are the
/// JSON the editor sends as `playlist.import-xtream`'s `options`.
#[command("playlist:import-xtream")]
pub async fn import(
    /// A JSON file of the import's options.
    options: PathBuf,
    console: &mut Console,
) -> laravel::Result<()> {
    let options: xtream::Options = serde_json::from_slice(&std::fs::read(&options)?)?;

    let started = Instant::now();
    let (result, deferred) = xtream::stage(&options).await;
    let staged_in = started.elapsed();
    // The user info carries the provider credentials, so only its presence is shown
    console.line(
        json!({
            "user_info": deferred.user_info.is_some(),
            "import_prefs": deferred.import_prefs,
            "renames": deferred.renames,
            "new_group_names": deferred.new_group_names,
        })
        .to_string(),
    );

    let outcome = match result {
        Ok(outcome) => outcome,
        Err(failure) => {
            console.error(format!("Import failed: {failure:?}"));
            return Ok(());
        }
    };
    let Outcome::Staged {
        stage_file,
        live_chunks,
        vod_chunks,
        series_categories,
        ..
    } = outcome
    else {
        console.success(format!("Preprocessed in {staged_in:.2?}."));
        return Ok(());
    };

    let chunks_started = Instant::now();
    let finished = chunks::import(&chunks::Options {
        playlist_id: options.playlist_id,
        user_id: options.user_id,
        batch_no: options.batch_no.clone(),
        stage_file,
        live_chunks,
        vod_chunks,
        auto_sort: options.auto_sort,
        can_merge_enabled: options.can_merge_enabled,
        epg_map_enabled: options.epg_map_enabled,
        probe_enabled: options.probe_enabled,
        timezone: options.timezone.clone(),
        queued_at: None,
    })
    .await?;

    if let Finished::Imported { channels } = finished {
        console.success(format!(
            "Staged in {staged_in:.2?}, upserted {channels} channels in {:.2?} ({} series categories to import).",
            chunks_started.elapsed(),
            series_categories.len(),
        ));
    }
    Ok(())
}
