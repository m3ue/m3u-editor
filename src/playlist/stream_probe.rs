//! Stream probing with ffprobe: `Channel::probeStreamStats()` and `Episode::probeStreamStats()`,
//! and the sync pipeline's probe phases, in place of `ProbeChannelStreams` (live channels) and
//! `ProbeStreams` (VOD channels or series episodes) with their chunk jobs.
//!
//! The editor reads the playlist's probe settings at hand-off; `probe_finish` counts the results,
//! notifies and completes the phase afterwards.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use futures_util::{StreamExt, stream};
use laravel::db::{self, Condition, Raw, col, values};
use laravel::model::update;
use laravel::stream::TryStreamExt;
use laravel::time::tz::TimeZone;
use laravel::time::{Timestamp, ToSpan};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::models::{Channel, Episode};
use crate::playlist::import::provider::{Provider, Throttle};
use crate::playlist::import::xtream::wall_clock;
use crate::support::{app_time, ffprobe, json, strings};

/// Ids per chunk job, as the PHP orchestrators split them.
const CHUNK_SIZE: usize = 50;

/// ffprobe's streams (and, for channels, the container format) in the shape the editor stores
/// as `stream_stats`, or `[]` when there is no URL or ffprobe fails, times out or can't run.
/// Without `reach_private` it opens public addresses alone, wherever the URL leads.
pub async fn probe_stream_stats(
    url: Option<&str>,
    label: &str,
    title: &str,
    with_format: bool,
    timeout: u64,
    reach_private: bool,
) -> Value {
    let url = url.unwrap_or_default();
    if strings::falsy(url) {
        return json!([]);
    }

    let mut arguments = vec!["-v", "quiet", "-print_format", "json", "-show_streams"];
    if with_format {
        arguments.push("-show_format");
    }
    arguments.push(url);
    let child = ffprobe::run(&arguments, reach_private);
    let output = match laravel::task::timeout(Duration::from_secs(timeout), child).await {
        Ok(Ok(output)) if output.status.success() => output,
        Ok(Ok(output)) => {
            tracing::warn!(
                "Error running ffprobe for {label} \"{title}\": {}",
                String::from_utf8_lossy(&output.stderr)
            );
            return json!([]);
        }
        Ok(Err(error)) => {
            tracing::warn!("Error running ffprobe for {label} \"{title}\": {error}");
            return json!([]);
        }
        Err(_) => {
            tracing::warn!("Error running ffprobe for {label} \"{title}\": timed out after {timeout}s");
            return json!([]);
        }
    };

    parse_stream_stats(&output.stdout, with_format)
}

/// ffprobe's JSON output (`-print_format json -show_streams`, and `-show_format` when
/// `with_format`) in the shape the editor stores as `stream_stats`, or `[]` without streams.
pub fn parse_stream_stats(stdout: &[u8], with_format: bool) -> Value {
    // `json_decode($output, true)`: PHP holds arrays, so `{}` comes back as `[]`
    let json = json::decoded_as_array(serde_json::from_slice(stdout).unwrap_or(Value::Null));
    let Some(streams) = json.get("streams").and_then(Value::as_array) else {
        return json!([]);
    };
    let field = |stream: &Value, name: &str| stream.get(name).cloned().unwrap_or(Value::Null);
    let mut stats: Vec<Value> = streams
        .iter()
        .filter(|stream| stream.get("codec_name").is_some_and(|name| !name.is_null()))
        .map(|stream| {
            json!({"stream": {
                "codec_type": field(stream, "codec_type"),
                "codec_name": field(stream, "codec_name"),
                "codec_long_name": field(stream, "codec_long_name"),
                "profile": field(stream, "profile"),
                "level": field(stream, "level"),
                "width": field(stream, "width"),
                "height": field(stream, "height"),
                "bit_rate": field(stream, "bit_rate"),
                "avg_frame_rate": field(stream, "avg_frame_rate"),
                "display_aspect_ratio": field(stream, "display_aspect_ratio"),
                "sample_rate": field(stream, "sample_rate"),
                "channels": field(stream, "channels"),
                "channel_layout": field(stream, "channel_layout"),
                "bits_per_raw_sample": field(stream, "bits_per_raw_sample"),
                "refs": field(stream, "refs"),
                "pix_fmt": field(stream, "pix_fmt"),
                "color_transfer": field(stream, "color_transfer"),
                "color_space": field(stream, "color_space"),
                "color_primaries": field(stream, "color_primaries"),
                "color_range": field(stream, "color_range"),
                "codec_tag_string": field(stream, "codec_tag_string"),
                "side_data_list": field(stream, "side_data_list"),
                "tags": stream.get("tags").filter(|tags| !tags.is_null()).cloned().unwrap_or_else(|| json!([])),
            }})
        })
        .collect();

    if with_format {
        let format = json.get("format");
        let format_name = format
            .and_then(|format| format.get("format_name"))
            .cloned()
            .unwrap_or(Value::Null);
        let bit_rate = format
            .and_then(|format| format.get("bit_rate"))
            .cloned()
            .unwrap_or(Value::Null);
        if !format_name.is_null() || !bit_rate.is_null() {
            stats.push(json!({"format": {"format_name": format_name, "bit_rate": bit_rate}}));
        }
    }
    Value::Array(stats)
}

