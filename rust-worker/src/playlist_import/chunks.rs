//! `ProcessM3uImportChunk` and `ProcessM3uVodImportChunk`: upsert the staged channel rows,
//! 50 at a time in the PHP import's order, moving channels the provider re-homed first.

use std::collections::HashSet;
use std::path::PathBuf;

use laravel::db::sqlx::{self, PgPool, Row};
use laravel::time::tz::TimeZone;
use serde::{Deserialize, Serialize};

use super::sql::{self, Cell, Column, column};
use super::xtream::{loose_insert, wall_clock};
use super::{ChannelRow, Format, Kind, StagedChunk, staging};
use crate::{php_time, sync_reset};

/// The shared columns of every staged row, as `$channelFields` sets them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Options {
    pub playlist_id: i64,
    pub user_id: i64,
    pub batch_no: String,
    pub stage_file: PathBuf,
    pub live_chunks: usize,
    pub vod_chunks: usize,
    #[serde(default)]
    pub auto_sort: bool,
    #[serde(default = "default_true")]
    pub can_merge_enabled: bool,
    #[serde(default = "default_true")]
    pub epg_map_enabled: bool,
    #[serde(default = "default_true")]
    pub probe_enabled: bool,
    #[serde(default)]
    pub timezone: Option<String>,
    /// When the sync was queued, for the editor's "reset" guard.
    #[serde(default)]
    pub queued_at: Option<f64>,
}

fn default_true() -> bool {
    true
}

pub enum Finished {
    Imported {
        channels: usize,
    },
    /// The user reset the sync: the rest is dropped, like the PHP chain's guard does.
    Reset,
}

/// The columns of a staged row's upsert, in `ChannelRow` order plus the shared ones.
const ROW_COLUMNS: [Column; 36] = [
    column("title", "text"),
    column("name", "text"),
    column("url", "text"),
    column("logo", "text"),
    column("logo_internal", "text"),
    column("channel", "integer"),
    column("channel_minor", "smallint"),
    column("group", "text"),
    column("group_internal", "text"),
    column("stream_id", "text"),
    column("lang", "text"),
    column("country", "text"),
    column("playlist_id", "bigint"),
    column("user_id", "bigint"),
    column("import_batch_no", "text"),
    column("new", "boolean"),
    column("enabled", "boolean"),
    column("catchup", "text"),
    column("catchup_source", "text"),
    column("shift", "integer"),
    column("tvg_shift", "text"),
    column("stream_type", "varchar"),
    column("is_vod", "boolean"),
    column("container_extension", "text"),
    column("year", "text"),
    column("rating", "text"),
    column("rating_5based", "double precision"),
    column("source_added_at", "timestamp"),
    column("source_id", "text"),
    column("can_merge", "boolean"),
    column("epg_map_enabled", "boolean"),
    column("probe_enabled", "boolean"),
    column("group_id", "bigint"),
    column("station_id", "text"),
    column("extvlcopt", "jsonb"),
    column("kodidrop", "jsonb"),
];

/// Whether a column is in the format's rows: PHP's Xtream and M3U row arrays differ.
fn in_format(format: Format, name: &str) -> bool {
    match format {
        Format::Xtream => !matches!(name, "station_id" | "extvlcopt" | "kodidrop"),
        Format::M3u => !matches!(name, "year" | "rating" | "rating_5based" | "source_added_at"),
    }
}

const LIVE_UPDATES: [&str; 19] = [
    "url",
    "title",
    "name",
    "stream_id",
    "logo_internal",
    "group_internal",
    "lang",
    "country",
    "import_batch_no",
    "extvlcopt",
    "kodidrop",
    "catchup",
    "catchup_source",
    "shift",
    "stream_type",
    "container_extension",
    "year",
    "rating",
    "rating_5based",
];

const VOD_UPDATES: [&str; 19] = [
    "url",
    "title",
    "name",
    "stream_id",
    "logo_internal",
    "group_internal",
    "lang",
    "country",
    "import_batch_no",
    "extvlcopt",
    "kodidrop",
    "catchup",
    "catchup_source",
    "shift",
    "stream_type",
    "container_extension",
    "rating",
    "rating_5based",
    "source_added_at",
];

