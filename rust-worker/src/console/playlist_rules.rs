use std::path::PathBuf;

use laravel::console::{Console, command};
use serde_json::{Value, json};

use crate::playlist::rules::{self, EnableRule, FindReplaceRule};
use crate::support::app_time;

/// Run a playlist's find & replace rules now, without queueing (for local testing). The rules
/// file holds the playlist's `find_replace_rules` JSON.
#[command("playlist:find-replace")]
pub async fn find_replace(
    playlist_id: i64,
    user_id: i64,
    rules: PathBuf,
    console: &mut Console,
) -> laravel::Result<()> {
    let rules: Vec<FindReplaceRule> = serde_json::from_slice(&std::fs::read(rules)?)?;
    match rules::find_replace(playlist_id, user_id, &rules, &app_time::timezone(None)).await {
        Ok(counts) => console.success(json!(counts).to_string()),
        Err(message) => console.error(message),
    }
    Ok(())
}

/// Run a playlist's channel enable/disable rules now, without queueing (for local testing).
#[command("playlist:enable-rules")]
pub async fn enable_rules(playlist_id: i64, rules: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let rules: Vec<EnableRule> = serde_json::from_slice(&std::fs::read(rules)?)?;
    match rules::channel_enable_rules(playlist_id, &rules, &app_time::timezone(None)).await {
        Ok(counts) => console.success(json!(counts).to_string()),
        Err(message) => console.error(message),
    }
    Ok(())
}

/// Run a playlist's sort rules now, without queueing (for local testing).
#[command("playlist:sort-alpha")]
pub async fn sort_alpha(playlist_id: i64, rules: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let rules: Vec<rules::SortRule> = serde_json::from_slice(&std::fs::read(rules)?)?;
    match rules::sort_alpha(playlist_id, &rules, &app_time::timezone(None)).await {
        Ok(counts) => console.success(json!(counts).to_string()),
        Err(message) => console.error(message),
    }
    Ok(())
}

/// Run a channel merge now, without queueing (for local testing). The file holds the
/// `MergeChannels` job's properties, as the editor sends them.
#[command("playlist:merge")]
pub async fn merge(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::playlist::channel_merge::Options = serde_json::from_slice(&std::fs::read(options)?)?;
    let counts = crate::playlist::channel_merge::merge(&options, &app_time::timezone(None)).await?;
    console.success(json!(counts).to_string());
    Ok(())
}

/// Sync one Custom Playlist Sync rule now, without queueing (for local testing). The file
/// holds `AutoSyncGroupsToCustomPlaylist::rustOptions()`.
#[command("playlist:custom-sync")]
pub async fn custom_sync(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::custom_playlist::group_sync::Options = serde_json::from_slice(&std::fs::read(options)?)?;
    match crate::custom_playlist::group_sync::sync(&options).await {
        Ok(counts) => console.success(json!(counts).to_string()),
        Err(message) => console.error(message),
    }
    Ok(())
}

/// Finish a Custom Playlist Sync rule the worker synced outside the pipeline (the config prune,
/// the notification, the custom playlist's processing rules), from the job the editor queued
/// (`{options, context: {rule}}`), as the queued job does once its sync ran (for local testing).
#[command("playlist:custom-sync-finish")]
pub async fn custom_sync_finish(queued: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let queued: Value = serde_json::from_slice(&std::fs::read(queued)?)?;
    let rule: crate::custom_playlist::auto_sync::Rule = serde_json::from_value(queued["context"]["rule"].clone())?;
    let active_group_ids: Vec<i64> =
        serde_json::from_value(queued["options"]["active_group_ids"].clone()).unwrap_or_default();
    match crate::custom_playlist::auto_sync::finish(&rule, &active_group_ids).await? {
        Ok(()) => console.success("finished"),
        Err(message) => console.error(message),
    }
    Ok(())
}

/// Probe a playlist's live channels now, without queueing or callbacks (for local testing).
/// The file holds `ProbeChannelStreams::rustOptions()`.
#[command("playlist:probe-live")]
pub async fn probe_live(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::playlist::stream_probe::LiveOptions = serde_json::from_slice(&std::fs::read(options)?)?;
    let timezone = app_time::timezone(None);
    let ids = crate::playlist::stream_probe::live_channel_ids(&options).await?;
    crate::playlist::stream_probe::probe_live_channels(&options, &ids, &timezone).await?;
    console.success(json!({"total": ids.len()}).to_string());
    Ok(())
}

/// Probe a playlist's VOD channels or episodes now, without queueing or callbacks (for local
/// testing). The file holds `ProbeStreams::rustOptions()`.
#[command("playlist:probe-vod")]
pub async fn probe_vod(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::playlist::stream_probe::VodOptions = serde_json::from_slice(&std::fs::read(options)?)?;
    let timezone = app_time::timezone(None);
    let plan = crate::playlist::stream_probe::plan_vod(&options, &timezone).await?;
    let run = crate::playlist::stream_probe::probe_vod(&options, plan, &timezone).await?;
    console.success(json!(run).to_string());
    Ok(())
}

/// Sync a playlist's VOD STRM files now, without queueing or callbacks (for local testing).
/// The file holds `SyncVodStrmFiles::rustOptions()`.
#[command("playlist:sync-vod-strm")]
pub async fn sync_vod_strm(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::playlist::strm_sync::VodOptions = serde_json::from_slice(&std::fs::read(options)?)?;
    let counts = crate::playlist::strm_sync::sync_vod(&options, &app_time::timezone(None)).await?;
    console.success(json!(counts).to_string());
    Ok(())
}

/// Sync a playlist's series STRM files now, without queueing or callbacks (for local
/// testing). The file holds `SyncSeriesStrmFiles::rustOptions()`.
#[command("playlist:sync-series-strm")]
pub async fn sync_series_strm(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::playlist::strm_sync::SeriesOptions = serde_json::from_slice(&std::fs::read(options)?)?;
    let counts = crate::playlist::strm_sync::sync_series(&options, &app_time::timezone(None)).await?;
    console.success(json!(counts).to_string());
    Ok(())
}

/// Fetch a playlist's VOD metadata now, without queueing or callbacks (for local testing).
/// The file holds the options `ProcessVodChannels` sends.
#[command("playlist:fetch-vod-metadata")]
pub async fn fetch_vod_metadata(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::media::vod_metadata::Options = serde_json::from_slice(&std::fs::read(options)?)?;
    let outcome = crate::media::vod_metadata::fetch(&options, &app_time::timezone(None)).await?;
    console.success(json!(outcome).to_string());
    Ok(())
}