/// PHP's `empty()` of a decoded `stream_stats` value.
pub fn stats_empty(stats: &Value) -> bool {
    match stats {
        Value::Null => true,
        Value::Array(items) => items.is_empty(),
        Value::Object(map) => map.is_empty(),
        Value::Bool(bool) => !bool,
        Value::String(string) => strings::falsy(string),
        Value::Number(number) => number.as_f64() == Some(0.0),
    }
}

/// A stored `stream_stats`, decoded as the models' `array` cast does.
fn decode_stats(stats: Option<Value>) -> Value {
    stats.map(json::decoded_as_array).unwrap_or(Value::Null)
}

/// `episodes.stream_stats` is a plain `json` column, which keeps the text as written: the
/// framework binds JSON through serde, so the value is bound as PHP's `json_encode()` text and
/// cast, keeping the stored bytes identical to the editor's (`\/` and `\uXXXX` escapes).
fn episode_stats_value(encoded: Option<&str>) -> Raw {
    match encoded {
        Some(encoded) => db::raw!("{encoded}::json"),
        None => db::raw!("null"),
    }
}

/// `$channel->updateQuietly(['stream_stats' => $stats, 'stream_stats_probed_at' => now()])`.
pub async fn save_channel_stats(channel_id: i64, stats: &Value, timezone: &TimeZone) -> laravel::Result<()> {
    write_channel_stats(channel_id, Some(stats.clone()), timezone).await
}

/// Stats a channel scrubber's check read, saved unless the channel's stats were probed again
/// since `seen` (a full probe's stats win over the check's shorter sample). A channel never
/// probed stays unprobed, so the probe of unprobed channels still gives it a full probe.
pub async fn save_sampled_channel_stats(
    channel_id: i64,
    seen: Option<Timestamp>,
    stats: &Value,
    timezone: &TimeZone,
) -> laravel::Result<()> {
    let unchanged = match seen {
        Some(seen) => col("stream_stats_probed_at").eq(seen),
        None => col("stream_stats_probed_at").is_null(),
    };
    let now = app_time::now(timezone);
    update!(Channel::query().filter(Channel::id.eq(channel_id) & unchanged) {
        stream_stats: Some(stats.clone()),
        stream_stats_probed_at: seen.map(|_| now),
        updated_at: Some(now),
    })
    .await?;
    Ok(())
}

/// `channels.stream_stats` is `jsonb`, which normalizes the text, so the model writes it.
async fn write_channel_stats(channel_id: i64, stats: Option<Value>, timezone: &TimeZone) -> laravel::Result<()> {
    let now = app_time::now(timezone);
    update!(Channel::query().filter(Channel::id.eq(channel_id)) {
        stream_stats: stats,
        stream_stats_probed_at: Some(now),
        updated_at: Some(now),
    })
    .await?;
    Ok(())
}

/// Whether an item's probe may reach private addresses, or the guard's refusal of its URL
/// (`network_guard::check_owned_stream_url`). An empty URL is left to the probe.
pub async fn probe_reach(url: Option<&str>, owner: Option<i64>) -> Result<bool, String> {
    match url.filter(|url| !strings::falsy(url)) {
        Some(url) => crate::support::network_guard::check_owned_stream_url(url, owner).await,
        None => Ok(false),
    }
}

