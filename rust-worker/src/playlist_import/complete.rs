//! The database half of `ProcessM3uImportComplete`: the added/removed counts, the sync
//! invalidation thresholds, the sync status and its log entries, and the cleanup of removed
//! groups, channels, series and categories. The editor does the rest (provider EPG, playlist
//! status, notifications, the SyncPipeline hand-off) with what this returns.

use std::collections::HashMap;

use laravel::db::sqlx::{self, PgPool, Row};
use laravel::time::ToSpan;
use laravel::time::civil::DateTime;
use laravel::time::tz::TimeZone;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::sql::{self, Cell, column};
use super::xtream::wall_clock;
use crate::php;
use crate::php_time;

/// `ProcessM3uImportComplete`'s constructor, with the invalidation settings it resolves.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Options {
    pub playlist_id: i64,
    pub user_id: i64,
    pub batch_no: String,
    /// When the import started, as a unix timestamp.
    pub started_at: f64,
    #[serde(default)]
    pub is_new: bool,
    #[serde(default)]
    pub max_hit: bool,
    #[serde(default = "default_true")]
    pub running_live_import: bool,
    #[serde(default = "default_true")]
    pub running_vod_import: bool,
    #[serde(default)]
    pub running_series_import: bool,
    #[serde(default)]
    pub previous_series_batch_no: Option<String>,
    pub invalidate: Invalidation,
    /// `config('dev.disable_sync_logs')` or the playlist's sync logs turned off.
    #[serde(default)]
    pub sync_logs_disabled: bool,
    /// `config('dev.max_channels')`: log entries per query.
    pub log_limit: i64,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub queued_at: Option<f64>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Invalidation {
    pub enabled: bool,
    pub threshold: i64,
    pub group_threshold: i64,
    pub series_threshold: i64,
}

/// How the cleanup ended, for the editor's `PlaylistImportCompleted`.
#[derive(Debug, Serialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Outcome {
    Completed {
        completed_in: f64,
        /// Categories the series cleanup deleted, for `pruneAutoSyncGroupIds()`.
        removed_category_ids: Vec<i64>,
    },
    Canceled {
        completed_in: f64,
        reason: String,
        message: String,
    },
}

/// The query of each added/removed set, as SQL conditions.
struct Sets {
    removed_groups: String,
    new_groups: String,
    removed_channels: String,
    new_channels: String,
    series: Option<SeriesSets>,
}

struct SeriesSets {
    new_categories: String,
    removed_categories: String,
    new_series: String,
    removed_series: String,
    threshold_removed_series: String,
}

