//! The database half of `ProcessM3uImportComplete`: the added/removed counts, the sync
//! invalidation thresholds, the sync status and its log entries, and the cleanup of removed
//! groups, channels, series and categories. The editor does the rest (provider EPG, playlist
//! status, notifications, the SyncPipeline hand-off) with what this returns.

use std::collections::HashMap;

use laravel::db::AssertSqlSafe;
use laravel::db::{self, Builder, Condition, Json, col};
use laravel::model::{create, row, update};
use laravel::time::ToSpan;
use laravel::time::civil::DateTime;
use laravel::time::tz::TimeZone;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::sql;
use crate::models::{Category, Channel, Group, Playlist, PlaylistSyncStatus, PlaylistSyncStatusLog, Series};
use crate::support::{app_time, json, numbers, strings};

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

/// How the cleanup ended, for the rest of the completion (`editor::completed()`).
#[derive(Debug, Clone, Serialize)]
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

/// The added/removed sets as the PHP job's Eloquent queries.
struct Sets {
    removed_groups: Builder<Group>,
    new_groups: Builder<Group>,
    removed_channels: Builder<Channel>,
    new_channels: Builder<Channel>,
    series: Option<SeriesSets>,
}

struct SeriesSets {
    new_categories: Builder<Category>,
    removed_categories: Builder<Category>,
    new_series: Builder<Series>,
    removed_series: Builder<Series>,
    threshold_removed_series: Builder<Series>,
}