/// The settings `ProbeChannelStreams` reads from its constructor and the playlist.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveOptions {
    /// 0 when the probe names its channels instead.
    pub playlist_id: i64,
    /// `$channelIds`: probe exactly these channels (only `notAioManaged()` applies).
    #[serde(default)]
    pub channel_ids: Option<Vec<i64>>,
    #[serde(default = "default_true")]
    pub only_unprobed: bool,
    #[serde(default)]
    pub include_disabled: bool,
    #[serde(default = "default_timeout")]
    pub probe_timeout: u64,
    /// `probe_use_batching`: chunks run in parallel (as the batch's workers would) instead of
    /// one after another (the chain).
    #[serde(default)]
    pub use_batching: bool,
    #[serde(default = "default_concurrency")]
    pub batch_concurrency: usize,
    #[serde(default)]
    pub throttle: Throttle,
}

fn default_true() -> bool {
    true
}

fn default_timeout() -> u64 {
    15
}

fn default_concurrency() -> usize {
    12
}

/// What a probe pass did, for the editor's completion job.
#[derive(Debug, Default, Serialize)]
pub struct ProbeRun {
    pub total: usize,
    /// When the pass started, in the editor's wall-clock time (`$start = now()`).
    pub start: String,
    pub inferred: u64,
    /// The circuit breaker's `summary()` (VOD/series only, when a threshold is set).
    pub breaker: Option<BreakerSummary>,
}

/// The live channels `ProbeChannelStreams` probes for a playlist.
///
/// Like the PHP jobs' `pluck('id')` and `whereIn()->get()`, the probe's reads have no ORDER BY:
/// items are probed in the table's physical order, which decides which items a tripped
/// circuit breaker leaves for the next run.
pub async fn live_channel_ids(options: &LiveOptions) -> laravel::Result<Vec<i64>> {
    if let Some(ids) = options.channel_ids.as_ref().filter(|ids| !ids.is_empty()) {
        return Channel::query()
            .filter(
                Channel::aio_integration_id.is_null()
                    & Channel::id.is_in(ids.iter().copied())
                    & Channel::is_aio_failover_clone.eq(false),
            )
            .order_by(Channel::id)
            .pluck(Channel::id)
            .await;
    }
    let mut query = Channel::query().filter(
        Channel::aio_integration_id.is_null()
            & Channel::playlist_id.eq(options.playlist_id)
            & Channel::is_vod.eq(false)
            & Channel::probe_enabled.eq(true)
            & Channel::is_aio_failover_clone.eq(false),
    );
    if !options.include_disabled {
        query = query.filter(Channel::enabled.eq(true));
    }
    if options.only_unprobed {
        query = query.filter(Channel::stream_stats_probed_at.is_null());
    }
    // In id order, so a run probes the same channels first whatever the table's layout
    query.order_by(Channel::id).pluck(Channel::id).await
}

/// `ProbeChannelStreamsChunk::handle()` for each chunk: probe every channel, keeping only
/// successful results (a failed live probe isn't recorded).
pub async fn probe_live_channels(options: &LiveOptions, ids: &[i64], timezone: &TimeZone) -> laravel::Result<()> {
    let provider = throttle_provider(&options.throttle);
    run_chunks(
        ids,
        options.use_batching,
        options.batch_concurrency,
        |chunk: Vec<i64>| {
            let provider = &provider;
            async move {
                let channels = Channel::query()
                    .filter(
                        Channel::id.is_in(chunk)
                            & Channel::aio_integration_id.is_null()
                            & Channel::is_aio_failover_clone.eq(false),
                    )
                    .order_by(Channel::id)
                    .get()
                    .await?;
                for channel in channels {
                    let url = channel.url_custom.clone().or(channel.url.clone());
                    let reach_private = match probe_reach(url.as_deref(), channel.user_id).await {
                        Ok(reach_private) => reach_private,
                        Err(refused) => {
                            tracing::warn!(channel_id = channel.id, "Not probing channel: {refused}");
                            continue;
                        }
                    };
                    let stats = provider
                        .throttled_task(url.as_deref(), || {
                            probe_stream_stats(
                                url.as_deref(),
                                "channel",
                                channel.title.as_deref().unwrap_or(""),
                                true,
                                options.probe_timeout,
                                reach_private,
                            )
                        })
                        .await;
                    if !stats_empty(&stats) {
                        save_channel_stats(channel.id, &stats, timezone).await?;
                    }
                }
                Ok(())
            }
        },
    )
    .await
}

