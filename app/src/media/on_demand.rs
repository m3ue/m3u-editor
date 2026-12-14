//! On-demand metadata, as a request needs it right away (`Channel::fetchMetadata()`,
//! `Series::fetchMetadata()` and `FetchTmdbIds::processVodChannel()` /
//! `processSingleSeries()` called inline): the worker's own fetches run for the one item, then
//! what the editor's callbacks did after a fetch (release years, a promoted fallback URL, the
//! account's cooldown, the queued TMDB lookup).

use laravel::db::{self, col};
use laravel::time::tz::TimeZone;
use serde_json::{Value, json};

use crate::jobs::fetch_tmdb_ids::FetchTmdbIds;
use crate::media::tmdb::client::Config;
use crate::media::tmdb::ids::{Lookup, Options as TmdbOptions};
use crate::media::{series_metadata, vod_metadata};
use crate::playlist::xtream_connection;
use crate::support::json;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, php_datetime};

/// The provider's rate-limit cooldown stopped the fetch (`XtreamRateLimitedException`).
#[derive(Debug)]
pub struct RateLimited;

impl std::fmt::Display for RateLimited {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("The Xtream account is rate limited")
    }
}

impl std::error::Error for RateLimited {}

/// How a VOD fetch runs.
pub struct VodFetch {
    pub refresh: bool,
    pub skip_tmdb: bool,
    pub prefer_tmdb: bool,
}

/// `Channel::fetchMetadata($refresh, $skipTmdb, $preferTmdb)` for one VOD channel: whether it
/// succeeded, or the cooldown that stopped it.
pub async fn vod(
    channel_id: i64,
    playlist_id: i64,
    enabled: bool,
    fetch: VodFetch,
    settings: &GeneralSettings,
    timezone: &TimeZone,
) -> laravel::Result<Result<bool, RateLimited>> {
    let xtream = xtream_connection::connection(playlist_id).await?;
    let rate_limited = match &xtream {
        Some(xtream) => xtream_connection::is_rate_limited(xtream).await,
        None => false,
    };
    let options = vod_metadata::Options {
        playlist_id,
        chunks: vec![vec![channel_id]],
        xtream: xtream.clone(),
        rate_limited,
        throttle: xtream_connection::provider_throttle(settings),
        batch_concurrency: 1,
        items: true,
        refresh: fetch.refresh,
        prefer_tmdb: fetch.prefer_tmdb,
    };
    let outcome = vod_metadata::fetch(&options, timezone).await?;
    set_release_years(playlist_id, &outcome.release_dates, timezone).await?;
    record_provider_outcome(
        playlist_id,
        xtream.as_ref(),
        outcome.promoted_url.as_deref(),
        outcome.cooldown_started,
        timezone,
    )
    .await?;
    if outcome.failed_chunks > 0 {
        return Ok(Err(RateLimited));
    }
    let succeeded = outcome.succeeded_ids.unwrap_or_default().contains(&channel_id);
    if succeeded && !fetch.skip_tmdb && enabled && settings.bool("tmdb_auto_lookup_on_import", false) {
        queue_tmdb_lookup(vec![channel_id], Vec::new(), fetch.refresh, settings).await?;
    }
    Ok(Ok(succeeded))
}

/// How a series fetch runs.
pub struct SeriesFetch {
    pub refresh: bool,
    pub dispatch_tmdb: bool,
    pub prefer_tmdb: bool,
}

/// `Series::fetchMetadata(refresh:, sync: false, dispatchTmdb:, preferTmdb:)` for one series:
/// whether it fetched new data, or the cooldown that stopped it.
pub async fn series(
    series_id: i64,
    playlist_id: i64,
    enabled: bool,
    fetch: SeriesFetch,
    settings: &GeneralSettings,
    timezone: &TimeZone,
) -> laravel::Result<Result<bool, RateLimited>> {
    #[derive(db::FromRow)]
    struct Owner {
        user_id: i64,
        preserve_series_metadata: Option<bool>,
    }
    let owner: Option<Owner> = db::table("playlists")
        .filter(col("id").eq(playlist_id))
        .select(["user_id", "preserve_series_metadata"])
        .first()
        .await?;
    let Some(owner) = owner else {
        return Ok(Ok(false));
    };
    let xtream = xtream_connection::connection(playlist_id).await?;
    let rate_limited = match &xtream {
        Some(xtream) => xtream_connection::is_rate_limited(xtream).await,
        None => false,
    };
    let options = series_metadata::Options {
        playlist_id,
        user_id: Some(owner.user_id),
        total: 1,
        xtream: xtream.clone(),
        rate_limited,
        preserve_series_metadata: owner.preserve_series_metadata.unwrap_or(false),
        overwrite_existing: false,
        abort_on_failure: false,
        throttle: xtream_connection::provider_throttle(settings),
        series_ids: Some(vec![series_id]),
        refresh: fetch.refresh,
        prefer_tmdb: fetch.prefer_tmdb,
    };
    let outcome = series_metadata::sync(&options, timezone).await?;
    record_provider_outcome(
        playlist_id,
        xtream.as_ref(),
        outcome.promoted_url.as_deref(),
        outcome.cooldown_started,
        timezone,
    )
    .await?;
    if outcome.rate_limited {
        return Ok(Err(RateLimited));
    }
    let fetched = outcome.fetched_ids.unwrap_or_default().contains(&series_id);
    if fetched && fetch.dispatch_tmdb && enabled && settings.bool("tmdb_auto_lookup_on_import", false) {
        queue_tmdb_lookup(Vec::new(), vec![series_id], fetch.refresh, settings).await?;
    }
    Ok(Ok(fetched))
}

