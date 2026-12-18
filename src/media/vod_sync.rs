//! VOD metadata runs: `ProcessVodChannels` starts them (a playlist's due movies in chunks, or
//! the fetch actions' named channels, for `playlist.fetch-vod-metadata`), and
//! `VodMetadataFetched` with `ProcessVodChannelsComplete` finish them: the sync pipeline's VOD
//! Metadata phase, or the TMDB lookup and STRM sync that follow outside it.

use laravel::db::Values;
use laravel::time::tz::TimeZone;
use serde_json::{Value, json};

use crate::jobs::{CompleteSyncPhase, FetchVodMetadata};
use crate::media::on_demand;
use crate::media::tmdb::scope::Scope;
use crate::media::vod_metadata::{Options, Outcome};
use crate::models::{Channel, Playlist, SyncRunPhase};
use crate::notifications::{self, Notification};
use crate::playlist::follow_ups::{self, FollowUp, StrmScope, TmdbLookup};
use crate::playlist::xtream_connection;
use crate::support::lang;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, json as php};

/// `ProcessVodChannels::CHUNK_SIZE`.
const CHUNK_SIZE: usize = 100;

/// `ProcessVodChannels::fetchPlaylist()` for a sync run: the playlist's enabled movies without
/// metadata, fetched in chunks of 100; with none due, the phase finishes straight away.
pub async fn start(playlist: &Playlist, sync_run_id: i64, timezone_name: Option<String>) -> laravel::Result<()> {
    process_playlist(playlist, Some(sync_run_id), false, timezone_name).await
}

/// `ProcessVodChannels::fetchPlaylist()`: the playlist's due movies in chunks of 100; with
/// `force`, every enabled one, each fetched again. With none, the run finishes straight away.
pub async fn process_playlist(
    playlist: &Playlist,
    sync_run_id: Option<i64>,
    force: bool,
    timezone_name: Option<String>,
) -> laravel::Result<()> {
    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    let ids = Channel::query()
        .filter(Channel::playlist_id.eq(playlist.id))
        .filter(Channel::is_vod.eq(true) & Channel::enabled.eq(true) & Channel::source_id.is_not_null())
        .when(!force, |query| query.filter(Channel::last_metadata_fetch.is_null()))
        .order_by(Channel::id.asc())
        .pluck(Channel::id)
        .await?;

    if ids.is_empty() {
        tracing::info!("No VOD channels to process for playlist ID {}", playlist.id);
        set_status(playlist.id, "completed", None, 100.0, &timezone).await?;
        // Still finish, so the TMDB lookup and STRM sync run
        return finish(playlist.id, sync_run_id, 0, 0).await;
    }

    set_status(playlist.id, "processing", Some(None), 0.0, &timezone).await?;
    if let Some(user_id) = notifications::existing_user(playlist.user_id).await? {
        Notification::info()
            .title("VOD Sync Started")
            .body(format!(
                "Processing {} VOD channels for playlist: {}. This may take a while.",
                ids.len(),
                playlist.name
            ))
            .send_to(user_id)
            .await?;
    }
    let chunks: Vec<Vec<i64>> = ids.chunks(CHUNK_SIZE).map(<[i64]>::to_vec).collect();
    tracing::info!(
        "Starting chunked VOD processing for playlist ID {}: {} channels in {} chunks",
        playlist.id,
        ids.len(),
        chunks.len()
    );
    dispatch_fetch(
        playlist.id,
        chunks,
        false,
        force,
        json!({"sync_run_id": sync_run_id}),
        timezone_name,
    )
    .await
}

/// `ProcessVodChannels::fetchNamedChannels()`: one run per playlist of the named channels (each
/// has its own provider), which notifies the playlist's owner instead of finishing a playlist
/// run. `force` fetches channels fetched before again.
pub async fn process_named(channel_ids: &[i64], force: bool, timezone_name: Option<String>) -> laravel::Result<()> {
    let channels = Channel::query()
        .filter(Channel::id.is_in(channel_ids.to_vec()) & Channel::playlist_id.is_not_null())
        .order_by(Channel::id.asc())
        .get()
        .await?;
    let mut by_playlist: Vec<(i64, Vec<i64>)> = Vec::new();
    for channel in channels {
        let playlist_id = channel.playlist_id.unwrap_or_default();
        match by_playlist.iter_mut().find(|(id, _)| *id == playlist_id) {
            Some((_, ids)) => ids.push(channel.id),
            None => by_playlist.push((playlist_id, vec![channel.id])),
        }
    }
    for (playlist_id, ids) in by_playlist {
        let playlist = Playlist::query().filter(Playlist::id.eq(playlist_id)).first().await?;
        let xtream = xtream_connection::connection(playlist_id).await?;
        let (Some(playlist), Some(_)) = (playlist, xtream) else {
            tracing::error!("Xtream service initialization failed for playlist ID {playlist_id}");
            continue;
        };
        // `RustWorker::fetchVodMetadataItems()`
        let chunks = ids.chunks(CHUNK_SIZE).map(<[i64]>::to_vec).collect();
        let context = json!({
            "sync_run_id": null,
            "items": true,
            "notify_user_id": playlist.user_id,
            "channel_ids": ids,
        });
        dispatch_fetch(playlist.id, chunks, true, force, context, timezone_name.clone()).await?;
    }
    Ok(())
}

