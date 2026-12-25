use laravel::queue::{Attempt, Queueable, job};
use laravel::time::ToSpan;
use serde_json::Value;

use laravel::db::{self, col};

use crate::jobs::CompleteSyncPhase;
use crate::models::SyncRunPhase;
use crate::notifications::{Notification, existing_user};
use crate::playlist::rules::{
    self, EnableCounts, EnableRule, FindReplaceCounts, FindReplaceRule, SortCounts, SortRule,
};
use crate::playlist::sync_pipeline;
use crate::support::numbers::float_to_string;
use crate::support::{app_time, lock::RedisLock};
use laravel::lang;

/// Queued by the editor's sync pipeline for its Find & Replace / Sort phase, in place of
/// `RunPlaylistFindReplaceRules` then `RunPlaylistSortAlpha`, or by either job queued on its
/// own. Sends their summaries, then completes the phase (or resumes the job's chain).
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
    async fn handle(self, attempt: &Attempt) -> laravel::Result<()> {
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
            Ok::<_, String>((find_replace, sort_alpha))
        }
        .await;

        match result {
            Ok((find_replace, sort_alpha)) => {
                tracing::info!(playlist_id = self.playlist_id, "ran find & replace and sort rules");
                find_replace_done(
                    self.playlist_id,
                    find_replace.as_ref(),
                    sort_alpha.as_ref(),
                    &self.context,
                )
                .await
            }
            Err(message) => {
                let chained = sync_run_id(&self.context).is_none();
                failed(self.playlist_id, "find_replace", &message, self.context).await?;
                end_chain(attempt, chained, message);
                Ok(())
            }
        }
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        failed(self.playlist_id, "find_replace", &error.to_string(), self.context).await
    }
}

/// Queued by the editor's sync pipeline for its Channel Enable/Disable Rules phase, in place
/// of `RunPlaylistChannelEnableDisableRules`, or by that job queued on its own.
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
                channel_enable_done(self.playlist_id, &counts, &self.context).await
            }
            Err(message) => failed(self.playlist_id, "channel_enable", &message, self.context).await,
        }
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        failed(self.playlist_id, "channel_enable", &error.to_string(), self.context).await
    }
}

/// Stands in for the pipeline phase chain's `->catch()`: fails the sync run, or (outside the
/// pipeline) logs the failure and drops the steps after it.
pub async fn failed(playlist_id: i64, kind: &str, message: &str, context: Value) -> laravel::Result<()> {
    if let Some(run_id) = sync_run_id(&context) {
        return sync_pipeline::fail_running(run_id, &format!("Chain job failed: {message}")).await;
    }
    tracing::error!("Rust worker {kind} run failed for playlist {playlist_id}: {message}");
    Ok(())
}

/// Queued by the editor's sync pipeline for its Channel Merge phase, in place of the
/// `MergeChannels` jobs (live, then VOD) `SyncListener::getChannelMergeJobs()` builds, or by a
/// `MergeChannels` queued on its own. Sends each merge's notification, then completes the
/// phase (or resumes the job's chain).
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
    async fn handle(self, attempt: &Attempt) -> laravel::Result<()> {
        let timezone = app_time::timezone(self.timezone.as_deref());
        let mut results = Vec::new();
        for merge in &self.merges {
            match crate::playlist::channel_merge::merge(merge, &timezone).await {
                Ok(counts) => results.push(counts),
                Err(error) => {
                    let chained = sync_run_id(&self.context).is_none();
                    let message = error.to_string();
                    failed(self.playlist_id, "channel_merge", &message, self.context).await?;
                    end_chain(attempt, chained, message);
                    return Ok(());
                }
            }
        }
        tracing::info!(
            playlist_id = self.playlist_id,
            merges = results.len(),
            "merged playlist channels"
        );
        channel_merge_done(self.playlist_id, &results, &self.context).await
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        failed(self.playlist_id, "channel_merge", &error.to_string(), self.context).await
    }
}