/// Chunks of 50 ids, one after another or `concurrency` at a time.
async fn run_chunks<F, Fut>(ids: &[i64], parallel: bool, concurrency: usize, run: F) -> laravel::Result<()>
where
    F: Fn(Vec<i64>) -> Fut,
    Fut: Future<Output = laravel::Result<()>>,
{
    let limit = if parallel { concurrency.max(1) } else { 1 };
    let mut results = stream::iter(
        ids.chunks(CHUNK_SIZE)
            .map(<[i64]>::to_vec)
            .collect::<Vec<_>>()
            .into_iter()
            .map(run),
    )
    .buffer_unordered(limit);
    while let Some(result) = results.next().await {
        result?;
    }
    Ok(())
}

fn throttle_provider(throttle: &Throttle) -> Provider {
    Provider {
        user_agent: String::new(),
        verify_tls: true,
        throttle: throttle.clone(),
        reach_private: false,
    }
}

/// The settings `ProbeStreams` resolves from its constructor and the playlist.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VodOptions {
    pub playlist_id: i64,
    /// Episodes (`SeriesProbe`) rather than VOD channels (`VodProbe`).
    #[serde(default)]
    pub is_series_probe: bool,
    #[serde(default = "default_true")]
    pub only_unprobed: bool,
    #[serde(default)]
    pub include_disabled: bool,
    #[serde(default = "default_retry_days")]
    pub retry_failed_after_days: i64,
    /// Failure percentage that trips the run's breaker (0 = off).
    #[serde(default)]
    pub failure_threshold: i64,
    /// `SeriesProbeScope::groupColumn()`: `season_id`, `series_id`, or none for every episode.
    #[serde(default)]
    pub series_group_column: Option<String>,
    #[serde(default = "default_timeout")]
    pub probe_timeout: u64,
    #[serde(default)]
    pub use_batching: bool,
    #[serde(default = "default_concurrency")]
    pub batch_concurrency: usize,
    #[serde(default)]
    pub throttle: Throttle,
    /// Named VOD channels to probe instead of the playlist's (the VOD probe actions): they skip
    /// the probe opt-out and the retry window, never AIOStreams content.
    #[serde(default)]
    pub channel_ids: Option<Vec<i64>>,
    /// Named episodes to probe instead of the playlist's (the episode probe actions).
    #[serde(default)]
    pub episode_ids: Option<Vec<i64>>,
}

fn default_retry_days() -> i64 {
    7
}

/// `ProbeCircuitBreaker`: every chunk of one run shares its counters.
pub struct Breaker {
    threshold: u64,
    attempted: AtomicU64,
    failed: AtomicU64,
    tripped: AtomicBool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BreakerSummary {
    pub attempted: u64,
    pub failed: u64,
    pub tripped: bool,
}

const BREAKER_MIN_SAMPLE: u64 = 20;

impl Breaker {
    /// `forRun()`: none when the threshold is off (0) or not below 100%.
    pub fn for_threshold(threshold: i64) -> Option<Self> {
        (threshold > 0 && threshold < 100).then(|| Self {
            threshold: threshold as u64,
            attempted: AtomicU64::new(0),
            failed: AtomicU64::new(0),
            tripped: AtomicBool::new(false),
        })
    }

    pub fn record(&self, succeeded: bool) {
        let attempted = self.attempted.fetch_add(1, Ordering::SeqCst) + 1;
        let failed = if succeeded {
            self.failed.load(Ordering::SeqCst)
        } else {
            self.failed.fetch_add(1, Ordering::SeqCst) + 1
        };
        if attempted >= BREAKER_MIN_SAMPLE && failed * 100 > attempted * self.threshold {
            self.tripped.store(true, Ordering::SeqCst);
        }
    }

    pub fn is_tripped(&self) -> bool {
        self.tripped.load(Ordering::SeqCst)
    }