/// Plan a VOD or series metadata fetch now, with the queue faked (for the parity suite): the
/// options of the `playlist.fetch-*-metadata` run its entry would queue, written to `out` (its
/// context to `out.context`), with a batch concurrency of 1. `vod`: a playlist's due movies;
/// `vod-items`: the channels `ids` names (comma-separated), fetched again with `flag` 1;
/// `series`: a playlist's eligible series, all of them with `flag` 1, for a sync run with
/// `pipeline` 1; `series-items`: the series `ids` names, `flag` 1 overwriting.
#[command("playlist:metadata-plan")]
pub async fn metadata_plan(
    kind: String,
    playlist_id: i64,
    out: PathBuf,
    ids: Option<String>,
    flag: Option<i64>,
    pipeline: Option<i64>,
    console: &mut Console,
) -> laravel::Result<()> {
    use crate::jobs::{FetchSeriesMetadata, FetchVodMetadata};
    use crate::media::series_sync::{self, Request};
    use crate::media::vod_sync;
    use crate::models::Playlist;

    let queue = laravel::queue::fake();
    let ids: Vec<i64> = ids
        .unwrap_or_default()
        .split(',')
        .filter_map(|id| id.trim().parse().ok())
        .collect();
    let flag = flag.unwrap_or(0) == 1;
    let Some(playlist) = Playlist::query().filter(Playlist::id.eq(playlist_id)).first().await? else {
        console.error(format!("playlist {playlist_id} not found"));
        return Ok(());
    };
    match kind.as_str() {
        "vod" => vod_sync::process_playlist(&playlist, None, false, None).await?,
        "vod-items" => vod_sync::process_named(&ids, flag, None).await?,
        "series" => {
            let request = Request {
                user_id: playlist.user_id,
                overwrite_existing: flag,
                ..Request::default()
            };
            let sync_run_id = (pipeline.unwrap_or(1) == 1).then_some(1);
            series_sync::fetch_playlist(&playlist, sync_run_id, &request, None).await?;
        }
        "series-items" => {
            let request = Request {
                notify: false,
                overwrite_existing: flag,
                sync_stream_files: Some(false),
                ..Request::default()
            };
            series_sync::process_named(&ids, &request, None).await?;
        }
        _ => {
            console.error(format!("unknown kind {kind}"));
            return Ok(());
        }
    }
    let (mut options, context) = if kind.starts_with("vod") {
        let pushed = queue.pushed::<FetchVodMetadata>();
        let Some(pushed) = pushed.first() else {
            console.error("nothing queued");
            return Ok(());
        };
        let job = pushed.job();
        (json!(job.options), job.context.clone())
    } else {
        let pushed = queue.pushed::<FetchSeriesMetadata>();
        let Some(pushed) = pushed.first() else {
            console.error("nothing queued");
            return Ok(());
        };
        let job = pushed.job();
        (json!(job.options), job.context.clone())
    };
    if kind.starts_with("vod") {
        options["batch_concurrency"] = json!(1);
    }
    std::fs::write(&out, options.to_string())?;
    let mut context_path = out.into_os_string();
    context_path.push(".context");
    std::fs::write(context_path, context.to_string())?;
    console.success(format!("planned {kind}"));
    Ok(())
}

/// Collect Dynamic Group rules' TMDB ids now, without queueing or callbacks (for local
/// testing). The file holds `{"tmdb": …, "rules": […]}` as the editor sends them.
#[command("playlist:dynamic-group-ids")]
pub async fn dynamic_group_ids(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: Value = serde_json::from_slice(&std::fs::read(options)?)?;
    let config: crate::media::tmdb::client::Config = serde_json::from_value(options["tmdb"].clone())?;
    let client = crate::media::tmdb::client::Client::new(config);
    let mut ids = serde_json::Map::new();
    for rule in options["rules"].as_array().cloned().unwrap_or_default() {
        let found = client
            .dynamic_group_ids(
                rule["type"].as_str().unwrap_or(""),
                rule["source"].as_str().unwrap_or(""),
                &rule["params"],
            )
            .await;
        ids.insert(rule["index"].to_string(), json!(found));
    }
    console.success(Value::Object(ids).to_string());
    Ok(())
}

/// Sync a playlist's Dynamic Groups now from collected TMDB ids (`playlist:dynamic-group-ids`'
/// output: each rule's ids by its index), outside the pipeline, without callbacks (for local
/// testing and the parity suite).
#[command("playlist:sync-dynamic-groups")]
pub async fn sync_dynamic_groups(playlist_id: i64, ids: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let output = std::fs::read_to_string(ids)?;
    let ids: std::collections::HashMap<String, Vec<String>> =
        serde_json::from_str(output.get(output.find('{').unwrap_or(0)..).unwrap_or_default())?;
    let callbacks = crate::support::callbacks::fake();
    crate::media::dynamic_groups::collected(playlist_id, None, Ok(&ids)).await?;
    for (job, data) in callbacks.take() {
        console.line(json!({"job": "callback", "callback": job, "data": data}).to_string());
    }
    console.success("dynamic groups synced");
    Ok(())
}

/// Fetch a playlist's series metadata now, without queueing or callbacks (for local testing).
/// The file holds the options `ProcessM3uImportSeriesEpisodes` sends.
#[command("playlist:fetch-series-metadata")]
pub async fn fetch_series_metadata(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::media::series_metadata::Options = serde_json::from_slice(&std::fs::read(options)?)?;
    let outcome = crate::media::series_metadata::sync(&options, &app_time::timezone(None)).await?;
    console.success(json!(outcome).to_string());
    Ok(())
}

/// Look up TMDB ids for a playlist's VOD channels or series now, without queueing or
/// callbacks (for local testing). The file holds the options `FetchTmdbIds` sends.
#[command("playlist:fetch-tmdb-ids")]
pub async fn fetch_tmdb_ids(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::media::tmdb::ids::Options = serde_json::from_slice(&std::fs::read(options)?)?;
    let timezone = app_time::timezone(None);
    let mut lookup = crate::media::tmdb::ids::Lookup::new(&options, &timezone);
    match lookup.run().await {
        Ok(()) => console.success(json!(lookup.counts).to_string()),
        Err(message) => console.error(message),
    }
    Ok(())
}

/// Resolve a lookup's scope and look up its TMDB ids now, without queueing or callbacks (for
/// local testing). The file holds the `scope` and `options` `FetchTmdbIds` sends.
#[command("playlist:lookup-tmdb-ids")]
pub async fn lookup_tmdb_ids(payload: PathBuf, console: &mut Console) -> laravel::Result<()> {
    #[derive(serde::Deserialize)]
    struct Payload {
        scope: crate::media::tmdb::scope::Scope,
        options: crate::media::tmdb::ids::Options,
    }
    let payload: Payload = serde_json::from_slice(&std::fs::read(payload)?)?;
    let resolved = payload.scope.resolve(payload.options).await?;
    let timezone = app_time::timezone(None);
    let mut lookup = crate::media::tmdb::ids::Lookup::new(&resolved.options, &timezone);
    match lookup.run().await {
        Ok(()) => console.success(json!(lookup.counts).to_string()),
        Err(message) => console.error(message),
    }
    Ok(())
}

/// Merge series across playlists now, without queueing or callbacks (for local testing). The
/// file holds `MergeEpisodes::rustOptions()`.
#[command("playlist:series-merge")]
pub async fn series_merge(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::playlist::series_merge::Options = serde_json::from_slice(&std::fs::read(options)?)?;
    let counts = crate::playlist::series_merge::merge(&options, &app_time::timezone(None)).await?;
    console.success(json!(counts).to_string());
    Ok(())
}

/// Rebuild a playlist's media source matches now, without queueing or callbacks (for local
/// testing).
#[command("playlist:media-source-match")]
pub async fn media_source_match(playlist_id: i64, console: &mut Console) -> laravel::Result<()> {
    let rebuilt = crate::media::source_match::rebuild_for_playlist(playlist_id, &app_time::timezone(None)).await?;
    console.success(json!(rebuilt).to_string());
    Ok(())
}

