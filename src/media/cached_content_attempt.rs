//! A cached content download's attempts (`DownloadCachedContentFile::handle()`), and their
//! ends (`App\Jobs\RustWorker\CachedContentDownloaded`): one download per playlist at a time,
//! waiting while the playlist's live viewers use up its connections, the row claimed before
//! its transfer (`media::cached_content`) starts, and a failed transfer tried again after a
//! backoff, for a day at most.

use std::net::IpAddr;
use std::path::PathBuf;

use laravel::db::col;
use laravel::model::{model, update};
use laravel::time::tz::TimeZone;
use serde::{Deserialize, Serialize};

use crate::media::cached_content::{self, Options, Outcome};
use crate::models::CachedContentFile;
use crate::proxy::cached;
use crate::support::php_cache::{self, CacheLock};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, network_guard, storage};

/// `$maxExceptions`: the failed transfers allowed before giving up. Waits for a free playlist
/// slot don't count.
const MAX_EXCEPTIONS: i64 = 3;
/// `$timeout`: movie files can be multi-GB.
const TIMEOUT_SECONDS: u64 = 3600;
/// A Downloading row with no progress for this long was abandoned (its worker died), so it
/// can be claimed again.
const STALE_DOWNLOAD_SECONDS: i64 = 600;
/// How long to wait before trying again while the playlist is busy.
const BUSY_RELEASE_SECONDS: i64 = 120;
const DEFAULT_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/115.0.0.0 Safari/537.36";
const ALLOWED_EXTENSIONS: [&str; 6] = ["mp4", "m4v", "mkv", "ts", "avi", "webm"];
const MAX_REDIRECTS: u32 = 5;
/// The waits before the next attempt after the first, second and third failure.
const BACKOFF_SECONDS: [i64; 3] = [10, 60, 300];
/// A day of attempts.
const GIVE_UP_AFTER_SECONDS: i64 = 86_400;

/// One attempt at a row's download: the failures so far, and when attempts stop.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attempt {
    pub cached_content_file_id: i64,
    #[serde(default)]
    pub exceptions: i64,
    #[serde(default)]
    pub give_up_at: Option<i64>,
}

/// What the transfer's end reads: the row, the playlist lock to release, and the attempt it
/// was.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Context {
    pub file_id: i64,
    pub lock_key: String,
    pub lock_owner: String,
    pub exceptions: i64,
    pub give_up_at: Option<i64>,
}

/// Where an attempt left off.
#[derive(Debug)]
pub enum Next {
    /// The row is claimed and its playlist locked: the transfer runs next.
    Transfer(Box<Options>, Context),
    /// Another attempt after this many seconds.
    Retry(Attempt, i64),
    /// Nothing more to do (done, failed or someone else's).
    Stop,
}

/// `lockKey()`: downloads are serialized per playlist, from the claim until the transfer ends.
pub fn lock_key(playlist_id: Option<i64>) -> String {
    let playlist = playlist_id.map_or_else(|| "none".to_owned(), |id| id.to_string());
    format!("cached-content-download:playlist:{playlist}")
}

/// `CachedContentFile::cancellationCacheKey()`.
pub(crate) fn cancellation_key(id: i64) -> String {
    format!("cached-content:cancel:{id}")
}

/// The source playlist, limited to what a download reads.
#[model(table = "playlists")]
struct SourcePlaylist {
    id: i64,
    uuid: String,
    user_agent: Option<String>,
    available_streams: i32,
}

#[model(table = "channels")]
struct SourceChannel {
    id: i64,
    url: Option<String>,
    url_custom: Option<String>,
    container_extension: Option<String>,
}

#[model(table = "episodes")]
struct SourceEpisode {
    id: i64,
    url: Option<String>,
    container_extension: Option<String>,
}

/// The row's movie or episode: `cacheSourceUrl()` (a channel's custom URL first) and its
/// container extension.
struct Source {
    url: String,
    container_extension: String,
}