/// Queued for each Custom Playlist Sync rule in turn, in place of
/// `AutoSyncGroupsToCustomPlaylist`, with the rule's tags already resolved: by the sync
/// pipeline (`custom_playlist::auto_sync`), which then finishes the rule and queues the next,
/// or by the editor for a rule run on its own, which finishes the rule and resumes its chain.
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
                let rule = serde_json::from_value(self.context["rule"].clone())?;
                match crate::custom_playlist::auto_sync::finish(&rule, &self.options.active_group_ids).await? {
                    Ok(()) => crate::playlist::follow_ups::resume(&self.context).await,
                    Err(message) => failed(self.playlist_id, "custom_playlist_sync", &message, self.context).await,
                }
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
/// `MergeEpisodes` job `SyncListener::getSeriesMergeJob()` builds, or by a `MergeEpisodes`
/// queued on its own. Sends its notification, then completes the phase (or resumes the job's
/// chain).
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
                series_merge_done(self.playlist_id, &counts, &self.context).await
            }
            Err(error) => failed(self.playlist_id, "series_merge", &error.to_string(), self.context).await,
        }
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        failed(self.playlist_id, "series_merge", &error.to_string(), self.context).await
    }
}

/// Outside the pipeline, a run that failed (and reported it) ends the chain it's part of, as
/// the PHP chain stopped when the worker's run failed: the sync listener's next steps don't
/// run. `fail_settled()` (hidden in the framework's docs) fails the job without a failed job
/// row or a second report.
fn end_chain(attempt: &Attempt, chained: bool, message: String) {
    if chained {
        attempt.fail_settled(laravel::Error::msg(message));
    }
}

fn sync_run_id(context: &Value) -> Option<i64> {
    context.get("sync_run_id").and_then(Value::as_i64)
}

/// `PlaylistRulesRun` for a find & replace and sort run: each part's summary, then the phase.
pub(crate) async fn find_replace_done(
    playlist_id: i64,
    find_replace: Option<&FindReplaceCounts>,
    sort_alpha: Option<&SortCounts>,
    context: &Value,
) -> laravel::Result<()> {
    if let Some(playlist) = Owner::find(playlist_id).await? {
        if let Some(counts) = find_replace {
            notify_find_replace(&playlist, counts).await?;
        }
        if let Some(counts) = sort_alpha {
            notify_sort_alpha(&playlist, counts).await?;
        }
    }
    finish(context, SyncRunPhase::FindReplace).await
}

/// `PlaylistRulesRun` for a channel enable/disable rules run: the Plex DVR sync when channels
/// changed and the summary (when a rule ran), then the phase.
pub(crate) async fn channel_enable_done(
    playlist_id: i64,
    counts: &EnableCounts,
    context: &Value,
) -> laravel::Result<()> {
    if counts.ran
        && let Some(playlist) = Owner::find(playlist_id).await?
    {
        if counts.enabled > 0 || counts.disabled > 0 {
            crate::jobs::SyncPlexDvr::queue_if_configured(None, "channel_enable_rules").await?;
        }
        notify_channel_enable(&playlist, counts).await?;
    }
    finish(context, SyncRunPhase::ChannelEnableRules).await
}

/// `PlaylistRulesRun` for channel merges: each merge's notification, the Plex DVR sync for the
/// channels they enabled or disabled (the Channel observer's), then the phase.
pub(crate) async fn channel_merge_done(
    playlist_id: i64,
    results: &[crate::playlist::channel_merge::Counts],
    context: &Value,
) -> laravel::Result<()> {
    let user_id = notify_user(playlist_id, context).await?;
    for counts in results {
        if let Some(user_id) = user_id {
            notify_channel_merge(user_id, counts).await?;
        }
    }
    if let Some(user_id) = user_id {
        let timezone = crate::support::settings::GeneralSettings::load().await?.timezone();
        crate::playlist::failover_review::notify(user_id, app_time::to_second(app_time::now(&timezone))).await?;
    }
    if results.iter().any(|counts| counts.enabled_changed) {
        crate::jobs::SyncPlexDvr::queue_if_configured(None, "channel_observer").await?;
    }
    finish(context, SyncRunPhase::ChannelMerge).await
}