    pub fn summary(&self) -> BreakerSummary {
        BreakerSummary {
            attempted: self.attempted.load(Ordering::SeqCst),
            failed: self.failed.load(Ordering::SeqCst),
            tripped: self.is_tripped(),
        }
    }
}

/// The items a VOD/series probe run measures.
pub struct VodPlan {
    pub run: ProbeRun,
    channel_ids: Vec<i64>,
    episode_ids: Vec<i64>,
    /// Sampled series probing: sample episode id => siblings that inherit its stats.
    siblings: HashMap<i64, Vec<i64>>,
}

/// `ProbeStreams::handle()` up to queueing its chunks: what to probe, with the sampled scopes'
/// inherited stats already shared.
pub async fn plan_vod(options: &VodOptions, timezone: &TimeZone) -> laravel::Result<VodPlan> {
    let mut run = ProbeRun {
        start: wall_clock(app_time::instant(), timezone),
        ..ProbeRun::default()
    };
    let mut channel_ids = Vec::new();
    let mut episode_ids = Vec::new();
    let mut siblings: HashMap<i64, Vec<i64>> = HashMap::new();
    let retry_before = retry_before(options, timezone);

    if options.channel_ids.is_some() || options.episode_ids.is_some() {
        // `ProbeStreamsChunk` for named items: every one of them, in id order
        if let Some(ids) = options.channel_ids.as_ref().filter(|ids| !ids.is_empty()) {
            channel_ids = Channel::query()
                .filter(
                    Channel::id.is_in(ids.iter().copied())
                        & Channel::aio_integration_id.is_null()
                        & Channel::is_aio_failover_clone.eq(false),
                )
                .order_by(Channel::id)
                .pluck(Channel::id)
                .await?;
        }
        if let Some(ids) = options.episode_ids.as_ref().filter(|ids| !ids.is_empty()) {
            episode_ids = Episode::query()
                .filter(
                    Episode::id.is_in(ids.iter().copied())
                        & Episode::aio_item_id.is_null()
                        & Episode::is_aio_failover_clone.eq(false),
                )
                .order_by(Episode::id)
                .pluck(Episode::id)
                .await?;
        }
    } else if options.is_series_probe {
        let group_column = options
            .series_group_column
            .as_deref()
            .filter(|column| matches!(*column, "season_id" | "series_id"));
        let candidates = episode_candidates(options, group_column, retry_before);
        match group_column {
            None => {
                episode_ids = Episode::query()
                    .filter(candidates)
                    .order_by(Episode::id)
                    .pluck(Episode::id)
                    .await?
            }
            Some(group_column) => {
                let plan = plan_sampled_episodes(options, group_column, candidates, timezone).await?;
                episode_ids = plan.sample_ids;
                siblings = plan.siblings;
                run.inferred = plan.inferred;
            }
        }
    } else {
        let mut query = Channel::query().filter(
            Channel::playlist_id.eq(options.playlist_id)
                & Channel::is_vod.eq(true)
                & Channel::aio_integration_id.is_null()
                & Channel::probe_enabled.eq(true)
                & Channel::is_aio_failover_clone.eq(false),
        );
        if !options.include_disabled {
            query = query.filter(Channel::enabled.eq(true));
        }
        if options.only_unprobed {
            query = query.filter(due_for_probe(retry_before));
        }
        // In id order, so a failure threshold trips on the same titles whatever the layout
        channel_ids = query.order_by(Channel::id).pluck(Channel::id).await?;
    }

    run.total = channel_ids.len() + episode_ids.len();
    tracing::info!(
        playlist_id = options.playlist_id,
        channels = channel_ids.len(),
        episodes = episode_ids.len(),
        inferred = run.inferred,
        "planned VOD/series probe run"
    );
    Ok(VodPlan {
        run,
        channel_ids,
        episode_ids,
        siblings,
    })
}

/// The run's `ProbeStreamsChunk` jobs, one after another or in parallel.
pub async fn probe_vod(options: &VodOptions, plan: VodPlan, timezone: &TimeZone) -> laravel::Result<ProbeRun> {
    let VodPlan {
        mut run,
        channel_ids,
        episode_ids,
        siblings,
    } = plan;
    let breaker = Breaker::for_threshold(options.failure_threshold);
    let provider = throttle_provider(&options.throttle);
    let probe = ItemProbe {
        options,
        timezone,
        breaker: breaker.as_ref(),
        provider: &provider,
        siblings: &siblings,
    };
    // The PHP orchestrator queues the channel chunks, then the episode chunks
    let chunks: Vec<(bool, Vec<i64>)> = channel_ids
        .chunks(CHUNK_SIZE)
        .map(|chunk| (false, chunk.to_vec()))
        .chain(episode_ids.chunks(CHUNK_SIZE).map(|chunk| (true, chunk.to_vec())))
        .collect();
    let limit = if options.use_batching {
        options.batch_concurrency.max(1)
    } else {
        1
    };
    let mut results =
        stream::iter(chunks.into_iter().map(|(episodes, ids)| probe.chunk(episodes, ids))).buffer_unordered(limit);
    while let Some(result) = results.next().await {
        result?;
    }
    drop(results);

    run.breaker = breaker.as_ref().map(Breaker::summary);
    Ok(run)
}

/// What `probe()` reads from a channel or an episode.
struct ProbeItem {
    id: i64,
    title: Option<String>,
    url: Option<String>,
    stored: Value,
    probed: bool,
    inferred_from: Option<i64>,
    owner: Option<i64>,
}

impl From<Channel> for ProbeItem {
    fn from(channel: Channel) -> Self {
        Self {
            id: channel.id,
            title: channel.title,
            url: channel.url_custom.or(channel.url),
            stored: decode_stats(channel.stream_stats),
            probed: channel.stream_stats_probed_at.is_some(),
            inferred_from: None,
            owner: channel.user_id,
        }
    }
}

impl From<Episode> for ProbeItem {
    fn from(episode: Episode) -> Self {
        Self {
            id: episode.id,
            title: episode.title,
            url: episode.url,
            stored: decode_stats(episode.stream_stats),
            probed: episode.stream_stats_probed_at.is_some(),
            inferred_from: episode.stream_stats_inferred_from_id,
            owner: episode.user_id,
        }
    }
}

/// One `ProbeStreamsChunk` run's shared state.
struct ItemProbe<'a> {
    options: &'a VodOptions,
    timezone: &'a TimeZone,
    breaker: Option<&'a Breaker>,
    provider: &'a Provider,
    siblings: &'a HashMap<i64, Vec<i64>>,
}

