//! Cached content downloads: the transfer half of the editor's `DownloadCachedContentFile`.
//!
//! An attempt (`media::cached_content_attempt`, or the editor's first) claims the row (moving
//! it to Downloading), holds its playlist's download lock and resolves the source URL and file
//! path; this streams the source into `<path>.part` on the cache disk, every redirect hop
//! checked by the private network guard and pinned to the address that was checked, then moves
//! it into place and completes the row. Byte progress is written every MiB. Cancelling deletes
//! the row, which the download polls for.

use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use laravel::http::client::reqwest::Url;
use laravel::http::client::{self, StreamedResponse};
use laravel::model::update;
use laravel::time::ToSpan;
use laravel::time::tz::TimeZone;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;

use crate::models::CachedContentFile;
use crate::playlist::import::provider::{Provider, Throttle};
use crate::support::{app_time, network_guard};

/// The editor's `DownloadCachedContentFile::$timeout`, reported when a download runs past it.
const TIMED_OUT: &str = "App\\Jobs\\DownloadCachedContentFile has timed out.";
const PROGRESS_THRESHOLD: u64 = 1_048_576;
/// PHP reads the body 64 KiB at a time, checking progress after each read.
const READ_CHUNK_SIZE: u64 = 65_536;
const CANCELLATION_CHECK_INTERVAL: Duration = Duration::from_secs(2);

/// What an attempt hands over once it claimed the row.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Options {
    pub file_id: i64,
    pub url: String,
    pub user_agent: String,
    #[serde(default = "default_timeout")]
    pub timeout: u64,
    #[serde(default = "default_max_redirects")]
    pub max_redirects: u32,
    /// The cache disk's root directory, and the file's path under it.
    pub disk_root: PathBuf,
    pub relative_path: String,
    #[serde(default)]
    pub throttle: Throttle,
    /// Addresses the guard treats as public anyway (a test's local server; the
    /// app never sends any).
    #[serde(default)]
    pub guard_exempt_ips: Vec<IpAddr>,
}

fn default_timeout() -> u64 {
    3600
}

fn default_max_redirects() -> u32 {
    5
}

/// How a download ended. `retry` marks the failures the editor's job threw (so its queue tried
/// again); the others were final.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Outcome {
    pub status: String,
    pub message: Option<String>,
    pub retry: bool,
}

impl Outcome {
    fn completed() -> Self {
        Self {
            status: "completed".into(),
            message: None,
            retry: false,
        }
    }

    fn failed(message: impl Into<String>, retry: bool) -> Self {
        Self {
            status: "failed".into(),
            message: Some(message.into()),
            retry,
        }
    }

    fn cancelled(message: &str) -> Self {
        Self {
            status: "cancelled".into(),
            message: Some(message.into()),
            retry: false,
        }
    }
}

/// Why fetching the source stopped short of a response.
enum FetchError {
    /// A hop the private network guard refused.
    Guard(String),
    /// `RequestException` / `ConnectionException`.
    Http { message: String, status: Option<u16> },
    /// Anything else (the redirect limit).
    Other(String),
}

/// Download the row's source, within the editor's job timeout.
pub async fn download(options: &Options, timezone: &TimeZone) -> laravel::Result<Outcome> {
    let partial = options.disk_root.join(format!("{}.part", options.relative_path));
    let limit = Duration::from_secs(options.timeout);
    match laravel::task::timeout(limit, Download::new(options, timezone).run(&partial)).await {
        Ok(outcome) => outcome,
        Err(_) => {
            // `failed()`: the partial file goes and the row is failed
            let _ = tokio::fs::remove_file(&partial).await;
            mark_failed(options.file_id, TIMED_OUT, timezone).await?;
            Ok(Outcome::failed(TIMED_OUT, false))
        }
    }
}

struct Download<'a> {
    options: &'a Options,
    timezone: &'a TimeZone,
    bytes_expected: Option<i64>,
    last_reported: u64,
    last_progress_at: Option<Instant>,
    last_cancellation_check: Option<Instant>,
    cancelled: bool,
}