/// `PlaylistRulesRun` for the series merge: its notification, then the phase.
pub(crate) async fn series_merge_done(
    playlist_id: i64,
    counts: &crate::playlist::series_merge::Counts,
    context: &Value,
) -> laravel::Result<()> {
    if let Some(user_id) = notify_user(playlist_id, context).await? {
        notify_series_merge(user_id, counts).await?;
    }
    finish(context, SyncRunPhase::SeriesMerge).await
}

/// What `PlaylistRulesRun` did once the notifications were sent: the pipeline phase completed
/// (`continuePhase()` with its `CompleteSyncPhase`), or outside the pipeline the chain the PHP
/// job was part of resumed.
async fn finish(context: &Value, phase: SyncRunPhase) -> laravel::Result<()> {
    match sync_run_id(context) {
        Some(run_id) => {
            CompleteSyncPhase {
                sync_run_id: run_id,
                phase,
            }
            .dispatch()
            .await?;
            Ok(())
        }
        None => crate::playlist::follow_ups::resume(context).await,
    }
}

/// The playlist a rules run notifies about: its name and owner (`Playlist::find()`).
struct Owner {
    name: String,
    user_id: i64,
}

impl Owner {
    async fn find(playlist_id: i64) -> laravel::Result<Option<Self>> {
        let row = db::table("playlists")
            .select(["name", "user_id"])
            .filter(col("id").eq(playlist_id))
            .first::<(Option<String>, i64)>()
            .await?;
        Ok(row.map(|(name, user_id)| Self {
            name: name.unwrap_or_default(),
            user_id,
        }))
    }
}

/// A merge's user: the one who queued it (`user_id` in the context), else the playlist's owner.
async fn notify_user(playlist_id: i64, context: &Value) -> laravel::Result<Option<i64>> {
    let user_id = match context.get("user_id").and_then(Value::as_i64) {
        Some(user_id) => Some(user_id),
        None => Owner::find(playlist_id).await?.map(|playlist| playlist.user_id),
    };
    existing_user(user_id).await
}

/// "`{count} {label} rule(s)`", one part of a rules summary.
fn rule_part(count: u32, label: &str) -> Option<String> {
    (count > 0).then(|| format!("{count} {label} {}", if count == 1 { "rule" } else { "rules" }))
}

/// `RunPlaylistFindReplaceRules::notifyCompleted()`.
async fn notify_find_replace(playlist: &Owner, counts: &FindReplaceCounts) -> laravel::Result<()> {
    let Some(user_id) = existing_user(Some(playlist.user_id)).await? else {
        return Ok(());
    };
    Notification::success()
        .title("Saved Find & Replace rules completed")
        .body(find_replace_body(&playlist.name, counts))
        .send_to(user_id)
        .await
}

fn find_replace_body(playlist: &str, counts: &FindReplaceCounts) -> String {
    let summary = [
        rule_part(counts.live_channels, "live channel"),
        rule_part(counts.vod_channels, "VOD channel"),
        rule_part(counts.series, "series"),
        rule_part(counts.live_groups, "live group"),
        rule_part(counts.vod_groups, "VOD group"),
        rule_part(counts.categories, "category"),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" and ");
    format!(
        "Ran {summary} for \"{playlist}\" in {}s.",
        float_to_string(counts.completed_in)
    )
}

