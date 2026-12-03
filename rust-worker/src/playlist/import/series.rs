//! `ProcessM3uImportSeriesChunk`, for every series category of an Xtream import in turn:
//! fetch the category's `get_series` listing, update the series the playlist already has,
//! insert the new ones (adopting series the provider moved between categories), and stamp
//! the listed series with this sync's batch.

use std::collections::HashMap;

use laravel::db::{self, Json, Values, values};
use laravel::model::{create, update};
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::provider::{Provider, RequestFailed, Throttle};
use super::sql;
use crate::epg::cache::url;
use crate::models::{Category, Playlist, Series};
use crate::playlist::sync_reset;
use crate::support::json::Key;
use crate::support::{app_time, json, numbers, strings};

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

impl From<String> for Failed {
    fn from(message: String) -> Self {
        Failed(message)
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
    let timezone = app_time::timezone(options.timezone.as_deref());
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
        if strings::falsy(&json::to_string(&category.category_id))
            || options.base_url.is_empty()
            || options.username.is_empty()
            || options.password.is_empty()
        {
            continue;
        }

        let counts = import_category(options, &provider, category, &timezone).await?;
        inserted += counts.0;
        updated += counts.1;

        // Progress scales to 99 across the categories; the last one finishes at 100
        let last = index == count - 1;
        let progress = if last {
            100
        } else {
            ((index + 1) as f64 / count.max(1) as f64 * 99.0).round() as i64
        };
        // `$playlist->update(['series_progress' => …])`, plus the `processing` flag on the last
        let mut changes = Values::new()
            .set("series_progress", progress as f64)
            .set("updated_at", app_time::now(&timezone));
        if last {
            changes = changes.set("processing->series_processing", false);
        }
        Playlist::query()
            .filter(Playlist::id.eq(options.playlist_id))
            .update_values(changes)
            .await?;
    }

