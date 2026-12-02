//! `ProcessM3uImportSeriesChunk`, for every series category of an Xtream import in turn:
//! fetch the category's `get_series` listing, update the series the playlist already has,
//! insert the new ones (adopting series the provider moved between categories), and stamp
//! the listed series with this sync's batch.

use std::collections::HashMap;

use laravel::db::sqlx::{self, PgPool, Postgres, Row, Transaction};
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::provider::{Provider, RequestFailed, Throttle};
use super::sql::{self, Cell, column};
use super::xtream::wall_clock;
use crate::epg_cache::url;
use crate::php::{self, Key};
use crate::{php_time, sync_reset};

/// TMDB's image host: a cover there may be a manual TMDB match, so it is never replaced.
const TMDB_IMAGE_HOST: &str = "image.tmdb.org";

/// Rows per insert, as the PHP job's buffer.
const INSERT_BUFFER: usize = 100;

/// A series category to import (from `playlist.import-xtream`'s staging).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SeriesCategory {
    pub category_id: Value,
    pub category_name: Value,
    pub auto_enable: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Options {
    pub playlist_id: i64,
    pub user_id: i64,
    pub batch_no: String,
    /// `xtream_config.url`, `username` and `password`, as the PHP job reads them.
    #[serde(default)]
    pub base_url: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
    pub user_agent: String,
    #[serde(default = "default_true")]
    pub verify_tls: bool,
    #[serde(default)]
    pub throttle: Throttle,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub queued_at: Option<f64>,
    pub categories: Vec<SeriesCategory>,
}

fn default_true() -> bool {
    true
}

pub enum Finished {
    Imported {
        inserted: usize,
        updated: usize,
    },
    /// The user reset the sync: the rest is dropped, like the PHP chain's guard does.
    Reset,
}

/// A failure that fails the import chain, with the PHP job's message.
#[derive(Debug)]
pub struct Failed(pub String);

impl From<sqlx::Error> for Failed {
    fn from(error: sqlx::Error) -> Self {
        Failed(error.to_string())
    }
}

impl From<laravel::Error> for Failed {
    fn from(error: laravel::Error) -> Self {
        Failed(error.to_string())
    }
}

impl From<RequestFailed> for Failed {
    fn from(failed: RequestFailed) -> Self {
        Failed(failed.message)
    }
}

pub async fn import(options: &Options) -> Result<Finished, Failed> {
    let pool = sql::pool().await?;
    let timezone = php_time::timezone(options.timezone.as_deref());
    let provider = Provider {
        user_agent: options.user_agent.clone(),
        verify_tls: options.verify_tls,
        throttle: options.throttle.clone(),
    };

    let count = options.categories.len();
    let (mut inserted, mut updated) = (0, 0);
    for (index, category) in options.categories.iter().enumerate() {
        if let Some(queued_at) = options.queued_at
            && sync_reset::was_reset("Playlist", options.playlist_id, queued_at).await?
        {
            tracing::info!(
                playlist_id = options.playlist_id,
                "skipping series import: its sync was reset"
            );
            return Ok(Finished::Reset);
        }

        // The PHP job's early returns: no category id, or no Xtream credentials
        if php::falsy(&php::to_string(&category.category_id))
            || options.base_url.is_empty()
            || options.username.is_empty()
            || options.password.is_empty()
        {
            continue;
        }

        let counts = import_category(&pool, options, &provider, category, &timezone).await?;
        inserted += counts.0;
        updated += counts.1;

        // Progress scales to 99 across the categories; the last one finishes at 100
        let last = index == count - 1;
        let progress = if last {
            100
        } else {
            ((index + 1) as f64 / count.max(1) as f64 * 99.0).round() as i64
        };
        let processing = if last {
            ", \"processing\" = coalesce(\"processing\", '{}'::jsonb) || '{\"series_processing\": false}'::jsonb"
        } else {
            ""
        };
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "update \"playlists\" set \"series_progress\" = $1{processing}, \"updated_at\" = $2::timestamp where \"id\" = $3"
        )))
        .bind(progress as f64)
        .bind(now(&timezone))
        .bind(options.playlist_id)
        .execute(&pool)
        .await?;
    }

    Ok(Finished::Imported { inserted, updated })
}

