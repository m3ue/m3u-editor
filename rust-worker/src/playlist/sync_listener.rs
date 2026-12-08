//! The editor's `SyncListener`: what follows a finished sync of a playlist, a custom playlist
//! or an EPG (`SyncCompleted`). The editor's event and the worker's own sync runs queue
//! [`crate::jobs::SyncCompleted`], which runs [`completed`].
//!
//! Outside the sync pipeline (or for the phases its run didn't cover) a completed playlist
//! sync runs its name rules, its channel merges, scrubbers and probe, its series merge and its
//! custom playlist rules, as chains of the worker's jobs where PHP chained its own. Then the
//! Plex DVR sync, the post processes and the `playlist.synced` plugin hook. A completed EPG
//! sync rebuilds its cache.

use laravel::db::{self, Values, col};
use laravel::queue;
use laravel::time::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::http::panel::request_job;
use crate::jobs::{
    MergePlaylistChannels, MergePlaylistSeries, ProbeLiveStreams, RequestEditorJob, RunFindReplaceRules,
};
use crate::models::{ChannelScrubber, Epg, Playlist, SyncRun, SyncRunPhase as Phase};
use crate::playlist::sync_pipeline;
use crate::post_process;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, plugin_hooks};

/// The model a sync finished for (`SyncCompleted::$model`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Synced {
    Playlist,
    CustomPlaylist,
    Epg,
}

/// `SyncListener::handle()`. `sync_run_id` is the pipeline run that finished, if any.
pub async fn completed(model: Synced, id: i64, sync_run_id: Option<i64>) -> laravel::Result<()> {
    match model {
        Synced::Playlist => playlist_synced(id, sync_run_id).await,
        Synced::CustomPlaylist => custom_playlist_synced(id).await,
        Synced::Epg => epg_synced(id).await,
    }
}

async fn playlist_synced(playlist_id: i64, sync_run_id: Option<i64>) -> laravel::Result<()> {
    let Some(playlist) = Playlist::query().filter(Playlist::id.eq(playlist_id)).first().await? else {
        return Ok(());
    };
    // `$playlist->syncStatuses()->first()`: the latest
    let last_sync = db::table("playlist_sync_statuses")
        .filter(col("playlist_id").eq(playlist_id))
        .order_by(col("created_at").desc())
        .value::<i64>("id")
        .await?;
    let completed = playlist.status == "completed";

    if completed {
        let run = match sync_run_id {
            Some(run_id) => {
                SyncRun::query()
                    .filter(SyncRun::id.eq(run_id) & SyncRun::playlist_id.eq(playlist_id))
                    .first()
                    .await?
            }
            None => None,
        };
        let ran = |phase: Phase| run.as_ref().is_some_and(|run| run.is_phase_complete(phase));
        let timezone = Some(GeneralSettings::load().await?.timezone_name());

        if !ran(Phase::FindReplace) {
            name_rules(&playlist, &timezone).await?;
        }
        channel_scans(&playlist, ran(Phase::ChannelMerge), ran(Phase::LiveProbe), &timezone).await?;
        if !ran(Phase::SeriesMerge) {
            series_merge(&playlist, &timezone).await?;
        }
        if !ran(Phase::CustomPlaylistSync) {
            crate::custom_playlist::auto_sync::sync_after_import(playlist.id, playlist.user_id.unwrap_or_default())
                .await?;
        }
        // The channel maps of the Plex DVR (its lineup may have changed)
        request_job("plex_dvr_sync", json!({"trigger": "playlist_sync"})).await?;
    }

    post_process::dispatch(
        post_process::Target {
            kind: post_process::Kind::Playlist,
            id: playlist.id,
            attributes: None,
        },
        "synced",
        last_sync,
    )
    .await?;
    if completed && let Some(user_id) = playlist.user_id {
        plugin_hooks::dispatch(
            "playlist.synced",
            user_id,
            json!({"playlist_id": playlist.id, "user_id": user_id}),
            json!({"dry_run": false, "user_id": user_id}),
        )
        .await?;
    }
    Ok(())
}

