use laravel::queue::{Queueable, job};
use serde_json::Value;

use crate::playlist::strm_finish::{self, Context, Kind};
use crate::playlist::strm_sync::{self, SeriesOptions, VodOptions};
use crate::support::app_time;

/// Queued by the sync pipeline for its VOD STRM phases, or by `SyncVodStrmFiles`, in place of
/// its batch chain and cleanup job. `strm_finish` refreshes media servers, notifies and
/// completes the phase.
#[derive(Queueable)]
pub struct SyncVodStrm {
    pub options: VodOptions,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "playlist.sync-vod-strm", tries = 1, timeout = 120.minutes())]
impl SyncVodStrm {
    async fn handle(self) -> laravel::Result<()> {
        let timezone = app_time::timezone(self.timezone.as_deref());
        let playlist_id = self.options.playlist_id;
        match strm_sync::sync_vod(&self.options, &timezone).await {
            Ok(counts) => {
                tracing::info!(
                    playlist_id,
                    total = counts.total,
                    orphans = counts.orphans_removed,
                    "synced VOD STRM files"
                );
                if let Some(reason) = strm_finish::total_failure(Kind::Vod, &counts.errors, &counts.blocked) {
                    return Err(laravel::Error::msg(reason));
                }
                strm_finish::completed(
                    Kind::Vod,
                    playlist_id,
                    &counts.errors,
                    &counts.blocked,
                    &Context::from_value(&self.context),
                )
                .await
            }
            // `failed()` below tells the owner and completes the phase
            Err(error) => Err(error),
        }
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        strm_finish::failed(
            Kind::Vod,
            self.options.playlist_id,
            &error.to_string(),
            &Context::from_value(&self.context),
        )
        .await
    }
}

/// Queued by the sync pipeline for its Series STRM phases, or by `SyncSeriesStrmFiles`, in
/// place of its batch chain and cleanup job.
#[derive(Queueable)]
pub struct SyncSeriesStrm {
    pub options: SeriesOptions,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "playlist.sync-series-strm", tries = 1, timeout = 120.minutes())]
impl SyncSeriesStrm {
    async fn handle(self) -> laravel::Result<()> {
        let timezone = app_time::timezone(self.timezone.as_deref());
        let playlist_id = self.options.playlist_id;
        match strm_sync::sync_series(&self.options, &timezone).await {
            Ok(counts) => {
                tracing::info!(
                    playlist_id,
                    total = counts.total,
                    orphans = counts.orphans_removed,
                    "synced series STRM files"
                );
                if let Some(reason) = strm_finish::total_failure(Kind::Series, &counts.errors, &counts.blocked) {
                    return Err(laravel::Error::msg(reason));
                }
                strm_finish::completed(
                    Kind::Series,
                    playlist_id,
                    &counts.errors,
                    &counts.blocked,
                    &Context::from_value(&self.context),
                )
                .await
            }
            // `failed()` below tells the owner and completes the phase
            Err(error) => Err(error),
        }
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        strm_finish::failed(
            Kind::Series,
            self.options.playlist_id,
            &error.to_string(),
            &Context::from_value(&self.context),
        )
        .await
    }
}
