use laravel::queue::{Queueable, job};
use serde_json::{Value, json};

use crate::media::series_sync::{self, Request};
use crate::media::{on_demand, vod_metadata::Xtream};
use crate::models::{Playlist, Series};
use crate::playlist::profiles;
use crate::playlist::xtream_account::{self, DnsHealthOptions, ProfileCall, SeriesOptions, SeriesOutcome};
use crate::playlist::xtream_connection;
use crate::support::{app_time, lock::RedisLock, php_cache};

/// Queued by the editor's `UpdateXtreamStats` in place of its `userInfo()` call, then
/// `XtreamStatsFetched`: the status stored and cached. A second run for the same playlist
/// while one is in flight is dropped, as the unique PHP job is.
#[derive(Queueable)]
pub struct FetchXtreamStats {
    /// `p_{id}` or `a_{id}`, the PHP job's unique id.
    pub unique_id: String,
    pub xtream: Xtream,
    #[serde(default)]
    pub rate_limited: bool,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "xtream.stats", tries = 1, timeout = 2.minutes())]
impl FetchXtreamStats {
    async fn handle(self) -> laravel::Result<()> {
        let Some(lock) = RedisLock::acquire(format!("xtream-stats:{}", self.unique_id), 120).await? else {
            return Ok(());
        };
        let outcome = xtream_account::user_info(self.xtream.clone(), 3, self.rate_limited).await;
        lock.release().await?;
        xtream_account::finish_stats(&self.context, &self.xtream, &outcome).await
    }
}

/// Queued by the editor's `RefreshPlaylistProfiles` in place of its provider calls, then
/// `PlaylistProfilesRefreshed`: each profile's provider info stored and its expiry checked.
#[derive(Queueable)]
pub struct RefreshPlaylistProfiles {
    pub profiles: Vec<ProfileCall>,
    /// Wait 3-5 seconds after each profile (a playlist's or every playlist's profiles).
    #[serde(default)]
    pub pause: bool,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "xtream.refresh-profiles", tries = 1, timeout = 60.minutes())]
impl RefreshPlaylistProfiles {
    async fn handle(self) -> laravel::Result<()> {
        let results = xtream_account::refresh_profiles(&self.profiles, self.pause).await;
        profiles::finish_refresh(&results, &self.profiles).await
    }
}

/// Queued by the editor's `SyncXtreamSeries` once it resolved the category. Its outcome
/// finishes as `XtreamSeriesSynced` did: the provider outcome recorded, then each enabled
/// series' episodes fetched.
#[derive(Queueable)]
pub struct SyncXtreamSeries {
    pub options: SeriesOptions,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "xtream.sync-series", tries = 1, timeout = 60.minutes())]
impl SyncXtreamSeries {
    async fn handle(self) -> laravel::Result<()> {
        let timezone = app_time::timezone(self.timezone.as_deref());
        match xtream_account::sync_series(&self.options, &timezone).await {
            Ok(outcome) => series_synced(self.options.playlist_id, &outcome, self.timezone).await,
            Err(error) => {
                tracing::error!(
                    "Rust worker series import failed for playlist {} category {}: {error}",
                    self.options.playlist_id,
                    self.options.category_id
                );
                Ok(())
            }
        }
    }
}

/// `XtreamSeriesSynced::handle()`: the provider outcome recorded, then each enabled series'
/// episodes fetched (`ProcessM3uImportSeriesEpisodes($series)`), in the import's order.
pub async fn series_synced(
    playlist_id: i64,
    outcome: &SeriesOutcome,
    timezone_name: Option<String>,
) -> laravel::Result<()> {
    if Playlist::query().filter(Playlist::id.eq(playlist_id)).exists().await? {
        let xtream = xtream_connection::connection(playlist_id).await?;
        on_demand::record_provider_outcome(
            playlist_id,
            xtream.as_ref(),
            outcome.promoted_url.as_deref(),
            outcome.cooldown_started,
            &app_time::timezone(timezone_name.as_deref()),
        )
        .await?;
    }
    let existing = Series::query()
        .filter(Series::id.is_in(outcome.enabled_series_ids.clone()))
        .pluck(Series::id)
        .await?;
    for id in outcome.enabled_series_ids.iter().filter(|id| existing.contains(id)) {
        series_sync::process_named(&[*id], &Request::default(), timezone_name.clone()).await?;
    }
    Ok(())
}

/// Queued by the editor's `CheckXtreamDnsHealth` in place of `XtreamHealthService::checkAllUrls()`,
/// whose results it caches for the status panel. A second run for the same playlist while one
/// is in flight is dropped, as the unique PHP job is.
#[derive(Queueable)]
pub struct CheckXtreamDnsHealth {
    pub playlist_id: i64,
    pub options: DnsHealthOptions,
}

#[job(name = "xtream.dns-health", tries = 1, timeout = 5.minutes())]
impl CheckXtreamDnsHealth {
    async fn handle(self) -> laravel::Result<()> {
        let Some(lock) = RedisLock::acquire(format!("dns-health:{}", self.playlist_id), 300).await? else {
            return Ok(());
        };
        let results = xtream_account::check_all_urls(&self.options).await;
        lock.release().await?;
        // `CheckXtreamDnsHealth::storeResults()`: five minutes for the status panel
        php_cache::put(&format!("xtream_dns_health:{}", self.playlist_id), &json!(results), 300).await;
        Ok(())
    }
}
