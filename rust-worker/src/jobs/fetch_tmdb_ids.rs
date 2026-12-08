use laravel::queue::{Queueable, job};
use serde_json::Value;

use crate::media::tmdb::ids::{Lookup, Options};
use crate::media::tmdb_sync::{self, Outcome};
use crate::support::app_time;

/// Queued by the editor's `FetchTmdbIds` for the sync pipeline's VOD/Series TMDB phases, in
/// place of its lookup (or its batch of chunk jobs), then finished by `tmdb_sync::finished()`:
/// the notification, the genre reclassify and the phase.
#[derive(Queueable)]
pub struct FetchTmdbIds {
    pub options: Options,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "playlist.fetch-tmdb-ids", tries = 1, timeout = 360.minutes())]
impl FetchTmdbIds {
    async fn handle(self) -> laravel::Result<()> {
        let timezone = app_time::timezone(self.timezone.as_deref());
        let mut lookup = Lookup::new(&self.options, &timezone);
        let result = lookup.run().await;
        tracing::info!(
            playlist_id = self.options.playlist_id,
            kind = self.options.kind,
            failed = result.is_err(),
            "fetched TMDB ids"
        );
        let outcome = match &result {
            Ok(()) => Outcome::Completed(&lookup.counts),
            Err(message) => Outcome::Failed(Some(message)),
        };
        tmdb_sync::finished(
            self.options.playlist_id,
            outcome,
            &self.context,
            Some(&self.options.tmdb),
            &timezone,
        )
        .await
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        let timezone = app_time::timezone(self.timezone.as_deref());
        let message = error.to_string();
        tmdb_sync::finished(
            self.options.playlist_id,
            Outcome::Failed(Some(&message)),
            &self.context,
            Some(&self.options.tmdb),
            &timezone,
        )
        .await
    }
}