/// `RunPlaylistSortAlpha::notifyCompleted()`: nothing when no rule ran.
async fn notify_sort_alpha(playlist: &Owner, counts: &SortCounts) -> laravel::Result<()> {
    if counts.live + counts.vod + counts.series == 0 {
        return Ok(());
    }
    let Some(user_id) = existing_user(Some(playlist.user_id)).await? else {
        return Ok(());
    };
    Notification::success()
        .title("Sort Alpha completed")
        .body(sort_alpha_body(&playlist.name, counts))
        .send_to(user_id)
        .await
}

fn sort_alpha_body(playlist: &str, counts: &SortCounts) -> String {
    let summary = [
        rule_part(counts.live, "live"),
        rule_part(counts.vod, "VOD"),
        rule_part(counts.series, "Series"),
    ]
    .into_iter()
    .flatten()
    .collect::<Vec<_>>()
    .join(" and ");
    format!(
        "Ran {summary} for \"{playlist}\" in {}s.",
        float_to_string(counts.completed_in)
    )
}

/// `RunPlaylistChannelEnableDisableRules::notifyCompleted()`.
async fn notify_channel_enable(playlist: &Owner, counts: &EnableCounts) -> laravel::Result<()> {
    let Some(user_id) = existing_user(Some(playlist.user_id)).await? else {
        return Ok(());
    };
    Notification::success()
        .title("Channel enable/disable rules completed")
        .body(channel_enable_body(&playlist.name, counts))
        .send_to(user_id)
        .await
}

fn channel_enable_body(playlist: &str, counts: &EnableCounts) -> String {
    let mut body = format!(
        "Enabled {} and disabled {} channels for \"{playlist}\" in {}s.",
        counts.enabled,
        counts.disabled,
        float_to_string(counts.completed_in)
    );
    if !counts.invalid_rules.is_empty() {
        body.push_str(&format!(" Skipped invalid rules: {}.", counts.invalid_rules.join(", ")));
    }
    body
}

/// `MergeChannels::notifyCompleted()`.
async fn notify_channel_merge(user_id: i64, counts: &crate::playlist::channel_merge::Counts) -> laravel::Result<()> {
    Notification::success()
        .title("Channel merge complete")
        .body(channel_merge_body(counts))
        .send_to(user_id)
        .await
}

fn channel_merge_body(counts: &crate::playlist::channel_merge::Counts) -> String {
    if counts.processed == 0 {
        return "No channels were merged.".to_owned();
    }
    let mut body = format!("Merged {} channels successfully.", counts.processed);
    if counts.deactivated > 0 {
        body.push_str(&format!(" {} failover channels were deactivated.", counts.deactivated));
    }
    body
}

/// `MergeEpisodes::notifyCompleted()`.
async fn notify_series_merge(user_id: i64, counts: &crate::playlist::series_merge::Counts) -> laravel::Result<()> {
    let mut body = lang::get!(
        ":series series linked, :episodes episode failover relationship(s) created or updated.",
        series = counts.linked_series,
        episodes = counts.processed_episodes
    );
    if counts.deactivated_episodes > 0 {
        body.push(' ');
        body.push_str(&lang::get!(
            ":count failover episode(s) deactivated.",
            count = counts.deactivated_episodes
        ));
    }
    Notification::success()
        .title(lang::get!("Series merge completed"))
        .body(body)
        .send_to(user_id)
        .await
}

/// Queued by the editor's sync pipeline for its Media Source Match phase, in place of
/// `MatchMediaServerSources`. Completes the phase whatever the outcome, as the PHP job's
/// `finally` does; pipeline runs regenerate STRM files in their own later phase, so only an
/// ad-hoc rebuild that changed the matches refreshes the playlist's STRM files (otherwise
/// "original"-url files stay on the old source).
#[derive(Queueable)]
pub struct MatchPlaylistMediaSources {
    pub playlist_id: i64,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub context: Value,
}