/// Run one Find & Replace job (or its reset) now, without queueing (for local testing). The
/// file holds the options the editor's job sends (`FindReplaceJob::rustOptions()`).
#[command("find-replace")]
pub async fn find_replace_job(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::playlist::find_replace::Options = serde_json::from_slice(&std::fs::read(options)?)?;
    match crate::playlist::find_replace::run(&options, &app_time::timezone(None)).await {
        Ok(counts) => console.success(json!(counts).to_string()),
        Err(message) => console.error(message),
    }
    Ok(())
}

/// Run a Channel Scrubber now, without queueing (for local testing): its start, checks and
/// finish, with the queue (the post-scan merge), the editor requests (the Plex DVR sync) and
/// broadcasts faked.
#[command("channel-scrubber:run")]
pub async fn run_channel_scrubber(scrubber_id: i64, console: &mut Console) -> laravel::Result<()> {
    let _queue = laravel::queue::fake();
    let _callbacks = crate::support::callbacks::fake();
    let _broadcasts = laravel::broadcast::fake();
    let timezone = app_time::timezone(None);
    let Some((options, started)) = crate::playlist::channel_scrubber::start(scrubber_id, &timezone).await? else {
        console.success("not started");
        return Ok(());
    };
    match crate::playlist::channel_scrubber::scrub(&options, &timezone).await {
        Ok(counts) => {
            crate::playlist::channel_scrubber::finish(&started, &counts, &timezone).await?;
            console.success(json!(counts).to_string());
        }
        Err(error) => {
            crate::playlist::channel_scrubber::fail(scrubber_id, &error.to_string(), &timezone).await?;
            console.error(error.to_string());
        }
    }
    Ok(())
}

/// Map a playlist's channels to an EPG now, without queueing (for local testing), as the
/// queued job does. The file holds the job `MapPlaylistChannelsToEpg` pushes.
#[command("epg:map-channels")]
pub async fn map_epg_channels(job: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let JobFile {
        options,
        timezone,
        context,
    } = JobFile::read(job)?;
    crate::jobs::MapEpgChannels {
        options,
        timezone,
        context,
    }
    .dispatch_sync()
    .await?;
    console.success("mapped");
    Ok(())
}

/// Build an EPG map's review candidates now, without queueing (for local testing), as the
/// panel's build queues them. The file holds `{"epg_map_id": .., "timezone": ..}`; the map is
/// marked building first, as `BuildEpgMapCandidatesJob` did.
#[command("epg:build-map-candidates")]
pub async fn build_epg_map_candidates(job: PathBuf, console: &mut Console) -> laravel::Result<()> {
    use laravel::db::Values;

    use crate::models::EpgMap;

    #[derive(serde::Deserialize)]
    struct Build {
        epg_map_id: i64,
        #[serde(default)]
        timezone: Option<String>,
    }

    let Build { epg_map_id, timezone } = serde_json::from_slice(&std::fs::read(job)?)?;
    let Some(map) = EpgMap::query().filter(EpgMap::id.eq(epg_map_id)).first().await? else {
        return Err(laravel::Error::msg(format!("EPG map {epg_map_id} not found")));
    };
    EpgMap::query()
        .filter(EpgMap::id.eq(map.id))
        .update_values(
            Values::new()
                .set("candidates_building", true)
                .set("candidates_progress", 0.0),
        )
        .await?;
    crate::jobs::BuildEpgMapCandidates {
        options: crate::epg::mapping::CandidateOptions::for_map(&map),
        timezone,
    }
    .dispatch_sync()
    .await?;
    console.success("built");
    Ok(())
}

/// Start an EPG map run now with the queue faked (for local testing), as the panel's run
/// queues it, and print the mapping it would queue as JSON. The file holds
/// `{"epg_id": .., "playlist_id": .., "epg_map_id": ..}`.
#[command("epg:start-map")]
pub async fn start_epg_map(job: PathBuf, console: &mut Console) -> laravel::Result<()> {
    use crate::jobs::{MapEpgChannels, StartEpgMap};

    #[derive(serde::Deserialize)]
    struct Start {
        epg_id: i64,
        #[serde(default)]
        playlist_id: Option<i64>,
        epg_map_id: i64,
    }

    let Start {
        epg_id,
        playlist_id,
        epg_map_id,
    } = serde_json::from_slice(&std::fs::read(job)?)?;
    let queue = laravel::queue::fake().only::<MapEpgChannels>();
    StartEpgMap {
        epg_id,
        playlist_id,
        epg_map_id,
        queued_at: laravel::time::Timestamp::now().as_microsecond() as f64 / 1_000_000.0,
    }
    .dispatch_sync()
    .await?;
    for pushed in queue.pushed::<MapEpgChannels>() {
        let mapping = pushed.job();
        console.line(
            json!({"options": mapping.options, "timezone": mapping.timezone, "context": mapping.context}).to_string(),
        );
    }
    Ok(())
}

/// Run a series category import and its finish now, with the queue faked (for local testing
/// and the parity suite): the outcome, with the series whose episodes it queued
/// (`queued_series_ids`). The file holds the options `SyncXtreamSeries` sends.
#[command("xtream:sync-series")]
pub async fn sync_xtream_series(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let queue = laravel::queue::fake();
    let options: crate::playlist::xtream_account::SeriesOptions = serde_json::from_slice(&std::fs::read(options)?)?;
    let outcome = crate::playlist::xtream_account::sync_series(&options, &app_time::timezone(None)).await?;
    crate::jobs::series_synced(options.playlist_id, &outcome, None).await?;
    let queued: Vec<i64> = queue
        .pushed::<crate::jobs::FetchSeriesMetadata>()
        .into_iter()
        .flat_map(|pushed| pushed.job().options.series_ids.clone().unwrap_or_default())
        .collect();
    let mut result = json!(outcome);
    result["queued_series_ids"] = json!(queued);
    console.success(result.to_string());
    Ok(())
}

/// Record a VOD metadata fetch now (`VodMetadataFetched` up to `ProcessVodChannelsComplete`),
/// with the queue faked (for the parity suite): the release years, the provider's outcome, and
/// the named channels' toast and TMDB lookup or a stopped chunk's warning. The output file
/// holds `playlist:fetch-vod-metadata`'s outcome; the context defaults to a run outside the
/// pipeline.
#[command("playlist:vod-metadata-fetched")]
pub async fn vod_metadata_fetched(
    playlist_id: i64,
    output: PathBuf,
    context: Option<PathBuf>,
    console: &mut Console,
) -> laravel::Result<()> {
    let _queue = laravel::queue::fake();
    let output = std::fs::read_to_string(output)?;
    let outcome: crate::media::vod_metadata::Outcome =
        serde_json::from_str(output.get(output.find('{').unwrap_or(0)..).unwrap_or_default())?;
    let context = match context {
        Some(path) => serde_json::from_slice(&std::fs::read(path)?)?,
        None => json!({"sync_run_id": null}),
    };
    crate::media::vod_sync::record_fetch(playlist_id, &context, Ok(&outcome)).await?;
    console.success(format!(
        "  Rust vod metadata attempted={} failed={} failed_chunks={}",
        outcome.attempted, outcome.failed, outcome.failed_chunks
    ));
    Ok(())
}