/// `dispatchNameProcessingPipeline()`: Find & Replace then Sort Alpha (sorting reads the names
/// the rules change), each when it has an enabled rule.
async fn name_rules(playlist: &Playlist, timezone: &Option<String>) -> laravel::Result<()> {
    let (rules, sort_rules) = sync_pipeline::playlist_rules(playlist.id).await?;
    let has_find_replace = rules.iter().any(|rule| rule.enabled);
    let has_sort_alpha = sort_rules.iter().any(|rule| rule.enabled);
    // `RunPlaylistFindReplaceRules` and `RunPlaylistSortAlpha` each run their own rules
    let run = |rules, sort_rules| RunFindReplaceRules {
        playlist_id: playlist.id,
        user_id: playlist.user_id.unwrap_or_default(),
        rules,
        sort_rules,
        timezone: timezone.clone(),
        context: json!({"sync_run_id": null}),
    };
    match (has_find_replace, has_sort_alpha) {
        (true, true) => {
            queue::chain((run(rules, Vec::new()), run(Vec::new(), sort_rules))).await?;
        }
        (true, false) => {
            run(rules, Vec::new()).dispatch().await?;
        }
        (false, true) => {
            run(Vec::new(), sort_rules).dispatch().await?;
        }
        (false, false) => {}
    }
    Ok(())
}

/// `dispatchChannelScanJobs()`: the channel merges (live, then VOD), the recurring scrubbers
/// and the live probe, one after another, less what the pipeline's run already did.
async fn channel_scans(
    playlist: &Playlist,
    skip_merge: bool,
    skip_live_probe: bool,
    timezone: &Option<String>,
) -> laravel::Result<()> {
    let mut merges = Vec::new();
    if !skip_merge {
        let (enabled, deactivate_failover, config) = sync_pipeline::auto_merge_columns(playlist.id).await?;
        let merge = sync_pipeline::auto_merge(playlist, deactivate_failover, &config);
        if enabled {
            merges.push(merge.channel_merge("live"));
        }
        if merge.merges_vod() {
            merges.push(merge.channel_merge("vod"));
        }
    }
    // Each `MergeChannels` runs for its preferred playlist, and does nothing when it's gone
    let mut merge_jobs = Vec::new();
    for merge in merges {
        if exists(merge.playlist_id).await? {
            merge_jobs.push(MergePlaylistChannels {
                playlist_id: merge.playlist_id,
                context: json!({"sync_run_id": null, "user_id": merge.user_id}),
                merges: vec![merge],
                timezone: timezone.clone(),
            });
        }
    }

    // The scrubbers share the Live Probe phase when the pipeline runs them
    let scrubbers = if skip_live_probe {
        Vec::new()
    } else {
        ChannelScrubber::query()
            .filter(ChannelScrubber::playlist_id.eq(playlist.id) & ChannelScrubber::recurring.eq(true))
            .order_by(ChannelScrubber::id.asc())
            .pluck(ChannelScrubber::id)
            .await?
    };
    let scrubbers = scrubbers.into_iter().map(|scrubber_id| RequestEditorJob {
        job: "process_channel_scrubber".into(),
        data: json!({"channel_scrubber_id": scrubber_id}),
    });

    let probe = if skip_live_probe {
        None
    } else {
        sync_pipeline::live_probe_options(playlist.id, &GeneralSettings::load().await?).await?
    }
    .map(|options| ProbeLiveStreams {
        options,
        timezone: timezone.clone(),
        context: json!({"sync_run_id": null, "channel_ids": null}),
    });

    // `Bus::chain()`: each starts once the one before it finished
    let mut chain: Option<queue::PendingChain> = None;
    for merge in merge_jobs {
        chain = Some(then(chain, merge));
    }
    for scrubber in scrubbers {
        chain = Some(then(chain, scrubber));
    }
    if let Some(probe) = probe {
        chain = Some(then(chain, probe));
    }
    if let Some(chain) = chain {
        chain.await?;
    }
    Ok(())
}

