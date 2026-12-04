//! A Channel Scrubber run's checks: `ProcessChannelScrubberChunk` for every chunk of 50 channels
//! `ProcessChannelScrubber` would queue, one after another (its chain) or in parallel (its
//! batch). The editor starts the run (status, log, start notification) and its
//! `ProcessChannelScrubberComplete` finishes it once the worker reports back.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use futures_util::{StreamExt, stream};
use laravel::http::client::{self, reqwest};
use laravel::model::{create, update};
use laravel::time::ToSpan;
use laravel::time::tz::TimeZone;
use serde::{Deserialize, Serialize};

use crate::models::{Channel, ChannelFailover, ChannelScrubber, ChannelScrubberLog, ChannelScrubberLogChannel};
use crate::playlist::import::provider::{Provider, Throttle};
use crate::support::{app_time, strings};

/// Channels per chunk job, as `ProcessChannelScrubber` splits them.
const CHUNK_SIZE: usize = 50;

const USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36";

/// Redirects Guzzle follows (`allow_redirects` max) before giving up.
const MAX_REDIRECTS: usize = 5;

/// The run `ProcessChannelScrubber` set up, and the chunk jobs' settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Options {
    pub scrubber_id: i64,
    pub log_id: i64,
    pub batch_no: String,
    /// The channels the run counted, in the order the query returned them.
    pub channel_ids: Vec<i64>,
    /// `http` or `ffprobe`.
    pub check_method: String,
    pub total_channels: i64,
    pub probe_timeout: u64,
    pub disable_dead: bool,
    pub enable_live: bool,
    pub protect_failover_channels: bool,
    /// The scrubber's `use_batching`: chunks run in parallel (as the batch's workers would)
    /// instead of one after another (the chain).
    #[serde(default)]
    pub use_batching: bool,
    #[serde(default = "default_batch_concurrency")]
    pub batch_concurrency: usize,
    /// `provider_max_concurrent_requests ?? 3`: the checks a chunk runs at once when provider
    /// throttling is off.
    #[serde(default = "default_concurrency")]
    pub concurrency: usize,
    #[serde(default)]
    pub throttle: Throttle,
}

fn default_batch_concurrency() -> usize {
    12
}

fn default_concurrency() -> usize {
    3
}

/// What the run did, for the editor's callback.
#[derive(Debug, Default, Serialize)]
pub struct Counts {
    pub dead: u64,
    pub disabled: u64,
    pub live: u64,
    /// Whether any channel's `enabled` changed (the editor's `ChannelObserver` then queues a
    /// Plex DVR sync).
    pub enabled_changed: bool,
}

/// Every chunk's checks and writes.
pub async fn scrub(options: &Options, timezone: &TimeZone) -> laravel::Result<Counts> {
    let run = Run {
        options,
        timezone,
        provider: Provider {
            user_agent: String::new(),
            verify_tls: true,
            throttle: options.throttle.clone(),
        },
        dead: AtomicU64::new(0),
        disabled: AtomicU64::new(0),
        live: AtomicU64::new(0),
        enabled_changed: AtomicBool::new(false),
        progress: tokio::sync::Mutex::new(()),
    };
    let limit = if options.use_batching {
        options.batch_concurrency.max(1)
    } else {
        1
    };
    let chunks: Vec<Vec<i64>> = options.channel_ids.chunks(CHUNK_SIZE).map(<[i64]>::to_vec).collect();
    let mut results = stream::iter(chunks.into_iter().map(|chunk| run.chunk(chunk))).buffer_unordered(limit);
    while let Some(result) = results.next().await {
        result?;
    }
    drop(results);

    Ok(Counts {
        dead: run.dead.into_inner(),
        disabled: run.disabled.into_inner(),
        live: run.live.into_inner(),
        enabled_changed: run.enabled_changed.into_inner(),
    })
}

struct Run<'a> {
    options: &'a Options,
    timezone: &'a TimeZone,
    provider: Provider,
    dead: AtomicU64,
    disabled: AtomicU64,
    live: AtomicU64,
    enabled_changed: AtomicBool,
    /// The progress update reads then writes, as PHP's `refresh()` then `update()`.
    progress: tokio::sync::Mutex<()>,
}