pub async fn complete(options: &Options) -> laravel::Result<Outcome> {
    let pool = sql::pool().await?;
    let timezone = php_time::timezone(options.timezone.as_deref());
    let now = laravel::time::Timestamp::now();
    let completed_in = (now.as_millisecond() as f64 / 1000.0 - options.started_at).max(0.0);
    let completed_in = (completed_in * 1_000_000.0).round() / 1_000_000.0;

    let sets = build_sets(&pool, options, &timezone).await?;

    let mut sync_stats = None;
    if !options.is_new {
        let removed_group_count = count(&pool, "groups", &sets.removed_groups).await?;
        let new_group_count = count(&pool, "groups", &sets.new_groups).await?;
        let removed_channel_count = count(&pool, "channels", &sets.removed_channels).await?;
        let new_channel_count = count(&pool, "channels", &sets.new_channels).await?;
        let (mut removed_series, mut new_series, mut removed_categories, mut new_categories) = (0, 0, 0, 0);
        if let Some(series) = &sets.series {
            removed_series = count(&pool, "series", &series.removed_series).await?;
            new_series = count(&pool, "series", &series.new_series).await?;
            removed_categories = count(&pool, "categories", &series.removed_categories).await?;
            new_categories = count(&pool, "categories", &series.new_categories).await?;
        }

        let stats = json!({
            "time": completed_in,
            "time_rounded": (completed_in * 100.0).round() / 100.0,
            "removed_groups": removed_group_count,
            "added_groups": new_group_count,
            "removed_channels": removed_channel_count,
            "added_channels": new_channel_count,
            "removed_series": removed_series,
            "added_series": new_series,
            "removed_categories": removed_categories,
            "added_categories": new_categories,
            "max_hit": options.max_hit,
        });

        if options.invalidate.enabled {
            let mut reason = None;
            if removed_channel_count > 0 {
                let current = count(
                    &pool,
                    "channels",
                    &format!("\"channels\".\"playlist_id\" = {} and \"channels\".\"playlist_id\" is not null and \"is_custom\" = false", options.playlist_id),
                )
                .await?;
                let new_count = current + new_channel_count - removed_channel_count;
                if new_count < current - options.invalidate.threshold {
                    reason = Some(format!(
                        "The channel count would have been {new_count} after import, which is less than the current count of {current} minus the threshold of {}.",
                        options.invalidate.threshold
                    ));
                }
            }
            if reason.is_none() && removed_group_count > options.invalidate.group_threshold {
                reason = Some(format!(
                    "{removed_group_count} groups/categories would have been removed, which exceeds the threshold of {}.",
                    options.invalidate.group_threshold
                ));
            }
            if reason.is_none()
                && let Some(series) = &sets.series
            {
                let threshold_removed = count(&pool, "series", &series.threshold_removed_series).await?;
                if threshold_removed > options.invalidate.series_threshold {
                    reason = Some(format!(
                        "{threshold_removed} series would have been removed, which exceeds the threshold of {}.",
                        options.invalidate.series_threshold
                    ));
                }
            }

            if let Some(reason) = reason {
                let message = format!("Playlist Sync Invalidated: {reason}");
                if !options.sync_logs_disabled {
                    let mut stats = stats.clone();
                    stats["message"] = json!(message);
                    stats["status"] = json!("canceled");
                    write_sync_status(&pool, options, &stats, &sets, &timezone).await?;
                }
                cancel_new_content(&pool, &sets, &timezone).await?;
                return Ok(Outcome::Canceled {
                    completed_in,
                    reason,
                    message,
                });
            }
        }
        sync_stats = Some(stats);
    }

    if let Some(mut stats) = sync_stats
        && !options.sync_logs_disabled
    {
        stats["status"] = json!("success");
        write_sync_status(&pool, options, &stats, &sets, &timezone).await?;
    }

    // Clear out removed groups (soft-deleted) and channels, then orphans and old trash
    let timestamp = wall_clock(laravel::time::Timestamp::now(), &timezone);
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "update \"groups\" set \"deleted_at\" = $1::timestamp, \"updated_at\" = $1::timestamp where {}",
        sets.removed_groups
    )))
    .bind(&timestamp)
    .execute(&pool)
    .await?;
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "delete from \"channels\" where {}",
        sets.removed_channels
    )))
    .execute(&pool)
    .await?;
    sqlx::query(
        "delete from \"channels\" where \"playlist_id\" = $1 and \"is_custom\" = false and \"group_id\" is null",
    )
    .bind(options.playlist_id)
    .execute(&pool)
    .await?;
    // `now()->subDays(30)`: calendar days in the app timezone
    let thirty_days_ago = now
        .to_zoned_datetime(timezone.clone())
        .checked_sub(30.days())
        .map(|zoned| wall_clock(zoned.timestamp(), &timezone))
        .unwrap_or_else(|_| timestamp.clone());
    sqlx::query(
        "delete from \"groups\" where \"playlist_id\" = $1 and \"deleted_at\" < $2::timestamp and \"groups\".\"deleted_at\" is not null",
    )
    .bind(options.playlist_id)
    .bind(thirty_days_ago)
    .execute(&pool)
    .await?;

    // seriesCleanup(): only when series import ran this sync
    let mut removed_category_ids = Vec::new();
    if options.running_series_import {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "delete from \"series\" where \"series\".\"playlist_id\" = {} and \"series\".\"playlist_id\" is not null and {}",
            options.playlist_id,
            no_longer_listed(&options.batch_no)
        )))
        .execute(&pool)
        .await?;

        let stale: Vec<i64> = sqlx::query_scalar(
            "select \"id\" from \"categories\" where \"categories\".\"playlist_id\" = $1 and \"categories\".\"playlist_id\" is not null \
             and \"import_batch_no\" != $2",
        )
        .bind(options.playlist_id)
        .bind(&options.batch_no)
        .fetch_all(&pool)
        .await?;
        for category_id in stale {
            sqlx::query("delete from \"series\" where \"series\".\"category_id\" = $1 and \"series\".\"category_id\" is not null")
                .bind(category_id)
                .execute(&pool)
                .await?;
            sqlx::query("delete from \"categories\" where \"id\" = $1")
                .bind(category_id)
                .execute(&pool)
                .await?;
            removed_category_ids.push(category_id);
        }
    } else {
        tracing::info!(
            playlist_id = options.playlist_id,
            "skipping seriesCleanup (no series import ran this sync)"
        );
    }

    Ok(Outcome::Completed {
        completed_in,
        removed_category_ids,
    })
}

