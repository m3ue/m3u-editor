//! A Channel Scrubber run: `ProcessChannelScrubber`'s start (status, log, start notification,
//! the channels to check), then `ProcessChannelScrubberChunk` for every chunk of 50 channels it
//! would queue, one after another (its chain) or in parallel (its batch), then
//! `ProcessChannelScrubberComplete`'s finish (the log, the post-scan merge, the notification).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use futures_util::{StreamExt, stream};
use laravel::http::client::{self, reqwest};
use laravel::model::{create, update};
use laravel::time::ToSpan;
use laravel::time::tz::TimeZone;
use serde::{Deserialize, Serialize};

use laravel::db::{self, Values, col};
use laravel::time::Timestamp;
use serde_json::json;

use crate::jobs::MergePlaylistChannels;
use crate::models::{
    Channel, ChannelFailover, ChannelScrubber, ChannelScrubberLog, ChannelScrubberLogChannel, Playlist,
};
use crate::notifications::{Notification, existing_user};
use crate::playlist::import::provider::{Provider, Throttle};
use crate::playlist::{stream_probe, sync_pipeline, xtream_connection};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, json as php_json, network_guard, numbers, strings};

/// The logs a scrubber keeps (`ProcessChannelScrubberComplete::$maxLogs`).
const MAX_LOGS: u64 = 15;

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
    /// The FFprobe checks save the stream stats they read (see `stats_sample`).
    #[serde(default)]
    pub save_stream_stats: bool,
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

/// The run `start()` set up, which the finish reads (`ProcessChannelScrubberComplete`'s
/// arguments).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Started {
    pub scrubber_id: i64,
    pub log_id: i64,
    pub batch_no: String,
    pub start: Timestamp,
}

/// `ProcessChannelScrubber::handle()`: the scrubber marked processing under a new batch, its
/// channels counted, its log and the start notification, and the checks' options. `None` when
/// there's nothing to scan (the scrubber is gone, or its run failed and is marked so).
pub async fn start(scrubber_id: i64, timezone: &TimeZone) -> laravel::Result<Option<(Options, Started)>> {
    let start = app_time::instant();
    let batch_no = strings::ordered_uuid(start);
    let Some(scrubber) = find(scrubber_id).await? else {
        return Ok(None);
    };
    let now = app_time::now(timezone);
    db::table("channel_scrubbers")
        .filter(col("id").eq(scrubber.id))
        .update(
            Values::new()
                .set("uuid", db::raw!("{batch_no}::uuid"))
                .set("progress", 0.0)
                .set("status", "processing")
                .set("processing", true)
                .set("last_run_at", now)
                .set("errors", None::<String>)
                .set("updated_at", now),
        )
        .await?;

    match run_started(&scrubber, &batch_no, start, timezone).await {
        Ok(started) => Ok(started),
        Err(error) => {
            let message = error.to_string();
            tracing::error!("Error processing channel scrubber #{}: {message}", scrubber.id);
            if let Some(user_id) = existing_user(Some(scrubber.user_id)).await? {
                Notification::danger()
                    .title(format!("Channel Scrubber \"{}\" failed", scrubber.name))
                    .body("Please view your notifications for details.")
                    .broadcast(user_id)
                    .await;
                Notification::danger()
                    .title(format!("Channel Scrubber \"{}\" failed", scrubber.name))
                    .body(message.clone())
                    .send_to_database(user_id)
                    .await?;
            }
            mark_failed(scrubber.id, &message, timezone).await?;
            Ok(None)
        }
    }
}

async fn find(scrubber_id: i64) -> laravel::Result<Option<ChannelScrubber>> {
    ChannelScrubber::query()
        .filter(ChannelScrubber::id.eq(scrubber_id))
        .first()
        .await
}