/// `VodMetadataFetched::setReleaseYears()`: a year for each channel that had none, from its
/// release date as PHP's `DateTime` reads it.
pub(crate) async fn set_release_years(
    playlist_id: i64,
    release_dates: &std::collections::HashMap<String, String>,
    timezone: &TimeZone,
) -> laravel::Result<()> {
    let today = app_time::instant().to_zoned_datetime(timezone.clone()).date();
    for (channel_id, release_date) in release_dates {
        let Some(year) = php_datetime::year(release_date, today) else {
            tracing::warn!("Unable to parse release date \"{release_date}\" for VOD {channel_id}");
            continue;
        };
        let Ok(channel_id) = channel_id.parse::<i64>() else {
            continue;
        };
        db::table("channels")
            .filter(col("id").eq(channel_id) & col("playlist_id").eq(playlist_id))
            .update(db::values! { year: year.to_string() })
            .await?;
    }
    Ok(())
}

/// `recordProviderOutcome()`: a fallback URL that answered becomes the primary, and a 429
/// starts the account's cooldown.
pub(crate) async fn record_provider_outcome(
    playlist_id: i64,
    xtream: Option<&vod_metadata::Xtream>,
    promoted_url: Option<&str>,
    cooldown_started: bool,
    timezone: &TimeZone,
) -> laravel::Result<()> {
    if let Some(url) = promoted_url.filter(|url| !url.trim().is_empty()) {
        xtream_connection::promote_url(playlist_id, url, timezone).await?;
    }
    if cooldown_started && let Some(xtream) = xtream {
        xtream_connection::start_rate_limit_cooldown(xtream).await;
    }
    Ok(())
}

/// `TmdbService::rustConfig()`: the API key and its settings, or `None` without a key.
pub fn tmdb_config(settings: &GeneralSettings) -> Option<Config> {
    let api_key = settings.string("tmdb_api_key").filter(|key| !key.is_empty())?;
    Some(Config {
        api_key,
        language: settings.string("tmdb_language").unwrap_or_else(|| "en-US".into()),
        rate_limit: settings.value("tmdb_rate_limit").map_or(40, json::int),
        base_url: crate::config::editor().tmdb_base_url,
    })
}

/// `FetchTmdbIds::rustOptions()` for named channels and series.
pub fn tmdb_options(
    settings: &GeneralSettings,
    channel_ids: Vec<i64>,
    series_ids: Vec<i64>,
    overwrite_existing: bool,
    backfill_enrichment: bool,
) -> Option<TmdbOptions> {
    let tmdb = tmdb_config(settings)?;
    let patterns = |name: &str| crate::playlist::output::items(settings.value(name));
    Some(TmdbOptions {
        kind: String::new(),
        playlist_id: 0,
        channel_ids: Some(channel_ids),
        series_ids: Some(series_ids),
        user_id: None,
        lookup_scope: "enabled".into(),
        overwrite_existing,
        backfill_enrichment,
        auto_create_groups: settings.bool("tmdb_auto_create_groups", false),
        vod_name_filter_enabled: settings.bool("vod_stream_file_sync_name_filter_enabled", false),
        vod_name_filter_patterns: patterns("vod_stream_file_sync_name_filter_patterns"),
        series_name_filter_enabled: settings.bool("stream_file_sync_name_filter_enabled", false),
        series_name_filter_patterns: patterns("stream_file_sync_name_filter_patterns"),
        tmdb,
        confidence_threshold: settings.value("tmdb_confidence_threshold").map_or(70, json::int),
    })
}

/// `FetchTmdbIds::processVodChannel()` / `processSingleSeries()` with `backfillEnrichment`:
/// the item's TMDB lookup and enrichment, now.
pub async fn enrich_now(
    channel_ids: Vec<i64>,
    series_ids: Vec<i64>,
    settings: &GeneralSettings,
    timezone: &TimeZone,
) -> laravel::Result<()> {
    let Some(options) = tmdb_options(settings, channel_ids, series_ids, false, true) else {
        return Ok(());
    };
    let mut lookup = Lookup::new(&options, timezone);
    if let Err(message) = lookup.run().await {
        tracing::warn!("On-demand TMDB enrichment failed: {message}");
    }
    Ok(())
}

/// `dispatch(new FetchTmdbIds(vodChannelIds: / seriesIds:, sendCompletionNotification: false))`:
/// the lookup queued on the worker, its completion reported to the editor as the editor's
/// own dispatch would.
async fn queue_tmdb_lookup(
    channel_ids: Vec<i64>,
    series_ids: Vec<i64>,
    overwrite_existing: bool,
    settings: &GeneralSettings,
) -> laravel::Result<()> {
    let vod_playlist_ids = touched_playlists("channels", &channel_ids).await?;
    let series_playlist_ids = touched_playlists("series", &series_ids).await?;
    let Some(options) = tmdb_options(settings, channel_ids, series_ids, overwrite_existing, false) else {
        return Ok(());
    };
    FetchTmdbIds {
        options,
        timezone: Some(settings.timezone_name()),
        context: json!({
            "sync_run_id": null,
            "completion_phase": null,
            "batched": false,
            "send_completion_notification": false,
            "user_id": null,
            "vod_playlist_ids": vod_playlist_ids,
            "series_playlist_ids": series_playlist_ids,
            "post_completion": null,
        }),
    }
    .dispatch()
    .await?;
    Ok(())
}

/// The playlists the items belong to (`resolveTouched*PlaylistIds()`).
async fn touched_playlists(table: &str, ids: &[i64]) -> laravel::Result<Vec<Value>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let playlists: Vec<Option<i64>> = db::table(table)
        .filter(col("id").is_in(ids.to_vec()))
        .distinct()
        .pluck("playlist_id")
        .await?;
    Ok(playlists.into_iter().flatten().map(Value::from).collect())
}