impl Run<'_> {
    /// `ProcessChannelScrubberChunk::handle()`.
    async fn chunk(&self, ids: Vec<i64>) -> laravel::Result<()> {
        let options = self.options;
        let scrubber = ChannelScrubber::query()
            .filter(ChannelScrubber::id.eq(options.scrubber_id))
            .first()
            .await?;
        let Some(scrubber) = scrubber else {
            return Ok(());
        };
        if scrubber.uuid.as_deref() != Some(options.batch_no.as_str()) || scrubber.status == "cancelled" {
            return Ok(());
        }

        // `Channel::whereIn()->get()`: no order, and the model's scope leaves out failover clones
        let channels = Channel::query()
            .filter(Channel::id.is_in(ids.iter().copied()) & Channel::is_aio_failover_clone.eq(false))
            .get()
            .await?;
        let protected: Vec<i64> = if options.protect_failover_channels && !channels.is_empty() {
            ChannelFailover::query()
                .filter(ChannelFailover::channel_failover_id.is_in(channels.iter().map(|channel| channel.id)))
                .pluck(ChannelFailover::channel_failover_id)
                .await?
        } else {
            Vec::new()
        };

        let dead = if options.check_method == "ffprobe" {
            self.check_ffprobe(&channels).await
        } else {
            self.check_http(&channels).await
        };

        let checked_at = app_time::now(self.timezone);
        let mut disabled: i64 = 0;
        for channel in channels.iter().filter(|channel| dead.contains(&channel.id)) {
            let title = channel
                .title
                .as_deref()
                .or(channel.name_custom.as_deref())
                .or(channel.name.as_deref())
                .unwrap_or("");
            let logged = create!(ChannelScrubberLogChannel {
                channel_scrubber_log_id: options.log_id,
                channel_id: Some(channel.id),
                // channel_scrubber_log_channels.title is varchar(255)
                title: strings::str_limit(title, 255),
                url: channel.url_custom.clone().or(channel.url.clone()).unwrap_or_default(),
                created_at: Some(checked_at),
                updated_at: Some(checked_at),
            })
            .await;
            if let Err(error) = logged {
                tracing::warn!(
                    "Channel scrubber: error processing dead channel #{}: {error}",
                    channel.id
                );
                continue;
            }

            let disable = options.disable_dead && channel.enabled == Some(true);
            let updated = if disable {
                update!(Channel::query().filter(Channel::id.eq(channel.id)) {
                    last_scrubbed_at: Some(checked_at),
                    last_scrubber_live: Some(false),
                    enabled: Some(false),
                    updated_at: Some(checked_at),
                })
                .await
            } else {
                update!(Channel::query().filter(Channel::id.eq(channel.id)) {
                    last_scrubbed_at: Some(checked_at),
                    last_scrubber_live: Some(false),
                    updated_at: Some(checked_at),
                })
                .await
            };
            match updated {
                Ok(_) if disable => {
                    disabled += 1;
                    self.enabled_changed.store(true, Ordering::Relaxed);
                }
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(
                        "Channel scrubber: error processing dead channel #{}: {error}",
                        channel.id
                    );
                }
            }
        }

        // Every channel that isn't dead is live
        let mut live: i64 = 0;
        for channel in channels.iter().filter(|channel| !dead.contains(&channel.id)) {
            live += 1;
            let enable = options.enable_live && channel.enabled != Some(true) && !protected.contains(&channel.id);
            let updated = if enable {
                update!(Channel::query().filter(Channel::id.eq(channel.id)) {
                    last_scrubbed_at: Some(checked_at),
                    last_scrubber_live: Some(true),
                    enabled: Some(true),
                    updated_at: Some(checked_at),
                })
                .await
            } else {
                update!(Channel::query().filter(Channel::id.eq(channel.id)) {
                    last_scrubbed_at: Some(checked_at),
                    last_scrubber_live: Some(true),
                    updated_at: Some(checked_at),
                })
                .await
            };
            match updated {
                Ok(_) if enable => self.enabled_changed.store(true, Ordering::Relaxed),
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(
                        "Channel scrubber: error updating live channel state #{}: {error}",
                        channel.id
                    );
                }
            }
        }

        // Eloquent's increment() touches updated_at too
        let dead_count = dead.len() as i64;
        if dead_count > 0 {
            ChannelScrubber::query()
                .filter(ChannelScrubber::id.eq(options.scrubber_id))
                .increment(ChannelScrubber::dead_count, dead_count)
                .updated_at(Some(checked_at))
                .await?;
        }
        if disabled > 0 {
            ChannelScrubberLog::query()
                .filter(ChannelScrubberLog::id.eq(options.log_id))
                .increment(ChannelScrubberLog::disabled_count, disabled)
                .updated_at(Some(checked_at))
                .await?;
        }
        if live > 0 {
            ChannelScrubberLog::query()
                .filter(ChannelScrubberLog::id.eq(options.log_id))
                .increment(ChannelScrubberLog::live_count, live)
                .updated_at(Some(checked_at))
                .await?;
        }
        self.dead.fetch_add(dead_count as u64, Ordering::Relaxed);
        self.disabled.fetch_add(disabled as u64, Ordering::Relaxed);
        self.live.fetch_add(live as u64, Ordering::Relaxed);

        // Progress: 90 points across the run's channels, capped at 95
        if options.total_channels > 0 {
            let _guard = self.progress.lock().await;
            let current = ChannelScrubber::query()
                .filter(ChannelScrubber::id.eq(options.scrubber_id))
                .first()
                .await?;
            if let Some(current) = current {
                let increment = (ids.len() as f64 / options.total_channels as f64) * 90.0;
                let progress = (current.progress + increment).min(95.0);
                if progress != current.progress {
                    update!(ChannelScrubber::query().filter(ChannelScrubber::id.eq(options.scrubber_id)) {
                        progress: progress,
                        updated_at: Some(app_time::now(self.timezone)),
                    })
                    .await?;
                }
            }
        }
        Ok(())
    }

    /// `probeHttpBatch()`: HEAD requests, one at a time under the provider throttle, or
    /// `concurrency` at a time (`Http::pool()`) without it. The dead channels' ids.
    async fn check_http(&self, channels: &[Channel]) -> Vec<i64> {
        let mut dead = Vec::new();
        if self.options.throttle.enabled {
            for channel in channels {
                let Some(url) = channel_url(channel) else {
                    log_result("OFF", channel);
                    dead.push(channel.id);
                    continue;
                };
                let is_dead = self
                    .provider
                    .throttled_task(|| async {
                        // `Http::head()` turns a redirect loop's last response into a
                        // ConnectionException, which the job counts as dead
                        !matches!(head(url, self.options.probe_timeout).await, Ok(status) if status < 300)
                    })
                    .await;
                log_result(if is_dead { "OFF" } else { "ON" }, channel);
                if is_dead {
                    dead.push(channel.id);
                }
            }
            return dead;
        }

        for batch in channels.chunks(self.options.concurrency.max(1)) {
            if batch.iter().all(|channel| channel_url(channel).is_none()) {
                dead.extend(batch.iter().map(|channel| channel.id));
                continue;
            }
            let statuses = futures_util::future::join_all(batch.iter().map(|channel| async move {
                match channel_url(channel) {
                    Some(url) => Some(head(url, self.options.probe_timeout).await),
                    None => None,
                }
            }))
            .await;
            for (channel, status) in batch.iter().zip(statuses) {
                match status {
                    // `Http::pool()` answers a redirect loop with its last (3xx) response, which
                    // hasn't failed()
                    Some(Ok(status)) if status < 400 => log_result("ON", channel),
                    Some(Err(Failure::Connection)) => {
                        log_result("OFF (Timeout)", channel);
                        dead.push(channel.id);
                    }
                    _ => {
                        log_result("OFF", channel);
                        dead.push(channel.id);
                    }
                }
            }
        }
        dead
    }

    /// `probeFfprobeBatch()`: ffprobe opens each stream, one at a time under the provider
    /// throttle, or `concurrency` at a time without it. The dead channels' ids.
    async fn check_ffprobe(&self, channels: &[Channel]) -> Vec<i64> {
        let mut dead = Vec::new();
        let timeout = self.options.probe_timeout;
        if self.options.throttle.enabled {
            for channel in channels {
                let Some(url) = channel_url(channel) else {
                    log_result("OFF", channel);
                    dead.push(channel.id);
                    continue;
                };
                let status = self.provider.throttled_task(|| ffprobe(url, timeout)).await;
                log_result(status, channel);
                if status != "ON" {
                    dead.push(channel.id);
                }
            }
            return dead;
        }

        for batch in channels.chunks(self.options.concurrency.max(1)) {
            let statuses = futures_util::future::join_all(batch.iter().map(|channel| async move {
                match channel_url(channel) {
                    Some(url) => ffprobe(url, timeout).await,
                    None => "OFF",
                }
            }))
            .await;
            for (channel, status) in batch.iter().zip(statuses) {
                // A process that couldn't start is plain "OFF" here
                let status = if status == "OFF (Error)" { "OFF" } else { status };
                log_result(status, channel);
                if status != "ON" {
                    dead.push(channel.id);
                }
            }
        }
        dead
    }
}