fn now(timezone: &TimeZone) -> String {
    wall_clock(laravel::time::Timestamp::now(), timezone)
}

/// A provider value as a PHP array key (`$collection->has($item->series_id)`).
fn php_key(value: &Value) -> Key {
    match value {
        Value::Number(number) => match number.as_i64() {
            Some(int) => Key::Int(int),
            None => Key::Int(number.as_f64().map_or(0, |float| float as i64)),
        },
        Value::Bool(bool) => Key::Int(i64::from(*bool)),
        Value::Null => Key::Str(String::new()),
        value => Key::from_php_string(&php::to_string(value)),
    }
}

/// Laravel's `blank()` for a decoded JSON value.
fn blank(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => true,
        Some(Value::String(string)) => string.trim().is_empty(),
        Some(Value::Array(items)) => items.is_empty(),
        Some(Value::Object(map)) => map.is_empty(),
        _ => false,
    }
}

/// `$item->{$a} ?? $item->{$b} ?? …`
fn first_set<'a>(item: &'a Value, names: &[&str]) -> Option<&'a Value> {
    names
        .iter()
        .find_map(|name| item.get(*name).filter(|value| !value.is_null()))
}

/// `(float) $value`
fn php_float(value: &Value) -> f64 {
    match value {
        Value::Number(number) => number.as_f64().unwrap_or(0.0),
        Value::Bool(bool) => f64::from(u8::from(*bool)),
        Value::String(string) => float_prefix(string),
        _ => 0.0,
    }
}

/// The leading numeric part of a string, as PHP's `(float)` reads it.
fn float_prefix(value: &str) -> f64 {
    let trimmed = value.trim_start_matches([' ', '\t', '\n', '\r', '\x0B', '\x0C']);
    let mut end = 0;
    let bytes = trimmed.as_bytes();
    let mut seen_digit = false;
    let mut seen_dot = false;
    let mut seen_exponent = false;
    while end < bytes.len() {
        match bytes[end] {
            b'+' | b'-' if end == 0 || matches!(bytes[end - 1], b'e' | b'E') => {}
            b'0'..=b'9' => seen_digit = true,
            b'.' if !seen_dot && !seen_exponent => seen_dot = true,
            b'e' | b'E' if seen_digit && !seen_exponent => seen_exponent = true,
            _ => break,
        }
        end += 1;
    }
    let mut candidate = &trimmed[..end];
    while !candidate.is_empty() {
        if let Ok(float) = candidate.parse::<f64>() {
            return float;
        }
        candidate = &candidate[..candidate.len() - 1];
    }
    0.0
}

/// The host of `parse_url($url, PHP_URL_HOST)`, for the URLs covers use.
fn url_host(url: &str) -> Option<String> {
    let rest = if let Some(at) = url.find("://") {
        &url[at + 3..]
    } else {
        url.strip_prefix("//")?
    };
    let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
    let host = if host.starts_with('[') {
        &host[..host.find(']').map_or(host.len(), |end| end + 1)]
    } else {
        host.split(':').next().unwrap_or(host)
    };
    (!host.is_empty()).then(|| host.to_string())
}

/// `refreshedProviderCover()`: the provider's new cover for a stored series, or `None` to
/// keep the stored one (another host's, or any TMDB cover).
fn refreshed_cover(stored: Option<&str>, provider: Option<&Value>) -> Option<String> {
    let provider = match provider {
        Some(Value::String(cover)) => php::trim(cover).to_string(),
        _ => String::new(),
    };
    if provider.is_empty() || Some(provider.as_str()) == stored || !url::is_valid(&provider) {
        return None;
    }
    let stored = match stored {
        Some(stored) if !stored.trim().is_empty() => stored,
        _ => return Some(provider),
    };

    match (url_host(stored), url_host(&provider)) {
        (Some(stored_host), Some(provider_host))
            if stored_host.eq_ignore_ascii_case(&provider_host)
                && !stored_host.eq_ignore_ascii_case(TMDB_IMAGE_HOST) =>
        {
            Some(provider)
        }
        _ => None,
    }
}

