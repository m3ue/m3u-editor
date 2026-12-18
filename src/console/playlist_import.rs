use std::path::PathBuf;
use std::time::Instant;

use laravel::console::{Console, command};
use serde_json::json;

use crate::playlist::import::chunks::{self, Finished};
use crate::playlist::import::xtream::{self, Outcome};
use crate::playlist::import::{editor, m3u, series};

/// Write the options a playlist's import would queue its staging with
/// (`playlist.import-xtream` or `playlist.import-m3u`), for the commands below.
#[command("playlist:import-options")]
pub async fn import_options(
    /// The playlist's id.
    playlist_id: i64,
    /// Where to write the JSON.
    out: PathBuf,
    console: &mut Console,
) -> laravel::Result<()> {
    match editor::import_options(playlist_id).await? {
        Some(options) => std::fs::write(&out, serde_json::to_vec_pretty(&options)?)?,
        None => console.error(format!("No playlist {playlist_id}.")),
    }
    Ok(())
}

/// Run an Xtream playlist import now, without queueing: both Rust phases back to back,
/// skipping the editor-side steps but the deferred edits (for local testing and benchmarks).
/// The options are `playlist:import-options`'.
#[command("playlist:import-xtream")]
pub async fn import(
    /// A JSON file of the import's options.
    options: PathBuf,
    /// Also import the series categories, as `playlist.import-series` does.
    #[arg(long)]
    series: bool,
    /// Apply the deferred edits (import preferences, provider renames, new group names; not
    /// the user info) once the rows are staged.
    #[arg(long)]
    deferred: bool,
    console: &mut Console,
) -> laravel::Result<()> {
    let options: xtream::Options = serde_json::from_slice(&std::fs::read(&options)?)?;

    let started = Instant::now();
    let (result, deferred_edits) = xtream::stage(&options).await;
    let staged_in = started.elapsed();
    // The user info carries the provider credentials, so only its presence is shown
    console.line(
        json!({
            "user_info": deferred_edits.user_info.is_some(),
            "import_prefs": deferred_edits.import_prefs,
            "renames": deferred_edits.renames,
            "new_group_names": deferred_edits.new_group_names,
        })
        .to_string(),
    );

    if deferred {
        let mut edits = json!(deferred_edits);
        edits["user_info"] = serde_json::Value::Null;
        crate::playlist::import::deferred::apply(options.playlist_id, &edits).await?;
    }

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

    if series && !series_categories.is_empty() {
        let series_started = Instant::now();
        let imported = series::import(&series::Options {
            playlist_id: options.playlist_id,
            user_id: options.user_id,
            batch_no: options.batch_no.clone(),
            base_url: options.base_url.clone(),
            username: options.username.clone(),
            password: options.password.clone(),
            user_agent: options.user_agent.clone(),
            verify_tls: options.verify_tls,
            throttle: options.throttle.clone(),
            timezone: options.timezone.clone(),
            queued_at: None,
            categories: series_categories,
        })
        .await;
        match imported {
            Ok(series::Finished::Imported { inserted, updated }) => console.success(format!(
                "Imported series in {:.2?} ({inserted} inserted, {updated} updated).",
                series_started.elapsed()
            )),
            Ok(series::Finished::Reset) => {}
            Err(series::Failed(message)) => console.error(format!("Series import failed: {message}")),
        }
    }
    Ok(())
}

/// Run an M3U playlist import now, without queueing (for local testing and benchmarks). The
/// options are `playlist:import-options`'.
#[command("playlist:import-m3u")]
pub async fn import_m3u(
    /// A JSON file of the import's options.
    options: PathBuf,
    console: &mut Console,
) -> laravel::Result<()> {
    // The options, plus the `chunk_options` the editor sends in the job's context
    let raw: serde_json::Value = serde_json::from_slice(&std::fs::read(&options)?)?;
    let flag = |name: &str| raw["chunk_options"][name].as_bool().unwrap_or(true);
    let options: m3u::Options = serde_json::from_value(raw.clone())?;

    let started = Instant::now();
    let outcome = match m3u::stage(&options).await {
        Ok(outcome) => outcome,
        Err(failure) => {
            console.error(format!("Import failed: {failure:?}"));
            return Ok(());
        }
    };
    let staged_in = started.elapsed();
    let m3u::Outcome::Staged {
        stage_file,
        live_chunks,
        max_hit,
        parse_errors,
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
        vod_chunks: 0,
        auto_sort: options.auto_sort,
        can_merge_enabled: flag("can_merge_enabled"),
        epg_map_enabled: flag("epg_map_enabled"),
        probe_enabled: flag("probe_enabled"),
        timezone: options.timezone.clone(),
        queued_at: None,
    })
    .await?;

    if let Finished::Imported { channels } = finished {
        console.success(format!(
            "Staged in {staged_in:.2?}, upserted {channels} channels in {:.2?} ({} parse errors, max hit: {max_hit}).",
            chunks_started.elapsed(),
            parse_errors.len(),
        ));
    }
    Ok(())
}

/// Run an import's completion now, without queueing: the counts, invalidation, sync log and
/// cleanup, then the editor's steps (provider EPG, status, auto-sync pruning, the pipeline
/// hand-off). The run is a JSON file of its playlist, batch, start and
/// `editor::Completion` settings.
#[command("playlist:import-complete")]
pub async fn import_complete(
    /// A JSON file of the run.
    run: PathBuf,
    console: &mut Console,
) -> laravel::Result<()> {
    #[derive(serde::Deserialize)]
    struct Run {
        playlist_id: i64,
        batch_no: String,
        started_at: f64,
        #[serde(default)]
        is_new: bool,
        #[serde(flatten)]
        completion: editor::Completion,
    }
    let run: Run = serde_json::from_slice(&std::fs::read(&run)?)?;
    let started = Instant::now();
    match editor::complete_now(
        run.playlist_id,
        &run.batch_no,
        run.started_at,
        run.is_new,
        run.completion,
    )
    .await?
    {
        Some(outcome) => {
            console.line(json!(outcome).to_string());
            console.success(format!("Completed in {:.2?}.", started.elapsed()));
        }
        None => console.error(format!("No playlist {}.", run.playlist_id)),
    }
    Ok(())
}