/// A string as a SQL literal (the batch numbers are uuids, but quote them properly anyway).
fn literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// `Series::noLongerListed()`
fn no_longer_listed(batch_no: &str) -> String {
    format!(
        "\"source_series_id\" is not null and \"source_category_id\" is not null and \"import_batch_no\" != {} and \"import_batch_no\" != 'dvr'",
        literal(batch_no)
    )
}

async fn build_sets(pool: &PgPool, options: &Options, timezone: &TimeZone) -> Result<Sets, sqlx::Error> {
    let playlist = options.playlist_id;
    let batch = literal(&options.batch_no);
    let playlist_channels =
        format!("\"channels\".\"playlist_id\" = {playlist} and \"channels\".\"playlist_id\" is not null");

    let mut removed_groups = format!(
        "\"custom\" = false and \"playlist_id\" = {playlist} and (\"import_batch_no\" is null or \"import_batch_no\" != {batch}) \
         and \"groups\".\"deleted_at\" is null"
    );
    let mut removed_channels =
        format!("(\"playlist_id\" = {playlist} and \"is_custom\" = false and \"import_batch_no\" != {batch})");

    // A run that imported VOD (or live) but landed none of it likely hit a provider blip:
    // keep what's there instead of removing it all
    for (running, is_vod, group_type, keep) in [
        (options.running_vod_import, true, "vod", "\"is_vod\" = false"),
        (options.running_live_import, false, "live", "\"is_vod\" = true"),
    ] {
        if !running {
            continue;
        }
        let in_batch = exists(
            pool,
            "channels",
            &format!("{playlist_channels} and \"is_custom\" = false and \"is_vod\" = {is_vod} and \"import_batch_no\" = {batch}"),
        )
        .await?;
        if !in_batch
            && exists(
                pool,
                "channels",
                &format!("{playlist_channels} and \"is_custom\" = false and \"is_vod\" = {is_vod}"),
            )
            .await?
        {
            tracing::warn!(
                playlist_id = playlist,
                "No {group_type} channels found in batch {}, excluding {group_type} from removal to prevent accidental mass deletion.",
                options.batch_no
            );
            removed_groups.push_str(&format!(" and \"type\" != '{group_type}'"));
            removed_channels.push_str(&format!(" and {keep}"));
        }
    }

    let new_groups = format!(
        "\"groups\".\"playlist_id\" = {playlist} and \"groups\".\"playlist_id\" is not null and (\"import_batch_no\" = {batch} and \"new\" = true) \
         and \"groups\".\"deleted_at\" is null"
    );
    let new_channels = format!("{playlist_channels} and (\"import_batch_no\" = {batch} and \"new\" = true)");

    let series = options.running_series_import.then(|| {
        // Categories and series have no "new" flag: added ones were created since the sync began
        let started = laravel::time::Timestamp::from_second(options.started_at.floor() as i64)
            .map(|start| literal(&wall_clock(start, timezone)))
            .unwrap_or_else(|_| "'1970-01-01 00:00:00'".into());
        let in_removed_category = format!(
            "exists (select * from \"categories\" where \"series\".\"category_id\" = \"categories\".\"id\" \
             and \"playlist_id\" = {playlist} and \"import_batch_no\" != {batch})"
        );
        let threshold = match &options.previous_series_batch_no {
            Some(previous) => format!(
                "({in_removed_category} or ({} and \"import_batch_no\" = {}))",
                no_longer_listed(&options.batch_no),
                literal(previous)
            ),
            None => format!("({in_removed_category})"),
        };
        SeriesSets {
            new_categories: format!("\"playlist_id\" = {playlist} and \"created_at\" >= {started}"),
            removed_categories: format!("\"playlist_id\" = {playlist} and \"import_batch_no\" != {batch}"),
            new_series: format!("\"playlist_id\" = {playlist} and \"created_at\" >= {started}"),
            removed_series: format!(
                "\"playlist_id\" = {playlist} and ({in_removed_category} or ({}))",
                no_longer_listed(&options.batch_no)
            ),
            threshold_removed_series: format!("\"playlist_id\" = {playlist} and {threshold}"),
        }
    });

    Ok(Sets {
        removed_groups,
        new_groups,
        removed_channels,
        new_channels,
        series,
    })
}