/// One category: returns (inserted, updated) counts.
async fn import_category(
    pool: &PgPool,
    options: &Options,
    provider: &Provider,
    category: &SeriesCategory,
    timezone: &TimeZone,
) -> Result<(usize, usize), Failed> {
    let category_id = php::to_string(&category.category_id);
    let url = format!(
        "{}/player_api.php?username={}&password={}&action=get_series&category_id={category_id}",
        options.base_url, options.username, options.password
    );
    let response = provider.get(&url, 60).await?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(Failed(format!(
            "get_series returned HTTP {status} for category {category_id} (playlist {})",
            options.playlist_id
        )));
    }

    // A non-JSON body (an error image with 200 OK) must fail the chain, never land partially
    let body = response.bytes();
    let first = body
        .iter()
        .find(|byte| !matches!(byte, b' ' | b'\t' | b'\n' | b'\r' | b'\0' | b'\x0B'));
    if !matches!(first, Some(b'[' | b'{')) {
        tracing::warn!(
            playlist_id = options.playlist_id,
            category_id,
            "non-JSON response for series category, aborting import"
        );
        return Err(Failed(format!(
            "get_series returned a non-JSON body for category {category_id} (playlist {})",
            options.playlist_id
        )));
    }
    let items: Vec<Value> = match serde_json::from_slice::<Value>(body) {
        Ok(Value::Array(items)) => items,
        Ok(Value::Object(map)) => map.into_iter().map(|(_, item)| item).collect(),
        Ok(_) => Vec::new(),
        Err(error) => return Err(Failed(format!("Syntax error: {error}"))),
    };

    // source_series_id => (last_modified as `Y-m-d H:i:s`, cover)
    let mut existing: HashMap<Key, (Option<String>, Option<String>)> = HashMap::new();
    for row in sqlx::query(
        "select \"source_series_id\", to_char(\"last_modified\", 'YYYY-MM-DD HH24:MI:SS') as \"last_modified\", \"cover\" from \"series\" where \"series\".\"playlist_id\" = $1 \
         and \"series\".\"playlist_id\" is not null and \"source_category_id\" = $2::integer",
    )
    .bind(options.playlist_id)
    .bind(&category_id)
    .fetch_all(pool)
    .await?
    {
        let id: Option<i64> = row.get("source_series_id");
        existing.insert(
            id.map_or(Key::Str(String::new()), Key::Int),
            (row.get("last_modified"), row.get("cover")),
        );
    }

    let mut buffer: Vec<Vec<Cell>> = Vec::new();
    let mut buffer_ids: Vec<String> = Vec::new();
    let mut listed_existing: Vec<Cell> = Vec::new();
    let mut listed_any = false;
    let (mut inserted, mut updated) = (0, 0);

    for item in &items {
        let name = php::trim(&php::to_string(
            first_set(item, &["name", "title"]).unwrap_or(&Value::Null),
        ))
        .to_string();
        if name.is_empty() {
            continue;
        }
        let series_id = item.get("series_id");
        if blank(series_id) {
            tracing::warn!(
                playlist_id = options.playlist_id,
                category_id,
                name,
                "series entry has no series_id, skipping"
            );
            continue;
        }
        let series_id = series_id.cloned().unwrap_or(Value::Null);
        listed_any = true;

        let last_modified = item
            .get("last_modified")
            .filter(|value| !value.is_null() && !php::falsy(&php::to_string(value)))
            .and_then(|value| Timestamp::from_second(php_int(value)).ok())
            .map(|timestamp| wall_clock(timestamp, timezone));

        if let Some((stored_modified, stored_cover)) = existing.get(&php_key(&series_id)) {
            listed_existing.push(sql::cell(&series_id));

            // Only a changed last_modified or a refreshed provider cover is written
            let last_modified = last_modified.filter(|modified| Some(modified) != stored_modified.as_ref());
            let cover = refreshed_cover(stored_cover.as_deref(), item.get("cover"));
            if last_modified.is_some() || cover.is_some() {
                sqlx::query(
                    "update \"series\" set \"last_modified\" = coalesce($1::timestamp, \"last_modified\"), \
                     \"cover\" = coalesce($2, \"cover\"), \"updated_at\" = $3::timestamp \
                     where \"series\".\"playlist_id\" = $4 and \"series\".\"playlist_id\" is not null \
                     and \"source_series_id\" = $5::bigint and \"source_category_id\" = $6::integer",
                )
                .bind(&last_modified)
                .bind(&cover)
                .bind(now(timezone))
                .bind(options.playlist_id)
                .bind(sql::cell(&series_id))
                .bind(&category_id)
                .execute(pool)
                .await?;
                updated += 1;
            }
            continue;
        }

        let text = |names: &[&str]| first_set(item, names).and_then(sql::cell);
        buffer_ids.push(php::to_string(&series_id));
        buffer.push(vec![
            sql::bool(category.auto_enable),
            sql::text(name),
            sql::cell(&series_id),
            sql::cell(&category.category_id),
            sql::text(options.batch_no.clone()),
            sql::int(options.user_id),
            sql::int(options.playlist_id),
            text(&["num"]),
            text(&["cover"]),
            text(&["plot"]),
            text(&["genre"]),
            text(&["releaseDate", "release_date"]),
            text(&["cast"]),
            text(&["director"]),
            text(&["rating"]),
            sql::text(php::float_to_string(php_float(
                item.get("rating_5based").unwrap_or(&Value::Null),
            ))),
            sql::text(
                first_set(item, &["backdrop_path"])
                    .cloned()
                    .unwrap_or_else(|| Value::Array(Vec::new()))
                    .to_string(),
            ),
            text(&["youtube_trailer"]),
            last_modified,
        ]);

        if buffer.len() == INSERT_BUFFER {
            inserted += flush(
                pool,
                options,
                category,
                std::mem::take(&mut buffer),
                std::mem::take(&mut buffer_ids),
                timezone,
            )
            .await?;
        }
    }
    if !buffer.is_empty() {
        inserted += flush(pool, options, category, buffer, buffer_ids, timezone).await?;
    }

    stamp_listed(pool, options, &category_id, &listed_existing, listed_any, timezone).await?;
    Ok((inserted, updated))
}

