use std::path::PathBuf;

use laravel::console::{Console, command};
use serde_json::{Value, json};

use crate::php_time;
use crate::playlist_rules::{self, EnableRule, FindReplaceRule};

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
    match playlist_rules::find_replace(playlist_id, user_id, &rules, &php_time::timezone(None)).await {
        Ok(counts) => console.success(json!(counts).to_string()),
        Err(message) => console.error(message),
    }
    Ok(())
}

/// Run a playlist's channel enable/disable rules now, without queueing (for local testing).
#[command("playlist:enable-rules")]
pub async fn enable_rules(playlist_id: i64, rules: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let rules: Vec<EnableRule> = serde_json::from_slice(&std::fs::read(rules)?)?;
    match playlist_rules::channel_enable_rules(playlist_id, &rules, &php_time::timezone(None)).await {
        Ok(counts) => console.success(json!(counts).to_string()),
        Err(message) => console.error(message),
    }
    Ok(())
}

/// Run a playlist's sort rules now, without queueing (for local testing).
#[command("playlist:sort-alpha")]
pub async fn sort_alpha(playlist_id: i64, rules: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let rules: Vec<playlist_rules::SortRule> = serde_json::from_slice(&std::fs::read(rules)?)?;
    match playlist_rules::sort_alpha(playlist_id, &rules, &php_time::timezone(None)).await {
        Ok(counts) => console.success(json!(counts).to_string()),
        Err(message) => console.error(message),
    }
    Ok(())
}

/// Run a channel merge now, without queueing (for local testing). The file holds the
/// `MergeChannels` job's properties, as the editor sends them.
#[command("playlist:merge")]
pub async fn merge(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::channel_merge::Options = serde_json::from_slice(&std::fs::read(options)?)?;
    let counts = crate::channel_merge::merge(&options, &php_time::timezone(None)).await?;
    console.success(json!(counts).to_string());
    Ok(())
}

/// Sync one Custom Playlist Sync rule now, without queueing (for local testing). The file
/// holds `AutoSyncGroupsToCustomPlaylist::rustOptions()`.
#[command("playlist:custom-sync")]
pub async fn custom_sync(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::custom_playlist_sync::Options = serde_json::from_slice(&std::fs::read(options)?)?;
    match crate::custom_playlist_sync::sync(&options).await {
        Ok(counts) => console.success(json!(counts).to_string()),
        Err(message) => console.error(message),
    }
    Ok(())
}

/// Probe a playlist's live channels now, without queueing or callbacks (for local testing).
/// The file holds `ProbeChannelStreams::rustOptions()`.
#[command("playlist:probe-live")]
pub async fn probe_live(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::stream_probe::LiveOptions = serde_json::from_slice(&std::fs::read(options)?)?;
    let timezone = php_time::timezone(None);
    let ids = crate::stream_probe::live_channel_ids(&options).await?;
    crate::stream_probe::probe_live_channels(&options, &ids, &timezone).await?;
    console.success(json!({"total": ids.len()}).to_string());
    Ok(())
}

/// Probe a playlist's VOD channels or episodes now, without queueing or callbacks (for local
/// testing). The file holds `ProbeStreams::rustOptions()`.
#[command("playlist:probe-vod")]
pub async fn probe_vod(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::stream_probe::VodOptions = serde_json::from_slice(&std::fs::read(options)?)?;
    let timezone = php_time::timezone(None);
    let plan = crate::stream_probe::plan_vod(&options, &timezone).await?;
    let run = crate::stream_probe::probe_vod(&options, plan, &timezone).await?;
    console.success(json!(run).to_string());
    Ok(())
}

/// Sync a playlist's VOD STRM files now, without queueing or callbacks (for local testing).
/// The file holds `SyncVodStrmFiles::rustOptions()`.
#[command("playlist:sync-vod-strm")]
pub async fn sync_vod_strm(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::strm_sync::VodOptions = serde_json::from_slice(&std::fs::read(options)?)?;
    let counts = crate::strm_sync::sync_vod(&options, &php_time::timezone(None)).await?;
    console.success(json!(counts).to_string());
    Ok(())
}

/// Sync a playlist's series STRM files now, without queueing or callbacks (for local
/// testing). The file holds `SyncSeriesStrmFiles::rustOptions()`.
#[command("playlist:sync-series-strm")]
pub async fn sync_series_strm(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::strm_sync::SeriesOptions = serde_json::from_slice(&std::fs::read(options)?)?;
    let counts = crate::strm_sync::sync_series(&options, &php_time::timezone(None)).await?;
    console.success(json!(counts).to_string());
    Ok(())
}

/// Fetch a playlist's VOD metadata now, without queueing or callbacks (for local testing).
/// The file holds the options `ProcessVodChannels` sends.
#[command("playlist:fetch-vod-metadata")]
pub async fn fetch_vod_metadata(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::vod_metadata::Options = serde_json::from_slice(&std::fs::read(options)?)?;
    let outcome = crate::vod_metadata::fetch(&options, &php_time::timezone(None)).await?;
    console.success(json!(outcome).to_string());
    Ok(())
}

