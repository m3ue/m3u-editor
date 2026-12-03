//! Stream probing with ffprobe: `Channel::probeStreamStats()` and `Episode::probeStreamStats()`,
//! and the sync pipeline's probe phases, in place of `ProbeChannelStreams` (live channels) and
//! `ProbeStreams` (VOD channels or series episodes) with their chunk jobs.
//!
//! The editor reads the playlist's probe settings at hand-off; its `ProbeChannelStreamsComplete`
//! and `ProbeStreamsComplete` count the results, notify and complete the phase afterwards.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use futures_util::{StreamExt, stream};
use laravel::db::sqlx::{self, PgPool, Row};
use laravel::time::tz::TimeZone;
use laravel::time::{Timestamp, ToSpan};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::php;
use crate::playlist_import::provider::{Provider, Throttle};
use crate::playlist_import::xtream::wall_clock;

/// Ids per chunk job, as the PHP orchestrators split them.
const CHUNK_SIZE: usize = 50;

/// ffprobe's streams (and, for channels, the container format) in the shape the editor stores
/// as `stream_stats`, or `[]` when there is no URL or ffprobe fails, times out or can't run.
pub async fn probe_stream_stats(url: Option<&str>, label: &str, title: &str, with_format: bool, timeout: u64) -> Value {
    let url = url.unwrap_or_default();
    if php::falsy(url) {
        return json!([]);
    }

    let mut arguments = vec!["-v", "quiet", "-print_format", "json", "-show_streams"];
    if with_format {
        arguments.push("-show_format");
    }
    arguments.push(url);
    let child = tokio::process::Command::new("ffprobe")
        .args(&arguments)
        .kill_on_drop(true)
        .output();
    let output = match tokio::time::timeout(Duration::from_secs(timeout), child).await {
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

    // `json_decode($output, true)`: PHP holds arrays, so `{}` comes back as `[]`
    let json = php::decoded_as_array(serde_json::from_slice(&output.stdout).unwrap_or(Value::Null));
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
        Value::String(string) => php::falsy(string),
        Value::Number(number) => number.as_f64() == Some(0.0),
    }
}

/// A channel's stored `stream_stats`, decoded as the model's `array` cast does.
fn decode_stats(text: Option<String>) -> Value {
    text.and_then(|text| serde_json::from_str(&text).ok())
        .map(php::decoded_as_array)
        .unwrap_or(Value::Null)
}

/// `$channel->updateQuietly(['stream_stats' => $stats, 'stream_stats_probed_at' => now()])`.
pub async fn save_channel_stats(
    pool: &PgPool,
    channel_id: i64,
    stats: &Value,
    timezone: &TimeZone,
) -> Result<(), sqlx::Error> {
    let now = wall_clock(Timestamp::now(), timezone);
    sqlx::query(
        "update \"channels\" set \"stream_stats\" = $1::jsonb, \"stream_stats_probed_at\" = $2::timestamp, \
         \"updated_at\" = $2::timestamp where \"id\" = $3",
    )
    .bind(php::json_encode_ascii(stats))
    .bind(now)
    .bind(channel_id)
    .execute(pool)
    .await?;
    Ok(())
}

/// The settings `ProbeChannelStreams` reads from its constructor and the playlist.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveOptions {
    pub playlist_id: i64,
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
pub async fn live_channel_ids(pool: &PgPool, options: &LiveOptions) -> Result<Vec<i64>, sqlx::Error> {
    let mut conditions = vec![
        "\"aio_integration_id\" is null",
        "\"playlist_id\" = $1",
        "\"is_vod\" = false",
        "\"probe_enabled\" = true",
        "\"is_aio_failover_clone\" = false",
    ];
    if !options.include_disabled {
        conditions.push("\"enabled\" = true");
    }
    if options.only_unprobed {
        conditions.push("\"stream_stats_probed_at\" is null");
    }
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "select \"id\" from \"channels\" where {}",
        conditions.join(" and ")
    )))
    .bind(options.playlist_id)
    .fetch_all(pool)
    .await
}

