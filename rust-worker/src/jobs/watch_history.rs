use laravel::db::{self, col};
use laravel::model::update;
use laravel::queue::{Attempt, Queueable, job};
use laravel::time::ToSpan;
use laravel::time::tz::TimeZone;

use crate::media::watch_history::{self, Client, Error, QUIET_SECONDS, SyncStats};
use crate::models::{PlaylistAuth, ViewerWatchProgress, WatchHistoryIntegration};
use crate::notifications::{Notification, existing_user};
use crate::support::app_time;
use crate::support::lang;
use crate::support::php_cache::CacheLock;
use crate::support::settings::GeneralSettings;

fn push_lock(integration_id: i64, progress_id: i64) -> String {
    format!("laravel_unique_job:App\\Jobs\\PushWatchHistoryProgress:{integration_id}:{progress_id}")
}

fn sync_lock(integration_id: i64, playlist_auth_id: i64) -> String {
    format!("laravel_unique_job:App\\Jobs\\SyncWatchHistoryIntegration:{integration_id}:{playlist_auth_id}")
}

/// `$uniqueFor`: the lock is kept across a long film's worth of releases.
const PUSH_UNIQUE_SECONDS: u64 = 21600;

const SYNC_UNIQUE_SECONDS: u64 = 1800;

/// `WatchHistoryIntegration::pushing()`: enabled, pushing progress and signed in.
fn pushing() -> laravel::db::Builder<WatchHistoryIntegration> {
    WatchHistoryIntegration::query().filter(
        WatchHistoryIntegration::enabled.eq(true)
            & WatchHistoryIntegration::push_progress.eq(true)
            & WatchHistoryIntegration::access_token.is_not_null(),
    )
}

/// `WatchHistoryScrobbler::queue()`: once the Xtream API saved a Playlist Auth viewer's movie
/// or episode progress, a delayed push to each of the auth's accounts the client doesn't
/// scrobble to itself.
pub async fn queue_pushes(
    progress: &ViewerWatchProgress,
    playlist_auth_id: Option<i64>,
    client_providers: &[String],
) -> laravel::Result<()> {
    let Some(playlist_auth_id) = playlist_auth_id.filter(|id| *id != 0) else {
        return Ok(());
    };
    if !matches!(progress.content_type.as_str(), "vod" | "episode") {
        return Ok(());
    }
    let attached = db::table("playlist_auth_watch_history_integration")
        .select(["watch_history_integration_id"])
        .filter(col("playlist_auth_id").eq(playlist_auth_id));
    let integrations = pushing()
        .filter(col("id").is_in(attached))
        .order_by(WatchHistoryIntegration::id)
        .get()
        .await?;
    for integration in integrations {
        if client_providers.contains(&integration.provider) {
            continue;
        }
        PushWatchHistoryProgress::queue(integration.id, progress.id).await?;
    }
    Ok(())
}

/// The editor's `PushWatchHistoryProgress`: one progress row pushed to one account once the
/// row has stopped changing. Unique per (account, row), so the saves a player makes every few
/// seconds collapse into this one job, which waits by releasing itself until the row has
/// been quiet for `QUIET_SECONDS`.
#[derive(Queueable)]
pub struct PushWatchHistoryProgress {
    pub integration_id: i64,
    pub progress_id: i64,
}

// Releasing to wait out playback counts as an attempt, so the job is bound by time
#[job(name = "watch-history.push-progress", retry_for = 12.hours(), max_errors = 1)]
impl PushWatchHistoryProgress {
    async fn handle(self, attempt: &Attempt) -> laravel::Result<()> {
        let step = self.step().await;
        match step {
            Ok(Some(delay)) => attempt.release(delay.seconds()),
            _ => CacheLock::force_release(&push_lock(self.integration_id, self.progress_id)).await,
        }
        step.map(|_| ())
    }

    async fn failed(self, _error: &laravel::Error) -> laravel::Result<()> {
        CacheLock::force_release(&push_lock(self.integration_id, self.progress_id)).await;
        Ok(())
    }
}

impl PushWatchHistoryProgress {
    /// Queued a quiet period from now, unless the pair already has one queued.
    pub async fn queue(integration_id: i64, progress_id: i64) -> laravel::Result<()> {
        if CacheLock::try_acquire(&push_lock(integration_id, progress_id), PUSH_UNIQUE_SECONDS)
            .await
            .is_some()
        {
            Self {
                integration_id,
                progress_id,
            }
            .dispatch()
            .delay(QUIET_SECONDS.seconds())
            .await?;
        }
        Ok(())
    }

