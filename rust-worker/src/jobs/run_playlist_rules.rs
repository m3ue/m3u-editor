use laravel::queue::{Attempt, Queueable, job};
use laravel::time::ToSpan;
use serde_json::{Value, json};

use crate::models::SyncRunPhase;
use crate::playlist::rules::{self, EnableRule, FindReplaceRule, SortRule};
use crate::playlist::sync_pipeline;
use crate::support::{app_time, callbacks, lock::RedisLock};

/// Queued by the editor's sync pipeline for its Find & Replace / Sort phase, in place of
/// `RunPlaylistFindReplaceRules` then `RunPlaylistSortAlpha`. The editor's `PlaylistRulesRun`
/// sends their summaries and completes the phase.
#[derive(Queueable)]
pub struct RunFindReplaceRules {
    pub playlist_id: i64,
    pub user_id: i64,
    pub rules: Vec<FindReplaceRule>,
    #[serde(default)]
    pub sort_rules: Vec<SortRule>,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "playlist.find-replace-rules", tries = 1, timeout = 30.minutes())]
impl RunFindReplaceRules {
    async fn handle(self) -> laravel::Result<()> {
        let timezone = app_time::timezone(self.timezone.as_deref());
        let result = async {
            // Each part runs when the playlist has an enabled rule for it, as the phase's chain does
            let find_replace = if self.rules.iter().any(|rule| rule.enabled) {
                Some(rules::find_replace(self.playlist_id, self.user_id, &self.rules, &timezone).await?)
            } else {
                None
            };
            let sort_alpha = if self.sort_rules.iter().any(|rule| rule.enabled) {
                Some(rules::sort_alpha(self.playlist_id, &self.sort_rules, &timezone).await?)
            } else {
                None
            };
            Ok::<_, String>(json!({"find_replace": find_replace, "sort_alpha": sort_alpha}))
        }
        .await;

        match result {
            Ok(result) => {
                tracing::info!(playlist_id = self.playlist_id, "ran find & replace and sort rules");
                report(
                    self.playlist_id,
                    "find_replace",
                    "App\\Jobs\\RustWorker\\PlaylistRulesRun@handle",
                    result,
                    self.context,
                )
                .await
            }
            Err(message) => failed(self.playlist_id, "find_replace", &message, self.context).await,
        }
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        failed(self.playlist_id, "find_replace", &error.to_string(), self.context).await
    }
}

/// Queued by the editor's sync pipeline for its Channel Enable/Disable Rules phase, in place
/// of `RunPlaylistChannelEnableDisableRules`.
#[derive(Queueable)]
pub struct RunChannelEnableRules {
    pub playlist_id: i64,
    pub rules: Vec<EnableRule>,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "playlist.channel-enable-rules", tries = 1, timeout = 15.minutes())]
impl RunChannelEnableRules {
    async fn handle(self) -> laravel::Result<()> {
        let timezone = app_time::timezone(self.timezone.as_deref());
        match rules::channel_enable_rules(self.playlist_id, &self.rules, &timezone).await {
            Ok(counts) => {
                tracing::info!(
                    playlist_id = self.playlist_id,
                    enabled = counts.enabled,
                    disabled = counts.disabled,
                    "ran channel enable/disable rules in {}s",
                    counts.completed_in
                );
                report(
                    self.playlist_id,
                    "channel_enable",
                    "App\\Jobs\\RustWorker\\PlaylistRulesRun@handle",
                    json!(counts),
                    self.context,
                )
                .await
            }
            Err(message) => failed(self.playlist_id, "channel_enable", &message, self.context).await,
        }
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        failed(self.playlist_id, "channel_enable", &error.to_string(), self.context).await
    }
}

async fn report(playlist_id: i64, kind: &str, job: &str, result: Value, context: Value) -> laravel::Result<()> {
    callbacks::push(
        "import",
        job,
        json!({"playlist_id": playlist_id, "kind": kind, "result": result, "context": context}),
    )
    .await
}