// Deduplicated in two, as `MatchMediaServerSources` is: unique per playlist and sync run (or
// ad hoc), so a pipeline run's phase job is never dropped for an ad-hoc rebuild's lock (which
// would strand the SyncRun at this phase), while the lock below serializes the rebuilds
#[job(name = "playlist.media-source-match", timeout = 15.minutes(), retry_for = 30.minutes(), max_errors = 1, unique_for = 30.minutes())]
impl MatchPlaylistMediaSources {
    fn unique_id(&self) -> String {
        let run = sync_run_id(&self.context).map_or_else(|| "adhoc".to_owned(), |id| id.to_string());
        format!("{}:{run}", self.playlist_id)
    }

    async fn handle(self, attempt: &Attempt) -> laravel::Result<()> {
        // One rebuild per playlist (`WithoutOverlapping`): a colliding run waits its turn
        let Some(lock) = RedisLock::acquire(format!("media-source-match:{}", self.playlist_id), 15 * 60).await? else {
            attempt.release(15.seconds());
            return Ok(());
        };
        let timezone = app_time::timezone(self.timezone.as_deref());
        let rebuilt = crate::media::source_match::rebuild_for_playlist(self.playlist_id, &timezone).await;
        lock.release().await?;
        let changed = match rebuilt {
            Ok(rebuilt) => rebuilt.is_some_and(|rebuilt| rebuilt.changed),
            Err(error) => {
                tracing::error!(playlist_id = self.playlist_id, %error, "MatchMediaServerSources: unhandled error");
                false
            }
        };
        if let Some(run_id) = sync_run_id(&self.context) {
            return sync_pipeline::complete_phase(run_id, SyncRunPhase::MediaSourceMatch).await;
        }
        if changed {
            crate::playlist::follow_ups::strm_refresh(self.playlist_id).await?;
        }
        Ok(())
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        tracing::error!(playlist_id = self.playlist_id, %error, "MatchMediaServerSources: unhandled error");
        if let Some(run_id) = sync_run_id(&self.context) {
            return sync_pipeline::complete_phase(run_id, SyncRunPhase::MediaSourceMatch).await;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::playlist::channel_merge::Counts as MergeCounts;

    #[test]
    fn summarizes_find_replace_rules_as_php_does() {
        let counts = FindReplaceCounts {
            live_channels: 1,
            vod_channels: 0,
            series: 2,
            live_groups: 0,
            vod_groups: 1,
            categories: 3,
            completed_in: 2.0,
        };
        assert_eq!(
            find_replace_body("Main", &counts),
            "Ran 1 live channel rule and 2 series rules and 1 VOD group rule and 3 category rules for \"Main\" in 2s."
        );
    }

    #[test]
    fn summarizes_sort_rules_as_php_does() {
        let counts = SortCounts {
            live: 2,
            vod: 0,
            series: 1,
            completed_in: 0.25,
        };
        assert_eq!(
            sort_alpha_body("Main", &counts),
            "Ran 2 live rules and 1 Series rule for \"Main\" in 0.25s."
        );
    }

    #[test]
    fn reports_enable_rules_with_the_invalid_ones() {
        let counts = EnableCounts {
            ran: true,
            enabled: 3,
            disabled: 0,
            invalid_rules: vec!["Bad".into(), "Worse".into()],
            completed_in: 1.5,
        };
        assert_eq!(
            channel_enable_body("Main", &counts),
            "Enabled 3 and disabled 0 channels for \"Main\" in 1.5s. Skipped invalid rules: Bad, Worse."
        );
    }

    #[test]
    fn reports_a_merge_and_an_empty_one() {
        let merged = MergeCounts {
            processed: 4,
            deactivated: 2,
            enabled_changed: true,
        };
        assert_eq!(
            channel_merge_body(&merged),
            "Merged 4 channels successfully. 2 failover channels were deactivated."
        );
        let empty = MergeCounts {
            processed: 0,
            deactivated: 5,
            enabled_changed: false,
        };
        assert_eq!(channel_merge_body(&empty), "No channels were merged.");
    }
}