impl Source {
    async fn of(row: &CachedContentFile) -> laravel::Result<Option<Self>> {
        let id = row.cacheable_id;
        Ok(match row.cacheable_type.as_str() {
            "App\\Models\\Channel" => SourceChannel::query()
                .filter(SourceChannel::id.eq(id))
                .first()
                .await?
                .map(|channel| Self {
                    url: channel
                        .url_custom
                        .filter(|url| !url.is_empty() && url != "0")
                        .or(channel.url)
                        .unwrap_or_default(),
                    container_extension: channel.container_extension.unwrap_or_default(),
                }),
            "App\\Models\\Episode" => SourceEpisode::query()
                .filter(SourceEpisode::id.eq(id))
                .first()
                .await?
                .map(|episode| Self {
                    url: episode.url.unwrap_or_default(),
                    container_extension: episode.container_extension.unwrap_or_default(),
                }),
            _ => None,
        })
    }

    /// `resolveExtension()`: the URL's, then the item's container extension, then mp4.
    fn extension(&self) -> String {
        let from_url = url_extension(&self.url);
        if ALLOWED_EXTENSIONS.contains(&from_url.as_str()) {
            return from_url;
        }
        let container = self.container_extension.to_lowercase();
        if ALLOWED_EXTENSIONS.contains(&container.as_str()) {
            container
        } else {
            "mp4".into()
        }
    }
}

/// `strtolower(pathinfo(parse_url($url, PHP_URL_PATH), PATHINFO_EXTENSION))`.
fn url_extension(url: &str) -> String {
    let path = laravel::http::client::reqwest::Url::parse(url)
        .map(|url| url.path().to_owned())
        .unwrap_or_default();
    let base = path.trim_end_matches('/').rsplit('/').next().unwrap_or_default();
    match base.rfind('.') {
        Some(dot) => base[dot + 1..].to_lowercase(),
        None => String::new(),
    }
}

/// `storagePathFor()`: the row's file under its playlist's directory, named by its uuid.
fn storage_path(row: &CachedContentFile, extension: &str) -> String {
    let playlist = row
        .playlist_id
        .map_or_else(|| "unassigned".to_owned(), |id| id.to_string());
    format!("{playlist}/{}.{}", row.uuid, extension.trim_start_matches('.'))
}

async fn find(id: i64) -> laravel::Result<Option<CachedContentFile>> {
    CachedContentFile::query()
        .filter(CachedContentFile::id.eq(id))
        .first()
        .await
}

impl Attempt {
    /// A row's first attempt, with a day to succeed in.
    pub fn first(cached_content_file_id: i64) -> Self {
        Self {
            cached_content_file_id,
            exceptions: 0,
            give_up_at: Some(app_time::instant().as_second() + GIVE_UP_AFTER_SECONDS),
        }
    }

    fn give_up_at(&self) -> i64 {
        self.give_up_at
            .unwrap_or_else(|| app_time::instant().as_second() + GIVE_UP_AFTER_SECONDS)
    }

    /// `handle()`. `guard_exempt_ips` are addresses the private network guard treats as public
    /// (the parity suite's local server; never any otherwise).
    pub async fn run(&self, guard_exempt_ips: &[IpAddr], timezone: &TimeZone) -> laravel::Result<Next> {
        let Some(row) = find(self.cached_content_file_id).await? else {
            // Deleted (or cancelled while Pending) before its turn
            return Ok(Next::Stop);
        };
        // `retryUntil()` for an attempt that waited
        if app_time::instant().as_second() >= self.give_up_at() {
            self.failed("Gave up after a day of attempts.", timezone).await?;
            return Ok(Next::Stop);
        }
        if !cached::is_enabled(&GeneralSettings::load().await?) {
            cached_content::mark_failed(row.id, "Caching is disabled.", timezone).await?;
            return Ok(Next::Stop);
        }
        let Some(source) = Source::of(&row).await? else {
            cached_content::mark_failed(row.id, "The source channel or episode no longer exists.", timezone).await?;
            return Ok(Next::Stop);
        };
        let playlist = match row.playlist_id {
            Some(id) => {
                SourcePlaylist::query()
                    .filter(SourcePlaylist::id.eq(id))
                    .first()
                    .await?
            }
            None => None,
        };
        let Some(playlist) = playlist else {
            cached_content::mark_failed(row.id, "The source playlist no longer exists.", timezone).await?;
            return Ok(Next::Stop);
        };

        let key = lock_key(row.playlist_id);
        let Some(lock) = CacheLock::try_acquire(&key, TIMEOUT_SECONDS + 300).await else {
            return Ok(self.wait_for_free_slot());
        };
        let next = self
            .hand_off(row, &source, &playlist, &key, &lock, guard_exempt_ips, timezone)
            .await;
        if !matches!(next, Ok(Next::Transfer(..))) {
            lock.release().await;
        }
        next
    }