/// `(int) $value`
fn php_int(value: &Value) -> i64 {
    match value {
        Value::Number(number) => number
            .as_i64()
            .unwrap_or_else(|| number.as_f64().map_or(0, |float| float as i64)),
        Value::Bool(bool) => i64::from(*bool),
        Value::String(string) => php::int(string),
        _ => 0,
    }
}

/// `flushInsertBuffer()`: the category, adopted series, then the inserts, in one transaction
/// retried on deadlocks. A foreign key violation (a concurrent sync deleted the category) skips
/// the buffer, as PHP logs and moves on.
async fn flush(
    pool: &PgPool,
    options: &Options,
    category: &SeriesCategory,
    rows: Vec<Vec<Cell>>,
    ids: Vec<String>,
    timezone: &TimeZone,
) -> Result<usize, Failed> {
    let mut attempt = 1;
    loop {
        let result = async {
            let mut transaction = pool.begin().await?;
            let inserted = insert_buffer(&mut transaction, options, category, &rows, &ids, timezone).await?;
            transaction.commit().await?;
            Ok::<usize, sqlx::Error>(inserted)
        }
        .await;

        match result {
            Ok(inserted) => return Ok(inserted),
            Err(error) => {
                let code = error
                    .as_database_error()
                    .and_then(|database| database.code())
                    .map(|code| code.into_owned());
                match code.as_deref() {
                    Some("40P01" | "40001") if attempt < 5 => attempt += 1,
                    Some("23503") => {
                        tracing::warn!(
                            playlist_id = options.playlist_id,
                            "Series insert skipped: category deleted by concurrent sync: {error}"
                        );
                        return Ok(0);
                    }
                    _ => {
                        tracing::error!(playlist_id = options.playlist_id, "Series bulk insert failed: {error}");
                        return Err(error.into());
                    }
                }
            }
        }
    }
}