/// Run an `xtream.stats`, `xtream.refresh-profiles` or `xtream.dns-health` job now, without
/// queueing (for local testing): the calls and their finish (the DNS checks only print), with
/// the queue faked (a playlist save can queue the primary profile's refresh). The file holds
/// `{"job": ..., "data": ...}` as the editor pushes it.
#[command("xtream:account-calls")]
pub async fn xtream_account_calls(pushed: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let _queue = laravel::queue::fake();
    let pushed: Value = serde_json::from_slice(&std::fs::read(pushed)?)?;
    let data = &pushed["data"];
    let result = match pushed["job"].as_str() {
        Some("xtream.stats") => {
            let xtream: crate::media::vod_metadata::Xtream = serde_json::from_value(data["xtream"].clone())?;
            let outcome = crate::playlist::xtream_account::user_info(
                xtream.clone(),
                3,
                data["rate_limited"].as_bool().unwrap_or(false),
            )
            .await;
            crate::playlist::xtream_account::finish_stats(&data["context"], &xtream, &outcome).await?;
            json!(outcome)
        }
        Some("xtream.refresh-profiles") => {
            let profiles: Vec<crate::playlist::xtream_account::ProfileCall> =
                serde_json::from_value(data["profiles"].clone())?;
            let pause = data["pause"].as_bool().unwrap_or(false);
            let results = crate::playlist::xtream_account::refresh_profiles(&profiles, pause).await;
            crate::playlist::profiles::finish_refresh(&results, &profiles).await?;
            json!({"profiles": results})
        }
        Some("xtream.dns-health") => {
            let options = serde_json::from_value(data["options"].clone())?;
            json!(crate::playlist::xtream_account::check_all_urls(&options).await)
        }
        other => return Err(laravel::Error::msg(format!("not an account call job: {other:?}"))),
    };
    console.success(result.to_string());
    Ok(())
}

/// Unmerge now, without queueing (for local testing), as the queued job does. The file holds
/// the job `UnmergeChannels` / `UnmergeEpisodes` push.
#[command("unmerge")]
pub async fn unmerge(job: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let JobFile {
        options,
        timezone,
        context,
    } = JobFile::read(job)?;
    crate::jobs::Unmerge {
        options,
        timezone,
        context,
    }
    .dispatch_sync()
    .await?;
    console.success("unmerged");
    Ok(())
}

/// Duplicate a playlist now, without queueing (for local testing). The file holds the
/// options `DuplicatePlaylist` sends.
#[command("playlist:duplicate")]
pub async fn duplicate_playlist(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::playlist::duplicate::Options = serde_json::from_slice(&std::fs::read(options)?)?;
    match crate::playlist::duplicate::duplicate(&options, &app_time::timezone(None)).await {
        Ok(copied) => console.success(json!(copied).to_string()),
        Err(message) => console.error(message),
    }
    Ok(())
}

/// Sync a media server integration now, without queueing (for local testing): its start,
/// library sync and finish, with the queue (the source matching), the editor requests (the
/// TMDB lookup, the Plex DVR sync) and broadcasts faked. The file holds `integration_id`, the
/// sync's `batch_no` and optionally `now` (RFC 3339) for the sync and its finish.
#[command("media-server:run")]
pub async fn media_server_run(file: PathBuf, console: &mut Console) -> laravel::Result<()> {
    #[derive(serde::Deserialize)]
    struct Run {
        integration_id: i64,
        batch_no: String,
        #[serde(default)]
        now: Option<String>,
    }
    let run: Run = serde_json::from_slice(&std::fs::read(file)?)?;
    let _queue = laravel::queue::fake();
    let _callbacks = crate::support::callbacks::fake();
    let _broadcasts = laravel::broadcast::fake();
    let timezone = app_time::timezone(None);
    let server_sync = crate::media::server_sync::start(run.integration_id, run.batch_no, &timezone).await?;
    let Some(mut options) = server_sync else {
        console.success("not started");
        return Ok(());
    };
    options.now = run.now;
    match crate::media::server_sync::sync(&options, &timezone).await {
        Ok(outcome) => {
            crate::media::server_sync::finish(&options, &outcome, &timezone).await?;
            console.success(json!(outcome).to_string());
        }
        Err(error) => {
            crate::media::server_sync::job_failed(options.integration_id, &error.to_string(), &timezone).await?;
            console.error(error.to_string());
        }
    }
    Ok(())
}

/// Enforce the DVR retention policies now, without queueing (for local testing). The file
/// holds the options `DvrRetentionCleanup` sends (and optionally `now`).
#[command("dvr:retention")]
pub async fn dvr_retention(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::dvr::retention::Options = serde_json::from_slice(&std::fs::read(options)?)?;
    let missing = crate::dvr::retention::run_all(&options, &app_time::timezone(None)).await?;
    console.success(json!({"missing": missing}).to_string());
    Ok(())
}

/// Generate a network's schedule now, without queueing (for local testing). The file holds
/// the options `RegenerateNetworkSchedule` sends (and optionally `now`).
#[command("network:schedule")]
pub async fn network_schedule(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::network::schedule::Options = serde_json::from_slice(&std::fs::read(options)?)?;
    let programmes = crate::network::schedule::generate(&options, &app_time::timezone(None)).await?;
    console.success(json!({"programmes": programmes}).to_string());
    Ok(())
}

/// Run custom playlist add/detach chunks now, without queueing (for local testing). The file
/// holds the options the editor sends.
#[command("custom-playlist:items")]
pub async fn custom_playlist_items(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::custom_playlist::items::Options = serde_json::from_slice(&std::fs::read(options)?)?;
    console.success(json!(crate::custom_playlist::items::run(&options).await).to_string());
    Ok(())
}

/// Run a custom playlist add or detach now (`add-items`, `add-groups` or `detach-items`), its
/// chunk batch inline and its broadcasts faked (for local testing). The file holds
/// `{operation, request}`.
#[command("custom-playlist:edit")]
pub async fn custom_playlist_edit(input: PathBuf, console: &mut Console) -> laravel::Result<()> {
    use crate::custom_playlist::items::{self, Counts, Operation, Request};

    #[derive(serde::Deserialize)]
    struct Input {
        operation: String,
        request: Request,
    }

    let _broadcasts = laravel::broadcast::fake();
    let input: Input = serde_json::from_slice(&std::fs::read(input)?)?;
    let operation = match input.operation.as_str() {
        "add-items" => Operation::AddItems,
        "add-groups" => Operation::AddGroups,
        "detach-items" => Operation::Detach,
        other => {
            return Err(laravel::Error::msg(format!(
                "Unknown custom playlist operation {other}"
            )));
        }
    };
    let chunks = match operation.chunks(&input.request).await {
        Ok(chunks) => chunks,
        Err(error) => {
            // The job's `failed()`
            items::notify_failed(operation, input.request.user_id, &error.to_string()).await?;
            return Err(error);
        }
    };
    let counts = match items::batch_options(&input.request, chunks).await? {
        Some(options) => items::run(&options).await,
        None => Counts::default(),
    };
    items::finish(&operation.notice(input.request.user_id), &counts).await?;
    console.success(json!(counts).to_string());
    Ok(())
}

/// Run a custom playlist's processing rules now, without queueing (for local testing).
#[command("custom-playlist:processing")]
pub async fn custom_playlist_processing(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::custom_playlist::processing::Options = serde_json::from_slice(&std::fs::read(options)?)?;
    match crate::custom_playlist::processing::run(&options).await {
        Ok(counts) => console.success(json!(counts).to_string()),
        Err(message) => console.error(message),
    }
    Ok(())
}

