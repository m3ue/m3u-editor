//! What a login reaches: its playlist's channels, movies, series and episodes, and the
//! recordings it may see, each a query already limited to them (`$playlist->channels()`). A
//! handler finds a record a request names through these, never by its id alone;
//! `tests/suite/login_lookups.rs` checks that.

use laravel::db::{self, Builder, col};

use super::{Login, features, streams};
use crate::models::Episode;
use crate::playlist::output::channels;

impl Login {
    /// The channels and movies its playlist serves, disabled ones included.
    pub async fn channels(&self) -> laravel::Result<Builder> {
        Ok(channels::related(&self.playlist).await?.select(["channels.*"]))
    }

    /// The enabled movies its playlist serves.
    pub async fn movies(&self) -> laravel::Result<Builder> {
        Ok(self
            .channels()
            .await?
            .filter(col("channels.is_vod").eq(true) & col("channels.enabled").eq(true)))
    }

    /// The series its playlist serves, disabled ones included.
    pub async fn series(&self) -> laravel::Result<Builder> {
        streams::series_relation(&self.playlist).await
    }

    /// The episodes of those series.
    pub async fn episodes(&self) -> laravel::Result<Builder<Episode>> {
        Ok(Episode::query().filter(
            Episode::is_aio_failover_clone.eq(false)
                & Episode::series_id.is_in(self.series().await?.select(["series.id"])),
        ))
    }

    /// The recordings it may see, as `r`: those on a DVR setting its playlist uses, less other
    /// logins' for a guest, and those of channels a limited playlist doesn't serve. `None` when
    /// its playlist uses no DVR setting.
    pub async fn recordings(&self) -> laravel::Result<Option<Builder>> {
        let auth_id = self.playlist_auth.as_ref().map(|auth| auth.id);
        let reachable = features::reachable_recordings(&self.playlist, auth_id, "r.").await?;
        Ok(reachable.map(|reachable| db::table("dvr_recordings as r").filter(reachable)))
    }
}
