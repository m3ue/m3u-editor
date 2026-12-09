use std::time::Duration;

use laravel::queue::{Queueable, job};
use laravel::time::ToSpan;

use crate::media::library_refresh;
use crate::media::server_sync::{self, Options};
use crate::notifications::Notification;
use crate::proxy::media_server::Integration;
use crate::support::php_cache::CacheLock;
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

/// `RefreshMediaServerLibraryJob`'s unique id, under Laravel's unique job lock prefix: the
/// editor's refreshes and the worker's take the same lock, so they collapse together.
fn refresh_lock(integration_id: i64) -> String {
    format!("laravel_unique_job:App\\Jobs\\RefreshMediaServerLibraryJob:refresh-media-server-{integration_id}")
}

/// `RefreshMediaServerLibraryJob::$uniqueFor`: the refreshes asked for within five minutes
/// of a queued or running one are dropped, so a bulk STRM sync scans each server once.
const REFRESH_UNIQUE_SECONDS: u64 = 300;

/// The editor's `RefreshMediaServerLibraryJob`: a media server's library scan, its owner told
/// how it went when asked to. Queued through `queue_after()`, which holds its unique lock.
#[derive(Queueable)]
pub struct RefreshMediaServerLibrary {
    pub integration_id: i64,
    pub notify: bool,
}

#[job(name = "media-server.refresh-library", tries = 3, timeout = 5.minutes())]
impl RefreshMediaServerLibrary {
    async fn handle(self) -> laravel::Result<()> {
        let refreshed = self.refresh().await;
        // The queue releases a unique job's lock once it ran
        Self::forget_lock(self.integration_id).await;
        refreshed
    }

    async fn failed(self, _error: &laravel::Error) -> laravel::Result<()> {
        Self::forget_lock(self.integration_id).await;
        Ok(())
    }
}

impl RefreshMediaServerLibrary {
    /// `queueAfter()`: the refresh queued after `delay_seconds`, unless one for the server is
    /// already queued or running.
    pub async fn queue_after(integration_id: i64, notify: bool, delay_seconds: i64) -> laravel::Result<()> {
        if CacheLock::try_acquire(&refresh_lock(integration_id), REFRESH_UNIQUE_SECONDS)
            .await
            .is_none()
        {
            return Ok(());
        }
        let refresh = Self { integration_id, notify };
        if delay_seconds > 0 {
            refresh.dispatch().delay(delay_seconds.seconds()).await?;
        } else {
            refresh.dispatch().await?;
        }
        Ok(())
    }

    /// The server's refresh lock released, so the next request queues again.
    pub async fn forget_lock(integration_id: i64) {
        CacheLock::force_release(&refresh_lock(integration_id)).await;
    }

    async fn refresh(&self) -> laravel::Result<()> {
        let Some(integration) = Integration::query()
            .filter(Integration::id.eq(self.integration_id))
            .first()
            .await?
        else {
            return Ok(());
        };
        if !matches!(integration.kind.as_str(), "jellyfin" | "emby" | "plex") {
            tracing::warn!(
                integration_id = integration.id,
                kind = integration.kind,
                "RefreshMediaServerLibraryJob: Unsupported media server type"
            );
            return Ok(());
        }

        let outcome = library_refresh::refresh(&integration).await;
        let notification = if outcome.success {
            tracing::info!(
                integration_id = integration.id,
                server_name = integration.name,
                "RefreshMediaServerLibraryJob: Library refresh triggered"
            );
            Notification::success()
                .title("Media Server Library Scan")
                .body(format!("Library scan triggered on \"{}\".", integration.name))
        } else {
            tracing::error!(
                integration_id = integration.id,
                message = outcome.message,
                "RefreshMediaServerLibraryJob: Failed to trigger library refresh"
            );
            Notification::danger()
                .title("Media Server Library Scan Failed")
                .body(format!(
                    "Failed to trigger library scan on \"{}\": {}",
                    integration.name, outcome.message
                ))
        };
        if self.notify
            && let Some(user_id) = crate::notifications::existing_user(Some(integration.user_id)).await?
        {
            notification.send_to(user_id).await?;
        }
        Ok(())
    }
}