/// Duplicate a custom playlist now, without queueing (for local testing): the copy only,
/// without the notifications. The file holds the options `DuplicateCustomPlaylist` sends.
#[command("custom-playlist:duplicate")]
pub async fn duplicate_custom_playlist(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::custom_playlist::duplicate::Options = serde_json::from_slice(&std::fs::read(options)?)?;
    match crate::custom_playlist::duplicate::duplicate(&options).await {
        Ok(counts) => console.success(json!(counts).to_string()),
        Err(message) => console.error(message),
    }
    Ok(())
}

/// Copy playlist attributes now, without queueing (for local testing): the writes and their
/// finish (group tags, EPG cache file, notification). The file holds the job
/// `CopyAttributesToPlaylist` queues (`options`, `timezone` and `context`).
#[command("playlist:copy-attributes")]
pub async fn copy_attributes(job: PathBuf, console: &mut Console) -> laravel::Result<()> {
    #[derive(serde::Deserialize)]
    struct Queued {
        options: crate::playlist::copy_attributes::Options,
        #[serde(default)]
        timezone: Option<String>,
        #[serde(default)]
        context: Value,
    }
    let Queued {
        options,
        timezone,
        context,
    } = serde_json::from_slice(&std::fs::read(job)?)?;
    let job = crate::jobs::CopyAttributesToPlaylist {
        options,
        timezone,
        context,
    };
    match job.run().await? {
        Ok(outcome) => console.success(json!(outcome).to_string()),
        Err(message) => console.error(message),
    }
    Ok(())
}

/// Attempt a cached content row's download now, without queueing (for local testing): the
/// claim, the transfer and its end, another attempt faked. The file holds
/// `cached_content_file_id`, and the `guard_exempt_ips` the private network guard lets through.
#[command("cache:attempt")]
pub async fn attempt_cached_content(file: PathBuf, console: &mut Console) -> laravel::Result<()> {
    use crate::media::cached_content_attempt::{self as attempts, Attempt, Next};

    #[derive(serde::Deserialize)]
    struct Run {
        cached_content_file_id: i64,
        #[serde(default)]
        guard_exempt_ips: Vec<std::net::IpAddr>,
    }

    let run: Run = serde_json::from_slice(&std::fs::read(file)?)?;
    let timezone = app_time::timezone(None);
    let _queue = laravel::queue::fake();
    match Attempt::first(run.cached_content_file_id)
        .run(&run.guard_exempt_ips, &timezone)
        .await?
    {
        Next::Transfer(options, context) => {
            let downloaded = crate::media::cached_content::download(&options, &timezone).await;
            attempts::transferred(&context, &downloaded, &timezone).await?;
            console.success(json!(downloaded?).to_string());
        }
        Next::Retry(_, delay) => console.line(json!({"status": "waiting", "delay": delay}).to_string()),
        Next::Stop => console.line(json!({"status": "stopped"}).to_string()),
    }
    Ok(())
}

/// A job's payload as the editor pushes it: the options, the timezone and the context its
/// completion reads.
#[derive(serde::Deserialize)]
struct JobFile<O> {
    options: O,
    #[serde(default)]
    timezone: Option<String>,
    #[serde(default)]
    context: Value,
}

impl<O: serde::de::DeserializeOwned> JobFile<O> {
    fn read(path: PathBuf) -> laravel::Result<Self> {
        Ok(serde_json::from_slice(&std::fs::read(path)?)?)
    }
}

/// Run post processes now, without queueing (for local testing). The file holds a list of the
/// jobs `RustWorker::runPostProcesses()` pushes, run in order.
#[command("post-process:run")]
pub async fn run_post_processes(jobs: PathBuf, console: &mut Console) -> laravel::Result<()> {
    #[derive(serde::Deserialize)]
    struct Job {
        post_process_id: i64,
        target: crate::post_process::Target,
        sync_status_id: Option<i64>,
    }

    let jobs: Vec<Job> = serde_json::from_slice(&std::fs::read(jobs)?)?;
    let count = jobs.len();
    for job in jobs {
        crate::jobs::RunPostProcess {
            post_process_id: job.post_process_id,
            target: job.target,
            sync_status_id: job.sync_status_id,
        }
        .dispatch_sync()
        .await?;
    }
    console.success(format!("ran {count} post processes"));
    Ok(())
}

/// Complete sync run phases now, in order, without dispatching what comes next (for local
/// testing): each next phase is only checked for its playlist, and a finished run isn't
/// announced to the editor. The file holds a list of `{sync_run_id, phase}`.
#[command("sync:complete-phase")]
pub async fn complete_sync_phases(phases: PathBuf, console: &mut Console) -> laravel::Result<()> {
    use crate::playlist::sync_pipeline::{self, Step};

    #[derive(serde::Deserialize)]
    struct Completion {
        sync_run_id: i64,
        phase: crate::models::SyncRunPhase,
    }

    let completions: Vec<Completion> = serde_json::from_slice(&std::fs::read(phases)?)?;
    for completion in completions {
        match sync_pipeline::advance(completion.sync_run_id, completion.phase).await? {
            None => console.line(format!("run {}: ignored", completion.sync_run_id)),
            Some((run, Step::Finish)) => {
                sync_pipeline::finish_row(run).await?;
                console.line(format!("run {}: finished", completion.sync_run_id));
            }
            Some((run, Step::Dispatch(next))) => {
                sync_pipeline::run_playlist(&run).await?;
                console.line(format!("run {}: dispatch {}", completion.sync_run_id, next.value()));
            }
        }
    }
    Ok(())
}

