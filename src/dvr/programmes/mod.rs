//! `EpgCacheService::writeDvrProgrammes()`: refreshes an EPG's `epg_programmes` rows (the DVR
//! scheduler's view of the guide) from its SQLite programme store, for the window from the
//! start of yesterday to the end of 30 days from now in the app timezone.

pub(crate) mod normalize;

use std::path::Path;

use laravel::time::tz::TimeZone;
use laravel::time::{Timestamp, ToSpan};
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;
use serde_json::Value;

use self::normalize::EpisodeNum;

/// One `epg_programmes` row, as `bufferDvrProgramme()` builds it. Times are the app
/// timezone's wall clock (`Y-m-d H:i:s`), which is what the editor stores.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DvrRow {
    pub epg_channel_id: String,
    pub title: String,
    pub subtitle: Option<String>,
    pub description: Option<String>,
    pub category: Option<String>,
    pub start_time: String,
    pub end_time: String,
    pub episode_num: Option<String>,
    pub season: Option<i64>,
    pub episode: Option<i64>,
    pub is_new: bool,
    pub previously_shown: bool,
    pub premiere: bool,
    pub icon: Option<String>,
    pub rating: Option<String>,
}

/// The `Y-m-d` buckets `writeDvrProgrammes()` reads: yesterday through 30 days from now.
pub fn window(now: Timestamp, timezone: &TimeZone) -> (String, String) {
    let today = now.to_zoned_datetime(timezone.clone()).date();
    let format = |date: laravel::time::civil::Date| format!("{:04}-{:02}-{:02}", date.year(), date.month(), date.day());

    (
        format(today.checked_sub(1.day()).unwrap_or(today)),
        format(today.checked_add(30.days()).unwrap_or(today)),
    )
}

/// Streams the store's programmes in the window (`EpgProgrammeStore::readForDvr()` order) to
/// `on_row`: `Some` for each row to insert, `None` for each programme the editor skips.
pub fn read(
    store: &Path,
    (from, to): (&str, &str),
    timezone: &TimeZone,
    mut on_row: impl FnMut(Option<DvrRow>) -> bool,
) -> rusqlite::Result<()> {
    let connection = Connection::open_with_flags(store, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut statement = connection.prepare(
        "SELECT channel_id, start_ts, stop_ts, data FROM programmes WHERE date >= ? AND date <= ? ORDER BY date, channel_id, start_ts",
    )?;
    let mut rows = statement.query([from, to])?;

    while let Some(row) = rows.next()? {
        let channel_id: String = row.get(0)?;
        let start_ts: i64 = row.get(1)?;
        let stop_ts: Option<i64> = row.get(2)?;
        let data: String = row.get(3)?;

        let built = stop_ts.and_then(|stop_ts| build_row(&channel_id, start_ts, stop_ts, &data, timezone));
        if !on_row(built) {
            break;
        }
    }

    Ok(())
}

/// `bufferDvrProgramme()` for one stored programme; `None` when it would be skipped.
fn build_row(channel_id: &str, start_ts: i64, stop_ts: i64, data: &str, timezone: &TimeZone) -> Option<DvrRow> {
    let programme: Value = serde_json::from_str(data).ok()?;
    let text = |key: &str| programme.get(key).and_then(Value::as_str).unwrap_or("");
    let flag = |key: &str| programme.get(key).and_then(Value::as_bool).unwrap_or(false);

    let episode_nums: Vec<EpisodeNum<'_>> = programme
        .get("episode_nums")
        .and_then(Value::as_array)
        .map(|numbers| {
            numbers
                .iter()
                .map(|number| EpisodeNum {
                    system: number.get("system").and_then(Value::as_str),
                    value: number.get("value").and_then(Value::as_str).unwrap_or(""),
                })
                .collect()
        })
        .unwrap_or_default();
    let (mut season, mut episode) = normalize::season_episode(&episode_nums, text("episode_num"));

    let (title, title_is_new) = normalize::normalize_title(text("title"));
    let mut subtitle = nullable(text("subtitle"), Some(500));
    let mut description = nullable(text("desc"), None);
    if (subtitle.is_none() || season.is_none() || episode.is_none())
        && let Some(prefix) = description.as_deref().and_then(normalize::description_prefix)
    {
        season = season.or(Some(prefix.season));
        episode = episode.or(Some(prefix.episode));
        if subtitle.is_none() {
            subtitle = prefix.subtitle.map(|value| truncate(&value, 500));
        }
        description = prefix.description;
    }

    Some(DvrRow {
        epg_channel_id: truncate(channel_id, 500),
        title: truncate(&title, 500),
        subtitle,
        description,
        category: nullable(text("category"), Some(255)),
        start_time: wall_clock(start_ts, timezone)?,
        end_time: wall_clock(stop_ts, timezone)?,
        episode_num: nullable(text("episode_num"), Some(255)),
        season,
        episode,
        is_new: flag("new") || title_is_new,
        previously_shown: flag("previously_shown"),
        premiere: flag("premiere"),
        icon: nullable(text("icon"), Some(500)),
        rating: nullable(text("rating"), Some(50)),
    })
}

/// `nullableString()`: null for an empty string, else truncated to the column's length.
fn nullable(value: &str, max_length: Option<usize>) -> Option<String> {
    if value.is_empty() {
        return None;
    }
    Some(match max_length {
        Some(length) => truncate(value, length),
        None => value.to_string(),
    })
}

/// `mb_substr($value, 0, $length)`
fn truncate(value: &str, length: usize) -> String {
    value.chars().take(length).collect()
}

/// `Carbon::parse($iso)->tz($appTimezone)->toDateTimeString()`
fn wall_clock(unix: i64, timezone: &TimeZone) -> Option<String> {
    let local = Timestamp::from_second(unix)
        .ok()?
        .to_zoned_datetime(timezone.clone())
        .datetime();
    Some(format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        local.year(),
        local.month(),
        local.day(),
        local.hour(),
        local.minute(),
        local.second()
    ))
}