impl ItemProbe<'_> {
    fn tripped(&self) -> bool {
        self.breaker.is_some_and(Breaker::is_tripped)
    }

    /// `ProbeStreamsChunk::handle()`: chunks queued behind a tripped breaker exit early.
    async fn chunk(&self, episodes: bool, ids: Vec<i64>) -> laravel::Result<()> {
        if self.tripped() {
            return Ok(());
        }
        let items: Vec<ProbeItem> = if episodes {
            Episode::query()
                .filter(
                    Episode::id.is_in(ids) & Episode::aio_item_id.is_null() & Episode::is_aio_failover_clone.eq(false),
                )
                .order_by(Episode::id)
                .get()
                .await?
                .into_iter()
                .map(ProbeItem::from)
                .collect()
        } else {
            Channel::query()
                .filter(
                    Channel::id.is_in(ids)
                        & Channel::aio_integration_id.is_null()
                        & Channel::is_aio_failover_clone.eq(false),
                )
                .order_by(Channel::id)
                .get()
                .await?
                .into_iter()
                .map(ProbeItem::from)
                .collect()
        };
        for item in items {
            if self.tripped() {
                break;
            }
            self.item(episodes, item).await?;
        }
        Ok(())
    }

    /// `probe()`: a failure is stored as `stream_stats_probed_at` without stats, unless the
    /// item still has stats of its own from an earlier probe.
    async fn item(&self, episode: bool, item: ProbeItem) -> laravel::Result<()> {
        let is_retry_of_failure = item.probed && stats_empty(&item.stored);
        let has_inferred_stats = item.inferred_from.is_some();

        let (label, with_format) = if episode { ("episode", false) } else { ("channel", true) };
        // Skipped rather than recorded as failed, so it's tried again once allowed
        let reach_private = match probe_reach(item.url.as_deref(), item.owner).await {
            Ok(reach_private) => reach_private,
            Err(refused) => {
                tracing::warn!("Not probing {label} {}: {refused}", item.id);
                return Ok(());
            }
        };
        let stats = self
            .provider
            .throttled_task(item.url.as_deref(), || {
                probe_stream_stats(
                    item.url.as_deref(),
                    label,
                    item.title.as_deref().unwrap_or(""),
                    with_format,
                    self.options.probe_timeout,
                    reach_private,
                )
            })
            .await;
        let succeeded = !stats_empty(&stats);

        if !is_retry_of_failure && let Some(breaker) = self.breaker {
            breaker.record(succeeded);
        }

        if !succeeded && !stats_empty(&item.stored) && !has_inferred_stats {
            return Ok(());
        }
        if !episode {
            return write_channel_stats(item.id, succeeded.then_some(stats), self.timezone).await;
        }
        let now = app_time::now(self.timezone);
        let encoded = succeeded.then(|| json::json_encode_ascii(&stats));
        Episode::query()
            .filter(Episode::id.eq(item.id))
            .update_values(values! {
                stream_stats: episode_stats_value(encoded.as_deref()),
                stream_stats_probed_at: now,
                stream_stats_inferred_from_id: None::<i64>,
                updated_at: now,
            })
            .await?;
        if succeeded && let Some(siblings) = self.siblings.get(&item.id) {
            share_stream_stats(item.id, &stats, None, siblings, self.timezone).await?;
        }
        Ok(())
    }
}