/// Dispatch sync run phases now, with the queue faked (for local testing): prints a summary
/// of each job the worker would queue, one JSON line per job. The file holds a list of
/// `{sync_run_id, phase}` whose phases the worker dispatches itself.
#[command("sync:dispatch-phase")]
pub async fn dispatch_sync_phases(phases: PathBuf, console: &mut Console) -> laravel::Result<()> {
    use crate::jobs::{
        CompleteSyncPhase, MatchPlaylistMediaSources, MergePlaylistChannels, MergePlaylistSeries, ProbeVodStreams,
        RunChannelEnableRules, RunFindReplaceRules, SyncSeriesStrm, SyncVodStrm,
    };
    use crate::models::SyncRun;

    #[derive(serde::Deserialize)]
    struct Dispatch {
        sync_run_id: i64,
        phase: crate::models::SyncRunPhase,
        /// A VOD Metadata fetch's outcome (`{stage, result}`): the phase's finish runs instead
        #[serde(default)]
        fetched: Option<Value>,
        /// A Custom Playlist Sync rule's group sync finished (`{rule, pending,
        /// active_group_ids}`): the rule's finish and the next rule run instead
        #[serde(default)]
        rule_done: Option<Value>,
        /// Dynamic Group rules' collected TMDB ids (each rule's by its index): the groups'
        /// sync runs instead
        #[serde(default)]
        dynamic_collected: Option<std::collections::HashMap<String, Vec<String>>>,
        /// A worker run's outcome as its old editor callback took it (`{callback, data}`): the
        /// worker's own finish runs instead
        #[serde(default)]
        finished: Option<Value>,
    }

    let dispatches: Vec<Dispatch> = serde_json::from_slice(&std::fs::read(phases)?)?;
    let callbacks = crate::support::callbacks::fake();
    // A rerun starts with no refresh, Plex DVR sync or group auto-cache held over from the last one
    for integration in crate::models::MediaServerIntegration::query().get().await? {
        crate::jobs::RefreshMediaServerLibrary::forget_lock(integration.id).await;
    }
    crate::jobs::SyncPlexDvr::forget_lock(None).await;
    for group_id in laravel::db::table("dynamic_groups").pluck::<i64>("id").await? {
        crate::jobs::QueueDynamicGroupCacheDownloads::forget_lock(group_id).await;
    }
    for dispatch in dispatches {
        let Some(run) = SyncRun::query()
            .filter(SyncRun::id.eq(dispatch.sync_run_id))
            .first()
            .await?
        else {
            continue;
        };
        let queue = laravel::queue::fake();
        if let Some(ids) = &dispatch.dynamic_collected {
            crate::media::dynamic_groups::collected(run.playlist_id, Some(run.id), Ok(ids)).await?;
        } else if let Some(finished) = &dispatch.finished {
            finish_run(finished).await?;
        } else if let Some(done) = &dispatch.rule_done {
            let rule = serde_json::from_value(done["rule"].clone())?;
            let pending = serde_json::from_value(done["pending"].clone())?;
            let active: Vec<i64> = serde_json::from_value(done["active_group_ids"].clone())?;
            crate::custom_playlist::auto_sync::completed(&rule, &active, run.id, pending).await?;
        } else {
            match &dispatch.fetched {
                Some(fetched) if fetched["kind"] == "series" => {
                    let mut context = fetched["context"].clone();
                    context["sync_run_id"] = json!(run.id);
                    let message = fetched["result"]["message"].as_str().unwrap_or_default();
                    let outcome: crate::media::series_metadata::Outcome =
                        serde_json::from_value(fetched["result"].clone())?;
                    let outcome = if fetched["stage"] == "failed" {
                        Err(message)
                    } else {
                        Ok(&outcome)
                    };
                    crate::media::series_sync::fetched(run.playlist_id, &context, outcome).await?;
                }
                Some(fetched) if fetched["stage"] == "failed" => {
                    let message = fetched["result"]["message"].as_str().unwrap_or_default();
                    let context = json!({"sync_run_id": run.id});
                    crate::media::vod_sync::fetched(run.playlist_id, &context, Err(message)).await?;
                }
                Some(fetched) => {
                    let outcome: crate::media::vod_metadata::Outcome =
                        serde_json::from_value(fetched["result"].clone())?;
                    let context = json!({"sync_run_id": run.id});
                    crate::media::vod_sync::fetched(run.playlist_id, &context, Ok(&outcome)).await?;
                }
                None => crate::playlist::sync_pipeline::dispatch_phase(&run, dispatch.phase).await?,
            }
        }
        // The summary the parity runner prints for the editor's pushes
        let mut lines = Vec::new();
        for pushed in queue.pushed::<RunFindReplaceRules>() {
            let job = pushed.job();
            lines.push(json!({"job": "playlist.find-replace-rules", "playlist_id": job.playlist_id, "user_id": job.user_id, "rules": job.rules.len(), "sort_rules": job.sort_rules.len(), "timezone": job.timezone, "context": job.context}));
        }
        for pushed in queue.pushed::<RunChannelEnableRules>() {
            let job = pushed.job();
            lines.push(json!({"job": "playlist.channel-enable-rules", "playlist_id": job.playlist_id, "rules": job.rules.len(), "timezone": job.timezone, "context": job.context}));
        }
        for pushed in queue.pushed::<ProbeVodStreams>() {
            let job = pushed.job();
            lines.push(json!({"job": "playlist.probe-vod-streams", "options": job.options, "timezone": job.timezone, "context": job.context}));
        }
        for pushed in queue.pushed::<crate::jobs::ProbeLiveStreams>() {
            let job = pushed.job();
            lines.push(json!({"job": "playlist.probe-live-streams", "options": job.options, "timezone": job.timezone, "context": job.context}));
        }
        for pushed in queue.pushed::<MatchPlaylistMediaSources>() {
            let job = pushed.job();
            lines.push(json!({"job": "playlist.media-source-match", "playlist_id": job.playlist_id, "timezone": job.timezone, "context": job.context}));
        }
        for pushed in queue.pushed::<SyncVodStrm>() {
            let job = pushed.job();
            lines.push(json!({"job": "playlist.sync-vod-strm", "options": job.options, "timezone": job.timezone, "context": job.context}));
        }
        for pushed in queue.pushed::<SyncSeriesStrm>() {
            let job = pushed.job();
            lines.push(json!({"job": "playlist.sync-series-strm", "options": job.options, "timezone": job.timezone, "context": job.context}));
        }
        for pushed in queue.pushed::<MergePlaylistChannels>() {
            let job = pushed.job();
            lines.push(json!({"job": "playlist.channel-merge", "playlist_id": job.playlist_id, "merges": job.merges, "timezone": job.timezone, "context": job.context}));
        }
        for pushed in queue.pushed::<MergePlaylistSeries>() {
            let job = pushed.job();
            lines.push(json!({"job": "playlist.series-merge", "playlist_id": job.playlist_id, "merge": job.merge, "timezone": job.timezone, "context": job.context}));
        }
        for pushed in queue.pushed::<crate::jobs::CollectDynamicGroupIds>() {
            use sha2::{Digest, Sha256};
            let job = pushed.job();
            let tmdb = json!({
                "key": hex::encode(Sha256::digest(job.tmdb.api_key.as_bytes())),
                "language": job.tmdb.language,
                "rate_limit": job.tmdb.rate_limit,
            });
            lines.push(json!({"job": "playlist.dynamic-group-ids", "playlist_id": job.playlist_id, "tmdb": tmdb, "rules": job.rules, "context": job.context}));
        }
        for pushed in queue.pushed::<crate::jobs::SyncCustomPlaylist>() {
            let job = pushed.job();
            lines.push(json!({"job": "playlist.custom-playlist-sync", "playlist_id": job.playlist_id, "options": job.options, "context": job.context}));
        }
        for pushed in queue.pushed::<crate::jobs::RunCustomPlaylistProcessing>() {
            let job = pushed.job();
            lines.push(json!({"job": "custom-playlist.processing", "options": job.options, "context": job.context}));
        }
        for pushed in queue.pushed::<crate::jobs::fetch_tmdb_ids::FetchTmdbIds>() {
            use sha2::{Digest, Sha256};
            let job = pushed.job();
            let mut options = serde_json::to_value(&job.options)?;
            let tmdb = &job.options.tmdb;
            options["tmdb"] = json!({
                "key": hex::encode(Sha256::digest(tmdb.api_key.as_bytes())),
                "language": tmdb.language,
                "rate_limit": tmdb.rate_limit,
            });
            lines.push(json!({"job": "playlist.fetch-tmdb-ids", "options": options, "timezone": job.timezone, "context": job.context}));
        }
        for pushed in queue.pushed::<crate::jobs::FetchSeriesMetadata>() {
            use sha2::{Digest, Sha256};
            let job = pushed.job();
            let mut options = serde_json::to_value(&job.options)?;
            let xtream = options.as_object_mut().and_then(|options| options.remove("xtream"));
            let mut context = job.context.clone();
            let started = context
                .as_object_mut()
                .and_then(|context| context.remove("started_at"))
                .is_some();
            context["started"] = json!(started);
            lines.push(json!({
                "job": "playlist.fetch-series-metadata",
                "options": options,
                "account": xtream.filter(|xtream| !xtream.is_null()).map(|xtream| hex::encode(Sha256::digest(format!(
                    "{}|{}|{}",
                    xtream["server"].as_str().unwrap_or_default(),
                    xtream["username"].as_str().unwrap_or_default(),
                    xtream["password"].as_str().unwrap_or_default()
                )))),
                "timezone": job.timezone,
                "context": context,
            }));
        }
        for pushed in queue.pushed::<crate::jobs::FetchVodMetadata>() {
            use sha2::{Digest, Sha256};
            let job = pushed.job();
            let options = &job.options;
            let xtream = options.xtream.as_ref();
            lines.push(json!({
                "job": "playlist.fetch-vod-metadata",
                "playlist_id": options.playlist_id,
                "chunks": options.chunks.iter().map(Vec::len).collect::<Vec<_>>(),
                "first": options.chunks.first().and_then(|chunk| chunk.first()),
                "last": options.chunks.last().and_then(|chunk| chunk.last()),
                "account": xtream.map(|xtream| hex::encode(Sha256::digest(format!("{}|{}|{}", xtream.server, xtream.username, xtream.password)))),
                "fallback_urls": xtream.map_or(0, |xtream| xtream.fallback_urls.len()),
                "user_agent": xtream.map(|xtream| &xtream.user_agent),
                "verify_tls": xtream.map(|xtream| xtream.verify_tls),
                "retry_limit": xtream.map(|xtream| xtream.retry_limit),
                "rate_limited": options.rate_limited,
                "throttle": options.throttle,
                "batch_concurrency": options.batch_concurrency,
                "items": options.items,
                "refresh": options.refresh,
                "timezone": job.timezone,
                "context": job.context,
            }));
        }
        for pushed in queue.pushed::<CompleteSyncPhase>() {
            let job = pushed.job();
            lines.push(json!({"job": "complete", "sync_run_id": job.sync_run_id, "phase": job.phase}));
        }
        // After the phase's completion, as the suite's PHP side runs the queued event job last
        for pushed in queue.pushed::<crate::jobs::RunPostProcess>() {
            let job = pushed.job();
            lines.push(json!({"job": "post-process.run", "post_process_id": job.post_process_id, "target": job.target, "sync_status_id": job.sync_status_id}));
        }
        // The scrubbers the Live Probe phase runs, as the suite prints the ones PHP queued
        for pushed in queue.pushed::<crate::jobs::ProcessChannelScrubber>() {
            lines.push(json!({"job": "scrubber", "channel_scrubber_id": pushed.job().channel_scrubber_id}));
        }
        // The media server refreshes a STRM pass queued, as the suite prints the ones PHP
        // queued (their unique locks held for the rest of the run, as PHP's are)
        for pushed in queue.pushed::<crate::jobs::RefreshMediaServerLibrary>() {
            let job = pushed.job();
            lines.push(json!({"job": "media-server-refresh", "integration_id": job.integration_id, "notify": job.notify, "delay": pushed.delay().as_secs()}));
        }
        for pushed in queue.pushed::<crate::jobs::SyncPlexDvr>() {
            lines.push(json!({"job": "plex-dvr-sync", "trigger": pushed.job().trigger}));
        }
        // Printed as the editor's QueueDynamicGroupCacheDownloads, the line the golden recorded
        for pushed in queue.pushed::<crate::jobs::QueueDynamicGroupCacheDownloads>() {
            lines.push(json!({"job": "dynamic-cache", "dynamic_group_id": pushed.job().dynamic_group_id}));
        }
        // The editor callbacks (PanelJobRequested for a PHP job chain),
        // which the suite runs on this copy as the editor's queue would
        for (job, data) in callbacks.take() {
            lines.push(json!({"job": "callback", "callback": job, "data": data}));
        }
        for line in lines {
            console.line(line.to_string());
        }
    }
    Ok(())
}

