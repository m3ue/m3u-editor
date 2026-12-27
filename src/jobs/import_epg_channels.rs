use std::path::PathBuf;

use laravel::queue::{Queueable, job};
use laravel::storage;
use serde_json::Value;

use crate::epg::import;
use crate::models::Epg;
use crate::playlist::sync_reset;
use crate::support::app_time;

/// Queued by `ProcessEpgImport` once it has the XMLTV file: parses and upserts the channels,
/// installs the download as the guide file and completes the import
/// (`ProcessEpgImportComplete`), or fails it.
#[derive(Queueable)]
pub struct ImportEpgChannels {
    pub epg_id: i64,
    /// The XMLTV file to read: the EPG's guide file, upload, or fresh download.
    pub file: PathBuf,
    /// The editor's `date_default_timezone_get()`, for the timestamps it writes.
    #[serde(default)]
    pub timezone: Option<String>,
    /// The download to install, and when the import was queued and started (`microtime(true)`).
    #[serde(default)]
    pub context: Value,
}

#[job(name = "epg.import-channels", tries = 1, timeout = 60.minutes())]
impl ImportEpgChannels {
    async fn handle(self) -> laravel::Result<()> {
        let timezone = app_time::timezone(self.timezone.as_deref());
        let queued_at = self.context.get("queued_at").and_then(Value::as_f64).unwrap_or(0.0);
        let download = self.context.get("download_path").and_then(Value::as_str);
        let Some(imported) = import::import(self.epg_id, Some(self.file.clone()), Some(queued_at), &timezone).await?
        else {
            return self.skip(download).await;
        };

        tracing::info!(
            epg_id = imported.epg_id,
            channels = imported.channels,
            programmes = imported.programmes,
            removed = imported.removed,
            "imported EPG channels in {:.2?} (parse {:.2?})",
            imported.total,
            imported.parsed_in,
        );

        // The editor's `EpgChannelsImported`: like the chain's `SkipIfSyncReset`, a reset after
        // queueing drops the rest
        let Some(epg) = Epg::find(self.epg_id).await? else {
            return self.skip(download).await;
        };
        if sync_reset::was_reset("Epg", epg.id, queued_at).await? {
            return self.skip(download).await;
        }

        // The download parsed as XMLTV, so it becomes the EPG's guide file
        if let Some(download) = download {
            storage::disk("local")?
                .move_to(download, &format!("epg/{}/epg.xml", epg.uuid))
                .await?;
        }
        let started_at = self.context.get("started_at").and_then(Value::as_f64).unwrap_or(0.0);
        import::complete(epg.id, &imported.batch_no, started_at, &timezone).await
    }

    /// Stands in for the `->catch()` on the PHP import chain, so the EPG never stays processing.
    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        self.fail(&error.to_string()).await
    }
}

impl ImportEpgChannels {
    /// The EPG was deleted or its sync reset since the import was queued: the download is dropped.
    async fn skip(&self, download: Option<&str>) -> laravel::Result<()> {
        tracing::info!(
            epg_id = self.epg_id,
            "Skipping Rust EPG import completion: the EPG was deleted or its sync was reset"
        );
        if let Some(download) = download {
            storage::disk("local")?.delete(download).await?;
        }
        Ok(())
    }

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