/// `handle()`'s `try` block.
async fn run_started(
    scrubber: &ChannelScrubber,
    batch_no: &str,
    start: Timestamp,
    timezone: &TimeZone,
) -> laravel::Result<Option<(Options, Started)>> {
    let playlist = match scrubber.playlist_id {
        Some(id) => Playlist::query().filter(Playlist::id.eq(id)).exists().await?,
        None => false,
    };
    if !playlist {
        let error = "No playlist associated with this scrubber.";
        tracing::error!("Channel scrubber #{}: {error}", scrubber.id);
        mark_failed(scrubber.id, error, timezone).await?;
        return Ok(None);
    }

    // `$playlist->channels()`, its failover clones left out by the model's scope
    let channels = || {
        let mut query = db::table("channels")
            .filter(col("playlist_id").eq(scrubber.playlist_id) & col("is_aio_failover_clone").eq(false));
        if !scrubber.include_vod {
            query = query.filter(col("is_vod").eq(false));
        }
        if scrubber.scan_failovers {
            query = query.filter(in_use(scrubber.recovery_reset_at));
        } else if !scrubber.scan_all {
            query = query.filter(col("enabled").eq(true));
        }
        query
    };
    let channel_count = channels().count().await?;
    db::table("channel_scrubbers")
        .filter(col("id").eq(scrubber.id))
        .update(
            Values::new()
                .set("channel_count", channel_count)
                .set("dead_count", 0)
                .set("progress", 3.0)
                .set("updated_at", app_time::now(timezone)),
        )
        .await?;
    let now = app_time::now(timezone);
    let log_id = db::table("channel_scrubber_logs")
        .insert_get_id(
            Values::new()
                .set("channel_scrubber_id", scrubber.id)
                .set("user_id", scrubber.user_id)
                .set("playlist_id", scrubber.playlist_id)
                .set("status", "processing")
                .set("channel_count", channel_count)
                .set("updated_at", now)
                .set("created_at", now),
            "id",
        )
        .await?;

    if let Some(user_id) = existing_user(Some(scrubber.user_id)).await? {
        Notification::info()
            .title(format!("Channel Scrubber \"{}\" started", scrubber.name))
            .body(format!(
                "Scanning {channel_count} channel(s). You will be notified when complete."
            ))
            .send_to(user_id)
            .await?;
    }

    // `pluck('id')`: no order, as PHP's
    let channel_ids: Vec<i64> = channels().pluck("id").await?;
    let settings = GeneralSettings::load().await?;
    let options = Options {
        scrubber_id: scrubber.id,
        log_id,
        batch_no: batch_no.to_owned(),
        channel_ids,
        check_method: scrubber.check_method.clone(),
        total_channels: i64::try_from(channel_count).unwrap_or(i64::MAX),
        probe_timeout: u64::try_from(scrubber.probe_timeout).unwrap_or(0),
        disable_dead: scrubber.disable_dead,
        enable_live: scrubber.enable_live,
        protect_failover_channels: scrubber.protect_failover_channels,
        save_stream_stats: scrubber.save_stream_stats,
        use_batching: scrubber.use_batching,
        batch_concurrency: crate::config::editor().queue_max_processes(),
        concurrency: settings
            .value("provider_max_concurrent_requests")
            .map_or(3, php_json::int)
            .max(0) as usize,
        throttle: xtream_connection::provider_throttle(&settings),
    };
    Ok(Some((
        options,
        Started {
            scrubber_id: scrubber.id,
            log_id,
            batch_no: batch_no.to_owned(),
            start,
        },
    )))
}

/// The channels a scrubber that scans failovers checks: the enabled ones, both sides of every
/// failover (a backup auto-merge disabled included), and those a check found dead since the
/// recovery retries were last reset, so a dead channel is retried until it's live again even
/// once it's disabled or its failover is gone.
fn in_use(recovery_reset_at: Option<Timestamp>) -> db::Condition {
    let linked = |column: &str| db::table("channel_failovers").select([column]);
    let mut retry = col("last_scrubber_live").eq(false);
    if let Some(reset_at) = recovery_reset_at {
        retry &= col("last_scrubbed_at").ge(reset_at);
    }
    col("enabled").eq(true)
        | col("id").is_in(linked("channel_id"))
        | col("id").is_in(linked("channel_failover_id"))
        | retry
}