/// The worker's finish of a run, from the data its old editor callback took (`{callback,
/// data}`): `StrmFilesSynced` or `PlaylistRulesRun`.
async fn finish_run(finished: &Value) -> laravel::Result<()> {
    use crate::jobs::run_playlist_rules as rules;
    use crate::playlist::strm_finish::{self, Context, Kind};

    let data = &finished["data"];
    let playlist_id = data["playlist_id"].as_i64().unwrap_or_default();
    let context = &data["context"];
    let result = &data["result"];
    match (finished["callback"].as_str(), data["kind"].as_str()) {
        (Some("StrmFilesSynced"), kind) => {
            let context = Context::from_value(context);
            if data["stage"] == "failed" {
                return strm_finish::failed(playlist_id, result["message"].as_str().unwrap_or_default(), &context)
                    .await;
            }
            let kind = if kind == Some("series") {
                Kind::Series
            } else {
                Kind::Vod
            };
            let errors: Vec<crate::playlist::strm_sync::SeriesError> =
                serde_json::from_value(result["errors"].clone()).unwrap_or_default();
            strm_finish::completed(kind, playlist_id, &errors, &context).await
        }
        (Some("PlaylistRulesRun"), Some("find_replace")) => {
            let find_replace: Option<crate::playlist::rules::FindReplaceCounts> =
                serde_json::from_value(result["find_replace"].clone())?;
            let sort_alpha: Option<crate::playlist::rules::SortCounts> =
                serde_json::from_value(result["sort_alpha"].clone())?;
            rules::find_replace_done(playlist_id, find_replace.as_ref(), sort_alpha.as_ref(), context).await
        }
        (Some("PlaylistRulesRun"), Some("channel_enable")) => {
            rules::channel_enable_done(playlist_id, &serde_json::from_value(result.clone())?, context).await
        }
        (Some("PlaylistRulesRun"), Some("channel_merge")) => {
            let merges: Vec<crate::playlist::channel_merge::Counts> = serde_json::from_value(result["merges"].clone())?;
            rules::channel_merge_done(playlist_id, &merges, context).await
        }
        (Some("PlaylistRulesRun"), Some("series_merge")) => {
            rules::series_merge_done(playlist_id, &serde_json::from_value(result.clone())?, context).await
        }
        (Some("TmdbIdsFetched"), _) => {
            use crate::media::tmdb_sync::{self, Outcome};

            let settings = crate::support::settings::GeneralSettings::load().await?;
            let tmdb = crate::media::on_demand::tmdb_config(&settings);
            let counts: crate::media::tmdb::ids::Counts = serde_json::from_value(result.clone()).unwrap_or_default();
            let outcome = if data["stage"] == "failed" {
                Outcome::Failed(result["message"].as_str())
            } else {
                Outcome::Completed(&counts)
            };
            tmdb_sync::finished(playlist_id, outcome, context, tmdb.as_ref(), &settings.timezone()).await
        }
        (Some("StreamProbeProgress"), Some(kind)) => {
            use crate::playlist::probe_finish::{self, Context, Kind};

            let kind = Kind::from_name(kind);
            let context = Context::from_value(context);
            let total = result["total"].as_u64().unwrap_or_default() as usize;
            let start = result["start"].as_str().unwrap_or_default();
            match data["stage"].as_str() {
                Some("started") => probe_finish::started(kind, playlist_id, total).await,
                Some("completed") if kind == Kind::Live => {
                    probe_finish::live_completed(playlist_id, total, start, &context).await
                }
                Some("completed") => {
                    let breaker: Option<crate::playlist::stream_probe::BreakerSummary> =
                        serde_json::from_value(result["breaker"].clone())?;
                    let threshold = result["failure_threshold"].as_i64().unwrap_or_default();
                    probe_finish::vod_completed(kind, playlist_id, total, start, breaker.as_ref(), threshold, &context)
                        .await
                }
                Some("failed") => probe_finish::finish(kind, playlist_id, result["message"].as_str(), &context).await,
                _ => probe_finish::finish(kind, playlist_id, None, &context).await,
            }
        }
        _ => Ok(()),
    }
}