async fn count(pool: &PgPool, table: &str, condition: &str) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "select count(*) from \"{table}\" where {condition}"
    )))
    .fetch_one(pool)
    .await
}

async fn exists(pool: &PgPool, table: &str, condition: &str) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "select exists(select * from \"{table}\" where {condition})"
    )))
    .fetch_one(pool)
    .await
}

/// `cancelImport()`'s cleanup: this run's new channels, and the groups it created or restored
/// that no channel was moved into (soft-deleted again).
async fn cancel_new_content(pool: &PgPool, sets: &Sets, timezone: &TimeZone) -> Result<(), sqlx::Error> {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "delete from \"channels\" where {}",
        sets.new_channels
    )))
    .execute(pool)
    .await?;
    let timestamp = wall_clock(laravel::time::Timestamp::now(), timezone);
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "update \"groups\" set \"deleted_at\" = $1::timestamp, \"updated_at\" = $1::timestamp where {} \
         and not exists (select * from \"channels\" where \"groups\".\"id\" = \"channels\".\"group_id\")",
        sets.new_groups
    )))
    .bind(timestamp)
    .execute(pool)
    .await?;
    Ok(())
}

/// `PlaylistSyncStatus::create()` and `createSyncLogEntries()`.
async fn write_sync_status(
    pool: &PgPool,
    options: &Options,
    stats: &Value,
    sets: &Sets,
    timezone: &TimeZone,
) -> laravel::Result<()> {
    let now = wall_clock(laravel::time::Timestamp::now(), timezone);
    let name: Option<String> = sqlx::query_scalar("select \"name\" from \"playlists\" where \"id\" = $1")
        .bind(options.playlist_id)
        .fetch_one(pool)
        .await?;
    let sync_id: i64 = sqlx::query_scalar(
        "insert into \"playlist_sync_statuses\" (\"name\", \"user_id\", \"playlist_id\", \"sync_stats\", \"updated_at\", \"created_at\") \
         values ($1, $2, $3, $4::jsonb, $5::timestamp, $5::timestamp) returning \"id\"",
    )
    .bind(name)
    .bind(options.user_id)
    .bind(options.playlist_id)
    .bind(stats.to_string())
    .bind(&now)
    .fetch_one(pool)
    .await?;

    let mut entries: Vec<(&str, &str, &str, &String)> = vec![
        ("groups", "group", "removed", &sets.removed_groups),
        ("groups", "group", "added", &sets.new_groups),
        ("channels", "channel", "removed", &sets.removed_channels),
        ("channels", "channel", "added", &sets.new_channels),
    ];
    if let Some(series) = &sets.series {
        entries.extend([
            ("series", "series", "removed", &series.removed_series),
            ("series", "series", "added", &series.new_series),
            ("categories", "category", "removed", &series.removed_categories),
            ("categories", "category", "added", &series.new_categories),
        ]);
    }

    let mut bulk: Vec<Vec<Cell>> = Vec::new();
    for (table, kind, status, condition) in entries {
        let serializer = ModelJson::load(pool, table, timezone.clone()).await?;
        let rows: Vec<Value> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "select {} from \"{table}\" where {condition} limit {}",
            serializer.select, options.log_limit
        )))
        .fetch_all(pool)
        .await?;

        for row in rows {
            let item = serializer.serialize(row);
            let name = if kind == "channel" {
                item.get("title")
                    .filter(|title| !title.is_null())
                    .or_else(|| item.get("name"))
            } else {
                item.get("name")
            };
            let content_type = match kind {
                "channel" => {
                    if item.get("is_vod").and_then(Value::as_bool).unwrap_or(false) {
                        "vod"
                    } else {
                        "live"
                    }
                }
                "group" => {
                    if item.get("type").and_then(Value::as_str) == Some("vod") {
                        "vod"
                    } else {
                        "live"
                    }
                }
                _ => "series",
            };
            bulk.push(vec![
                sql::int(sync_id),
                name.and_then(sql::cell),
                sql::text(kind),
                sql::text(content_type),
                sql::text(status),
                Some(item.to_string()),
                item.get("playlist_id").and_then(sql::cell),
                item.get("user_id").and_then(sql::cell),
                sql::text(now.clone()),
                sql::text(now.clone()),
            ]);
            if bulk.len() >= 100 {
                insert_logs(pool, &std::mem::take(&mut bulk)).await?;
            }
        }
    }
    if !bulk.is_empty() {
        insert_logs(pool, &bulk).await?;
    }
    Ok(())
}