/// `now()->subDays($retryFailedAfterDays)` in the editor's wall-clock time.
fn retry_before(options: &VodOptions, timezone: &TimeZone) -> Timestamp {
    let now = app_time::now(timezone);
    now.checked_sub((options.retry_failed_after_days.max(0) * 24).hours())
        .unwrap_or(now)
}

/// The `dueForProbe($retryFailedAfterDays)` scope Channel and Episode share.
fn due_for_probe(retry_before: Timestamp) -> Condition {
    col("stream_stats_probed_at").is_null()
        | (col("stream_stats").is_null() & col("stream_stats_probed_at").le(retry_before))
}

/// `ProbeStreams::episodeQuery()`: the episodes a series probe considers.
fn episode_candidates(options: &VodOptions, group_column: Option<&str>, retry_before: Timestamp) -> Condition {
    let mut conditions = col("playlist_id").eq(options.playlist_id)
        & col("aio_item_id").is_null()
        & col("probe_enabled").eq(true)
        & col("is_aio_failover_clone").eq(false);
    if !options.include_disabled {
        conditions &= col("enabled").eq(true);
    }
    if options.only_unprobed {
        conditions &= match group_column {
            // Episodes with stats inferred by an earlier sampled run are measured
            // individually once the playlist is switched back to all episodes
            None => due_for_probe(retry_before) | col("stream_stats_inferred_from_id").is_not_null(),
            // Inferred copies are revisited once stale: their source is gone, sits outside
            // the current group, or was re-probed after the copy was made
            Some(column) => {
                let current_source = db::table("episodes as sources").filter(
                    col("sources.id").eq(col("episodes.stream_stats_inferred_from_id"))
                        & col(format!("sources.{column}")).eq(col(format!("episodes.{column}")))
                        & col("sources.stream_stats_probed_at").le(col("episodes.stream_stats_probed_at")),
                );
                due_for_probe(retry_before)
                    | (col("stream_stats_inferred_from_id").is_not_null() & !db::exists(current_source))
            }
        };
    }
    conditions
}

struct SampledPlan {
    sample_ids: Vec<i64>,
    siblings: HashMap<i64, Vec<i64>>,
    inferred: u64,
}

/// A PHP array key from a group column value: `null` is the `""` key.
fn group_key(value: Option<i64>) -> String {
    value.map(|value| value.to_string()).unwrap_or_default()
}

#[derive(Default)]
struct SampleGroup {
    ids: Vec<i64>,
    first_regular: Option<i64>,
}

#[derive(db::FromRow)]
struct GroupSource {
    group_id: Option<i64>,
    source_id: i64,
}

#[derive(db::FromRow)]
struct Candidate {
    id: i64,
    season: Option<i32>,
    group_id: Option<i64>,
}

/// `planSampledEpisodes()`: one sample per group, or inherited stats when the group already has
/// a measured episode (incremental mode).
async fn plan_sampled_episodes(
    options: &VodOptions,
    group_column: &str,
    candidates: Condition,
    timezone: &TimeZone,
) -> laravel::Result<SampledPlan> {
    let mut plan = SampledPlan {
        sample_ids: Vec::new(),
        siblings: HashMap::new(),
        inferred: 0,
    };
    let group_alias = format!("{group_column} as group_id");

    // `->groupBy($groupColumn)->select($groupColumn)->selectRaw('MIN(id) as source_id')`
    let sources: HashMap<String, i64> = if options.only_unprobed {
        let mut query = db::table("episodes").filter(
            col("playlist_id").eq(options.playlist_id)
                & col("stream_stats").is_not_null()
                & col("stream_stats_inferred_from_id").is_null()
                & col("is_aio_failover_clone").eq(false),
        );
        if group_column == "series_id" {
            query = query.filter(col("season").gt(0));
        }
        query
            .group_by([group_column])
            .select([group_alias.as_str()])
            .add_select([col("id").min().alias("source_id")])
            .get::<GroupSource>()
            .await?
            .into_iter()
            .map(|row| (group_key(row.group_id), row.source_id))
            .collect()
    } else {
        HashMap::new()
    };

    // `->toBase()->select(['id', 'season', $groupColumn])->cursor()`
    let mut rows = db::table("episodes")
        .filter(candidates)
        .order_by(col(group_column).asc())
        .order_by(col("season").asc())
        .order_by(col("episode_num").asc())
        .order_by(col("id").asc())
        .select(["id", "season", group_alias.as_str()])
        .cursor::<Candidate>();

    // Groups in first-seen order, resolved 500 at a time as PHP's cursor loop does
    let mut groups: Vec<(String, SampleGroup)> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    while let Some(row) = rows.try_next().await? {
        let key = group_key(row.group_id);
        if !index.contains_key(&key) && groups.len() >= 500 {
            flush_groups(&mut plan, &mut groups, &sources, timezone).await?;
            index.clear();
        }
        let position = *index.entry(key.clone()).or_insert_with(|| {
            groups.push((key, SampleGroup::default()));
            groups.len() - 1
        });
        let group = &mut groups[position].1;
        group.ids.push(row.id);
        if row.season.unwrap_or(0) > 0 && group.first_regular.is_none() {
            group.first_regular = Some(row.id);
        }
    }
    flush_groups(&mut plan, &mut groups, &sources, timezone).await?;
    Ok(plan)
}