/// Collect Dynamic Group rules' TMDB ids now, without queueing or callbacks (for local
/// testing). The file holds `{"tmdb": …, "rules": […]}` as the editor sends them.
#[command("playlist:dynamic-group-ids")]
pub async fn dynamic_group_ids(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: Value = serde_json::from_slice(&std::fs::read(options)?)?;
    let config: crate::tmdb::Config = serde_json::from_value(options["tmdb"].clone())?;
    let client = crate::tmdb::Client::new(config);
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

/// Fetch a playlist's series metadata now, without queueing or callbacks (for local testing).
/// The file holds the options `ProcessM3uImportSeriesEpisodes` sends.
#[command("playlist:fetch-series-metadata")]
pub async fn fetch_series_metadata(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::series_metadata::Options = serde_json::from_slice(&std::fs::read(options)?)?;
    let outcome = crate::series_metadata::sync(&options, &php_time::timezone(None)).await?;
    console.success(json!(outcome).to_string());
    Ok(())
}

/// Look up TMDB ids for a playlist's VOD channels or series now, without queueing or
/// callbacks (for local testing). The file holds the options `FetchTmdbIds` sends.
#[command("playlist:fetch-tmdb-ids")]
pub async fn fetch_tmdb_ids(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::tmdb_ids::Options = serde_json::from_slice(&std::fs::read(options)?)?;
    let timezone = php_time::timezone(None);
    let mut lookup = crate::tmdb_ids::Lookup::new(&options, &timezone);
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
    let options: crate::series_merge::Options = serde_json::from_slice(&std::fs::read(options)?)?;
    let counts = crate::series_merge::merge(&options, &php_time::timezone(None)).await?;
    console.success(json!(counts).to_string());
    Ok(())
}

/// Rebuild a playlist's media source matches now, without queueing or callbacks (for local
/// testing).
#[command("playlist:media-source-match")]
pub async fn media_source_match(playlist_id: i64, console: &mut Console) -> laravel::Result<()> {
    let rebuilt = crate::media_source_match::rebuild_for_playlist(playlist_id, &php_time::timezone(None)).await?;
    console.success(json!(rebuilt).to_string());
    Ok(())
}

/// Run one Find & Replace job (or its reset) now, without queueing (for local testing). The
/// file holds the options the editor's job sends (`FindReplaceJob::rustOptions()`).
#[command("find-replace")]
pub async fn find_replace_job(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::find_replace::Options = serde_json::from_slice(&std::fs::read(options)?)?;
    match crate::find_replace::run(&options, &php_time::timezone(None)).await {
        Ok(counts) => console.success(json!(counts).to_string()),
        Err(message) => console.error(message),
    }
    Ok(())
}

/// Run a Channel Scrubber's checks now, without queueing (for local testing). The file holds
/// the options `ProcessChannelScrubber` sends.
#[command("channel-scrubber:scan")]
pub async fn scrub_channels(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::channel_scrubber::Options = serde_json::from_slice(&std::fs::read(options)?)?;
    let counts = crate::channel_scrubber::scrub(&options, &php_time::timezone(None)).await?;
    console.success(json!(counts).to_string());
    Ok(())
}

/// Map a playlist's channels to an EPG now, without queueing (for local testing). The file
/// holds the options `MapPlaylistChannelsToEpg` sends.
#[command("epg:map-channels")]
pub async fn map_epg_channels(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::epg_mapping::Options = serde_json::from_slice(&std::fs::read(options)?)?;
    let counts = crate::epg_mapping::map(&options, &php_time::timezone(None)).await?;
    console.success(json!(counts).to_string());
    Ok(())
}

/// Build an EPG map's review candidates now, without queueing (for local testing). The file
/// holds the options `BuildEpgMapCandidatesJob` sends.
#[command("epg:build-map-candidates")]
pub async fn build_epg_map_candidates(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::epg_mapping::CandidateOptions = serde_json::from_slice(&std::fs::read(options)?)?;
    let reviewed = crate::epg_mapping::build_candidates(&options, &php_time::timezone(None)).await?;
    console.success(json!({"reviewed": reviewed}).to_string());
    Ok(())
}

/// Run a series category import now, without queueing (for local testing). The file holds
/// the options `SyncXtreamSeries` sends.
#[command("xtream:sync-series")]
pub async fn sync_xtream_series(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::xtream_account::SeriesOptions = serde_json::from_slice(&std::fs::read(options)?)?;
    let outcome = crate::xtream_account::sync_series(&options, &php_time::timezone(None)).await?;
    console.success(json!(outcome).to_string());
    Ok(())
}

/// Run an `xtream.stats`, `xtream.refresh-profiles` or `xtream.dns-health` job's calls now, without queueing or
/// callbacks (for local testing). The file holds `{"job": ..., "data": ...}` as the editor
/// pushes it.
#[command("xtream:account-calls")]
pub async fn xtream_account_calls(pushed: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let pushed: Value = serde_json::from_slice(&std::fs::read(pushed)?)?;
    let data = &pushed["data"];
    let result = match pushed["job"].as_str() {
        Some("xtream.stats") => {
            let xtream = serde_json::from_value(data["xtream"].clone())?;
            json!(crate::xtream_account::user_info(xtream, 3, data["rate_limited"].as_bool().unwrap_or(false)).await)
        }
        Some("xtream.refresh-profiles") => {
            let profiles = serde_json::from_value(data["profiles"].clone())?;
            let pause = data["pause"].as_bool().unwrap_or(false);
            json!({"profiles": crate::xtream_account::refresh_profiles(profiles, pause).await})
        }
        Some("xtream.dns-health") => {
            let options = serde_json::from_value(data["options"].clone())?;
            json!(crate::xtream_account::check_all_urls(&options).await)
        }
        other => return Err(laravel::Error::msg(format!("not an account call job: {other:?}"))),
    };
    console.success(result.to_string());
    Ok(())
}

/// Unmerge now, without queueing (for local testing). The file holds the options
/// `UnmergeChannels` / `UnmergeEpisodes` send.
#[command("unmerge")]
pub async fn unmerge(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::unmerge::Options = serde_json::from_slice(&std::fs::read(options)?)?;
    let reactivated = crate::unmerge::unmerge(&options, &php_time::timezone(None)).await?;
    console.success(json!({"reactivated": reactivated}).to_string());
    Ok(())
}

/// Duplicate a playlist now, without queueing (for local testing). The file holds the
/// options `DuplicatePlaylist` sends.
#[command("playlist:duplicate")]
pub async fn duplicate_playlist(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::duplicate::Options = serde_json::from_slice(&std::fs::read(options)?)?;
    match crate::duplicate::duplicate(&options, &php_time::timezone(None)).await {
        Ok(copied) => console.success(json!(copied).to_string()),
        Err(message) => console.error(message),
    }
    Ok(())
}

/// Sync an Emby/Jellyfin integration now, without queueing (for local testing). The file
/// holds the options `SyncMediaServer` sends (and optionally `now`).
#[command("media-server:sync")]
pub async fn media_server_sync(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::media_server_sync::Options = serde_json::from_slice(&std::fs::read(options)?)?;
    let outcome = crate::media_server_sync::sync(&options, &php_time::timezone(None)).await?;
    console.success(json!(outcome).to_string());
    Ok(())
}

/// Enforce the DVR retention policies now, without queueing (for local testing). The file
/// holds the options `DvrRetentionCleanup` sends (and optionally `now`).
#[command("dvr:retention")]
pub async fn dvr_retention(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::dvr_retention::Options = serde_json::from_slice(&std::fs::read(options)?)?;
    let missing = crate::dvr_retention::run_all(&options, &php_time::timezone(None)).await?;
    console.success(json!({"missing": missing}).to_string());
    Ok(())
}

/// Generate a network's schedule now, without queueing (for local testing). The file holds
/// the options `RegenerateNetworkSchedule` sends (and optionally `now`).
#[command("network:schedule")]
pub async fn network_schedule(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::network_schedule::Options = serde_json::from_slice(&std::fs::read(options)?)?;
    let programmes = crate::network_schedule::generate(&options, &php_time::timezone(None)).await?;
    console.success(json!({"programmes": programmes}).to_string());
    Ok(())
}

/// Run custom playlist add/detach chunks now, without queueing (for local testing). The file
/// holds the options the editor sends.
#[command("custom-playlist:items")]
pub async fn custom_playlist_items(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::custom_playlist_items::Options = serde_json::from_slice(&std::fs::read(options)?)?;
    console.success(json!(crate::custom_playlist_items::run(&options).await).to_string());
    Ok(())
}

/// Run a custom playlist's processing rules now, without queueing (for local testing).
#[command("custom-playlist:processing")]
pub async fn custom_playlist_processing(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::custom_playlist_processing::Options = serde_json::from_slice(&std::fs::read(options)?)?;
    match crate::custom_playlist_processing::run(&options).await {
        Ok(counts) => console.success(json!(counts).to_string()),
        Err(message) => console.error(message),
    }
    Ok(())
}

/// Copy a custom playlist's items to its duplicate now, without queueing (for local testing).
#[command("custom-playlist:duplicate-items")]
pub async fn duplicate_custom_items(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::duplicate_custom::Options = serde_json::from_slice(&std::fs::read(options)?)?;
    match crate::duplicate_custom::copy(&options).await {
        Ok(counts) => console.success(json!(counts).to_string()),
        Err(message) => console.error(message),
    }
    Ok(())
}

/// Copy playlist attributes now, without queueing (for local testing). The file holds the
/// options `CopyAttributesToPlaylist` sends.
#[command("playlist:copy-attributes")]
pub async fn copy_attributes(options: PathBuf, console: &mut Console) -> laravel::Result<()> {
    let options: crate::copy_attributes::Options = serde_json::from_slice(&std::fs::read(options)?)?;
    match crate::copy_attributes::run(&options, &php_time::timezone(None)).await {
        Ok(outcome) => console.success(json!(outcome).to_string()),
        Err(message) => console.error(message),
    }
    Ok(())
}