    /// `handle()`: the seconds to release the job for when it should try again.
    pub async fn step(&self) -> laravel::Result<Option<i64>> {
        let integration = pushing()
            .filter(WatchHistoryIntegration::id.eq(self.integration_id))
            .first()
            .await?;
        let progress = ViewerWatchProgress::query()
            .filter(ViewerWatchProgress::id.eq(self.progress_id))
            .first()
            .await?;
        let (Some(integration), Some(progress)) = (integration, progress) else {
            return Ok(None);
        };
        let timezone = GeneralSettings::load().await?.timezone();

        let now = app_time::now(&timezone).as_second();
        let quiet_for = progress
            .updated_at
            .map_or(i64::MAX, |updated_at| (now - updated_at.as_second()).abs());
        if quiet_for < QUIET_SECONDS {
            return Ok(Some(QUIET_SECONDS - quiet_for + 1));
        }

        let Some(mut client) = Client::new(integration, timezone.clone()) else {
            return Ok(None);
        };
        match watch_history::push(&mut client, &progress, &timezone).await {
            Ok(_) => Ok(None),
            Err(Error::App(error)) => Err(error),
            Err(Error::Remote(failure)) => {
                if let Some(seconds) = failure.retry_after {
                    return Ok(Some(seconds));
                }
                if !failure.signed_out {
                    update!(WatchHistoryIntegration::query().filter(WatchHistoryIntegration::id.eq(self.integration_id)) {
                        last_error: Some(failure.message.clone()),
                        updated_at: Some(app_time::now(&timezone)),
                    })
                    .await?;
                }
                tracing::info!(
                    integration_id = self.integration_id,
                    progress_id = self.progress_id,
                    error = %failure.message,
                    "Watch history push failed"
                );
                Ok(None)
            }
        }
    }
}

/// The editor's `SyncWatchHistoryIntegration`: an on-demand import or export between one
/// Playlist Auth's watch progress and an account (`watch_history::sync`), then the owner
/// notified with what changed.
#[derive(Queueable)]
pub struct SyncWatchHistoryIntegration {
    pub integration_id: i64,
    pub playlist_auth_id: i64,
    /// `import`, `replace`, `export` or `sync`.
    pub mode: String,
}

#[job(name = "watch-history.sync", tries = 1, timeout = 30.minutes())]
impl SyncWatchHistoryIntegration {
    async fn handle(self) -> laravel::Result<()> {
        let result = self.run().await;
        CacheLock::force_release(&sync_lock(self.integration_id, self.playlist_auth_id)).await;
        result
    }

    async fn failed(self, _error: &laravel::Error) -> laravel::Result<()> {
        CacheLock::force_release(&sync_lock(self.integration_id, self.playlist_auth_id)).await;
        Ok(())
    }
}

impl SyncWatchHistoryIntegration {
    /// Queued unless one is already queued or running for the pair.
    pub async fn queue(integration_id: i64, playlist_auth_id: i64, mode: &str) -> laravel::Result<bool> {
        if CacheLock::try_acquire(&sync_lock(integration_id, playlist_auth_id), SYNC_UNIQUE_SECONDS)
            .await
            .is_none()
        {
            return Ok(false);
        }
        Self {
            integration_id,
            playlist_auth_id,
            mode: mode.to_owned(),
        }
        .dispatch()
        .await?;
        Ok(true)
    }

    pub async fn run(&self) -> laravel::Result<()> {
        let integration = WatchHistoryIntegration::query()
            .filter(WatchHistoryIntegration::id.eq(self.integration_id))
            .first()
            .await?;
        let playlist_auth = PlaylistAuth::query()
            .filter(PlaylistAuth::id.eq(self.playlist_auth_id))
            .first()
            .await?;
        let (Some(integration), Some(playlist_auth)) = (integration, playlist_auth) else {
            return Ok(());
        };
        let Some(user_id) = existing_user(Some(integration.user_id)).await? else {
            return Ok(());
        };
        let timezone = GeneralSettings::load().await?.timezone();
        let Some(mut client) = Client::new(integration, timezone.clone()) else {
            return Ok(());
        };
        let label = client.provider().label();
        let auth = playlist_auth.name.clone().unwrap_or_default();

        let stats = match watch_history::sync(&mut client, &playlist_auth, &self.mode).await {
            Ok(stats) => stats,
            Err(error) => {
                let message = error.to_string();
                self.save_error(&message, &timezone).await?;
                return Notification::danger()
                    .title(lang::trans(
                        ":provider sync failed for :auth",
                        &[("provider", &label), ("auth", &auth)],
                    ))
                    .body(message)
                    .send_to(user_id)
                    .await;
            }
        };

        Notification::success()
            .title(lang::trans(
                ":provider sync finished for :auth",
                &[("provider", &label), ("auth", &auth)],
            ))
            .body(summary(&stats, label))
            .send_to(user_id)
            .await
    }

    async fn save_error(&self, message: &str, timezone: &TimeZone) -> laravel::Result<()> {
        update!(WatchHistoryIntegration::query().filter(WatchHistoryIntegration::id.eq(self.integration_id)) {
            last_error: Some(message.to_owned()),
            updated_at: Some(app_time::now(timezone)),
        })
        .await?;
        Ok(())
    }
}

/// The notification body: what changed, or "Nothing to change.".
pub fn summary(stats: &SyncStats, provider: &str) -> String {
    let count = |key: &str, count: i64| lang::trans(key, &[("count", &count), ("provider", &provider)]);
    let parts: Vec<String> = [
        (stats.imported, ":count added"),
        (stats.updated, ":count updated"),
        (stats.cleared, ":count local entries cleared"),
        (stats.exported, ":count sent to :provider"),
        (stats.unchanged, ":count already up to date"),
        (stats.unmatched, ":count not found in the library"),
    ]
    .into_iter()
    .filter(|(value, _)| *value != 0)
    .map(|(value, key)| count(key, value))
    .collect();
    if parts.is_empty() {
        lang::get("Nothing to change.")
    } else {
        format!("{}.", parts.join(", "))
    }
}