/// `ProbeChannelStreamsChunk::handle()` for each chunk: probe every channel, keeping only
/// successful results (a failed live probe isn't recorded).
pub async fn probe_live_channels(
    pool: &PgPool,
    options: &LiveOptions,
    ids: &[i64],
    timezone: &TimeZone,
) -> Result<(), sqlx::Error> {
    let provider = throttle_provider(&options.throttle);
    run_chunks(
        ids,
        options.use_batching,
        options.batch_concurrency,
        |chunk: Vec<i64>| {
            let provider = &provider;
            async move {
                let rows = sqlx::query(
                    "select \"id\", \"title\", \"url\", \"url_custom\" from \"channels\" where \"id\" = any($1) \
                 and \"aio_integration_id\" is null and \"is_aio_failover_clone\" = false",
                )
                .bind(&chunk)
                .fetch_all(pool)
                .await?;
                for row in rows {
                    let url: Option<String> = row.get::<Option<String>, _>("url_custom").or(row.get("url"));
                    let title: Option<String> = row.get("title");
                    let stats = provider
                        .throttled_task(|| {
                            probe_stream_stats(
                                url.as_deref(),
                                "channel",
                                title.as_deref().unwrap_or(""),
                                true,
                                options.probe_timeout,
                            )
                        })
                        .await;
                    if !stats_empty(&stats) {
                        save_channel_stats(pool, row.get("id"), &stats, timezone).await?;
                    }
                }
                Ok(())
            }
        },
    )
    .await
}

/// Chunks of 50 ids, one after another or `concurrency` at a time.
async fn run_chunks<F, Fut>(ids: &[i64], parallel: bool, concurrency: usize, run: F) -> Result<(), sqlx::Error>
where
    F: Fn(Vec<i64>) -> Fut,
    Fut: Future<Output = Result<(), sqlx::Error>>,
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