async fn insert_logs(pool: &PgPool, rows: &[Vec<Cell>]) -> Result<u64, sqlx::Error> {
    sql::insert_or_fail(
        pool,
        "playlist_sync_status_logs",
        &[
            column("playlist_sync_status_id", "bigint"),
            column("name", "text"),
            column("type", "varchar"),
            column("content_type", "varchar"),
            column("status", "varchar"),
            column("meta", "jsonb"),
            column("playlist_id", "bigint"),
            column("user_id", "bigint"),
            column("created_at", "timestamp"),
            column("updated_at", "timestamp"),
        ],
        rows,
    )
    .await
}

/// A model's PHP cast, for `toJson()`.
#[derive(Clone, Copy, PartialEq)]
enum Cast {
    Integer,
    Boolean,
    Array,
    DateTime,
    Decimal4,
    String,
    /// `Channel::getStreamStatsAttribute()`: the decoded JSON, or `[]` when empty.
    StreamStats,
}

/// The casts of the models the sync log serializes (`Channel`, `Group`, `Series`,
/// `Category`), including the timestamps Eloquent serializes as dates.
fn casts(table: &str) -> HashMap<&'static str, Cast> {
    use Cast::*;
    let list: &[(&str, Cast)] = match table {
        "channels" => &[
            ("id", Integer),
            ("enabled", Boolean),
            ("channel", Integer),
            ("channel_minor", Integer),
            ("shift", Integer),
            ("user_id", Integer),
            ("playlist_id", Integer),
            ("network_id", Integer),
            ("group_id", Integer),
            ("stream_profile_id", Integer),
            ("catchup_channel_id", Integer),
            ("extvlcopt", Array),
            ("kodidrop", Array),
            ("is_custom", Boolean),
            ("is_vod", Boolean),
            ("enable_proxy", Boolean),
            ("proxy_options", Array),
            ("tmdb_id", Integer),
            ("tvdb_id", Integer),
            ("imdb_id", String),
            ("info", Array),
            ("movie_data", Array),
            ("sync_settings", Array),
            ("last_metadata_fetch", DateTime),
            ("source_added_at", DateTime),
            ("aed_profile_id", Integer),
            ("epg_map_enabled", Boolean),
            ("sort", Decimal4),
            ("stream_stats", StreamStats),
            ("stream_stats_probed_at", DateTime),
            ("probe_enabled", Boolean),
            ("last_scrubbed_at", DateTime),
            ("last_scrubber_live", Boolean),
            ("year", Integer),
            ("edition", String),
            ("aio_integration_id", Integer),
            ("aio_last_resolved_at", DateTime),
            ("is_aio_failover_clone", Boolean),
            ("created_at", DateTime),
            ("updated_at", DateTime),
        ],
        "groups" => &[
            ("id", Integer),
            ("user_id", Integer),
            ("playlist_id", Integer),
            ("stream_profile_id", Integer),
            ("aed_profile_id", Integer),
            ("parent_id", Integer),
            ("is_merged", Boolean),
            ("created_at", DateTime),
            ("updated_at", DateTime),
            ("deleted_at", DateTime),
        ],
        "series" => &[
            ("id", Integer),
            ("new", Boolean),
            ("source_category_id", Integer),
            ("source_series_id", Integer),
            ("user_id", Integer),
            ("playlist_id", Integer),
            ("category_id", Integer),
            ("tmdb_id", Integer),
            ("tvdb_id", Integer),
            ("imdb_id", String),
            ("rating_5based", Integer),
            ("enabled", Boolean),
            ("backdrop_path", Array),
            ("metadata", Array),
            ("sync_settings", Array),
            ("last_metadata_fetch", DateTime),
            ("last_modified", DateTime),
            ("is_custom", Boolean),
            ("aio_integration_id", Integer),
            ("aio_last_resolved_at", DateTime),
            ("created_at", DateTime),
            ("updated_at", DateTime),
        ],
        "categories" => &[
            ("id", Integer),
            ("source_category_id", Integer),
            ("user_id", Integer),
            ("playlist_id", Integer),
            ("parent_id", Integer),
            ("is_merged", Boolean),
            ("created_at", DateTime),
            ("updated_at", DateTime),
        ],
        _ => &[],
    };
    list.iter().copied().collect()
}

