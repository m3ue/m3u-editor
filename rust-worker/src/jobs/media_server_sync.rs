use std::time::Duration;

use laravel::queue::{Queueable, job};

use crate::media::server_sync::{self, Options};
use crate::support::{app_time, lock::RedisLock, strings};

/// `config('dev.media_server_sync_timeout')`'s cap, in seconds.
const MAX_TIMEOUT_SECONDS: u64 = 125 * 60;

/// `SyncMediaServer::handle()`: the integration marked processing and its playlist set up,
/// then the library sync queued.
#[derive(Queueable)]
pub struct StartMediaServerSync {
    pub integration_id: i64,
}

#[job(name = "media-server.start", tries = 1, timeout = 5.minutes())]
impl StartMediaServerSync {
    async fn handle(self) -> laravel::Result<()> {
        let timezone = app_time::timezone(None);
        let batch_no = strings::ordered_uuid(app_time::instant());
        if let Some(options) = server_sync::start(self.integration_id, batch_no, &timezone).await? {
            SyncMediaServer {
                options,
                timezone: timezone.iana_name().map(str::to_owned),
                timeout: Some(sync_timeout()),
            }
            .dispatch()
            .await?;
        }
        Ok(())
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        server_sync::job_failed(self.integration_id, &error.to_string(), &app_time::timezone(None)).await
    }
}

/// `config('dev.media_server_sync_timeout')`: `MEDIA_SERVER_SYNC_TIMEOUT` (7200), capped.
fn sync_timeout() -> u64 {
    std::env::var("MEDIA_SERVER_SYNC_TIMEOUT")
        .ok()
        .map_or(7200, |timeout| crate::support::numbers::int(&timeout).max(0) as u64)
        .min(MAX_TIMEOUT_SECONDS)
}

/// The connection test, the library check and the sync (an AIOStreams sync only reads the
/// manifest), then its finish.
#[derive(Queueable)]
pub struct SyncMediaServer {
    pub options: Options,
    #[serde(default)]
    pub timezone: Option<String>,
    /// `config('dev.media_server_sync_timeout')`, in seconds.
    #[serde(default)]
    pub timeout: Option<u64>,
}

#[job(name = "media-server.sync", tries = 1, timeout = 126.minutes())]
impl SyncMediaServer {
    async fn handle(self) -> laravel::Result<()> {
        let timeout = self.timeout.unwrap_or(7200).min(MAX_TIMEOUT_SECONDS);
        // ShouldBeUnique per integration, for as long as a sync may run: a sync already under
        // way covers this one
        let key = format!("media-server-sync:{}", self.options.integration_id);
        let Some(lock) = RedisLock::acquire(key, timeout).await? else {
            return Ok(());
        };
        let timezone = app_time::timezone(self.timezone.as_deref());
        let outcome = laravel::task::timeout(
            Duration::from_secs(timeout),
            server_sync::sync(&self.options, &timezone),
        )
        .await;
        lock.release().await?;

        match outcome {
            Ok(Ok(outcome)) => server_sync::finish(&self.options, &outcome, &timezone).await,
            Ok(Err(error)) => server_sync::job_failed(self.options.integration_id, &error.to_string(), &timezone).await,
            // The queue worker's TimeoutExceededException
            Err(_) => {
                server_sync::job_failed(
                    self.options.integration_id,
                    "App\\Jobs\\SyncMediaServer has timed out.",
                    &timezone,
                )
                .await
            }
        }
    }
}