/// `RustWorker::pushVodMetadata()`.
async fn dispatch_fetch(
    playlist_id: i64,
    chunks: Vec<Vec<i64>>,
    items: bool,
    refresh: bool,
    context: Value,
    timezone_name: Option<String>,
) -> laravel::Result<()> {
    let settings = GeneralSettings::load().await?;
    let xtream = xtream_connection::connection(playlist_id).await?;
    let rate_limited = match &xtream {
        Some(xtream) => xtream_connection::is_rate_limited(xtream).await,
        None => false,
    };
    FetchVodMetadata {
        options: Options {
            playlist_id,
            chunks,
            xtream,
            rate_limited,
            throttle: xtream_connection::provider_throttle(&settings),
            batch_concurrency: crate::config::editor().queue_max_processes(),
            items,
            refresh,
            prefer_tmdb: false,
        },
        timezone: timezone_name,
        context,
    }
    .dispatch()
    .await?;
    Ok(())
}

/// `VodMetadataFetched::handle()` (`outcome` is the run's error when it failed): the fetch
/// recorded ([`record_fetch`]), then `ProcessVodChannelsComplete`.
pub async fn fetched(playlist_id: i64, context: &Value, outcome: Result<&Outcome, &str>) -> laravel::Result<()> {
    let Some((attempted, failed)) = record_fetch(playlist_id, context, outcome).await? else {
        return Ok(());
    };
    let sync_run_id = context.get("sync_run_id").filter(|id| php::truthy(id)).map(php::int);
    finish(playlist_id, sync_run_id, attempted, failed).await
}

/// `VodMetadataFetched::handle()` up to `ProcessVodChannelsComplete`: the release years and the
/// provider's outcome, then the fetch actions' toast and TMDB lookup for named channels, or a
/// warning about a stopped chunk. The attempted and failed counts to finish with, unless
/// nothing follows (named channels, the playlist gone).
pub async fn record_fetch(
    playlist_id: i64,
    context: &Value,
    outcome: Result<&Outcome, &str>,
) -> laravel::Result<Option<(u64, u64)>> {
    let Some(playlist) = Playlist::query().filter(Playlist::id.eq(playlist_id)).first().await? else {
        return Ok(None);
    };
    let items = context.get("items").is_some_and(php::truthy);
    match outcome {
        Err(message) => {
            tracing::error!(playlist_id, error = message, "VOD metadata: Rust worker run failed");
            Ok((!items).then_some((0, 0)))
        }
        Ok(outcome) => {
            record_outcome(playlist_id, outcome).await?;
            if items {
                finish_items(context, outcome).await?;
                return Ok(None);
            }
            warn_about_failed_chunks(&playlist, outcome.failed_chunks, outcome.total_chunks).await?;
            Ok(Some((outcome.attempted, outcome.failed)))
        }
    }
}

/// The years `Channel::fetchMetadata()` parses from release dates, and a promoted fallback URL
/// or a rate-limit cooldown.
pub async fn record_outcome(playlist_id: i64, outcome: &Outcome) -> laravel::Result<()> {
    let timezone = GeneralSettings::load().await?.timezone();
    on_demand::set_release_years(playlist_id, &outcome.release_dates, &timezone).await?;
    let xtream = xtream_connection::connection(playlist_id).await?;
    on_demand::record_provider_outcome(
        playlist_id,
        xtream.as_ref(),
        outcome.promoted_url.as_deref(),
        outcome.cooldown_started,
        &timezone,
    )
    .await
}