    /// `handOff()`: the row claimed and its transfer's options, unless the playlist is busy,
    /// someone else owns the row, it was cancelled or its URL is refused.
    #[allow(clippy::too_many_arguments)]
    async fn hand_off(
        &self,
        row: CachedContentFile,
        source: &Source,
        playlist: &SourcePlaylist,
        key: &str,
        lock: &CacheLock,
        guard_exempt_ips: &[IpAddr],
        timezone: &TimeZone,
    ) -> laravel::Result<Next> {
        if playlist.available_streams > 0
            && crate::proxy::client::playlist_active_streams(&playlist.uuid).await
                >= i64::from(playlist.available_streams)
        {
            return Ok(self.wait_for_free_slot());
        }
        if !claim(row.id, timezone).await? {
            tracing::info!(
                "DownloadCachedContentFile: row {} is already Downloading/Completed or was deleted.",
                row.id
            );
            return Ok(Next::Stop);
        }
        if php_cache::has(&cancellation_key(row.id)).await {
            php_cache::forget_many(&[cancellation_key(row.id)]).await;
            cached_content::mark_cancelled(row.id, "Cancelled before download started.", timezone).await?;
            return Ok(Next::Stop);
        }
        if source.url.is_empty() {
            cached_content::mark_failed(row.id, "Source URL is empty.", timezone).await?;
            return Ok(Next::Stop);
        }
        if let Err(message) = network_guard::assert_url_safe(&source.url, guard_exempt_ips).await {
            cached_content::mark_failed(
                row.id,
                &format!("Source URL rejected (private network guard): {message}"),
                timezone,
            )
            .await?;
            return Ok(Next::Stop);
        }

        let settings = GeneralSettings::load().await?;
        let disk_root = storage::disk_root("cache").unwrap_or_else(|| storage::local_disk().join("cache"));
        let options = Options {
            file_id: row.id,
            url: source.url.clone(),
            user_agent: playlist
                .user_agent
                .clone()
                .filter(|agent| !agent.is_empty() && agent != "0")
                .unwrap_or_else(|| DEFAULT_USER_AGENT.into()),
            timeout: TIMEOUT_SECONDS,
            max_redirects: MAX_REDIRECTS,
            disk_root: PathBuf::from(disk_root.to_string_lossy().trim_end_matches('/')),
            relative_path: storage_path(&row, &source.extension()),
            throttle: crate::playlist::xtream_connection::provider_throttle(&settings),
            guard_exempt_ips: guard_exempt_ips.to_vec(),
        };
        let context = Context {
            file_id: row.id,
            lock_key: key.to_owned(),
            lock_owner: lock.owner().to_owned(),
            exceptions: self.exceptions,
            give_up_at: Some(self.give_up_at()),
        };
        Ok(Next::Transfer(Box::new(options), context))
    }

    /// `waitForFreeSlot()`: once the playlist's other download or live viewers leave room.
    fn wait_for_free_slot(&self) -> Next {
        Next::Retry(
            Self {
                give_up_at: Some(self.give_up_at()),
                ..self.clone()
            },
            BUSY_RELEASE_SECONDS,
        )
    }