/// Stands in for the pipeline phase chain's `->catch()`: fails the sync run, or (outside the
/// pipeline) the editor's `PlaylistRulesFailed` fails the chain the run was part of.
async fn failed(playlist_id: i64, kind: &str, message: &str, context: Value) -> laravel::Result<()> {
    if let Some(run_id) = sync_run_id(&context) {
        return sync_pipeline::fail_running(run_id, &format!("Chain job failed: {message}")).await;
    }
    report(
        playlist_id,
        kind,
        "App\\Jobs\\RustWorker\\PlaylistRulesFailed@handle",
        json!({"message": message}),
        context,
    )
    .await
}

/// Queued by the editor's sync pipeline for its Channel Merge phase, in place of the
/// `MergeChannels` jobs (live, then VOD) `SyncListener::getChannelMergeJobs()` builds. The
/// editor's `PlaylistRulesRun` sends each merge's notification and completes the phase.
#[derive(Queueable)]
pub struct MergePlaylistChannels {
    pub playlist_id: i64,
    pub merges: Vec<crate::playlist::channel_merge::Options>,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "playlist.channel-merge", tries = 1, timeout = 60.minutes())]
impl MergePlaylistChannels {
    async fn handle(self) -> laravel::Result<()> {
        let timezone = app_time::timezone(self.timezone.as_deref());
        let mut results = Vec::new();
        for merge in &self.merges {
            match crate::playlist::channel_merge::merge(merge, &timezone).await {
                Ok(counts) => results.push(counts),
                Err(error) => return failed(self.playlist_id, "channel_merge", &error.to_string(), self.context).await,
            }
        }
        tracing::info!(
            playlist_id = self.playlist_id,
            merges = results.len(),
            "merged playlist channels"
        );
        report(
            self.playlist_id,
            "channel_merge",
            "App\\Jobs\\RustWorker\\PlaylistRulesRun@handle",
            json!({"merges": results}),
            self.context,
        )
        .await
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        failed(self.playlist_id, "channel_merge", &error.to_string(), self.context).await
    }
}

/// Queued for each Custom Playlist Sync rule in turn, in place of
/// `AutoSyncGroupsToCustomPlaylist`, with the rule's tags already resolved: by the sync
/// pipeline (`custom_playlist::auto_sync`), which then finishes the rule and queues the next,
/// or by the editor for a rule run on its own (its `PlaylistRulesRun` finishes it).
#[derive(Queueable)]
pub struct SyncCustomPlaylist {
    pub playlist_id: i64,
    pub options: crate::custom_playlist::group_sync::Options,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "playlist.custom-playlist-sync", tries = 1, timeout = 15.minutes())]
impl SyncCustomPlaylist {
    async fn handle(self) -> laravel::Result<()> {
        match crate::custom_playlist::group_sync::sync(&self.options).await {
            Ok(counts) => {
                tracing::info!(
                    playlist_id = self.playlist_id,
                    custom_playlist_id = self.options.custom_playlist_id,
                    added = counts.added,
                    removed = counts.removed,
                    "synced groups to custom playlist"
                );
                if let Some(run_id) = sync_run_id(&self.context) {
                    let rule = serde_json::from_value(self.context["rule"].clone())?;
                    let pending = serde_json::from_value(self.context["pending"].clone())?;
                    return crate::custom_playlist::auto_sync::completed(
                        &rule,
                        &self.options.active_group_ids,
                        run_id,
                        pending,
                    )
                    .await;
                }
                report(
                    self.playlist_id,
                    "custom_playlist_sync",
                    "App\\Jobs\\RustWorker\\PlaylistRulesRun@handle",
                    json!({
                        "added": counts.added,
                        "removed": counts.removed,
                        "detached_tags": counts.detached_tags,
                        "active_group_ids": self.options.active_group_ids,
                    }),
                    self.context,
                )
                .await
            }
            Err(message) => failed(self.playlist_id, "custom_playlist_sync", &message, self.context).await,
        }
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        failed(
            self.playlist_id,
            "custom_playlist_sync",
            &error.to_string(),
            self.context,
        )
        .await
    }
}