impl<'a> Download<'a> {
    fn new(options: &'a Options, timezone: &'a TimeZone) -> Self {
        Self {
            options,
            timezone,
            bytes_expected: None,
            last_reported: 0,
            last_progress_at: None,
            last_cancellation_check: None,
            cancelled: false,
        }
    }

    async fn run(mut self, partial: &Path) -> laravel::Result<Outcome> {
        let id = self.options.file_id;
        let response = match self.fetch().await {
            Ok(response) => response,
            Err(FetchError::Guard(message)) => {
                return self
                    .fail(format!("Redirect rejected (private network guard): {message}"), false)
                    .await;
            }
            Err(FetchError::Http { message, .. }) => return self.fail(format!("HTTP error: {message}"), true).await,
            Err(FetchError::Other(message)) => return self.fail(format!("Unexpected error: {message}"), true).await,
        };

        // Asked for the whole file, so a part of one is never the film, and asking again would
        // only get the same part (#1948)
        if response.status().as_u16() == 206 || response.header("Content-Range").is_some() {
            drop(response);
            return self
                .fail(
                    "The provider returned a partial response instead of the full file.",
                    false,
                )
                .await;
        }

        let content_type = response.header("Content-Type").unwrap_or_default().to_lowercase();
        if content_type.contains("mpegurl") {
            drop(response);
            return self
                .fail(
                    "The source is an HLS stream, which cannot be cached as a single file.",
                    false,
                )
                .await;
        }

        if let Err(message) = self.stream_to_disk(response, partial).await {
            let _ = tokio::fs::remove_file(partial).await;
            return self.fail(format!("Unexpected error: {message}"), true).await;
        }

        self.check_cancellation(true).await?;
        if self.cancelled {
            let _ = tokio::fs::remove_file(partial).await;
            mark_cancelled(id, "Cancelled mid-download.", self.timezone).await?;
            return Ok(Outcome::cancelled("Cancelled mid-download."));
        }

        let size = tokio::fs::metadata(partial)
            .await
            .map(|metadata| metadata.len())
            .unwrap_or(0);
        if size < 1 {
            let _ = tokio::fs::remove_file(partial).await;
            return self.fail("The provider returned an empty file.", false).await;
        }
        // A body that ended before its declared length isn't playable to the end, so it's
        // tried again rather than published (#1940). A longer one isn't refused: a compressed
        // response's length counts its compressed bytes.
        if let Some(expected) = self.bytes_expected
            && size < u64::try_from(expected).unwrap_or(0)
        {
            let _ = tokio::fs::remove_file(partial).await;
            return self
                .fail(
                    format!("The transfer ended early: {size} of {expected} bytes were received."),
                    true,
                )
                .await;
        }

        let destination = self.options.disk_root.join(&self.options.relative_path);
        if tokio::fs::rename(partial, &destination).await.is_err() {
            let _ = tokio::fs::remove_file(partial).await;
            return self.fail("Could not move the downloaded file into place.", false).await;
        }

        let now = Some(app_time::to_second(app_time::now(self.timezone)));
        let size = i64::try_from(size).unwrap_or(i64::MAX);
        update!(CachedContentFile::query().filter(CachedContentFile::id.eq(id)) {
            status: "completed".to_string(),
            disk: Some("cache".to_string()),
            file_path: Some(self.options.relative_path.clone()),
            file_size_bytes: Some(size),
            bytes_downloaded: Some(size),
            bytes_expected: self.bytes_expected,
            last_progress_at: now,
            last_verified_at: now,
            failure_count: 0,
            last_failed_at: None,
            last_error_message: None,
            updated_at: now,
        })
        .await?;

        Ok(Outcome::completed())
    }

    async fn fail(&self, message: impl Into<String>, retry: bool) -> laravel::Result<Outcome> {
        let message = message.into();
        mark_failed(self.options.file_id, &message, self.timezone).await?;
        Ok(Outcome::failed(message, retry))
    }