async fn flush_groups(
    plan: &mut SampledPlan,
    groups: &mut Vec<(String, SampleGroup)>,
    sources: &HashMap<String, i64>,
    timezone: &TimeZone,
) -> laravel::Result<()> {
    let mut inherit: HashMap<i64, Vec<i64>> = HashMap::new();
    for (key, group) in groups.drain(..) {
        if let Some(source) = sources.get(&key) {
            inherit.insert(*source, group.ids);
            continue;
        }
        let sample = group.first_regular.unwrap_or(group.ids[0]);
        plan.sample_ids.push(sample);
        plan.siblings
            .insert(sample, group.ids.into_iter().filter(|id| *id != sample).collect());
    }
    if inherit.is_empty() {
        return Ok(());
    }

    // `Episode::query()->whereKey(array_keys($inheritFromSource))->get([...])->each(...)`
    let source_ids: Vec<i64> = inherit.keys().copied().collect();
    let found = Episode::query()
        .filter(Episode::id.is_in(source_ids) & Episode::is_aio_failover_clone.eq(false))
        .get()
        .await?;
    for source in found {
        let Some(ids) = inherit.get(&source.id) else {
            continue;
        };
        plan.inferred += share_stream_stats(
            source.id,
            &decode_stats(source.stream_stats),
            source.stream_stats_inferred_from_id,
            ids,
            timezone,
        )
        .await?;
    }
    Ok(())
}

/// `Episode::shareStreamStatsWith()`: copy a measured episode's stats onto siblings without a
/// measurement of their own, marking them inferred from it.
async fn share_stream_stats(
    source_id: i64,
    stats: &Value,
    source_inferred_from: Option<i64>,
    sibling_ids: &[i64],
    timezone: &TimeZone,
) -> laravel::Result<u64> {
    if sibling_ids.is_empty() || stats_empty(stats) || source_inferred_from.is_some_and(|id| id != 0) {
        return Ok(0);
    }
    let encoded = json::json_encode_ascii(stats);
    let now = app_time::now(timezone);
    let mut updated = 0;
    for chunk in sibling_ids.chunks(500) {
        updated += Episode::query()
            .filter(
                Episode::id.is_in(chunk.iter().copied())
                    & Episode::id.ne(source_id)
                    & (Episode::stream_stats.is_null() | Episode::stream_stats_inferred_from_id.is_not_null())
                    & Episode::is_aio_failover_clone.eq(false),
            )
            .update_values(values! {
                stream_stats: episode_stats_value(Some(&encoded)),
                stream_stats_probed_at: now,
                stream_stats_inferred_from_id: source_id,
                updated_at: now,
            })
            .await?;
    }
    Ok(updated)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn breaker_trips_after_the_minimum_sample() {
        let breaker = Breaker::for_threshold(50).unwrap();
        for _ in 0..19 {
            breaker.record(false);
        }
        assert!(!breaker.is_tripped());
        breaker.record(false);
        assert!(breaker.is_tripped());
        assert!(Breaker::for_threshold(0).is_none());
        assert!(Breaker::for_threshold(100).is_none());
    }

    #[test]
    fn empty_stats_follow_php_empty() {
        assert!(stats_empty(&json!([])));
        assert!(stats_empty(&Value::Null));
        assert!(!stats_empty(&json!([{"stream": {}}])));
    }
}
