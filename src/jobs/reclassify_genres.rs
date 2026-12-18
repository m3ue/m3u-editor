use laravel::queue::{Queueable, job};

use crate::media::on_demand;
use crate::media::tmdb::client::Client;
use crate::media::tmdb::genre_reclassify;
use crate::models::Playlist;
use crate::notifications::Notification;
use crate::support::lang;
use crate::support::settings::GeneralSettings;

/// "Reclassify to TMDB Genres" (`ReclassifyTmdbGenres`): a playlist's VOD groups (`vod`) or
/// series categories (`series`) re-routed by TMDB genre, then the notification.
#[derive(Queueable)]
pub struct ReclassifyTmdbGenres {
    pub kind: String,
    pub playlist_id: i64,
    pub user_id: i64,
}

#[job(name = "tmdb.reclassify", tries = 1, timeout = 60.minutes())]
impl ReclassifyTmdbGenres {
    async fn handle(self) -> laravel::Result<()> {
        let Some(playlist) = Playlist::query()
            .filter(Playlist::id.eq(self.playlist_id))
            .first()
            .await?
        else {
            return Ok(());
        };
        let settings = GeneralSettings::load().await?;
        let timezone = settings.timezone();
        let client = on_demand::tmdb_config(&settings).map(Client::new);
        let vod = self.kind == "vod";
        if vod {
            genre_reclassify::vod_groups(&playlist, client.as_ref(), &timezone).await?;
        } else {
            genre_reclassify::categories(&playlist, client.as_ref(), &timezone).await?;
        }
        let (title, body) = if vod {
            (
                "Groups Reclassified",
                "Channels in non-genre-matching groups have been moved to Uncategorized.",
            )
        } else {
            (
                "Categories Reclassified",
                "Series in non-genre-matching categories have been moved to Uncategorized.",
            )
        };
        Notification::success()
            .title(lang::get(title))
            .body(lang::get(body))
            .send_to(self.user_id)
            .await
    }
}