#[derive(Debug, Clone, Serialize)]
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
pub async fn plan_vod(pool: &PgPool, options: &VodOptions, timezone: &TimeZone) -> Result<VodPlan, sqlx::Error> {
    let mut run = ProbeRun {
        start: wall_clock(Timestamp::now(), timezone),
        ..ProbeRun::default()
    };
    let mut channel_ids = Vec::new();
    let mut episode_ids = Vec::new();
    let mut siblings: HashMap<i64, Vec<i64>> = HashMap::new();

    if options.is_series_probe {
        let group_column = options
            .series_group_column
            .as_deref()
            .filter(|column| matches!(*column, "season_id" | "series_id"));
        let (conditions, retry_before) = episode_conditions(options, group_column, timezone);
        match group_column {
            None => {
                episode_ids = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                    "select \"id\" from \"episodes\" where {conditions}"
                )))
                .bind(options.playlist_id)
                .bind(&retry_before)
                .fetch_all(pool)
                .await?;
            }
            Some(group_column) => {
                let plan =
                    plan_sampled_episodes(pool, options, group_column, &conditions, &retry_before, timezone).await?;
                episode_ids = plan.sample_ids;
                siblings = plan.siblings;
                run.inferred = plan.inferred;
            }
        }
    } else {
        let mut conditions = vec![
            "\"playlist_id\" = $1",
            "\"is_vod\" = true",
            "\"aio_integration_id\" is null",
            "\"probe_enabled\" = true",
            "\"is_aio_failover_clone\" = false",
        ];
        if !options.include_disabled {
            conditions.push("\"enabled\" = true");
        }
        if options.only_unprobed {
            conditions.push(DUE_FOR_PROBE);
        }
        channel_ids = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "select \"id\" from \"channels\" where {} and $2::text is not distinct from $2::text",
            conditions.join(" and ")
        )))
        .bind(options.playlist_id)
        .bind(retry_before(options, timezone))
        .fetch_all(pool)
        .await?;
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
pub async fn probe_vod(
    pool: &PgPool,
    options: &VodOptions,
    plan: VodPlan,
    timezone: &TimeZone,
) -> Result<ProbeRun, sqlx::Error> {
    let VodPlan {
        mut run,
        channel_ids,
        episode_ids,
        siblings,
    } = plan;
    let breaker = Breaker::for_threshold(options.failure_threshold);
    let provider = throttle_provider(&options.throttle);
    let probe = ItemProbe {
        pool,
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

/// One `ProbeStreamsChunk` run's shared state.
struct ItemProbe<'a> {
    pool: &'a PgPool,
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
    async fn chunk(&self, episodes: bool, ids: Vec<i64>) -> Result<(), sqlx::Error> {
        if self.tripped() {
            return Ok(());
        }
        let statement = if episodes {
            "select \"id\", \"title\", \"url\", null::text as \"url_custom\", \"stream_stats\"::text as \"stats\", \
             \"stream_stats_probed_at\" is not null as \"probed\", \"stream_stats_inferred_from_id\" from \"episodes\" \
             where \"id\" = any($1) and \"aio_item_id\" is null and \"is_aio_failover_clone\" = false"
        } else {
            "select \"id\", \"title\", \"url\", \"url_custom\", \"stream_stats\"::text as \"stats\", \
             \"stream_stats_probed_at\" is not null as \"probed\", null::bigint as \"stream_stats_inferred_from_id\" from \"channels\" \
             where \"id\" = any($1) and \"aio_integration_id\" is null and \"is_aio_failover_clone\" = false"
        };
        let rows = sqlx::query(statement).bind(&ids).fetch_all(self.pool).await?;
        for row in rows {
            if self.tripped() {
                break;
            }
            self.item(episodes, &row).await?;
        }
        Ok(())
    }

    /// `probe()`: a failure is stored as `stream_stats_probed_at` without stats, unless the
    /// item still has stats of its own from an earlier probe.
    async fn item(&self, episode: bool, row: &sqlx::postgres::PgRow) -> Result<(), sqlx::Error> {
        let id: i64 = row.get("id");
        let stored = decode_stats(row.get("stats"));
        let is_retry_of_failure = row.get::<bool, _>("probed") && stats_empty(&stored);
        let has_inferred_stats = row.get::<Option<i64>, _>("stream_stats_inferred_from_id").is_some();

        let url: Option<String> = row.get::<Option<String>, _>("url_custom").or(row.get("url"));
        let title: Option<String> = row.get("title");
        let (label, with_format) = if episode { ("episode", false) } else { ("channel", true) };
        let stats = self
            .provider
            .throttled_task(|| {
                probe_stream_stats(
                    url.as_deref(),
                    label,
                    title.as_deref().unwrap_or(""),
                    with_format,
                    self.options.probe_timeout,
                )
            })
            .await;
        let succeeded = !stats_empty(&stats);

        if !is_retry_of_failure && let Some(breaker) = self.breaker {
            breaker.record(succeeded);
        }

        if !succeeded && !stats_empty(&stored) && !has_inferred_stats {
            return Ok(());
        }
        let now = wall_clock(Timestamp::now(), self.timezone);
        let saved = succeeded.then(|| php::json_encode_ascii(&stats));
        if episode {
            sqlx::query(
                "update \"episodes\" set \"stream_stats\" = $1::json, \"stream_stats_probed_at\" = $2::timestamp, \
                 \"stream_stats_inferred_from_id\" = null, \"updated_at\" = $2::timestamp where \"id\" = $3",
            )
            .bind(&saved)
            .bind(&now)
            .bind(id)
            .execute(self.pool)
            .await?;
            if succeeded && let Some(siblings) = self.siblings.get(&id) {
                share_stream_stats(self.pool, id, &stats, None, siblings, self.timezone).await?;
            }
        } else {
            sqlx::query(
                "update \"channels\" set \"stream_stats\" = $1::jsonb, \"stream_stats_probed_at\" = $2::timestamp, \
                 \"updated_at\" = $2::timestamp where \"id\" = $3",
            )
            .bind(&saved)
            .bind(&now)
            .bind(id)
            .execute(self.pool)
            .await?;
        }
        Ok(())
    }
}

/// `dueForProbe($retryFailedAfterDays)`, with the cutoff bound as `$2`.
const DUE_FOR_PROBE: &str = "(\"stream_stats_probed_at\" is null or (\"stream_stats\" is null and \"stream_stats_probed_at\" <= $2::timestamp))";

/// `now()->subDays($retryFailedAfterDays)` in the editor's wall-clock time.
fn retry_before(options: &VodOptions, timezone: &TimeZone) -> String {
    let now = Timestamp::now().to_zoned_datetime(timezone.clone());
    let cutoff = now
        .checked_sub(options.retry_failed_after_days.max(0).days())
        .unwrap_or(now);
    cutoff.datetime().strftime("%Y-%m-%d %H:%M:%S").to_string()
}

fn episode_conditions(options: &VodOptions, group_column: Option<&str>, timezone: &TimeZone) -> (String, String) {
    let mut conditions = vec![
        "\"playlist_id\" = $1".to_string(),
        "\"aio_item_id\" is null".to_string(),
        "\"probe_enabled\" = true".to_string(),
        "\"is_aio_failover_clone\" = false".to_string(),
    ];
    if !options.include_disabled {
        conditions.push("\"enabled\" = true".into());
    }
    if options.only_unprobed {
        conditions.push(match group_column {
            // Episodes with stats inferred by an earlier sampled run are measured
            // individually once the playlist is switched back to all episodes
            None => format!("({DUE_FOR_PROBE} or \"stream_stats_inferred_from_id\" is not null)"),
            // Inferred copies are revisited once stale: their source is gone, sits outside
            // the current group, or was re-probed after the copy was made
            Some(column) => format!(
                "({DUE_FOR_PROBE} or (\"stream_stats_inferred_from_id\" is not null and not exists \
                 (select 1 from \"episodes\" as \"sources\" where \"sources\".\"id\" = \"episodes\".\"stream_stats_inferred_from_id\" \
                 and \"sources\".\"{column}\" = \"episodes\".\"{column}\" \
                 and \"sources\".\"stream_stats_probed_at\" <= \"episodes\".\"stream_stats_probed_at\")))"
            ),
        });
    } else {
        // Keeps `$2` bound in every statement
        conditions.push("$2::text is not distinct from $2::text".into());
    }
    (conditions.join(" and "), retry_before(options, timezone))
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

/// `planSampledEpisodes()`: one sample per group, or inherited stats when the group already has
/// a measured episode (incremental mode).
async fn plan_sampled_episodes(
    pool: &PgPool,
    options: &VodOptions,
    group_column: &str,
    conditions: &str,
    retry_before: &str,
    timezone: &TimeZone,
) -> Result<SampledPlan, sqlx::Error> {
    let mut plan = SampledPlan {
        sample_ids: Vec::new(),
        siblings: HashMap::new(),
        inferred: 0,
    };

    let sources: HashMap<String, i64> = if options.only_unprobed {
        let regular_only = if group_column == "series_id" {
            " and \"season\" > 0"
        } else {
            ""
        };
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "select \"{group_column}\" as \"group_id\", min(id) as \"source_id\" from \"episodes\" \
             where \"playlist_id\" = $1 and \"stream_stats\" is not null and \"stream_stats_inferred_from_id\" is null{regular_only} \
             and \"is_aio_failover_clone\" = false group by \"{group_column}\""
        )))
        .bind(options.playlist_id)
        .fetch_all(pool)
        .await?
        .into_iter()
        .map(|row| (group_key(row.get("group_id")), row.get("source_id")))
        .collect()
    } else {
        HashMap::new()
    };

    let candidates = sqlx::query(sqlx::AssertSqlSafe(format!(
        "select \"id\", \"season\", \"{group_column}\" as \"group_id\" from \"episodes\" where {conditions} \
         order by \"{group_column}\" asc, \"season\" asc, \"episode_num\" asc, \"id\" asc"
    )))
    .bind(options.playlist_id)
    .bind(retry_before)
    .fetch_all(pool)
    .await?;

    // Groups in first-seen order, resolved 500 at a time as PHP's cursor loop does
    let mut groups: Vec<(String, SampleGroup)> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for row in candidates {
        let key = group_key(row.get("group_id"));
        if !index.contains_key(&key) && groups.len() >= 500 {
            flush_groups(pool, &mut plan, &mut groups, &sources, timezone).await?;
            index.clear();
        }
        let position = *index.entry(key.clone()).or_insert_with(|| {
            groups.push((key, SampleGroup::default()));
            groups.len() - 1
        });
        let group = &mut groups[position].1;
        let id: i64 = row.get("id");
        group.ids.push(id);
        if row.get::<Option<i32>, _>("season").unwrap_or(0) > 0 && group.first_regular.is_none() {
            group.first_regular = Some(id);
        }
    }
    flush_groups(pool, &mut plan, &mut groups, &sources, timezone).await?;
    Ok(plan)
}

