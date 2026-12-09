use std::path::PathBuf;

use laravel::queue::{Queueable, job};
use laravel::storage;
use serde_json::{Value, json};

use crate::epg::import;
use crate::playlist::sync_reset;
use crate::support::{app_time, callbacks};

/// Queued by the editor's `ProcessEpgImport` once it has the XMLTV file: parses the channels and
/// upserts them. The outcome goes back to the editor's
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
        let imported = import::import(self.epg_id, Some(self.file), &timezone).await?;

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
        self.fail(&error.to_string()).await
    }
}

impl ImportEpgChannels {
    /// The editor's `EpgChannelsImportFailed`: a download that never became the guide file is
    /// dropped, as `ProcessEpgImport` does, then the import fails unless its sync was reset.
    pub async fn fail(&self, error: &str) -> laravel::Result<()> {
        if let Some(download) = self.context.get("download_path").and_then(Value::as_str) {
            storage::disk("local")?.delete(download).await?;
        }
        let queued_at = self.context.get("queued_at").and_then(Value::as_f64).unwrap_or(0.0);
        if sync_reset::was_reset("Epg", self.epg_id, queued_at).await? {
            return Ok(());
        }
        let timezone = app_time::timezone(self.timezone.as_deref());
        import::fail_import(self.epg_id, error, &timezone).await
    }
}