pub async fn import(options: &Options) -> laravel::Result<Finished> {
    let pool = sql::pool().await?;
    let timezone = php_time::timezone(options.timezone.as_deref());
    let preserve_vod_metadata: bool =
        sqlx::query_scalar("select coalesce(\"preserve_vod_metadata\", false) from \"playlists\" where \"id\" = $1")
            .bind(options.playlist_id)
            .fetch_optional(&pool)
            .await?
            .unwrap_or(false);

    let mut channels = 0;
    let mut index_in_kind = [0_usize; 2];
    for chunk in staging::read(&options.stage_file)? {
        let chunk = chunk?;
        let (slot, total, progress_column) = match chunk.kind {
            Kind::Live => (0, options.live_chunks, "progress"),
            Kind::Vod => (1, options.vod_chunks, "vod_progress"),
        };
        let index = index_in_kind[slot];
        index_in_kind[slot] += 1;

        // Each PHP chunk job takes 100 staged rows; the reset guard runs before each one
        if index.is_multiple_of(100)
            && let Some(queued_at) = options.queued_at
            && sync_reset::was_reset("Playlist", options.playlist_id, queued_at).await?
        {
            tracing::info!(
                playlist_id = options.playlist_id,
                "skipping playlist import: its sync was reset"
            );
            return Ok(Finished::Reset);
        }
        if (index % 100).is_multiple_of(10) {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "update \"playlists\" set \"{progress_column}\" = least(99, \"{progress_column}\" + $1), \
                 \"updated_at\" = $2::timestamp where \"id\" = $3"
            )))
            .bind(10.0 / total.max(1) as f64 * 100.0)
            .bind(now(&timezone))
            .bind(options.playlist_id)
            .execute(&pool)
            .await?;
        }

        channels += import_chunk(&pool, options, chunk, preserve_vod_metadata, &timezone).await?;
    }

    let _ = std::fs::remove_file(&options.stage_file);
    Ok(Finished::Imported { channels })
}

fn now(timezone: &TimeZone) -> String {
    wall_clock(laravel::time::Timestamp::now(), timezone)
}

async fn import_chunk(
    pool: &PgPool,
    options: &Options,
    mut chunk: StagedChunk,
    preserve_vod_metadata: bool,
    timezone: &TimeZone,
) -> laravel::Result<usize> {
    let profile_id: Option<i64> = sqlx::query_scalar(
        "select \"stream_profile_id\" from \"groups\" where \"groups\".\"id\" = $1 and \"groups\".\"deleted_at\" is null limit 1",
    )
    .bind(chunk.group_id)
    .fetch_optional(pool)
    .await?
    .flatten();

    // Rows without a name are skipped; duplicate stream ids keep their first row
    let mut seen = HashSet::new();
    let rows: Vec<ChannelRow> = std::mem::take(&mut chunk.rows)
        .into_iter()
        .filter(|row| row.name.is_some())
        .filter(|row| {
            loose_insert(
                &mut seen,
                format!("{}{}", row.source_id.as_deref().unwrap_or(""), options.playlist_id),
            )
        })
        .collect();

    let rows = apply_provider_group_moves(pool, options, &chunk, rows, timezone).await?;
    let is_vod = chunk.kind == Kind::Vod;
    let format = chunk.format;
    let mut columns: Vec<Column> = ROW_COLUMNS
        .into_iter()
        .filter(|column| in_format(format, column.name))
        .collect();
    if options.auto_sort {
        columns.push(column("sort", "numeric"));
    }
    if profile_id.is_some() {
        columns.push(column("stream_profile_id", "bigint"));
    }
    columns.push(column("created_at", "timestamp"));
    columns.push(column("updated_at", "timestamp"));

    let mut update: Vec<&str> = if is_vod {
        VOD_UPDATES
            .into_iter()
            .filter(|name| !preserve_vod_metadata || !matches!(*name, "rating" | "rating_5based" | "source_added_at"))
            .collect()
    } else {
        LIVE_UPDATES.to_vec()
    };
    if options.auto_sort {
        update.push("sort");
    }

    let cells = |row: &ChannelRow| -> Vec<Cell> {
        let timestamp = now(timezone);
        let all = [
            row.title.clone(),
            row.name.clone(),
            row.url.clone(),
            None,
            row.logo_internal.clone(),
            row.channel.clone(),
            row.channel_minor.clone(),
            sql::text(chunk.group_name.clone()),
            row.group_internal.clone(),
            row.stream_id.clone(),
            row.lang.clone(),
            row.country.clone(),
            sql::int(options.playlist_id),
            sql::int(options.user_id),
            sql::text(options.batch_no.clone()),
            sql::bool(true),
            sql::bool(row.enabled),
            row.catchup.clone(),
            row.catchup_source.clone(),
            sql::int(row.shift),
            row.tvg_shift.clone(),
            row.stream_type.clone(),
            sql::bool(is_vod),
            row.container_extension.clone(),
            row.year.clone(),
            row.rating.clone(),
            row.rating_5based.clone(),
            row.source_added_at.clone(),
            row.source_id.clone(),
            sql::bool(options.can_merge_enabled),
            sql::bool(options.epg_map_enabled),
            sql::bool(options.probe_enabled),
            sql::int(chunk.group_id),
            row.station_id.clone(),
            row.extvlcopt.clone(),
            row.kodidrop.clone(),
        ];
        let mut cells: Vec<Cell> = ROW_COLUMNS
            .iter()
            .zip(all)
            .filter(|(column, _)| in_format(format, column.name))
            .map(|(_, cell)| cell)
            .collect();
        if options.auto_sort {
            cells.push(row.sort.map(|sort| sort.to_string()));
        }
        if let Some(profile_id) = profile_id {
            cells.push(sql::int(profile_id));
        }
        cells.push(sql::text(timestamp.clone()));
        cells.push(sql::text(timestamp));
        cells
    };

    let unique_by = ["source_id", "playlist_id", "is_vod"];
    if is_vod {
        // Rows with a year first, so a provider that drops the field keeps the stored one
        let (with_year, without_year): (Vec<_>, Vec<_>) = rows.iter().partition(|row| row.has_year);
        let mut with_year_update = update.clone();
        if !preserve_vod_metadata {
            with_year_update.push("year");
        }
        with_year_update.push("updated_at");
        update.push("updated_at");
        let with_year: Vec<Vec<Cell>> = with_year.into_iter().map(&cells).collect();
        let without_year: Vec<Vec<Cell>> = without_year.into_iter().map(&cells).collect();
        sql::upsert(pool, "channels", &columns, &with_year, &unique_by, &with_year_update).await?;
        sql::upsert(pool, "channels", &columns, &without_year, &unique_by, &update).await?;
    } else {
        update.push("updated_at");
        let rows: Vec<Vec<Cell>> = rows.iter().map(&cells).collect();
        sql::upsert(pool, "channels", &columns, &rows, &unique_by, &update).await?;
    }

    Ok(rows.len())
}