async fn flush_groups(
    pool: &PgPool,
    plan: &mut SampledPlan,
    groups: &mut Vec<(String, SampleGroup)>,
    sources: &HashMap<String, i64>,
    timezone: &TimeZone,
) -> Result<(), sqlx::Error> {
    let mut inherit: Vec<(i64, Vec<i64>)> = Vec::new();
    for (key, group) in groups.drain(..) {
        if let Some(source) = sources.get(&key) {
            inherit.push((*source, group.ids));
            continue;
        }
        let sample = group.first_regular.unwrap_or(group.ids[0]);
        plan.sample_ids.push(sample);
        plan.siblings
            .insert(sample, group.ids.into_iter().filter(|id| *id != sample).collect());
    }

    for (source, ids) in inherit {
        let row = sqlx::query(
            "select \"stream_stats\"::text as \"stats\", \"stream_stats_inferred_from_id\" from \"episodes\" \
             where \"id\" = $1 and \"is_aio_failover_clone\" = false",
        )
        .bind(source)
        .fetch_optional(pool)
        .await?;
        if let Some(row) = row {
            plan.inferred += share_stream_stats(
                pool,
                source,
                &decode_stats(row.get("stats")),
                row.get("stream_stats_inferred_from_id"),
                &ids,
                timezone,
            )
            .await?;
        }
    }
    Ok(())
}