/// `Model::toJson()` for the rows the sync log stores as `meta`: each column as PDO returns
/// it (numeric, timestamp and uncast JSON as text), then the model's casts.
struct ModelJson {
    select: String,
    casts: HashMap<&'static str, Cast>,
    timezone: TimeZone,
}

impl ModelJson {
    async fn load(pool: &PgPool, table: &str, timezone: TimeZone) -> Result<Self, sqlx::Error> {
        let casts = casts(table);
        let columns = sqlx::query(
            "select \"column_name\", \"data_type\" from information_schema.columns \
             where \"table_schema\" = current_schema() and \"table_name\" = $1 order by \"ordinal_position\"",
        )
        .bind(table)
        .fetch_all(pool)
        .await?;

        let mut pairs = Vec::new();
        for row in columns {
            let name: String = row.get("column_name");
            let data_type: String = row.get("data_type");
            let cast = casts.get(name.as_str()).copied();
            let quoted = format!("\"{name}\"");
            let expression = match data_type.as_str() {
                "numeric" | "date" | "time without time zone" => format!("{quoted}::text"),
                "timestamp without time zone" | "timestamp with time zone" => {
                    format!("to_char({quoted}, 'YYYY-MM-DD HH24:MI:SS')")
                }
                "json" | "jsonb" if cast != Some(Cast::Array) => format!("{quoted}::text"),
                _ => quoted,
            };
            pairs.push(format!("'{}', {expression}", name.replace('\'', "''")));
        }

        // jsonb_build_object takes at most 100 arguments: merge objects of 40 columns
        let objects: Vec<String> = pairs
            .chunks(40)
            .map(|chunk| format!("jsonb_build_object({})", chunk.join(", ")))
            .collect();
        Ok(Self {
            select: objects.join(" || "),
            casts,
            timezone,
        })
    }

    fn serialize(&self, row: Value) -> Value {
        let Value::Object(columns) = row else {
            return row;
        };
        let mut item = Map::new();
        for (name, value) in columns {
            let value = match self.casts.get(name.as_str()) {
                Some(cast) => self.cast(*cast, value),
                None => value,
            };
            item.insert(name, value);
        }
        Value::Object(item)
    }

