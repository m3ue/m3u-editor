use laravel::queue::{Queueable, job};
use serde_json::{Value, json};

use crate::media::vod_metadata::Xtream;
use crate::playlist::xtream_account::{self, DnsHealthOptions, ProfileCall, SeriesOptions};
use crate::support::lock::RedisLock;
use crate::support::{app_time, callbacks};

/// Queued by the editor's `UpdateXtreamStats` in place of its `userInfo()` call. The editor's
/// `XtreamStatsFetched` stores the status and caches it. A second run for the same playlist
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
        let outcome = xtream_account::user_info(self.xtream, 3, self.rate_limited).await;
        lock.release().await?;
        callbacks::push(
            "default",
            "App\\Jobs\\RustWorker\\XtreamStatsFetched@handle",
            json!({"result": outcome, "context": self.context}),
        )
        .await
    }
}

/// Queued by the editor's `RefreshPlaylistProfiles` in place of its provider calls. The
/// editor's `PlaylistProfilesRefreshed` stores each profile's provider info and checks expiry.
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
        let results = xtream_account::refresh_profiles(self.profiles, self.pause).await;
        callbacks::push(
            "default",
            "App\\Jobs\\RustWorker\\PlaylistProfilesRefreshed@handle",
            json!({"result": {"profiles": results}, "context": self.context}),
        )
        .await
    }
}

/// Queued by the editor's `SyncXtreamSeries` once it resolved the category. The editor's
/// `XtreamSeriesSynced` records the provider outcome and queues the enabled series' episodes.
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
        let (method, result) = match xtream_account::sync_series(&self.options, &timezone).await {
            Ok(outcome) => ("handle", json!(outcome)),
            Err(error) => ("failed", json!({"message": error.to_string()})),
        };
        callbacks::push(
            "default",
            &format!("App\\Jobs\\RustWorker\\XtreamSeriesSynced@{method}"),
            json!({"result": result, "context": self.context}),
        )
        .await
    }
}

/// Queued by the editor's `CheckXtreamDnsHealth` in place of `XtreamHealthService::checkAllUrls()`.
/// The editor's `XtreamDnsHealthChecked` caches the results for the status panel. A second run
/// for the same playlist while one is in flight is dropped, as the unique PHP job is.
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
        callbacks::push(
            "default",
            "App\\Jobs\\RustWorker\\XtreamDnsHealthChecked@handle",
            json!({"result": results, "context": {"playlist_id": self.playlist_id}}),
        )
        .await
    }
}