/// `Episode::shareStreamStatsWith()`: copy a measured episode's stats onto siblings without a
/// measurement of their own, marking them inferred from it.
async fn share_stream_stats(
    pool: &PgPool,
    source_id: i64,
    stats: &Value,
    source_inferred_from: Option<i64>,
    sibling_ids: &[i64],
    timezone: &TimeZone,
) -> Result<u64, sqlx::Error> {
    if sibling_ids.is_empty() || stats_empty(stats) || source_inferred_from.is_some_and(|id| id != 0) {
        return Ok(0);
    }
    let encoded = php::json_encode_ascii(stats);
    let now = wall_clock(Timestamp::now(), timezone);
    let mut updated = 0;
    for chunk in sibling_ids.chunks(500) {
        updated += sqlx::query(
            "update \"episodes\" set \"stream_stats\" = $1::json, \"stream_stats_probed_at\" = $2::timestamp, \
             \"stream_stats_inferred_from_id\" = $3, \"updated_at\" = $2::timestamp \
             where \"id\" = any($4) and \"id\" != $3 \
             and (\"stream_stats\" is null or \"stream_stats_inferred_from_id\" is not null) \
             and \"is_aio_failover_clone\" = false",
        )
        .bind(&encoded)
        .bind(&now)
        .bind(source_id)
        .bind(chunk)
        .execute(pool)
        .await?
        .rows_affected();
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