/// The chain with `job` run after it, or a chain of `job` alone.
fn then<J: queue::Job>(chain: Option<queue::PendingChain>, job: J) -> queue::PendingChain {
    match chain {
        Some(chain) => chain.then(job),
        None => queue::chain(job),
    }
}

/// `getSeriesMergeJob()`, queued on its own.
async fn series_merge(playlist: &Playlist, timezone: &Option<String>) -> laravel::Result<()> {
    let (_, deactivate_failover, config) = sync_pipeline::auto_merge_columns(playlist.id).await?;
    let Some(merge) = sync_pipeline::auto_merge(playlist, deactivate_failover, &config).series_merge() else {
        return Ok(());
    };
    // `MergeEpisodes` runs for its preferred playlist (the first merged), and does nothing
    // when it's gone
    let target = merge.playlist_ids.first().copied().unwrap_or(playlist.id);
    if exists(target).await? {
        MergePlaylistSeries {
            playlist_id: target,
            context: json!({"sync_run_id": null, "user_id": merge.user_id}),
            merge,
            timezone: timezone.clone(),
        }
        .dispatch()
        .await?;
    }
    Ok(())
}

async fn exists(playlist_id: i64) -> laravel::Result<bool> {
    Playlist::query().filter(Playlist::id.eq(playlist_id)).exists().await
}

/// `dispatchCustomPlaylistProcessing()`.
async fn custom_playlist_synced(custom_playlist_id: i64) -> laravel::Result<()> {
    let row = db::table("custom_playlists")
        .select(["uuid", "processing_config"])
        .filter(col("id").eq(custom_playlist_id))
        .first::<(String, Option<Value>)>()
        .await?;
    if let Some((uuid, processing_config)) = row {
        crate::custom_playlist::auto_sync::queue_processing(custom_playlist_id, uuid, processing_config).await?;
    }
    Ok(())
}

async fn epg_synced(epg_id: i64) -> laravel::Result<()> {
    let Some(epg) = Epg::query().filter(Epg::id.eq(epg_id)).first().await? else {
        return Ok(());
    };

    post_process::dispatch(
        post_process::Target {
            kind: post_process::Kind::Epg,
            id: epg.id,
            attributes: None,
        },
        "synced",
        None,
    )
    .await?;
    if epg.status != "completed" {
        return Ok(());
    }
    plugin_hooks::dispatch(
        "epg.synced",
        epg.user_id,
        json!({"epg_id": epg.id, "user_id": epg.user_id}),
        json!({"user_id": epg.user_id}),
    )
    .await?;

    // `postProcessEpg()`: processing again (so the UI keeps refreshing) with the cache marked
    // stale, so nothing reads the cache files while they're rebuilt, then the rebuild. The
    // status changes, so the update always writes (with `updated_at`).
    let now = app_time::to_second(app_time::now(&GeneralSettings::load().await?.timezone()));
    Epg::query()
        .filter(Epg::id.eq(epg.id))
        .update_values(
            Values::new()
                .set("status", "processing")
                .set("is_cached", false)
                .set("cache_meta", None::<Value>)
                .set("processing_started_at", None::<Timestamp>)
                .set("processing_phase", None::<String>)
                .set("updated_at", now),
        )
        .await?;
    request_job("generate_epg_cache", json!({"uuid": epg.uuid.to_string()})).await?;

    // The Plex DVR's guide (the EPG data changed)
    request_job("plex_dvr_sync", json!({"trigger": "epg_sync"})).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::Synced;

    #[test]
    fn reads_the_models_the_editor_names() {
        for (name, model) in [
            ("playlist", Synced::Playlist),
            ("custom_playlist", Synced::CustomPlaylist),
            ("epg", Synced::Epg),
        ] {
            assert_eq!(
                serde_json::from_value::<Synced>(serde_json::json!(name)).unwrap(),
                model
            );
        }
    }
}