    fn cast(&self, cast: Cast, value: Value) -> Value {
        if cast == Cast::StreamStats {
            let decoded = match &value {
                Value::String(text) => serde_json::from_str(text).unwrap_or(Value::Null),
                other => other.clone(),
            };
            let empty = match &decoded {
                Value::Null => true,
                Value::Bool(bool) => !bool,
                Value::Array(items) => items.is_empty(),
                Value::Object(map) => map.is_empty(),
                Value::String(text) => php::falsy(text),
                Value::Number(number) => number.as_f64() == Some(0.0),
            };
            return if empty { json!([]) } else { decoded };
        }
        if value.is_null() {
            return Value::Null;
        }
        match cast {
            Cast::Integer => json!(match &value {
                Value::String(text) => php::int(text),
                Value::Bool(bool) => i64::from(*bool),
                Value::Number(number) => number
                    .as_i64()
                    .unwrap_or_else(|| number.as_f64().map_or(0, |float| float as i64)),
                _ => 0,
            }),
            Cast::Boolean => json!(match &value {
                Value::String(text) => !php::falsy(text),
                Value::Bool(bool) => *bool,
                Value::Number(number) => number.as_f64() != Some(0.0),
                _ => true,
            }),
            Cast::Array => match value {
                Value::String(text) => serde_json::from_str(&text).unwrap_or(Value::Null),
                other => other,
            },
            Cast::DateTime => match value.as_str().and_then(|text| self.iso_utc(text)) {
                Some(iso) => json!(iso),
                None => value,
            },
            Cast::Decimal4 => match value.as_str() {
                Some(text) => json!(decimal4(text)),
                None => value,
            },
            Cast::String => json!(php::to_string(&value)),
            Cast::StreamStats => unreachable!(),
        }
    }

    /// Carbon's `toJSON()` of an app-timezone wall clock: ISO 8601 in UTC with microseconds.
    fn iso_utc(&self, wall_clock: &str) -> Option<String> {
        let datetime: DateTime = wall_clock.replace(' ', "T").parse().ok()?;
        let zoned = datetime.to_zoned_datetime(self.timezone.clone()).ok()?;
        let utc = zoned.timestamp().to_zoned_datetime(TimeZone::UTC);
        Some(utc.strftime("%Y-%m-%dT%H:%M:%S.%6fZ").to_string())
    }
}

/// Laravel's `decimal:4` cast: the value rounded half-up to 4 places, as a string.
fn decimal4(text: &str) -> String {
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let (integer, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    let mut fraction: Vec<u8> = fraction.bytes().collect();
    let round_up = fraction.get(4).is_some_and(|digit| *digit >= b'5');
    fraction.resize(4, b'0');
    let mut number: Vec<u8> = integer.bytes().chain(fraction).collect();
    if round_up {
        let mut index = number.len();
        loop {
            if index == 0 {
                number.insert(0, b'1');
                break;
            }
            index -= 1;
            if number[index] == b'9' {
                number[index] = b'0';
            } else {
                number[index] += 1;
                break;
            }
        }
    }
    let split = number.len() - 4;
    let integer = String::from_utf8_lossy(&number[..split]).to_string();
    let integer = if integer.is_empty() { "0".to_string() } else { integer };
    let sign = if negative && number.iter().any(|digit| *digit != b'0') {
        "-"
    } else {
        ""
    };
    format!("{sign}{integer}.{}", String::from_utf8_lossy(&number[split..]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_decimals_like_laravel() {
        assert_eq!(decimal4("437"), "437.0000");
        assert_eq!(decimal4("437.0000"), "437.0000");
        assert_eq!(decimal4("1.23456"), "1.2346");
        assert_eq!(decimal4("9.99995"), "10.0000");
        assert_eq!(decimal4("-0.5"), "-0.5000");
    }

    #[test]
    fn serializes_dates_like_carbon() {
        let serializer = ModelJson {
            select: String::new(),
            casts: HashMap::new(),
            timezone: crate::php_time::timezone(Some("America/Denver")),
        };
        assert_eq!(
            serializer.iso_utc("2026-12-02 10:00:00").as_deref(),
            Some("2026-12-02T17:00:00.000000Z")
        );
    }
}