async fn insert_buffer(
    transaction: &mut Transaction<'static, Postgres>,
    options: &Options,
    category: &SeriesCategory,
    rows: &[Vec<Cell>],
    ids: &[String],
    timezone: &TimeZone,
) -> Result<usize, sqlx::Error> {
    let category_cell = sql::cell(&category.category_id);
    let category_condition = if category.category_id.is_null() {
        "\"source_category_id\" is null"
    } else {
        "\"source_category_id\" = $2::integer"
    };

    // Category::firstOrCreate()
    let existing: Option<i64> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "select \"id\" from \"categories\" where (\"playlist_id\" = $1 and {category_condition}) limit 1"
    )))
    .bind(options.playlist_id)
    .bind(&category_cell)
    .fetch_optional(&mut **transaction)
    .await?;
    let category_row_id = match existing {
        Some(id) => id,
        None => {
            let timestamp = now(timezone);
            sqlx::query_scalar(
                "insert into \"categories\" (\"playlist_id\", \"source_category_id\", \"name\", \"name_internal\", \"user_id\", \"import_batch_no\", \"updated_at\", \"created_at\") \
                 values ($1, $2::integer, $3, $3, $4, $5, $6::timestamp, $6::timestamp) returning \"id\"",
            )
            .bind(options.playlist_id)
            .bind(&category_cell)
            .bind(sql::cell(&category.category_name))
            .bind(options.user_id)
            .bind(&options.batch_no)
            .bind(timestamp)
            .fetch_one(&mut **transaction)
            .await?
        }
    };

    // adoptExistingSeries(): series the provider moved here keep their row
    let existing_ids: Vec<String> = sqlx::query_scalar::<_, Option<i64>>(
        "select \"source_series_id\" from \"series\" where \"series\".\"playlist_id\" = $1 \
         and \"series\".\"playlist_id\" is not null and \"source_series_id\" = any($2::text[]::bigint[])",
    )
    .bind(options.playlist_id)
    .bind(ids)
    .fetch_all(&mut **transaction)
    .await?
    .into_iter()
    .map(|id| id.map(|id| id.to_string()).unwrap_or_default())
    .collect();

    let mut new_rows: Vec<Vec<Cell>> = rows.to_vec();
    if !existing_ids.is_empty() {
        sqlx::query(
            "update \"series\" set \"category_id\" = $1, \"source_category_id\" = $2::integer, \"import_batch_no\" = $3, \
             \"updated_at\" = $4::timestamp where \"series\".\"playlist_id\" = $5 and \"series\".\"playlist_id\" is not null \
             and \"source_series_id\" = any($6::text[]::bigint[]) and \"import_batch_no\" != $3",
        )
        .bind(category_row_id)
        .bind(&category_cell)
        .bind(&options.batch_no)
        .bind(now(timezone))
        .bind(options.playlist_id)
        .bind(&existing_ids)
        .execute(&mut **transaction)
        .await?;

        new_rows = rows
            .iter()
            .zip(ids)
            .filter(|(_, id)| !existing_ids.contains(id))
            .map(|(row, _)| row.clone())
            .collect();
    }
    if new_rows.is_empty() {
        return Ok(0);
    }

    let columns = [
        column("enabled", "boolean"),
        column("name", "text"),
        column("source_series_id", "bigint"),
        column("source_category_id", "integer"),
        column("import_batch_no", "varchar"),
        column("user_id", "bigint"),
        column("playlist_id", "bigint"),
        column("sort", "numeric"),
        column("cover", "text"),
        column("plot", "text"),
        column("genre", "text"),
        column("release_date", "varchar"),
        column("cast", "text"),
        column("director", "text"),
        column("rating", "varchar"),
        column("rating_5based", "double precision"),
        column("backdrop_path", "jsonb"),
        column("youtube_trailer", "varchar"),
        column("last_modified", "timestamp"),
        column("category_id", "bigint"),
        column("created_at", "timestamp"),
        column("updated_at", "timestamp"),
    ];
    // Timestamped (insertOrIgnore() alone skips them): the completion finds added series by created_at
    let timestamp = now(timezone);
    let rows: Vec<Vec<Cell>> = new_rows
        .into_iter()
        .map(|mut row| {
            row.push(sql::int(category_row_id));
            row.push(sql::text(timestamp.clone()));
            row.push(sql::text(timestamp.clone()));
            row
        })
        .collect();
    Ok(sql::insert_or_ignore(&mut **transaction, "series", &columns, &rows).await? as usize)
}