    /// `withProviderThrottling(fn () => fetchWithSafeRedirects())`: a provider slot and the
    /// configured delay, then the guarded GET, tried three times on 429/5xx.
    async fn fetch(&self) -> Result<StreamedResponse, FetchError> {
        let provider = Provider {
            user_agent: self.options.user_agent.clone(),
            verify_tls: true,
            throttle: self.options.throttle.clone(),
            reach_private: false,
        };

        provider
            .throttled_task(Some(&self.options.url), || async {
                let mut attempt = 1;
                loop {
                    match self.fetch_with_safe_redirects().await {
                        Err(FetchError::Http {
                            status: Some(status @ (429 | 500 | 502 | 503 | 504)),
                            ..
                        }) if attempt < 3 => {
                            let wait = 1000 * 2u64.pow(attempt - 1);
                            tracing::info!("HTTP {status} on attempt {attempt}/3, retrying in {wait}ms");
                            laravel::task::sleep(Duration::from_millis(wait)).await;
                            attempt += 1;
                        }
                        result => return result,
                    }
                }
            })
            .await
    }

    /// `PrivateNetworkGuard::get()`: the GET with redirects off, walking each `Location` so
    /// every hop passes the guard and connects to the address that was checked.
    async fn fetch_with_safe_redirects(&self) -> Result<StreamedResponse, FetchError> {
        let options = self.options;
        let mut current = options.url.clone();

        for _ in 0..=options.max_redirects {
            let ip = network_guard::assert_url_safe(&current, &options.guard_exempt_ips)
                .await
                .map_err(FetchError::Guard)?;
            let url = Url::parse(&current).map_err(|error| FetchError::Other(error.to_string()))?;
            let host = url.host_str().unwrap_or_default().trim_matches(['[', ']']).to_string();
            let port = url.port_or_known_default().unwrap_or(80);
            let pinned = SocketAddr::new(ip, port);

            let response = client::get(current.clone())
                .user_agent(&options.user_agent)
                .timeout(i64::try_from(options.timeout).unwrap_or(i64::MAX).seconds())
                .configure_transport(move |transport| {
                    transport
                        .redirect(client::reqwest::redirect::Policy::none())
                        .resolve(&host, pinned)
                })
                .stream()
                .await
                .map_err(|error| FetchError::Http {
                    message: error.to_string(),
                    status: None,
                })?;

            // `->throw()`: Laravel's RequestException (no body summary, the body is a stream)
            let status = response.status().as_u16();
            if status >= 400 {
                return Err(FetchError::Http {
                    message: format!("HTTP request returned status code {status}"),
                    status: Some(status),
                });
            }

            let location = response.header("Location").map(str::to_string);
            match location {
                Some(location) if response.redirect() && !location.is_empty() => {
                    current = url
                        .join(&location)
                        .map_err(|error| FetchError::Other(error.to_string()))?
                        .to_string();
                }
                _ => return Ok(response),
            }
        }

        Err(FetchError::Other(format!(
            "Exceeded {} redirects while fetching {}.",
            options.max_redirects, options.url
        )))
    }

    /// `streamResponseToDisk()`: the body into the partial file, with progress and the
    /// cancellation check along the way.
    async fn stream_to_disk(&mut self, response: StreamedResponse, partial: &Path) -> Result<(), String> {
        self.bytes_expected = response
            .header("Content-Length")
            .and_then(|length| length.trim().parse::<i64>().ok())
            .filter(|length| *length > 0);

        if let Some(directory) = partial.parent() {
            tokio::fs::create_dir_all(directory)
                .await
                .map_err(|error| error.to_string())?;
        }
        let mut out = tokio::fs::File::create(partial).await.map_err(|_| {
            format!(
                "Unable to open {}.part for writing on the cache disk.",
                self.options.relative_path
            )
        })?;

        // Progress and cancellation as PHP checks them, after each 64 KiB read
        let mut downloaded: u64 = 0;
        let mut chunks = response.chunks();
        'reading: while let Some(chunk) = chunks.next().await {
            let chunk = chunk.map_err(|error| error.to_string())?;
            if chunk.is_empty() {
                break;
            }
            let mut rest = &chunk[..];
            while !rest.is_empty() {
                let to_boundary = READ_CHUNK_SIZE - (downloaded % READ_CHUNK_SIZE);
                let (piece, after) = rest.split_at(rest.len().min(usize::try_from(to_boundary).unwrap_or(usize::MAX)));
                out.write_all(piece)
                    .await
                    .map_err(|_| format!("Write to the cache disk failed after {downloaded} bytes (disk full?)."))?;
                downloaded += piece.len() as u64;
                rest = after;

                if downloaded.is_multiple_of(READ_CHUNK_SIZE) {
                    self.report_progress(downloaded, false).await;
                    if self.cancelled {
                        break 'reading;
                    }
                }
            }
        }
        self.report_progress(downloaded, true).await;
        out.flush().await.map_err(|error| error.to_string())?;