/// `url_custom ?? url`, or `None` when that is empty.
fn channel_url(channel: &Channel) -> Option<&str> {
    channel
        .url_custom
        .as_deref()
        .or(channel.url.as_deref())
        .filter(|url| !strings::falsy(url))
}

/// How a check request failed without a response.
#[derive(Debug)]
enum Failure {
    /// No connection, or no answer in time (`ConnectionException`).
    Connection,
    /// Anything else that threw.
    Other,
}

/// `Http::timeout()->withHeaders(['User-Agent' => …])->head($url)`: the final status, following
/// up to Guzzle's 5 redirects (a longer chain stops at its last redirect response).
async fn head(url: &str, timeout: u64) -> Result<u16, Failure> {
    let request = client::head(url)
        .header("User-Agent", USER_AGENT)
        .timeout((timeout as i64).seconds())
        .configure_transport(|transport| {
            transport.redirect(reqwest::redirect::Policy::custom(|attempt| {
                if attempt.previous().len() > MAX_REDIRECTS {
                    attempt.stop()
                } else {
                    attempt.follow()
                }
            }))
        });
    match request.send().await {
        Ok(response) => Ok(response.status().as_u16()),
        Err(client::Error::Connection(_)) => Err(Failure::Connection),
        Err(_) => Err(Failure::Other),
    }
}

/// `ffprobe -v quiet -analyzeduration 1000000 -probesize 1000000 -i <url>` with the timeout:
/// "ON", "OFF" (a non-zero exit), "OFF (Timeout)" or "OFF (Error)" (it couldn't run).
async fn ffprobe(url: &str, timeout: u64) -> &'static str {
    let child = tokio::process::Command::new("ffprobe")
        .args([
            "-v",
            "quiet",
            "-analyzeduration",
            "1000000",
            "-probesize",
            "1000000",
            "-i",
            url,
        ])
        .kill_on_drop(true)
        .output();
    match laravel::task::timeout(Duration::from_secs(timeout), child).await {
        Ok(Ok(output)) if output.status.success() => "ON",
        Ok(Ok(_)) => "OFF",
        Ok(Err(_)) => "OFF (Error)",
        Err(_) => "OFF (Timeout)",
    }
}

/// The IPTV-CHECK style result line: `[      ON       ] Channel Name`.
fn log_result(status: &str, channel: &Channel) {
    let name = channel
        .title
        .clone()
        .or(channel.name_custom.clone())
        .or(channel.name.clone())
        .unwrap_or_else(|| format!("#{}", channel.id));
    tracing::info!("[{status:^15}] {name}");
}