/// `VodMetadataFetched::finishItems()`: a TMDB lookup of the enabled channels
/// `fetchMetadata()` succeeded for, and the single-channel job's toast (a summary for several).
async fn finish_items(context: &Value, outcome: &Outcome) -> laravel::Result<()> {
    let succeeded = outcome.succeeded_ids.clone().unwrap_or_default();
    if !succeeded.is_empty() && GeneralSettings::load().await?.bool("tmdb_auto_lookup_on_import", false) {
        let enabled = Channel::query()
            .filter(Channel::id.is_in(succeeded.clone()) & Channel::enabled.eq(true))
            .order_by(Channel::id.asc())
            .pluck(Channel::id)
            .await?;
        if !enabled.is_empty() {
            follow_ups::run(vec![FollowUp::TmdbLookup(TmdbLookup {
                scope: Scope {
                    vod_channel_ids: Some(enabled.into_iter().map(|id| json!(id)).collect()),
                    ..Scope::default()
                },
                send_completion_notification: false,
                ..TmdbLookup::default()
            })])
            .await?;
        }
    }

    let notify_user_id = context.get("notify_user_id").filter(|id| !id.is_null()).map(php::int);
    let Some(user_id) = notifications::existing_user(notify_user_id).await? else {
        return Ok(());
    };
    let channel_ids: Vec<i64> = context
        .get("channel_ids")
        .and_then(Value::as_array)
        .map(|ids| ids.iter().map(php::int).collect())
        .unwrap_or_default();
    let single = match channel_ids.as_slice() {
        [id] => Channel::query().filter(Channel::id.eq(*id)).first().await?,
        _ => None,
    };
    let rate_limited = outcome.failed_chunks > 0;
    let notification = match (rate_limited, single) {
        (true, Some(channel)) => Notification::danger().title("VOD Processing Error").body(format!(
            "Failed to process VOD data for channel: {}. Error: Xtream account rate limited.",
            channel.name.unwrap_or_default()
        )),
        (true, None) => Notification::danger()
            .title(lang::get("VOD Processing Error"))
            .body(lang::trans(
                "The Xtream account is rate limited: VOD data was processed for :done of :total channels.",
                &[("done", &succeeded.len()), ("total", &channel_ids.len())],
            )),
        (false, Some(channel)) => Notification::success().title("VOD Channel Processed").body(format!(
            "Successfully processed VOD data for channel: {}",
            channel.name.unwrap_or_default()
        )),
        (false, None) => Notification::success()
            .title(lang::get("VOD Channels Processed"))
            .body(lang::trans(
                "Processed VOD data for :count channels.",
                &[("count", &channel_ids.len())],
            )),
    };
    notification.send_to(user_id).await?;
    Ok(())
}

/// `warnAboutFailedChunks()`: the chunk a rate limit stopped.
async fn warn_about_failed_chunks(playlist: &Playlist, failed: u64, total: usize) -> laravel::Result<()> {
    if failed == 0 {
        return Ok(());
    }
    let error = lang::trans(
        ":failed of :total VOD chunk(s) failed while processing \":playlist\". Successfully processed channels were kept; failed ones will be retried on the next sync.",
        &[("failed", &failed), ("total", &total), ("playlist", &playlist.name)],
    );
    tracing::warn!("{error}");
    if let Some(user_id) = notifications::existing_user(playlist.user_id).await? {
        Notification::warning()
            .title(lang::trans(
                "VOD sync completed with errors on \":playlist\"",
                &[("playlist", &playlist.name)],
            ))
            .body(error)
            .send_to(user_id)
            .await?;
    }
    Ok(())
}