    Ok(Finished::Imported { inserted, updated })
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
        value => Key::from_php_string(&json::to_string(value)),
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
        Some(Value::String(cover)) => strings::trim(cover).to_string(),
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
    options: &Options,
    provider: &Provider,
    category: &SeriesCategory,
    timezone: &TimeZone,
) -> Result<(usize, usize), Failed> {
    let category_id = json::to_string(&category.category_id);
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

    let source_category_id: Option<i32> = sql::integer(&category.category_id, "integer")?;
    let in_category = || {
        let category = match source_category_id {
            Some(id) => Series::source_category_id.eq(id),
            None => Series::source_category_id.is_null(),
        };
        Series::query()
            .filter(Series::playlist_id.eq(options.playlist_id) & Series::playlist_id.is_not_null() & category)
    };

    // source_series_id => (last_modified, cover)
    let mut existing: HashMap<Key, (Option<Timestamp>, Option<String>)> = HashMap::new();
    for series in in_category().get().await? {
        existing.insert(
            series.source_series_id.map_or(Key::Str(String::new()), Key::Int),
            (series.last_modified, series.cover),
        );
    }

    let mut buffer: Vec<Values> = Vec::new();
    let mut buffer_ids: Vec<i64> = Vec::new();
    let mut listed_existing: Vec<i64> = Vec::new();
    let mut listed_any = false;
    let (mut inserted, mut updated) = (0, 0);

    for item in &items {
        let name = strings::trim(&json::to_string(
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
            .filter(|value| !value.is_null() && !strings::falsy(&json::to_string(value)))
            .and_then(|value| Timestamp::from_second(php_int(value)).ok())
            .map(|timestamp| app_time::wall_clock(timestamp, timezone));
        let source_series_id: Option<i64> = sql::integer(&series_id, "bigint")?;

        if let Some((stored_modified, stored_cover)) = existing.get(&php_key(&series_id)) {
            listed_existing.extend(source_series_id);

            // Only a changed last_modified or a refreshed provider cover is written
            let last_modified = last_modified.filter(|modified| Some(*modified) != *stored_modified);
            let cover = refreshed_cover(stored_cover.as_deref(), item.get("cover"));
            if last_modified.is_some() || cover.is_some() {
                let mut changes = Values::new().set("updated_at", app_time::now(timezone));
                if let Some(last_modified) = last_modified {
                    changes = changes.set("last_modified", last_modified);
                }
                if let Some(cover) = cover {
                    changes = changes.set("cover", cover);
                }
                let by_id = match source_series_id {
                    Some(id) => Series::source_series_id.eq(id),
                    None => Series::source_series_id.is_null(),
                };
                in_category().filter(by_id).update_values(changes).await?;
                updated += 1;
            }
            continue;
        }

        // A `Series::insertOrIgnore()` row (`category_id` and timestamps added at flush)
        let text = |names: &[&str]| first_set(item, names).and_then(sql::cell);
        buffer_ids.extend(source_series_id);
        buffer.push(values! {
            enabled: category.auto_enable,
            name: name,
            source_series_id: source_series_id,
            source_category_id: source_category_id,
            import_batch_no: options.batch_no.clone(),
            user_id: options.user_id,
            playlist_id: options.playlist_id,
            sort: sql::decimal(first_set(item, &["num"]).unwrap_or(&Value::Null))?,
            cover: text(&["cover"]),
            plot: text(&["plot"]),
            genre: text(&["genre"]),
            release_date: text(&["releaseDate", "release_date"]),
            cast: text(&["cast"]),
            director: text(&["director"]),
            rating: text(&["rating"]),
            rating_5based: php_float(item.get("rating_5based").unwrap_or(&Value::Null)),
            backdrop_path: Json(first_set(item, &["backdrop_path"]).cloned().unwrap_or_else(|| Value::Array(Vec::new()))),
            youtube_trailer: text(&["youtube_trailer"]),
            last_modified: last_modified,
        });

        if buffer.len() == INSERT_BUFFER {
            inserted += flush(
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
        inserted += flush(options, category, buffer, buffer_ids, timezone).await?;
    }

    stamp_listed(options, source_category_id, &listed_existing, listed_any, timezone).await?;
    Ok((inserted, updated))
}

/// `(int) $value`
fn php_int(value: &Value) -> i64 {
    match value {
        Value::Number(number) => number
            .as_i64()
            .unwrap_or_else(|| number.as_f64().map_or(0, |float| float as i64)),
        Value::Bool(bool) => i64::from(*bool),
        Value::String(string) => numbers::int(string),
        _ => 0,
    }
}

/// `flushInsertBuffer()`: the category, adopted series, then the inserts, in one transaction
/// retried on deadlocks (`DB::transaction($callback, 5)`). A foreign key violation (a
/// concurrent sync deleted the category) skips the buffer, as PHP logs and moves on.
async fn flush(
    options: &Options,
    category: &SeriesCategory,
    rows: Vec<Values>,
    ids: Vec<i64>,
    timezone: &TimeZone,
) -> Result<usize, Failed> {
    let result = db::transaction_with_attempts(5, async |_| {
        insert_buffer(options, category, rows.clone(), &ids, timezone).await
    })
    .await;
    match result {
        Ok(inserted) => Ok(inserted),
        Err(error) if db::is_foreign_key_violation(&error) => {
            tracing::warn!(
                playlist_id = options.playlist_id,
                "Series insert skipped: category deleted by concurrent sync: {error}"
            );
            Ok(0)
        }
        Err(error) => {
            tracing::error!(playlist_id = options.playlist_id, "Series bulk insert failed: {error}");
            Err(error.into())
        }
    }
}

async fn insert_buffer(
    options: &Options,
    category: &SeriesCategory,
    rows: Vec<Values>,
    ids: &[i64],
    timezone: &TimeZone,
) -> laravel::Result<usize> {
    let source_category_id: Option<i32> =
        sql::integer(&category.category_id, "integer").map_err(laravel::Error::msg)?;
    let in_playlist =
        || Series::query().filter(Series::playlist_id.eq(options.playlist_id) & Series::playlist_id.is_not_null());

    // `Category::firstOrCreate(['playlist_id' => …, 'source_category_id' => …], [...])`
    let by_id = match source_category_id {
        Some(id) => Category::source_category_id.eq(id),
        None => Category::source_category_id.is_null(),
    };
    let now = app_time::now(timezone);
    let category_name = sql::cell(&category.category_name);
    let category_row = Category::first_or_create(
        Category::playlist_id.eq(options.playlist_id) & by_id,
        create!(Category {
            playlist_id: Some(options.playlist_id),
            source_category_id: source_category_id,
            name: category_name.clone(),
            name_internal: category_name,
            user_id: Some(options.user_id),
            import_batch_no: Some(options.batch_no.clone()),
            updated_at: Some(now),
            created_at: Some(now),
            ..
        }),
    )
    .await?;
    let category_row_id = category_row.id;

    // adoptExistingSeries(): series the provider moved here keep their row
    let existing_ids: Vec<i64> = in_playlist()
        .filter(Series::source_series_id.is_in(ids.iter().copied()))
        .pluck(Series::source_series_id)
        .await?
        .into_iter()
        .flatten()
        .collect();

    let mut new_rows = rows;
    if !existing_ids.is_empty() {
        update!(in_playlist().filter(
            Series::source_series_id.is_in(existing_ids.iter().copied())
                & Series::import_batch_no.ne(options.batch_no.as_str())
        ) {
            category_id: Some(category_row_id),
            source_category_id: source_category_id,
            import_batch_no: Some(options.batch_no.clone()),
            updated_at: Some(now),
        })
        .await?;

        new_rows = new_rows
            .into_iter()
            .zip(ids)
            .filter(|(_, id)| !existing_ids.contains(id))
            .map(|(row, _)| row)
            .collect();
    }
    if new_rows.is_empty() {
        return Ok(0);
    }

    // Timestamped (insertOrIgnore() alone skips them): the completion finds added series by created_at
    let rows: Vec<Values> = new_rows
        .into_iter()
        .map(|row| {
            row.set("category_id", category_row_id)
                .set("created_at", now)
                .set("updated_at", now)
        })
        .collect();
    Ok(db::table("series").insert_or_ignore(rows).await? as usize)
}

/// `stampListedSeries()`
async fn stamp_listed(
    options: &Options,
    source_category_id: Option<i32>,
    listed: &[i64],
    listed_any: bool,
    timezone: &TimeZone,
) -> laravel::Result<()> {
    let by_category = match source_category_id {
        Some(id) => Series::source_category_id.eq(id),
        None => Series::source_category_id.is_null(),
    };
    let in_category = || {
        Series::query().filter(
            Series::playlist_id.eq(options.playlist_id) & Series::playlist_id.is_not_null() & by_category.clone(),
        )
    };
    let now = app_time::now(timezone);

    if !listed_any {
        // An empty listing is treated as a provider blip: the category keeps its series
        let kept = update!(in_category() {
            import_batch_no: Some(options.batch_no.clone()),
            updated_at: Some(now),
        })
        .await?;
        if kept > 0 {
            tracing::warn!(
                playlist_id = options.playlist_id,
                ?source_category_id,
                kept,
                "category returned no series, keeping its existing series"
            );
        }
        return Ok(());
    }

    for ids in listed.chunks(500) {
        update!(in_category().filter(Series::source_series_id.is_in(ids.iter().copied())) {
            import_batch_no: Some(options.batch_no.clone()),
            updated_at: Some(now),
        })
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
