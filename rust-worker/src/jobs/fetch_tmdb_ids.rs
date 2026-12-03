use laravel::queue::{Queueable, job};
use serde_json::{Value, json};

use crate::media::tmdb::ids::{Lookup, Options};
use crate::php_queue;
use crate::php_time;

/// Queued by the editor's `FetchTmdbIds` for the sync pipeline's VOD/Series TMDB phases, in
/// place of its lookup (or its batch of chunk jobs). The editor's `TmdbIdsFetched` notifies,
/// reclassifies genre groups and completes the phase.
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
        let timezone = php_time::timezone(self.timezone.as_deref());
        let mut lookup = Lookup::new(&self.options, &timezone);
        let (stage, result) = match lookup.run().await {
            Ok(()) => ("completed", json!(lookup.counts)),
            Err(message) => ("failed", json!({"message": message, "counts": lookup.counts})),
        };
        tracing::info!(
            playlist_id = self.options.playlist_id,
            kind = self.options.kind,
            stage,
            "fetched TMDB ids"
        );
        report(self.options.playlist_id, stage, result, &self.context).await
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        report(
            self.options.playlist_id,
            "failed",
            json!({"message": error.to_string()}),
            &self.context,
        )
        .await
    }
}

async fn report(playlist_id: i64, stage: &str, result: Value, context: &Value) -> laravel::Result<()> {
    php_queue::push(
        "import",
        "App\\Jobs\\RustWorker\\TmdbIdsFetched@handle",
        json!({"playlist_id": playlist_id, "stage": stage, "result": result, "context": context}),
    )
    .await
}
