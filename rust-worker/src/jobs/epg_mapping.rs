use laravel::queue::{Queueable, job};
use serde_json::{Value, json};

use crate::epg_mapping::{self, Options};
use crate::{php_queue, php_time};

/// Queued by the editor's `MapPlaylistChannelsToEpg` in place of its chunk, gather and update
/// jobs. The editor's `EpgChannelsMapped` queues `MapEpgToChannelsComplete` afterwards; a run the
/// map's restart stopped reports nothing, as the guarded chain's skipped jobs don't.
#[derive(Queueable)]
pub struct MapEpgChannels {
    pub options: Options,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "epg.map-channels", tries = 1, timeout = 120.minutes())]
impl MapEpgChannels {
    async fn handle(self) -> laravel::Result<()> {
        let timezone = php_time::timezone(self.timezone.as_deref());
        match epg_mapping::map(&self.options, &timezone).await {
            Ok(counts) if counts.reset => {
                tracing::info!(
                    map_id = self.options.map_id,
                    "EPG mapping stopped: the map was restarted"
                );
                Ok(())
            }
            Ok(counts) => {
                tracing::info!(
                    map_id = self.options.map_id,
                    mapped = counts.mapped,
                    "mapped EPG channels"
                );
                report("handle", json!(counts), self.context).await
            }
            Err(error) => report("failed", json!({"message": error.to_string()}), self.context).await,
        }
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        report("failed", json!({"message": error.to_string()}), self.context).await
    }
}

async fn report(method: &str, result: Value, context: Value) -> laravel::Result<()> {
    php_queue::push(
        "import",
        &format!("App\\Jobs\\RustWorker\\EpgChannelsMapped@{method}"),
        json!({"result": result, "context": context}),
    )
    .await
}