    /// `failed()`: the row Failed (unless it completed meanwhile), and its file and partial
    /// file gone.
    pub async fn failed(&self, message: &str, timezone: &TimeZone) -> laravel::Result<()> {
        let Some(row) = find(self.cached_content_file_id).await? else {
            return Ok(());
        };
        if row.status == "completed" {
            return Ok(());
        }
        if let Some(path) = row.file_path.as_deref().filter(|path| !path.is_empty() && *path != "0") {
            let disk = row.disk.as_deref().filter(|disk| !disk.is_empty()).unwrap_or("cache");
            if let Some(root) = storage::disk_root(disk) {
                let _ = tokio::fs::remove_file(root.join(path)).await;
            }
        }
        let extension = match Source::of(&row).await? {
            Some(source) => source.extension(),
            None => "mp4".into(),
        };
        if let Some(root) = storage::disk_root("cache") {
            let _ = tokio::fs::remove_file(root.join(format!("{}.part", storage_path(&row, &extension)))).await;
        }
        if row.status != "failed" {
            let message = if message.is_empty() {
                "Download job failed."
            } else {
                message
            };
            cached_content::mark_failed(row.id, message, timezone).await?;
        }
        Ok(())
    }

    /// `afterFailedAttempt()`: the next attempt after the backoff, or none once the failures
    /// or the day ran out.
    pub async fn after_failure(&self, message: &str, timezone: &TimeZone) -> laravel::Result<Option<(Self, i64)>> {
        let next = Self {
            cached_content_file_id: self.cached_content_file_id,
            exceptions: self.exceptions + 1,
            give_up_at: Some(self.give_up_at()),
        };
        if next.exceptions >= MAX_EXCEPTIONS || app_time::instant().as_second() >= next.give_up_at() {
            next.failed(message, timezone).await?;
            return Ok(None);
        }
        let delay = BACKOFF_SECONDS[usize::try_from(next.exceptions - 1).unwrap_or(0).min(2)];
        Ok(Some((next, delay)))
    }
}

/// `claim()`: the row moved to Downloading when it's Pending, Failed, or a Downloading row whose
/// worker went quiet. Arr rows are the arr's to deliver. Whether this attempt got it.
async fn claim(id: i64, timezone: &TimeZone) -> laravel::Result<bool> {
    let now = app_time::to_second(app_time::now(timezone));
    let stale_before = laravel::time::Timestamp::from_second(now.as_second() - STALE_DOWNLOAD_SECONDS).unwrap_or(now);
    let claimed = update!(CachedContentFile::query()
        .filter(CachedContentFile::id.eq(id))
        .filter(col("source").ne("arr"))
        .filter(
            col("status").is_in(["pending", "failed"])
                | (col("status").eq("downloading") & col("updated_at").lt(stale_before))
        ) {
        status: "downloading".to_string(),
        bytes_downloaded: Some(0),
        bytes_per_second: None,
        updated_at: Some(now),
    })
    .await?;
    Ok(claimed > 0)
}

/// `CachedContentDownloaded`: the transfer ended, so its playlist lock is released, a
/// cancellation flag cleared, and a failure worth another attempt tried again. `Err` is the
/// transfer itself failing before it could finish the row. The attempt to queue, if any.
pub async fn transferred(
    context: &Context,
    result: &laravel::Result<Outcome>,
    timezone: &TimeZone,
) -> laravel::Result<Option<(Attempt, i64)>> {
    CacheLock::restore(&context.lock_key, context.lock_owner.clone())
        .release()
        .await;
    let attempt = Attempt {
        cached_content_file_id: context.file_id,
        exceptions: context.exceptions,
        give_up_at: context.give_up_at,
    };
    match result {
        Ok(outcome) if outcome.status == "cancelled" => {
            php_cache::forget_many(&[cancellation_key(context.file_id)]).await;
            Ok(None)
        }
        Ok(outcome) if outcome.status == "failed" && outcome.retry => {
            attempt
                .after_failure(outcome.message.as_deref().unwrap_or_default(), timezone)
                .await
        }
        Ok(_) => Ok(None),
        Err(error) => {
            let message = &error.to_string();
            // As the PHP job did before rethrowing, so the next attempt can claim the row
            if let Some(row) = find(context.file_id).await?
                && row.status != "failed"
            {
                cached_content::mark_failed(row.id, &format!("Unexpected error: {message}"), timezone).await?;
            }
            attempt.after_failure(message, timezone).await
        }
    }
}