/// `ProcessM3uImport::applyProviderGroupMoves()`
async fn apply_provider_group_moves(
    pool: &PgPool,
    options: &Options,
    chunk: &StagedChunk,
    rows: Vec<ChannelRow>,
    timezone: &TimeZone,
) -> laravel::Result<Vec<ChannelRow>> {
    let source_ids: Vec<String> = rows
        .iter()
        .filter_map(|row| row.source_id.clone())
        .filter(|source_id| !source_id.is_empty())
        .collect();
    if source_ids.is_empty() {
        return Ok(rows);
    }
    let is_vod = chunk.kind == Kind::Vod;

    let existing = sqlx::query(
        "select \"channels\".\"id\", \"channels\".\"source_id\", \"channels\".\"group_id\", \"channels\".\"group_internal\", \
         \"channels\".\"import_batch_no\", \"groups\".\"id\" as \"current_group_id\", \"groups\".\"deleted_at\" is not null as \"group_deleted\", \
         \"groups\".\"custom\" as \"group_custom\", \"groups\".\"name_internal\" as \"group_name_internal\", \"groups\".\"type\" as \"group_type\" \
         from \"channels\" left join \"groups\" on \"groups\".\"id\" = \"channels\".\"group_id\" \
         where \"channels\".\"playlist_id\" = $1 and \"channels\".\"is_custom\" = false and \"channels\".\"is_vod\" = $2 \
         and \"channels\".\"source_id\" = any($3)",
    )
    .bind(options.playlist_id)
    .bind(is_vod)
    .bind(&source_ids)
    .fetch_all(pool)
    .await?;

    // A stream an earlier category already imported this run keeps that category
    let imported_this_run: HashSet<String> = existing
        .iter()
        .filter(|row| row.get::<Option<String>, _>("import_batch_no").as_deref() == Some(options.batch_no.as_str()))
        .filter_map(|row| row.get::<Option<String>, _>("source_id"))
        .collect();
    let rows: Vec<ChannelRow> = if imported_this_run.is_empty() {
        rows
    } else {
        rows.into_iter()
            .filter(|row| !imported_this_run.contains(row.source_id.as_deref().unwrap_or("")))
            .collect()
    };

    if rows
        .first()
        .and_then(|row| row.group_internal.as_deref())
        .unwrap_or("")
        .is_empty()
    {
        return Ok(rows);
    }

    let other_type = if is_vod { "live" } else { "vod" };
    let moved: Vec<i64> = existing
        .iter()
        .filter(|row| {
            let import_batch_no: Option<String> = row.get("import_batch_no");
            let group_id: Option<i64> = row.get("group_id");
            let current_group_id: Option<i64> = row.get("current_group_id");
            let group_deleted: Option<bool> = row.get("group_deleted");
            let group_custom: bool = row.get::<Option<bool>, _>("group_custom").unwrap_or(false);
            let group_name_internal: Option<String> = row.get("group_name_internal");
            let group_internal: Option<String> = row.get("group_internal");
            let group_type: Option<String> = row.get("group_type");

            import_batch_no.as_deref() != Some(options.batch_no.as_str())
                && group_id != Some(chunk.group_id)
                && (current_group_id.is_none()
                    || group_deleted == Some(true)
                    || (!group_custom && group_name_internal == group_internal)
                    || (!group_custom && group_type.as_deref() == Some(other_type)))
        })
        .map(|row| row.get("id"))
        .collect();

    if !moved.is_empty() {
        sqlx::query(
            "update \"channels\" set \"group_id\" = $1, \"group\" = $2, \"updated_at\" = $3::timestamp where \"id\" = any($4)",
        )
        .bind(chunk.group_id)
        .bind(&chunk.group_name)
        .bind(now(timezone))
        .bind(&moved)
        .execute(pool)
        .await?;
    }

    Ok(rows)
}