/// "Reset recovery retries": the channels found dead so far are no longer retried (unless
/// they're enabled or in a failover), as when their streams were retired on purpose.
pub async fn reset_recovery(scrubber: &ChannelScrubber, now: Timestamp) -> laravel::Result<()> {
    ChannelScrubber::query()
        .filter(ChannelScrubber::id.eq(scrubber.id))
        .update_values(Values::new().set("recovery_reset_at", now).set("updated_at", now))
        .await?;
    Ok(())
}

/// The scrubber failed: done, with the error.
async fn mark_failed(scrubber_id: i64, error: &str, timezone: &TimeZone) -> laravel::Result<()> {
    db::table("channel_scrubbers")
        .filter(col("id").eq(scrubber_id))
        .update(
            Values::new()
                .set("status", "failed")
                .set("errors", error)
                .set("progress", 100.0)
                .set("processing", false)
                .set("updated_at", app_time::now(timezone)),
        )
        .await?;
    Ok(())
}

/// `handleScrubberFailure()`: the checks failed.
pub async fn fail(scrubber_id: i64, message: &str, timezone: &TimeZone) -> laravel::Result<()> {
    let Some(scrubber) = find(scrubber_id).await? else {
        return Ok(());
    };
    let error = format!("Error running scrubber \"{}\": {message}", scrubber.name);
    if let Some(user_id) = existing_user(Some(scrubber.user_id)).await? {
        Notification::danger()
            .title(format!("Channel Scrubber \"{}\" failed", scrubber.name))
            .body("Please view your notifications for details.")
            .broadcast(user_id)
            .await;
        Notification::danger()
            .title(format!("Channel Scrubber \"{}\" failed", scrubber.name))
            .body(error.clone())
            .send_to_database(user_id)
            .await?;
    }
    mark_failed(scrubber.id, &error, timezone).await
}

/// The checks are done: the `ChannelObserver`'s Plex DVR sync when a channel's `enabled`
/// changed, then `ProcessChannelScrubberComplete::handle()`.
pub async fn finish(started: &Started, counts: &Counts, timezone: &TimeZone) -> laravel::Result<()> {
    if counts.enabled_changed {
        crate::jobs::SyncPlexDvr::queue_if_configured(None, "channel_observer").await?;
    }
    complete(started, timezone).await
}

/// `ProcessChannelScrubberComplete::handle()`: a stale or cancelled run's log is cancelled;
/// otherwise the log and the scrubber are completed, the oldest logs past 15 trimmed, the Live
/// merge rebuilt when asked, and the owner notified.
pub async fn complete(started: &Started, timezone: &TimeZone) -> laravel::Result<()> {
    let scrubber = find(started.scrubber_id).await?;
    let Some(scrubber) = scrubber.filter(|scrubber| {
        scrubber.uuid.as_deref() == Some(started.batch_no.as_str()) && scrubber.status != "cancelled"
    }) else {
        db::table("channel_scrubber_logs")
            .filter(col("id").eq(started.log_id))
            .update(
                Values::new()
                    .set("status", "cancelled")
                    .set("updated_at", app_time::now(timezone)),
            )
            .await?;
        return Ok(());
    };

    // `round($start->diffInSeconds(now()), 2)`
    let elapsed = app_time::instant().as_microsecond() - started.start.as_microsecond();
    let runtime = numbers::round(elapsed as f64 / 1_000_000.0, 2);
    let now = app_time::now(timezone);
    // disabled_count and live_count were accumulated by the checks
    db::table("channel_scrubber_logs")
        .filter(col("id").eq(started.log_id))
        .update(
            Values::new()
                .set("status", "completed")
                .set("channel_count", scrubber.channel_count)
                .set("dead_count", scrubber.dead_count)
                .set("runtime", runtime)
                .set("updated_at", now),
        )
        .await?;

    // The oldest logs past the most kept (`orderBy('created_at')->limit()->delete()`)
    let logs = db::table("channel_scrubber_logs").filter(col("channel_scrubber_id").eq(scrubber.id));
    let log_count = logs.clone().count().await?;
    if log_count > MAX_LOGS {
        let oldest: Vec<i64> = logs
            .order_by(col("created_at").asc())
            .order_by(col("id").asc())
            .limit(log_count - MAX_LOGS)
            .pluck("id")
            .await?;
        db::table("channel_scrubber_logs")
            .filter(col("id").is_in(oldest))
            .delete()
            .await?;
    }

    db::table("channel_scrubbers")
        .filter(col("id").eq(scrubber.id))
        .update(
            Values::new()
                .set("status", "completed")
                .set("sync_time", runtime)
                .set("progress", 100.0)
                .set("processing", false)
                .set("errors", None::<String>)
                .set("updated_at", now),
        )
        .await?;

    post_scan_merge(&scrubber, timezone).await?;

    if let Some(user_id) = existing_user(Some(scrubber.user_id)).await? {
        Notification::success()
            .title(format!("Channel Scrubber \"{}\" completed", scrubber.name))
            .body(format!(
                "Checked {} channel(s), found {} dead link(s). Completed in {} seconds.",
                scrubber.channel_count,
                scrubber.dead_count,
                numbers::float_to_string(runtime)
            ))
            .send_to(user_id)
            .await?;
    }
    Ok(())
}