pub async fn complete(options: &Options) -> laravel::Result<Outcome> {
    let timezone = app_time::timezone(options.timezone.as_deref());
    let now = app_time::instant();
    let completed_in = (now.as_millisecond() as f64 / 1000.0 - options.started_at).max(0.0);
    let completed_in = (completed_in * 1_000_000.0).round() / 1_000_000.0;

    let sets = build_sets(options, &timezone).await?;

    let mut sync_stats = None;
    if !options.is_new {
        let removed_group_count = sets.removed_groups.count().await? as i64;
        let new_group_count = sets.new_groups.count().await? as i64;
        let removed_channel_count = sets.removed_channels.count().await? as i64;
        let new_channel_count = sets.new_channels.count().await? as i64;
        let (mut removed_series, mut new_series, mut removed_categories, mut new_categories) = (0, 0, 0, 0);
        if let Some(series) = &sets.series {
            removed_series = series.removed_series.count().await?;
            new_series = series.new_series.count().await?;
            removed_categories = series.removed_categories.count().await?;
            new_categories = series.new_categories.count().await?;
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
                // `$playlist->channels()->where('is_custom', false)->count()`
                let current = playlist_channels(options.playlist_id)
                    .filter(Channel::is_custom.eq(false))
                    .count()
                    .await? as i64;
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
                let threshold_removed = series.threshold_removed_series.count().await? as i64;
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
                    write_sync_status(options, &stats, &sets, &timezone).await?;
                }
                cancel_new_content(&sets, &timezone).await?;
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
        write_sync_status(options, &stats, &sets, &timezone).await?;
    }

    // Clear out removed groups (`$removedGroups->delete()` soft-deletes) and channels
    let timestamp = app_time::now(&timezone);
    update!(sets.removed_groups.clone() {
        deleted_at: Some(timestamp),
        updated_at: Some(timestamp),
    })
    .await?;
    // Orphaned channels: non-custom channels without a group
    let orphans = Channel::query().filter(
        Channel::playlist_id.eq(options.playlist_id)
            & Channel::is_custom.eq(false)
            & Channel::group_id.is_null()
            & Channel::is_aio_failover_clone.eq(false),
    );
    // The DVR rules and recordings pinned to them move to their stand-ins first (#1928)
    let mut going = sets.removed_channels.clone().pluck(Channel::id).await?;
    going.extend(orphans.clone().pluck(Channel::id).await?);
    crate::dvr::actions::release_channels(&going, &timezone).await?;
    sets.removed_channels.delete().await?;
    orphans.delete().await?;
    // `Group::onlyTrashed()->where('deleted_at', '<', now()->subDays(30))->forceDelete()`:
    // calendar days in the app timezone
    let thirty_days_ago = now
        .to_zoned_datetime(timezone.clone())
        .checked_sub(30.days())
        .map(|zoned| app_time::wall_clock(zoned.timestamp(), &timezone))
        .unwrap_or(timestamp);
    Group::query()
        .filter(
            Group::playlist_id.eq(options.playlist_id)
                & Group::deleted_at.lt(thirty_days_ago)
                & Group::deleted_at.is_not_null(),
        )
        .delete()
        .await?;

    // seriesCleanup(): only when series import ran this sync
    let mut removed_category_ids = Vec::new();
    if options.running_series_import {
        playlist_series(options.playlist_id)
            .filter(no_longer_listed(&options.batch_no))
            .delete()
            .await?;

        let stale: Vec<i64> = Category::query()
            .filter(
                Category::playlist_id.eq(options.playlist_id)
                    & Category::playlist_id.is_not_null()
                    & Category::import_batch_no.ne(options.batch_no.as_str()),
            )
            .pluck(Category::id)
            .await?;
        for category_id in stale {
            Series::query()
                .filter(Series::category_id.eq(category_id) & Series::category_id.is_not_null())
                .delete()
                .await?;
            Category::query().filter(Category::id.eq(category_id)).delete().await?;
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

/// `$playlist->channels()`, with the model's failover-clone scope.
fn playlist_channels(playlist_id: i64) -> Builder<Channel> {
    Channel::query().filter(
        Channel::playlist_id.eq(playlist_id)
            & Channel::playlist_id.is_not_null()
            & Channel::is_aio_failover_clone.eq(false),
    )
}

/// `$playlist->series()`
fn playlist_series(playlist_id: i64) -> Builder<Series> {
    Series::query().filter(Series::playlist_id.eq(playlist_id) & Series::playlist_id.is_not_null())
}

/// `Series::noLongerListed()`
fn no_longer_listed(batch_no: &str) -> Condition {
    Series::source_series_id.is_not_null()
        & Series::source_category_id.is_not_null()
        & Series::import_batch_no.ne(batch_no)
        & Series::import_batch_no.ne("dvr")
}

async fn build_sets(options: &Options, timezone: &TimeZone) -> laravel::Result<Sets> {
    let playlist = options.playlist_id;
    let batch = options.batch_no.as_str();

    // `Group::where('custom', false)->...` (soft deletes excluded)
    let mut removed_groups = Group::query().filter(
        Group::custom.eq(false)
            & Group::playlist_id.eq(playlist)
            & (Group::import_batch_no.is_null() | Group::import_batch_no.ne(batch))
            & Group::deleted_at.is_null(),
    );
    let mut removed_channels = Channel::query().filter(
        Channel::playlist_id.eq(playlist)
            & Channel::is_custom.eq(false)
            & Channel::import_batch_no.ne(batch)
            & Channel::is_aio_failover_clone.eq(false),
    );

    // A run that imported VOD (or live) but landed none of it likely hit a provider blip:
    // keep what's there instead of removing it all
    for (running, is_vod, group_type) in [
        (options.running_vod_import, true, "vod"),
        (options.running_live_import, false, "live"),
    ] {
        if !running {
            continue;
        }
        let of_kind = playlist_channels(playlist).filter(Channel::is_custom.eq(false) & Channel::is_vod.eq(is_vod));
        let in_batch = of_kind
            .clone()
            .filter(Channel::import_batch_no.eq(batch))
            .exists()
            .await?;
        if !in_batch && of_kind.exists().await? {
            tracing::warn!(
                playlist_id = playlist,
                "No {group_type} channels found in batch {}, excluding {group_type} from removal to prevent accidental mass deletion.",
                options.batch_no
            );
            removed_groups = removed_groups.filter(Group::kind.ne(group_type));
            removed_channels = removed_channels.filter(Channel::is_vod.eq(!is_vod));
        }
    }

    let new_groups = Group::query().filter(
        Group::playlist_id.eq(playlist)
            & Group::playlist_id.is_not_null()
            & Group::import_batch_no.eq(batch)
            & Group::new.eq(true)
            & Group::deleted_at.is_null(),
    );
    let new_channels = playlist_channels(playlist).filter(Channel::import_batch_no.eq(batch) & Channel::new.eq(true));

    let series = options.running_series_import.then(|| {
        // Categories and series have no "new" flag: added ones were created since the sync began
        let started = laravel::time::Timestamp::from_second(options.started_at.floor() as i64)
            .map(|start| app_time::wall_clock(start, timezone))
            .unwrap_or(laravel::time::Timestamp::UNIX_EPOCH);
        // `whereHas('category', ...)`
        let in_removed_category = || {
            db::exists(Category::query().filter(
                col("series.category_id").eq(col("categories.id"))
                    & Category::playlist_id.eq(playlist)
                    & Category::import_batch_no.ne(batch),
            ))
        };
        let threshold = match &options.previous_series_batch_no {
            Some(previous) => {
                in_removed_category() | (no_longer_listed(batch) & Series::import_batch_no.eq(previous.as_str()))
            }
            None => in_removed_category(),
        };
        SeriesSets {
            new_categories: Category::query()
                .filter(Category::playlist_id.eq(playlist) & Category::created_at.ge(started)),
            removed_categories: Category::query()
                .filter(Category::playlist_id.eq(playlist) & Category::import_batch_no.ne(batch)),
            new_series: Series::query().filter(Series::playlist_id.eq(playlist) & Series::created_at.ge(started)),
            removed_series: Series::query()
                .filter(Series::playlist_id.eq(playlist) & (in_removed_category() | no_longer_listed(batch))),
            threshold_removed_series: Series::query().filter(Series::playlist_id.eq(playlist) & threshold),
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

/// `cancelImport()`'s cleanup: this run's new channels, and the groups it created or restored
/// that no channel was moved into (soft-deleted again).
async fn cancel_new_content(sets: &Sets, timezone: &TimeZone) -> laravel::Result<()> {
    sets.new_channels.delete().await?;
    let timestamp = app_time::now(timezone);
    // `whereDoesntHave('channels')`
    let channels = Channel::query()
        .filter(col("groups.id").eq(col("channels.group_id")) & Channel::is_aio_failover_clone.eq(false));
    update!(sets.new_groups.clone().filter(!db::exists(channels)) {
        deleted_at: Some(timestamp),
        updated_at: Some(timestamp),
    })
    .await?;
    Ok(())
}

/// The rows of a set for the sync log, as `toJson()` serializes them: the set's query (limited
/// as PHP's `->limit()`) as a subquery, so the serializer sees every column.
fn log_rows<M>(query: &Builder<M>, table: &str, limit: i64) -> db::Builder {
    db::table(db::sub(query.clone().limit(limit.max(0) as u64), table))
}

/// `PlaylistSyncStatus::create()` and `createSyncLogEntries()`.
async fn write_sync_status(options: &Options, stats: &Value, sets: &Sets, timezone: &TimeZone) -> laravel::Result<()> {
    let now = app_time::now(timezone);
    let name = Playlist::find(options.playlist_id)
        .await?
        .map(|playlist| playlist.name)
        .unwrap_or_default();
    let sync = create!(PlaylistSyncStatus {
        name: name,
        user_id: options.user_id,
        playlist_id: options.playlist_id,
        sync_stats: Some(stats.clone()),
        updated_at: Some(now),
        created_at: Some(now),
    })
    .await?;

    let limit = options.log_limit;
    let mut entries: Vec<(&str, &str, &str, db::Builder)> = vec![
        (
            "groups",
            "group",
            "removed",
            log_rows(&sets.removed_groups, "groups", limit),
        ),
        ("groups", "group", "added", log_rows(&sets.new_groups, "groups", limit)),
        (
            "channels",
            "channel",
            "removed",
            log_rows(&sets.removed_channels, "channels", limit),
        ),
        (
            "channels",
            "channel",
            "added",
            log_rows(&sets.new_channels, "channels", limit),
        ),
    ];
    if let Some(series) = &sets.series {
        entries.extend([
            (
                "series",
                "series",
                "removed",
                log_rows(&series.removed_series, "series", limit),
            ),
            (
                "series",
                "series",
                "added",
                log_rows(&series.new_series, "series", limit),
            ),
            (
                "categories",
                "category",
                "removed",
                log_rows(&series.removed_categories, "categories", limit),
            ),
            (
                "categories",
                "category",
                "added",
                log_rows(&series.new_categories, "categories", limit),
            ),
        ]);
    }

    let mut bulk = Vec::new();
    for (table, kind, status, query) in entries {
        let serializer = ModelJson::load(table, timezone.clone()).await?;
        let rows: Vec<SerializedRow> = query.select([serializer.select()]).get().await?;

        for row in rows {
            let item = serializer.serialize(row.item.0);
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
            let required = |value: Option<&Value>, column: &str| -> laravel::Result<String> {
                sql::required(value.unwrap_or(&Value::Null), column).map_err(laravel::Error::msg)
            };
            let integer = |value: Option<&Value>, column: &str| -> laravel::Result<i64> {
                sql::integer::<i64>(value.unwrap_or(&Value::Null), "bigint")
                    .map_err(laravel::Error::msg)?
                    .ok_or_else(|| {
                        laravel::Error::msg(format!(
                            "null value in column \"{column}\" violates not-null constraint"
                        ))
                    })
            };
            bulk.push(row!(PlaylistSyncStatusLog {
                playlist_sync_status_id: sync.id,
                name: required(name, "name")?,
                kind: kind.to_string(),
                content_type: Some(content_type.to_string()),
                status: status.to_string(),
                meta: item.clone(),
                playlist_id: integer(item.get("playlist_id"), "playlist_id")?,
                user_id: integer(item.get("user_id"), "user_id")?,
                created_at: Some(now),
                updated_at: Some(now),
            }));
            if bulk.len() >= 100 {
                PlaylistSyncStatusLog::insert(std::mem::take(&mut bulk)).await?;
            }
        }
    }
    if !bulk.is_empty() {
        PlaylistSyncStatusLog::insert(bulk).await?;
    }
    Ok(())
}

#[derive(db::FromRow)]
struct SerializedRow {
    item: Json<Value>,
}

#[derive(db::FromRow)]
struct ColumnInfo {
    column_name: String,
    data_type: String,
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
    /// The `jsonb_build_object()` of every column, which stays raw SQL: Eloquent serializes
    /// the whole row as PDO returns it, beyond the columns the worker's models list.
    select: String,
    casts: HashMap<&'static str, Cast>,
    timezone: TimeZone,
}

impl ModelJson {
    async fn load(table: &str, timezone: TimeZone) -> laravel::Result<Self> {
        let casts = casts(table);
        let columns: Vec<ColumnInfo> = db::table("information_schema.columns")
            .filter(col("table_schema").eq(db::raw!("current_schema()")) & col("table_name").eq(table))
            .order_by(col("ordinal_position").asc())
            .select(["column_name", "data_type"])
            .get()
            .await?;

        let mut pairs = Vec::new();
        for column in columns {
            let name = column.column_name;
            let data_type = column.data_type;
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

    fn select(&self) -> db::Selection {
        db::raw!(AssertSqlSafe(self.select.clone())).alias("item")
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
                Value::String(text) => strings::falsy(text),
                Value::Number(number) => number.as_f64() == Some(0.0),
            };
            return if empty { json!([]) } else { decoded };
        }
        if value.is_null() {
            return Value::Null;
        }
        match cast {
            Cast::Integer => json!(match &value {
                Value::String(text) => numbers::int(text),
                Value::Bool(bool) => i64::from(*bool),
                Value::Number(number) => number
                    .as_i64()
                    .unwrap_or_else(|| number.as_f64().map_or(0, |float| float as i64)),
                _ => 0,
            }),
            Cast::Boolean => json!(match &value {
                Value::String(text) => !strings::falsy(text),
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
            Cast::String => json!(json::to_string(&value)),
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
            timezone: crate::support::app_time::timezone(Some("America/Denver")),
        };
        assert_eq!(
            serializer.iso_utc("2026-12-02 10:00:00").as_deref(),
            Some("2026-12-02T17:00:00.000000Z")
        );
    }
}