/// Queued by the editor's sync pipeline for its Series Merge phase, in place of the
/// `MergeEpisodes` job `SyncListener::getSeriesMergeJob()` builds. The editor's
/// `PlaylistRulesRun` sends its notification and completes the phase.
#[derive(Queueable)]
pub struct MergePlaylistSeries {
    pub playlist_id: i64,
    pub merge: crate::playlist::series_merge::Options,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "playlist.series-merge", tries = 1, timeout = 60.minutes())]
impl MergePlaylistSeries {
    async fn handle(self) -> laravel::Result<()> {
        let timezone = app_time::timezone(self.timezone.as_deref());
        match crate::playlist::series_merge::merge(&self.merge, &timezone).await {
            Ok(counts) => {
                tracing::info!(
                    playlist_id = self.playlist_id,
                    linked_series = counts.linked_series,
                    processed_episodes = counts.processed_episodes,
                    "merged playlist series"
                );
                report(
                    self.playlist_id,
                    "series_merge",
                    "App\\Jobs\\RustWorker\\PlaylistRulesRun@handle",
                    json!(counts),
                    self.context,
                )
                .await
            }
            Err(error) => failed(self.playlist_id, "series_merge", &error.to_string(), self.context).await,
        }
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        failed(self.playlist_id, "series_merge", &error.to_string(), self.context).await
    }
}

fn sync_run_id(context: &Value) -> Option<i64> {
    context.get("sync_run_id").and_then(Value::as_i64)
}

/// Queued by the editor's sync pipeline for its Media Source Match phase, in place of
/// `MatchMediaServerSources`. Completes the phase whatever the outcome, as the PHP job's
/// `finally` does; an ad-hoc rebuild goes to the editor's `MediaSourcesMatched` (its STRM
/// refresh).
#[derive(Queueable)]
pub struct MatchPlaylistMediaSources {
    pub playlist_id: i64,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "playlist.media-source-match", timeout = 15.minutes(), retry_for = 30.minutes(), max_errors = 1)]
impl MatchPlaylistMediaSources {
    async fn handle(self, attempt: &Attempt) -> laravel::Result<()> {
        // One rebuild per playlist (`WithoutOverlapping`): a colliding run waits its turn
        let Some(lock) = RedisLock::acquire(format!("media-source-match:{}", self.playlist_id), 15 * 60).await? else {
            attempt.release(15.seconds());
            return Ok(());
        };
        let timezone = app_time::timezone(self.timezone.as_deref());
        let rebuilt = crate::media::source_match::rebuild_for_playlist(self.playlist_id, &timezone).await;
        lock.release().await?;
        let result = match rebuilt {
            Ok(rebuilt) => json!({"rebuilt": rebuilt}),
            Err(error) => {
                tracing::error!(playlist_id = self.playlist_id, %error, "MatchMediaServerSources: unhandled error");
                json!({"error": error.to_string()})
            }
        };
        if let Some(run_id) = sync_run_id(&self.context) {
            return sync_pipeline::complete_phase(run_id, SyncRunPhase::MediaSourceMatch).await;
        }
        report(
            self.playlist_id,
            "media_source_match",
            "App\\Jobs\\RustWorker\\MediaSourcesMatched@handle",
            result,
            self.context,
        )
        .await
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        if let Some(run_id) = sync_run_id(&self.context) {
            tracing::error!(playlist_id = self.playlist_id, %error, "MatchMediaServerSources: unhandled error");
            return sync_pipeline::complete_phase(run_id, SyncRunPhase::MediaSourceMatch).await;
        }
        report(
            self.playlist_id,
            "media_source_match",
            "App\\Jobs\\RustWorker\\MediaSourcesMatched@handle",
            json!({"error": error.to_string()}),
            self.context,
        )
        .await
    }
}