/// `dispatchPostScanMerge()`: the playlist's Live merge rebuilt in full (scrubbers only check
/// Live channels), when the scrubber asks for it and the playlist auto-merges.
async fn post_scan_merge(scrubber: &ChannelScrubber, timezone: &TimeZone) -> laravel::Result<()> {
    if !scrubber.rebuild_failovers_after_scan {
        return Ok(());
    }
    let Some(playlist_id) = scrubber.playlist_id else {
        return Ok(());
    };
    let Some(playlist) = Playlist::query().filter(Playlist::id.eq(playlist_id)).first().await? else {
        return Ok(());
    };
    let (enabled, deactivate_failover, config) = sync_pipeline::auto_merge_columns(playlist.id).await?;
    if !enabled {
        return Ok(());
    }
    let mut merge = sync_pipeline::auto_merge(&playlist, deactivate_failover, &config).channel_merge("live");
    merge.new_channels_only = Some(false);
    merge.force_complete_remerge = true;
    // `MergeChannels` runs for its preferred playlist, and does nothing when it's gone
    if Playlist::query()
        .filter(Playlist::id.eq(merge.playlist_id))
        .exists()
        .await?
    {
        MergePlaylistChannels {
            playlist_id: merge.playlist_id,
            context: json!({"sync_run_id": null, "user_id": merge.user_id}),
            merges: vec![merge],
            timezone: timezone.iana_name().map(str::to_owned),
        }
        .dispatch()
        .await?;
    }
    Ok(())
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
            reach_private: false,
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
        let mut channels = Channel::query()
            .filter(Channel::id.is_in(ids.iter().copied()) & Channel::is_aio_failover_clone.eq(false))
            .get()
            .await?;
        // A channel the owner's checks may not reach is skipped, neither dead nor live
        let reach_private = network_guard::stream_checks_reach_private(Some(scrubber.user_id)).await;
        if !reach_private {
            let mut allowed = Vec::with_capacity(channels.len());
            for channel in channels {
                if let Some(url) = channel_url(&channel)
                    && let Err(message) = network_guard::check_stream_url(url, false).await
                {
                    tracing::warn!("Channel scrubber: skipping channel #{}: {message}", channel.id);
                    continue;
                }
                allowed.push(channel);
            }
            channels = allowed;
        }
        let protected: Vec<i64> = if options.protect_failover_channels && !channels.is_empty() {
            ChannelFailover::query()
                .filter(ChannelFailover::channel_failover_id.is_in(channels.iter().map(|channel| channel.id)))
                .pluck(ChannelFailover::channel_failover_id)
                .await?
        } else {
            Vec::new()
        };

        let dead = if options.check_method == "ffprobe" {
            self.check_ffprobe(&channels, reach_private).await
        } else {
            self.check_http(&channels, reach_private).await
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
    async fn check_http(&self, channels: &[Channel], reach_private: bool) -> Vec<i64> {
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
                    .throttled_task(Some(url), || async {
                        // `Http::head()` turns a redirect loop's last response into a
                        // ConnectionException, which the job counts as dead
                        !matches!(head(url, self.options.probe_timeout, reach_private).await, Ok(status) if status < 300)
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
                    Some(url) => Some(head(url, self.options.probe_timeout, reach_private).await),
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
    async fn check_ffprobe(&self, channels: &[Channel], reach_private: bool) -> Vec<i64> {
        let mut dead = Vec::new();
        let timeout = self.options.probe_timeout;
        if self.options.throttle.enabled {
            for channel in channels {
                let Some(url) = channel_url(channel) else {
                    log_result("OFF", channel);
                    dead.push(channel.id);
                    continue;
                };
                let stats = self.wants_stats(channel);
                let (status, output) = self
                    .provider
                    .throttled_task(Some(url), || ffprobe(url, timeout, stats, reach_private))
                    .await;
                log_result(status, channel);
                if status != "ON" {
                    dead.push(channel.id);
                }
                self.save_stats(channel, output).await;
            }
            return dead;
        }

        for batch in channels.chunks(self.options.concurrency.max(1)) {
            let results = futures_util::future::join_all(batch.iter().map(|channel| async move {
                match channel_url(channel) {
                    Some(url) => ffprobe(url, timeout, self.wants_stats(channel), reach_private).await,
                    None => ("OFF", None),
                }
            }))
            .await;
            for (channel, (status, output)) in batch.iter().zip(results) {
                // A process that couldn't start is plain "OFF" here
                let status = if status == "OFF (Error)" { "OFF" } else { status };
                log_result(status, channel);
                if status != "ON" {
                    dead.push(channel.id);
                }
                self.save_stats(channel, output).await;
            }
        }
        dead
    }

    /// Whether a check reads the channel's stream stats: when the scrubber saves them, for a
    /// live channel the stream probe would probe (`eligibleForProbe()`, not AIOStreams').
    fn wants_stats(&self, channel: &Channel) -> bool {
        self.options.save_stream_stats
            && channel.is_vod != Some(true)
            && channel.probe_enabled
            && channel.aio_integration_id.is_none()
    }

    /// A live check's stream stats, saved when they're a complete sample. A failed write only
    /// logs, as the probe's own, and the check's result stands.
    async fn save_stats(&self, channel: &Channel, output: Option<Vec<u8>>) {
        let Some(stats) = output.and_then(|output| stats_sample(&output)) else {
            return;
        };
        let saved =
            stream_probe::save_sampled_channel_stats(channel.id, channel.stream_stats_probed_at, &stats, self.timezone)
                .await;
        if let Err(error) = saved {
            tracing::warn!(
                "Channel scrubber: error saving stream stats for channel #{}: {error}",
                channel.id
            );
        }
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
/// up to Guzzle's 5 redirects (a longer chain stops at its last redirect response). A check
/// that must stay public has each hop held to the guard; a refused hop counts as dead.
async fn head(url: &str, timeout: u64, reach_private: bool) -> Result<u16, Failure> {
    if !reach_private {
        return match network_guard::head(url, USER_AGENT, (timeout as i64).seconds(), MAX_REDIRECTS).await {
            network_guard::Head::Status(status) | network_guard::Head::TooManyRedirects(status) => Ok(status),
            network_guard::Head::Failed(client::Error::Connection(_)) => Err(Failure::Connection),
            network_guard::Head::Refused(_) | network_guard::Head::Failed(_) => Err(Failure::Other),
        };
    }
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
/// "ON", "OFF" (a non-zero exit), "OFF (Timeout)" or "OFF (Error)" (it couldn't run). With
/// `stats`, the same sample's streams and format are printed as JSON too, and a live stream's
/// output comes back with its status.
async fn ffprobe(url: &str, timeout: u64, stats: bool, reach_private: bool) -> (&'static str, Option<Vec<u8>>) {
    let mut arguments = vec!["-v", "quiet", "-analyzeduration", "1000000", "-probesize", "1000000"];
    if stats {
        arguments.extend(["-print_format", "json", "-show_streams", "-show_format"]);
    }
    arguments.extend(["-i", url]);
    let child = crate::support::ffprobe::run(&arguments, reach_private);
    match laravel::task::timeout(Duration::from_secs(timeout), child).await {
        Ok(Ok(output)) if output.status.success() => ("ON", stats.then_some(output.stdout)),
        Ok(Ok(_)) => ("OFF", None),
        Ok(Err(_)) => ("OFF (Error)", None),
        Err(_) => ("OFF (Timeout)", None),
    }
}

/// A check's stream stats, when its short sample was enough to read the video (a codec and its
/// size): a sample cut short leaves the saved stats as they were.
pub fn stats_sample(output: &[u8]) -> Option<serde_json::Value> {
    let stats = stream_probe::parse_stream_stats(output, true);
    let complete = stats.as_array()?.iter().any(|entry| {
        let stream = &entry["stream"];
        stream["codec_type"] == "video"
            && stream["codec_name"].as_str().is_some_and(|name| !name.is_empty())
            && stream["width"].as_i64().is_some_and(|width| width > 0)
            && stream["height"].as_i64().is_some_and(|height| height > 0)
    });
    complete.then_some(stats)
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

/// `RunChannelScrubbers` for one scrubber: processing again from no progress, and queued. A
/// run skips a scrubber already pending or processing; a restart doesn't.
pub async fn queue_run(scrubber: &ChannelScrubber, restart: bool, now: Timestamp) -> laravel::Result<bool> {
    if !restart && matches!(scrubber.status.as_str(), "processing" | "pending") {
        return Ok(false);
    }
    let mut values = Values::new();
    let mut dirty = false;
    if scrubber.status != "processing" {
        values = values.set("status", "processing");
        dirty = true;
    }
    if scrubber.progress != 0.0 {
        values = values.set("progress", 0.0);
        dirty = true;
    }
    if dirty {
        ChannelScrubber::query()
            .filter(ChannelScrubber::id.eq(scrubber.id))
            .update_values(values.set("updated_at", now))
            .await?;
    }
    crate::jobs::ProcessChannelScrubber {
        channel_scrubber_id: scrubber.id,
    }
    .dispatch()
    .await?;
    Ok(true)
}

/// `CancelChannelScrubbers` for one scrubber: cancelled, with no progress and not processing.
pub async fn cancel(scrubber: &ChannelScrubber, now: Timestamp) -> laravel::Result<()> {
    let mut values = Values::new();
    let mut dirty = false;
    if scrubber.status != "cancelled" {
        values = values.set("status", "cancelled");
        dirty = true;
    }
    if scrubber.progress != 0.0 {
        values = values.set("progress", 0.0);
        dirty = true;
    }
    if scrubber.processing {
        values = values.set("processing", false);
        dirty = true;
    }
    if dirty {
        ChannelScrubber::query()
            .filter(ChannelScrubber::id.eq(scrubber.id))
            .update_values(values.set("updated_at", now))
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::stats_sample;
    use serde_json::json;

    fn output(streams: serde_json::Value) -> Vec<u8> {
        json!({"streams": streams, "format": {"format_name": "mpegts", "bit_rate": "4500000"}})
            .to_string()
            .into_bytes()
    }

    #[test]
    fn a_sample_with_the_videos_codec_and_size_is_kept_with_its_format() {
        let stats = stats_sample(&output(json!([
            {"codec_type": "video", "codec_name": "h264", "width": 1920, "height": 1080},
            {"codec_type": "audio", "codec_name": "aac", "channels": 2},
        ])))
        .expect("a complete sample");
        let entries = stats.as_array().expect("a list");
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0]["stream"]["height"], 1080);
        assert_eq!(entries[2]["format"]["bit_rate"], "4500000");
    }

    #[test]
    fn a_sample_cut_short_is_dropped() {
        assert!(stats_sample(&output(json!([{"codec_type": "audio", "codec_name": "aac"}]))).is_none());
        assert!(
            stats_sample(&output(
                json!([{"codec_type": "video", "codec_name": "h264", "width": 0, "height": 0}])
            ))
            .is_none()
        );
        assert!(stats_sample(b"").is_none());
    }
}