/// `stampListedSeries()`
async fn stamp_listed(
    pool: &PgPool,
    options: &Options,
    category_id: &str,
    listed: &[Cell],
    listed_any: bool,
    timezone: &TimeZone,
) -> Result<(), sqlx::Error> {
    let stamp = |condition: &'static str| {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "update \"series\" set \"import_batch_no\" = $1, \"updated_at\" = $2::timestamp where \"series\".\"playlist_id\" = $3 \
             and \"series\".\"playlist_id\" is not null and \"source_category_id\" = $4::integer{condition}"
        )))
        .bind(&options.batch_no)
        .bind(now(timezone))
        .bind(options.playlist_id)
        .bind(category_id)
    };

    if !listed_any {
        // An empty listing is treated as a provider blip: the category keeps its series
        let kept = stamp("").execute(pool).await?.rows_affected();
        if kept > 0 {
            tracing::warn!(
                playlist_id = options.playlist_id,
                category_id,
                kept,
                "category returned no series, keeping its existing series"
            );
        }
        return Ok(());
    }

    for ids in listed.chunks(500) {
        stamp(" and \"source_series_id\" = any($5::text[]::bigint[])")
            .bind(ids)
            .execute(pool)
            .await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn refreshes_provider_covers_like_php() {
        let fresh = json!("https://cdn.example.test/new.jpg");
        assert_eq!(
            refreshed_cover(None, Some(&fresh)).as_deref(),
            Some("https://cdn.example.test/new.jpg")
        );
        assert_eq!(
            refreshed_cover(Some("https://CDN.example.test/old.jpg?x=1"), Some(&fresh)).as_deref(),
            Some("https://cdn.example.test/new.jpg")
        );
        assert_eq!(refreshed_cover(Some("https://other.test/a.jpg"), Some(&fresh)), None);
        assert_eq!(
            refreshed_cover(
                Some("https://image.tmdb.org/t/p/w500/a.jpg"),
                Some(&json!("https://image.tmdb.org/t/p/w500/b.jpg"))
            ),
            None
        );
        assert_eq!(refreshed_cover(Some("x"), Some(&json!("not a url"))), None);
        assert_eq!(refreshed_cover(Some("x"), Some(&json!(5))), None);
    }

    #[test]
    fn casts_floats_like_php() {
        assert_eq!(php_float(&json!("4.5")), 4.5);
        assert_eq!(php_float(&json!("3.2abc")), 3.2);
        assert_eq!(php_float(&json!("abc")), 0.0);
        assert_eq!(php_float(&json!(null)), 0.0);
        assert_eq!(php_float(&json!(" 1e2")), 100.0);
    }
}
