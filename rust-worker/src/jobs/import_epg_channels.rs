use std::path::PathBuf;

use laravel::queue::{Queueable, job};
use serde_json::{Value, json};

use crate::epg::import as epg_import;
use crate::support::{app_time, callbacks};

/// Queued by the editor's `ProcessEpgImport` (when `RUST_WORKER_ENABLED=true`) in place of
/// its XMLTV parse and `ProcessEpgImportChunk` jobs. The outcome goes back to the editor's
/// `import` queue, which runs the usual completion or failure handling.
#[derive(Queueable)]
pub struct ImportEpgChannels {
    pub epg_id: i64,
    /// The XMLTV file to read: the EPG's guide file, upload, or fresh download.
    pub file: PathBuf,
    /// The editor's `date_default_timezone_get()`, for the timestamps it writes.
    #[serde(default)]
    pub timezone: Option<String>,
    /// Opaque state the editor needs back (its download path, queue time and start time).
    #[serde(default)]
    pub context: Value,
}

#[job(name = "epg.import-channels", tries = 1, timeout = 60.minutes())]
impl ImportEpgChannels {
    async fn handle(self) -> laravel::Result<()> {
        let timezone = app_time::timezone(self.timezone.as_deref());
        let imported = epg_import::import(self.epg_id, Some(self.file), &timezone).await?;

        tracing::info!(
            epg_id = imported.epg_id,
            channels = imported.channels,
            programmes = imported.programmes,
            removed = imported.removed,
            "imported EPG channels in {:.2?} (parse {:.2?})",
            imported.total,
            imported.parsed_in,
        );

        callbacks::push(
            "import",
            "App\\Jobs\\RustWorker\\EpgChannelsImported@handle",
            json!({
                "epg_id": imported.epg_id,
                "user_id": imported.user_id,
                "batch_no": imported.batch_no,
                "channels": imported.channels,
                "programmes": imported.programmes,
                "context": self.context,
            }),
        )
        .await
    }

    /// Stands in for the `->catch()` on the PHP import chain, so the EPG never stays processing.
    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        callbacks::push(
            "import",
            "App\\Jobs\\RustWorker\\EpgChannelsImportFailed@handle",
            json!({
                "epg_id": self.epg_id,
                "error": error.to_string(),
                "context": self.context,
            }),
        )
        .await
    }
}
