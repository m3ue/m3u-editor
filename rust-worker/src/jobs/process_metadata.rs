use laravel::queue::{Queueable, job};

use crate::media::series_sync::{self, Request};
use crate::media::vod_sync;
use crate::models::Playlist;
use crate::support::settings::GeneralSettings;

/// Queued in place of the editor's `ProcessVodChannels`: the fetch actions' named channels, or
/// a playlist's due movies (every enabled one with `force`).
#[derive(Queueable)]
pub struct ProcessVodMetadata {
    #[serde(default)]
    pub channel_ids: Option<Vec<i64>>,
    #[serde(default)]
    pub playlist_id: Option<i64>,
    #[serde(default)]
    pub force: bool,
}

#[job(name = "vod.process", tries = 1, timeout = 5.minutes())]
impl ProcessVodMetadata {
    async fn handle(self) -> laravel::Result<()> {
        let timezone = Some(GeneralSettings::load().await?.timezone_name());
        if let Some(channel_ids) = &self.channel_ids {
            return vod_sync::process_named(channel_ids, self.force, timezone).await;
        }
        let playlist = match self.playlist_id {
            Some(playlist_id) => Playlist::query().filter(Playlist::id.eq(playlist_id)).first().await?,
            None => None,
        };
        let Some(playlist) = playlist else {
            tracing::error!("Unable to process VOD channels: Playlist is null");
            return Ok(());
        };
        vod_sync::process_playlist(&playlist, None, self.force, timezone).await
    }
}

/// Queued in place of the editor's `ProcessM3uImportSeries` (`import`: a playlist's series
/// status starts processing and its own STRM setting applies) and
/// `ProcessM3uImportSeriesEpisodes`: named series, a playlist's eligible series, or those of
/// every playlist of the user's.
#[derive(Queueable)]
pub struct ProcessSeriesMetadata {
    #[serde(default)]
    pub series_ids: Option<Vec<i64>>,
    #[serde(default)]
    pub playlist_id: Option<i64>,
    #[serde(default)]
    pub all_playlists: bool,
    #[serde(default)]
    pub user_id: Option<i64>,
    #[serde(default = "yes")]
    pub notify: bool,
    #[serde(default)]
    pub overwrite_existing: bool,
    #[serde(default = "some_yes")]
    pub sync_stream_files: Option<bool>,
    #[serde(default)]
    pub import: bool,
}

fn yes() -> bool {
    true
}

fn some_yes() -> Option<bool> {
    Some(true)
}

#[job(name = "series.process", tries = 1, timeout = 60.minutes())]
impl ProcessSeriesMetadata {
    async fn handle(self) -> laravel::Result<()> {
        let timezone = Some(GeneralSettings::load().await?.timezone_name());
        let request = Request {
            user_id: self.user_id,
            notify: self.notify,
            overwrite_existing: self.overwrite_existing,
            sync_stream_files: self.sync_stream_files,
        };
        if let Some(series_ids) = &self.series_ids {
            return series_sync::process_named(series_ids, &request, timezone).await;
        }
        if let Some(playlist_id) = self.playlist_id.filter(|_| !self.all_playlists) {
            let Some(playlist) = Playlist::query().filter(Playlist::id.eq(playlist_id)).first().await? else {
                return Ok(());
            };
            if self.import {
                return series_sync::process_playlist(&playlist, None, self.overwrite_existing, timezone).await;
            }
            return series_sync::fetch_playlist(&playlist, None, &request, timezone).await;
        }
        series_sync::process_all(&request, timezone).await
    }
}