/// `ProcessVodChannelsComplete::handle()`: the playlist's VOD status and the outcome's
/// notification, then a sync run's phase completes, or the TMDB lookup and STRM sync follow. A
/// run whose every attempted fetch failed keeps an error on the playlist.
async fn finish(playlist_id: i64, sync_run_id: Option<i64>, attempted: u64, failed: u64) -> laravel::Result<()> {
    let Some(playlist) = Playlist::query().filter(Playlist::id.eq(playlist_id)).first().await? else {
        return Ok(());
    };
    let timezone = GeneralSettings::load().await?.timezone();
    let all_failed = attempted > 0 && failed >= attempted;
    let partially_failed = !all_failed && failed > 0;
    let error = all_failed.then(|| {
        format!(
            "VOD metadata sync completed, but all {attempted} attempted channel(s) failed to fetch metadata from the provider."
        )
    });
    set_status(playlist.id, "completed", Some(error), 100.0, &timezone).await?;
    tracing::info!("Completed processing VOD channels for playlist ID {}", playlist.id);

    let with_errors = || {
        lang::trans(
            "VOD sync completed with errors on \":playlist\"",
            &[("playlist", &playlist.name)],
        )
    };
    let notification = if all_failed {
        Notification::danger().title(with_errors()).body(lang::trans(
            "All :count attempted VOD metadata fetch(es) failed. Previously fetched metadata was kept; nothing new was retrieved.",
            &[("count", &attempted)],
        ))
    } else if partially_failed {
        Notification::warning().title(with_errors()).body(lang::trans(
            ":failed of :attempted VOD metadata fetch(es) failed. Successful channels were kept; failed ones will be retried on the next sync.",
            &[("failed", &failed), ("attempted", &attempted)],
        ))
    } else {
        Notification::success()
            .title(lang::get("VOD Sync Completed"))
            .body(lang::trans(
                "VOD sync completed successfully for playlist \":playlist\".",
                &[("playlist", &playlist.name)],
            ))
    };
    if let Some(user_id) = notifications::existing_user(playlist.user_id).await? {
        notification.send_to(user_id).await?;
    }

    if let Some(sync_run_id) = sync_run_id {
        tracing::info!("VOD Complete: Handing off to SyncPipeline. run={sync_run_id}");
        CompleteSyncPhase {
            sync_run_id,
            phase: SyncRunPhase::VodMetadata,
        }
        .dispatch()
        .await?;
        return Ok(());
    }

    // The TMDB lookup, then the playlist's find & replace rules and STRM sync
    let mut after = Vec::new();
    if auto_sync_vod_stream_files(playlist.id).await? {
        tracing::info!("VOD Complete: Queuing STRM sync for playlist ID {}", playlist.id);
        after.push(FollowUp::FindReplace {
            playlist_id: playlist.id,
        });
        after.push(FollowUp::VodStrm(StrmScope {
            playlist_id: Some(playlist.id),
            notify: true,
            ..StrmScope::default()
        }));
    }
    let steps = if GeneralSettings::load().await?.bool("tmdb_auto_lookup_on_import", false) {
        tracing::info!("VOD Complete: Queuing bulk TMDB fetch for playlist ID {}", playlist.id);
        std::iter::once(FollowUp::TmdbLookup(TmdbLookup {
            scope: Scope {
                vod_playlist_id: Some(playlist.id),
                ..Scope::default()
            },
            user_id: playlist.user_id,
            send_completion_notification: false,
            ..TmdbLookup::default()
        }))
        .chain(after)
        .collect()
    } else {
        after
    };
    follow_ups::run(steps).await
}

/// The playlist's `auto_sync_vod_stream_files`.
async fn auto_sync_vod_stream_files(playlist_id: i64) -> laravel::Result<bool> {
    let enabled = laravel::db::table("playlists")
        .select(["auto_sync_vod_stream_files"])
        .filter(laravel::db::col("id").eq(playlist_id))
        .first::<(Option<bool>,)>()
        .await?
        .and_then(|(enabled,)| enabled);
    Ok(enabled.unwrap_or(false))
}

/// `$playlist->update([...])` of the VOD status: `processing.vod_processing` (on while
/// processing), `status`, `errors` (when given) and `vod_progress`, touching `updated_at` only
/// when one changed.
async fn set_status(
    playlist_id: i64,
    status: &str,
    errors: Option<Option<String>>,
    vod_progress: f64,
    timezone: &TimeZone,
) -> laravel::Result<()> {
    // Re-read: a fetch may have moved the progress since the caller loaded the playlist
    let Some(playlist) = Playlist::query().filter(Playlist::id.eq(playlist_id)).first().await? else {
        return Ok(());
    };
    // `[...$playlist->processing ?? [], 'vod_processing' => ...]`
    let mut processing = match playlist.processing.clone() {
        Some(Value::Object(fields)) => fields,
        _ => serde_json::Map::new(),
    };
    let vod_processing = status == "processing";
    let processing_changed = processing.get("vod_processing") != Some(&Value::Bool(vod_processing));
    processing.insert("vod_processing".into(), Value::Bool(vod_processing));

    let mut values = Values::new();
    let mut dirty = false;
    if processing_changed || !matches!(playlist.processing, Some(Value::Object(_))) {
        values = values.set("processing", Value::Object(processing));
        dirty = true;
    }
    if playlist.status != status {
        values = values.set("status", status);
        dirty = true;
    }
    if let Some(errors) = errors
        && playlist.errors != errors
    {
        values = values.set("errors", errors);
        dirty = true;
    }
    if playlist.vod_progress != vod_progress {
        values = values.set("vod_progress", vod_progress);
        dirty = true;
    }
    if dirty {
        Playlist::query()
            .filter(Playlist::id.eq(playlist_id))
            .update_values(values.set("updated_at", app_time::to_second(app_time::now(timezone))))
            .await?;
    }
    Ok(())
}