/// Run the sync listener (`SyncCompleted`) now, with the queue, the editor callbacks and the
/// plugin hooks faked (for local testing): prints each case's label, then a summary of each job,
/// chain, editor request and hook it would fire, one JSON line each, sorted. The file holds a
/// list of `{label, model, id, sync_run_id}`.
#[command("sync:completed")]
pub async fn sync_completed(cases: PathBuf, console: &mut Console) -> laravel::Result<()> {
    use laravel::queue::JobList;

    use crate::jobs::{
        MergePlaylistChannels, MergePlaylistSeries, ProbeLiveStreams, ProcessChannelScrubber, RequestEditorJob,
        RunCustomPlaylistProcessing, RunFindReplaceRules, RunPostProcess, StartEpgCache, SyncCustomPlaylist,
    };
    use crate::playlist::sync_listener::{self, Synced};

    #[derive(serde::Deserialize)]
    struct Case {
        label: String,
        model: Synced,
        id: i64,
        #[serde(default)]
        sync_run_id: Option<i64>,
    }

    fn find_replace(job: &RunFindReplaceRules) -> Value {
        json!({"job": "playlist.find-replace-rules", "playlist_id": job.playlist_id, "user_id": job.user_id, "rules": job.rules.len(), "sort_rules": job.sort_rules.len(), "timezone": job.timezone, "context": job.context})
    }
    fn channel_merge(job: &MergePlaylistChannels) -> Value {
        json!({"job": "playlist.channel-merge", "playlist_id": job.playlist_id, "merges": job.merges, "timezone": job.timezone, "context": job.context})
    }
    fn probe(job: &ProbeLiveStreams) -> Value {
        json!({"job": "playlist.probe-live-streams", "options": job.options, "timezone": job.timezone, "context": job.context})
    }
    fn request(job: &str, data: &Value) -> Value {
        json!({"job": "request", "request": job, "data": data})
    }
    // Printed as the editor request it replaced (`process_channel_scrubber`), the line the
    // golden recorded
    fn scrubber(job: &ProcessChannelScrubber) -> Value {
        request(
            "process_channel_scrubber",
            &json!({"channel_scrubber_id": job.channel_scrubber_id}),
        )
    }
    // A chain's later steps, each as its job's summary
    fn chained(list: &JobList) -> Vec<Value> {
        (0..list.len())
            .map(|index| {
                if let Some(job) = list.get::<RunFindReplaceRules>(index) {
                    find_replace(&job)
                } else if let Some(job) = list.get::<MergePlaylistChannels>(index) {
                    channel_merge(&job)
                } else if let Some(job) = list.get::<RequestEditorJob>(index) {
                    request(&job.job, &job.data)
                } else if let Some(job) = list.get::<ProcessChannelScrubber>(index) {
                    scrubber(&job)
                } else if let Some(job) = list.get::<ProbeLiveStreams>(index) {
                    probe(&job)
                } else {
                    json!({"job": list.names()[index]})
                }
            })
            .collect()
    }
    fn with_chain(mut line: Value, list: &JobList) -> Value {
        if !list.is_empty() {
            line["then"] = json!(chained(list));
        }
        line
    }

    let cases: Vec<Case> = serde_json::from_slice(&std::fs::read(cases)?)?;
    let callbacks = crate::support::callbacks::fake();
    let hooks = crate::support::plugin_hooks::fake();
    for case in cases {
        let queue = laravel::queue::fake();
        // The Plex DVR sync's unique lock from the case before
        crate::jobs::SyncPlexDvr::forget_lock(None).await;
        sync_listener::completed(case.model, case.id, case.sync_run_id).await?;

        let mut lines = Vec::new();
        for pushed in queue.pushed::<RunFindReplaceRules>() {
            lines.push(with_chain(find_replace(pushed.job()), pushed.chain()));
        }
        for pushed in queue.pushed::<MergePlaylistChannels>() {
            lines.push(with_chain(channel_merge(pushed.job()), pushed.chain()));
        }
        for pushed in queue.pushed::<RequestEditorJob>() {
            lines.push(with_chain(
                request(&pushed.job().job, &pushed.job().data),
                pushed.chain(),
            ));
        }
        for pushed in queue.pushed::<ProcessChannelScrubber>() {
            lines.push(with_chain(scrubber(pushed.job()), pushed.chain()));
        }
        for pushed in queue.pushed::<ProbeLiveStreams>() {
            lines.push(with_chain(probe(pushed.job()), pushed.chain()));
        }
        for pushed in queue.pushed::<MergePlaylistSeries>() {
            let job = pushed.job();
            lines.push(json!({"job": "playlist.series-merge", "playlist_id": job.playlist_id, "merge": job.merge, "timezone": job.timezone, "context": job.context}));
        }
        for pushed in queue.pushed::<SyncCustomPlaylist>() {
            let job = pushed.job();
            lines.push(json!({"job": "playlist.custom-playlist-sync", "playlist_id": job.playlist_id, "options": job.options, "context": job.context}));
        }
        for pushed in queue.pushed::<RunCustomPlaylistProcessing>() {
            let job = pushed.job();
            lines.push(json!({"job": "custom-playlist.processing", "options": job.options, "context": job.context}));
        }
        for pushed in queue.pushed::<RunPostProcess>() {
            let job = pushed.job();
            lines.push(json!({"job": "post-process.run", "post_process_id": job.post_process_id, "target": job.target, "sync_status_id": job.sync_status_id}));
        }
        // As the editor requests they replaced (`generate_epg_cache`, `plex_dvr_sync`), the
        // lines the golden recorded
        for pushed in queue.pushed::<StartEpgCache>() {
            lines.push(request("generate_epg_cache", &json!({"uuid": pushed.job().uuid})));
        }
        for pushed in queue.pushed::<crate::jobs::SyncPlexDvr>() {
            lines.push(request("plex_dvr_sync", &json!({"trigger": pushed.job().trigger})));
        }
        for (_, data) in callbacks.take() {
            lines.push(request(data["job"].as_str().unwrap_or_default(), &data["data"]));
        }
        for hook in hooks.take() {
            lines.push(
                json!({"job": "hook", "hook": hook["hook"], "payload": hook["payload"], "options": hook["options"]}),
            );
        }

        console.line(json!({"case": case.label}).to_string());
        let mut lines: Vec<String> = lines.iter().map(Value::to_string).collect();
        lines.sort();
        for line in lines {
            console.line(line);
        }
    }
    Ok(())
}