        Ok(())
    }

    /// `reportDownloadProgress()`: the byte count every MiB (and at the end). Advisory, so a
    /// failed write is ignored.
    async fn report_progress(&mut self, downloaded: u64, force: bool) {
        if self.check_cancellation(false).await.is_err() {
            return;
        }
        if downloaded == 0 || downloaded == self.last_reported {
            return;
        }
        if !force && downloaded - self.last_reported < PROGRESS_THRESHOLD {
            return;
        }

        let now = Instant::now();
        let stamp = Some(app_time::to_second(app_time::now(self.timezone)));
        let written = update!(CachedContentFile::query().filter(CachedContentFile::id.eq(self.options.file_id)) {
            bytes_downloaded: Some(i64::try_from(downloaded).unwrap_or(i64::MAX)),
            bytes_expected: self.bytes_expected,
            bytes_per_second: self.bytes_per_second(downloaded, now),
            last_progress_at: stamp,
            updated_at: stamp,
        })
        .await;
        if written.is_ok() {
            self.last_reported = downloaded;
            self.last_progress_at = Some(now);
        }
    }

    /// `computeBytesPerSecond()`: the rate since the last report.
    fn bytes_per_second(&self, downloaded: u64, now: Instant) -> Option<i64> {
        let since = self.last_progress_at?;
        if self.last_reported == 0 {
            return None;
        }
        let seconds = (now.duration_since(since).as_secs_f64().round() as u64).max(1);
        let rate = ((downloaded - self.last_reported) as f64 / seconds as f64).round() as i64;
        (rate > 0).then_some(rate)
    }

    /// `checkCancellation()`: a cancelled download's row is gone. Polled every two seconds
    /// unless forced.
    async fn check_cancellation(&mut self, force: bool) -> laravel::Result<()> {
        let now = Instant::now();
        if !force
            && self
                .last_cancellation_check
                .is_some_and(|checked| now.duration_since(checked) < CANCELLATION_CHECK_INTERVAL)
        {
            return Ok(());
        }
        self.last_cancellation_check = Some(now);

        let exists = CachedContentFile::query()
            .filter(CachedContentFile::id.eq(self.options.file_id))
            .exists()
            .await?;
        if !exists {
            self.cancelled = true;
        }
        Ok(())
    }
}

/// `markFailed()`: Failed, with the reason (cut to 8,000 characters) and one more failure.
pub(crate) async fn mark_failed(id: i64, reason: &str, timezone: &TimeZone) -> laravel::Result<()> {
    let Some(row) = CachedContentFile::query()
        .filter(CachedContentFile::id.eq(id))
        .first()
        .await?
    else {
        return Ok(());
    };
    let now = Some(app_time::to_second(app_time::now(timezone)));
    update!(CachedContentFile::query().filter(CachedContentFile::id.eq(id)) {
        status: "failed".to_string(),
        failure_count: row.failure_count + 1,
        last_failed_at: now,
        last_error_message: Some(reason.chars().take(8000).collect::<String>()),
        updated_at: now,
    })
    .await?;
    tracing::warn!("DownloadCachedContentFile failed for row {id}: {reason}");
    Ok(())
}

/// `markCancelled()`: Failed with the reason, without counting a failure (a no-op once the
/// cancel deleted the row).
pub(crate) async fn mark_cancelled(id: i64, reason: &str, timezone: &TimeZone) -> laravel::Result<()> {
    let now = Some(app_time::to_second(app_time::now(timezone)));
    update!(CachedContentFile::query().filter(CachedContentFile::id.eq(id)) {
        status: "failed".to_string(),
        last_failed_at: now,
        last_error_message: Some(reason.chars().take(8000).collect::<String>()),
        updated_at: now,
    })
    .await?;
    Ok(())
}
