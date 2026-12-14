//! `FetchTmdbIds`: match VOD channels and series to TMDB, store their ids and TMDB details, and
//! enrich a matched series' seasons and episodes. A run covers a playlist's VOD channels or
//! series (the sync pipeline's VOD/Series TMDB phases), or the VOD channels and series the
//! editor resolved a lookup's scope to. The editor sends the job's settings; afterwards it
//! notifies, reclassifies genre groups and completes the phase or runs what follows.

use laravel::model::create;
use laravel::stream::TryStreamExt;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::media::tmdb::client::Config;
use crate::media::tmdb::matching::{Tmdb, empty, extract_year_from_title, int_cast, php_trim};
use crate::models::{Category, Channel, DvrRecording, Episode, Group, Season, Series};
use crate::support::{app_time, json, numbers, pcre::Pattern, strings};

/// `EPISODE_RECHECK_DAYS`
const EPISODE_RECHECK_DAYS: i64 = 7;

/// `FetchTmdbIds`' properties for one run, with the settings `handle()` reads.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Options {
    /// `vod` (vodPlaylistId) or `series` (seriesPlaylistId), for a playlist run.
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub playlist_id: i64,
    /// The VOD channels of a resolved scope (`buildVodQuery()`), in place of a playlist.
    #[serde(default)]
    pub channel_ids: Option<Vec<i64>>,
    /// The series of a resolved scope (`buildSeriesQuery()`), looked up after the channels.
    #[serde(default)]
    pub series_ids: Option<Vec<i64>>,
    #[serde(default)]
    pub user_id: Option<i64>,
    #[serde(default = "default_scope")]
    pub lookup_scope: String,
    #[serde(default)]
    pub overwrite_existing: bool,
    #[serde(default)]
    pub backfill_enrichment: bool,
    /// `tmdb_auto_create_groups`
    #[serde(default)]
    pub auto_create_groups: bool,
    /// `cleanTitleForSearch()`'s name filters: the VOD and the series STRM settings'.
    #[serde(default)]
    pub vod_name_filter_enabled: bool,
    #[serde(default)]
    pub vod_name_filter_patterns: Vec<Value>,
    #[serde(default)]
    pub series_name_filter_enabled: bool,
    #[serde(default)]
    pub series_name_filter_patterns: Vec<Value>,
    pub tmdb: Config,
    #[serde(default = "default_threshold")]
    pub confidence_threshold: i64,
}

fn default_scope() -> String {
    "enabled".into()
}

fn default_threshold() -> i64 {
    70
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Counts {
    pub found: u64,
    pub not_found: u64,
    pub skipped: u64,
    pub errors: u64,
}

type Failure = String;

fn fail(error: impl std::fmt::Display) -> Failure {
    error.to_string()
}

/// A JSON-cast column as PHP holds it after `json_decode($value, true)`: an array (a list's
/// keys are its indexes), or empty.
pub(super) fn bag(value: &Option<Value>) -> Map<String, Value> {
    match value.clone().map(json::decoded_as_array) {
        Some(Value::Object(map)) => map,
        Some(Value::Array(items)) => items
            .into_iter()
            .enumerate()
            .map(|(index, item)| (index.to_string(), item))
            .collect(),
        _ => Map::new(),
    }
}

/// `$bag[$key] ?? null`
pub(super) fn at<'a>(bag: &'a Map<String, Value>, key: &str) -> Option<&'a Value> {
    bag.get(key).filter(|value| !value.is_null())
}

/// `DvrLibraryFallback`
pub mod fallback {
    use super::*;

    const KEY: &str = "dvr_fallback";

    /// `mark()`: the fields holding a value (in `values`, else the bag) listed as stand-ins,
    /// replacing any earlier list (which moves to the end).
    pub fn mark(mut bag: Map<String, Value>, fields: &[&str], values: &Map<String, Value>) -> Map<String, Value> {
        let marked: Vec<Value> = fields
            .iter()
            .filter(|field| {
                let value = values
                    .get(**field)
                    .filter(|value| !value.is_null())
                    .or_else(|| bag.get(**field));
                value.is_some_and(json::filled)
            })
            .map(|field| Value::String((*field).to_string()))
            .collect();
        bag.shift_remove(KEY);
        if !marked.is_empty() {
            bag.insert(KEY.into(), Value::Array(marked));
        }
        bag
    }

    pub fn is_fallback(bag: &Map<String, Value>, field: &str) -> bool {
        match bag.get(KEY) {
            Some(Value::Array(fields)) => fields.iter().any(|value| value.as_str() == Some(field)),
            Some(Value::Object(fields)) => fields.values().any(|value| value.as_str() == Some(field)),
            _ => false,
        }
    }

    /// `replaceable($bag, $field)`
    pub fn replaceable(bag: &Map<String, Value>, field: &str) -> bool {
        json::blank(bag.get(field)) || is_fallback(bag, field)
    }

    /// `replaceable($bag, $field, $value)`
    pub fn replaceable_value(bag: &Map<String, Value>, field: &str, value: Option<&Value>) -> bool {
        json::blank(value) || is_fallback(bag, field)
    }

    /// `release()`: drop fields from the marker list, removing it when empty (it moves to the end).
    pub fn release(mut bag: Map<String, Value>, fields: &[&str]) -> Map<String, Value> {
        let Some(marked) = bag.get(KEY).cloned() else {
            return bag;
        };
        let remaining: Vec<Value> = match marked {
            Value::Array(items) => items,
            Value::Object(map) => map.into_iter().map(|(_, value)| value).collect(),
            other => vec![other],
        }
        .into_iter()
        .filter(|value| !fields.contains(&json::to_string(value).as_str()))
        .collect();
        bag.shift_remove(KEY);
        if !remaining.is_empty() {
            bag.insert(KEY.into(), Value::Array(remaining));
        }
        bag
    }
}

/// `Group::firstOrCreate(['playlist_id', 'name'], ['name_internal', 'user_id', 'type' => 'vod'])`:
/// the group's id.
pub(super) async fn vod_group(
    playlist_id: Option<i64>,
    user_id: Option<i64>,
    name: &str,
    now: Timestamp,
) -> laravel::Result<i64> {
    let mut lookup = Group::name.eq(name) & Group::deleted_at.is_null();
    lookup = match playlist_id {
        Some(playlist_id) => Group::playlist_id.eq(playlist_id) & lookup,
        None => Group::playlist_id.is_null() & lookup,
    };
    let group = Group::first_or_create(
        lookup,
        create!(Group {
            playlist_id,
            name: name,
            name_internal: name,
            user_id,
            kind: "vod",
            created_at: now,
            updated_at: now,
            ..
        }),
    )
    .await?;
    Ok(group.id)
}

/// `Category::firstOrCreate(['playlist_id', 'name'], ['name_internal', 'user_id'])`: the
/// category's id.
pub(super) async fn category(
    playlist_id: Option<i64>,
    user_id: Option<i64>,
    name: &str,
    now: Timestamp,
) -> laravel::Result<i64> {
    let lookup = match playlist_id {
        Some(playlist_id) => Category::playlist_id.eq(playlist_id) & Category::name.eq(name),
        None => Category::playlist_id.is_null() & Category::name.eq(name),
    };
    let category = Category::first_or_create(
        lookup,
        create!(Category {
            playlist_id,
            name: name,
            name_internal: name,
            user_id,
            created_at: now,
            updated_at: now,
            ..
        }),
    )
    .await?;
    Ok(category.id)
}

/// `in_array($needle, $haystack)` (loose)
fn in_array(needle: &Value, haystack: &[Value]) -> bool {
    haystack.iter().any(|item| json::loose_eq(needle, item))
}

/// A TMDB genre list: `explode(',')` of a string, or the array's values.
fn genre_list(genres: &Value) -> Vec<Value> {
    match genres {
        Value::String(text) => text.split(',').map(|genre| json!(php_trim(genre))).collect(),
        Value::Array(items) => items.clone(),
        Value::Object(map) => map.values().cloned().collect(),
        other => vec![other.clone()],
    }
}

/// The primary genre: `explode(', ', $genres)[0]` or `$genres[0]`.
pub(super) fn primary_genre(genres: &Value) -> Option<String> {
    match genres {
        Value::String(text) => Some(text.split(", ").next().unwrap_or("").to_string()),
        Value::Array(items) => items.first().map(json::to_string),
        _ => None,
    }
    .filter(|genre| !strings::falsy(genre))
}

/// `implode(', ', $value)` for an array, else the value.
pub(super) fn joined(value: &Value) -> Value {
    match value {
        Value::Array(items) => json!(items.iter().map(json::to_string).collect::<Vec<_>>().join(", ")),
        Value::Object(map) => json!(map.values().map(json::to_string).collect::<Vec<_>>().join(", ")),
        other => other.clone(),
    }
}

/// `gmdate('H:i:s', $seconds)`
pub(super) fn gmdate_time(seconds: i64) -> String {
    let seconds = seconds.rem_euclid(86_400);
    format!("{:02}:{:02}:{:02}", seconds / 3600, seconds % 3600 / 60, seconds % 60)
}

/// The column text of an id the editor writes into a varchar column.
pub(super) fn text(value: &Value) -> String {
    json::to_string(value)
}

/// Whether two JSON values differ as Eloquent compares JSON casts (key order included).
fn json_differs(current: &Option<Value>, new: &Value) -> bool {
    current
        .as_ref()
        .map(|current| json::decoded_as_array(current.clone()).to_string())
        != Some(new.to_string())
}

static LEADING_NUMBER: std::sync::LazyLock<Pattern> =
    std::sync::LazyLock::new(|| Pattern::compile("/^\\s*\\d+[\\.\\)]\\s+/").expect("valid pattern"));

pub struct Lookup<'a> {
    options: &'a Options,
    tmdb: Tmdb,
    timezone: &'a TimeZone,
    pub counts: Counts,
}

impl<'a> Lookup<'a> {
    pub fn new(options: &'a Options, timezone: &'a TimeZone) -> Self {
        Self {
            options,
            tmdb: Tmdb::new(options.tmdb.clone(), options.confidence_threshold),
            timezone,
            counts: Counts::default(),
        }
    }

    fn now(&self) -> Timestamp {
        app_time::now(self.timezone)
    }

    /// `cleanTitleForSearch()`
    fn clean_title(&self, title: Option<&str>, is_series: bool) -> String {
        let mut title = title.unwrap_or("").to_string();
        let (enabled, patterns) = if is_series {
            (
                self.options.series_name_filter_enabled,
                &self.options.series_name_filter_patterns,
            )
        } else {
            (
                self.options.vod_name_filter_enabled,
                &self.options.vod_name_filter_patterns,
            )
        };
        if enabled && !patterns.is_empty() {
            for pattern in patterns {
                let pattern = json::to_string(pattern);
                if !pattern.is_empty() {
                    title = title.replace(&pattern, "");
                }
            }
        }
        let title = LEADING_NUMBER.replace_all(&title, "").unwrap_or(title);
        php_trim(&title).to_string()
    }

    /// `processVodChannels()` / `processSeries()` over the playlist, 100 at a time by id.
    pub async fn run(&mut self) -> Result<(), Failure> {
        let options = self.options;
        if options.channel_ids.is_some() || options.series_ids.is_some() {
            return self.run_ids().await;
        }
        if options.kind == "series" {
            let mut query = Series::query().filter(Series::playlist_id.eq(options.playlist_id));
            if let Some(user_id) = options.user_id {
                query = query.filter(Series::user_id.eq(user_id));
            }
            query = match options.lookup_scope.as_str() {
                "new" => query.filter(Series::new.eq(true)),
                "both" => query.filter(Series::enabled.eq(true) | Series::new.eq(true)),
                _ => query.filter(Series::enabled.eq(true)),
            };
            let mut pages = query.chunk_by_id(100);
            while let Some(page) = pages.try_next().await.map_err(fail)? {
                for series in page {
                    if let Err(error) = self.series(series.clone()).await {
                        self.counts.errors += 1;
                        tracing::error!(series_id = series.id, "FetchTmdbIds: Error processing series: {error}");
                    }
                }
            }
        } else {
            let mut query = Channel::query().filter(
                Channel::is_vod.eq(true)
                    & Channel::playlist_id.eq(options.playlist_id)
                    & Channel::is_aio_failover_clone.eq(false),
            );
            if let Some(user_id) = options.user_id {
                query = query.filter(Channel::user_id.eq(user_id));
            }
            query = match options.lookup_scope.as_str() {
                "new" => query.filter(Channel::new.eq(true)),
                "both" => query.filter(Channel::enabled.eq(true) | Channel::new.eq(true)),
                _ => query.filter(Channel::enabled.eq(true)),
            };
            let mut pages = query.chunk_by_id(100);
            while let Some(page) = pages.try_next().await.map_err(fail)? {
                for channel in page {
                    if let Err(error) = self.vod_channel(channel.clone()).await {
                        self.counts.errors += 1;
                        tracing::error!(
                            channel_id = channel.id,
                            "FetchTmdbIds: Error processing VOD channel: {error}"
                        );
                    }
                }
            }
        }
        Ok(())
    }

    /// A resolved scope: its VOD channels, then its series, 100 at a time in id order.
    async fn run_ids(&mut self) -> Result<(), Failure> {
        let options = self.options;
        let mut channel_ids = options.channel_ids.clone().unwrap_or_default();
        channel_ids.sort_unstable();
        channel_ids.dedup();
        for chunk in channel_ids.chunks(100) {
            let page = Channel::query()
                .filter(Channel::id.is_in(chunk.iter().copied()) & Channel::is_aio_failover_clone.eq(false))
                .order_by(Channel::id.asc())
                .get()
                .await
                .map_err(fail)?;
            for channel in page {
                if let Err(error) = self.vod_channel(channel.clone()).await {
                    self.counts.errors += 1;
                    tracing::error!(
                        channel_id = channel.id,
                        "FetchTmdbIds: Error processing VOD channel: {error}"
                    );
                }
            }
        }
        let mut series_ids = options.series_ids.clone().unwrap_or_default();
        series_ids.sort_unstable();
        series_ids.dedup();
        for chunk in series_ids.chunks(100) {
            let page = Series::query()
                .filter(Series::id.is_in(chunk.iter().copied()))
                .order_by(Series::id.asc())
                .get()
                .await
                .map_err(fail)?;
            for series in page {
                if let Err(error) = self.series(series.clone()).await {
                    self.counts.errors += 1;
                    tracing::error!(series_id = series.id, "FetchTmdbIds: Error processing series: {error}");
                }
            }
        }
        Ok(())
    }

    /// `Group::firstOrCreate(['playlist_id', 'name'], ['name_internal', 'user_id', 'type' => 'vod'])`
    async fn vod_group(&self, playlist_id: Option<i64>, user_id: Option<i64>, name: &str) -> Result<i64, Failure> {
        vod_group(playlist_id, user_id, name, self.now()).await.map_err(fail)
    }

    /// `Category::firstOrCreate(['playlist_id', 'name'], ['name_internal', 'user_id'])`
    async fn category(&self, playlist_id: Option<i64>, user_id: Option<i64>, name: &str) -> Result<i64, Failure> {
        category(playlist_id, user_id, name, self.now()).await.map_err(fail)
    }

    /// `processVodChannel()`
    async fn vod_channel(&mut self, mut channel: Channel) -> Result<(), Failure> {
        let overwrite = self.options.overwrite_existing;
        let mut info = bag(&channel.info);
        let movie_data = bag(&channel.movie_data);

        let mut has_metadata = (!empty(info.get("plot")) && !fallback::replaceable(&info, "cover_big"))
            || info.contains_key("related_tmdb");
        if has_metadata && (self.options.backfill_enrichment || !empty(info.get("media_server_id"))) {
            has_metadata = info.contains_key("related_tmdb");
        }
        if has_metadata && self.options.backfill_enrichment {
            has_metadata = info.contains_key("tmdb_certification") && info.contains_key("studios");
        }

        // getTmdbId(): the first id that's set, cast to an integer
        let column_tmdb = channel.tmdb_id.clone().map(Value::String);
        let tmdb_id = [
            column_tmdb.as_ref(),
            at(&info, "tmdb_id"),
            at(&info, "tmdb"),
            at(&movie_data, "tmdb_id"),
            at(&movie_data, "tmdb"),
        ]
        .into_iter()
        .flatten()
        .next()
        .map(int_cast);
        let has_tmdb = tmdb_id.is_some_and(|id| id != 0);

        if has_tmdb && has_metadata && !overwrite {
            let tmdb_id = tmdb_id.unwrap_or(0);
            if empty(column_tmdb.as_ref()) {
                channel
                    .update()
                    .tmdb_id(Some(tmdb_id.to_string()))
                    .updated_at(Some(self.now()))
                    .await
                    .map_err(fail)?;
            }
            let current_genre = at(&info, "genre")
                .cloned()
                .or_else(|| channel.group.clone().map(Value::String))
                .unwrap_or_else(|| json!(""));
            let genre_text = text(&current_genre);
            if !empty(Some(&current_genre))
                && !genre_text.contains(',')
                && genre_text.len() <= 20
                && info.get("tmdb_genre_checked") != Some(&current_genre)
            {
                let media_type = at(&info, "tmdb_media_type").map(text);
                let details = self
                    .tmdb
                    .movie_details_with_tv_fallback(tmdb_id, media_type.as_deref())
                    .await;
                let mut genre_updated = false;
                if details.is_some() {
                    info.insert("tmdb_genre_checked".into(), current_genre.clone());
                }
                if let Some(details) = &details
                    && let Some(genres) = details.get("genres").filter(|genres| !empty(Some(genres)))
                {
                    let tmdb_genres = genre_list(genres);
                    if !in_array(&json!(php_trim(&genre_text)), &tmdb_genres) {
                        info.insert("genre".into(), genres.clone());
                        info.insert("tmdb_genre_checked".into(), genres.clone());
                        let group = match tmdb_genres.first().map(text).filter(|genre| !strings::falsy(genre)) {
                            Some(primary) if self.options.auto_create_groups => Some((
                                self.vod_group(channel.playlist_id, channel.user_id, &primary).await?,
                                primary,
                            )),
                            _ => None,
                        };
                        let mut update = channel.update().info(Some(Value::Object(info.clone())));
                        if let Some((group_id, primary)) = group {
                            update = update
                                .group(Some(primary.clone()))
                                .group_internal(Some(primary))
                                .group_id(Some(group_id));
                        }
                        update.updated_at(Some(self.now())).await.map_err(fail)?;
                        genre_updated = true;
                    }
                }
                if details.is_some() && !genre_updated && json_differs(&channel.info, &Value::Object(info.clone())) {
                    channel
                        .update()
                        .info(Some(Value::Object(info.clone())))
                        .updated_at(Some(self.now()))
                        .await
                        .map_err(fail)?;
                }
            }
            self.counts.skipped += 1;
            return Ok(());
        }

        if !has_tmdb && !empty(info.get("tmdb_search_failed")) && !overwrite {
            self.counts.skipped += 1;
            return Ok(());
        }

        let recording_title = match channel.dvr_recording_id {
            Some(id) if id != 0 => DvrRecording::find(id)
                .await
                .map_err(fail)?
                .and_then(|recording| recording.title),
            _ => None,
        };
        let raw_title = channel
            .title_custom
            .clone()
            .or(recording_title)
            .or(channel.title.clone())
            .or(channel.name.clone());
        let title = self.clean_title(raw_title.as_deref(), false);
        // `$channel->year ?? $channel->info['year'] ?? extractYearFromTitle()`, as the ?int parameter takes it
        let year = match (&channel.year, at(&info, "year")) {
            (Some(year), _) => Some(numbers::int(year)),
            (None, Some(year)) => match year {
                Value::Number(number) => Some(number.as_i64().unwrap_or_else(|| number.as_f64().unwrap_or(0.0) as i64)),
                Value::String(year) if numbers::numeric(year).is_some() => Some(numbers::int(year)),
                Value::Bool(bool) => Some(i64::from(*bool)),
                _ => return Err("year is not an integer".into()),
            },
            (None, None) => extract_year_from_title(&title),
        };
        if strings::falsy(&title) && title.is_empty() {
            self.counts.skipped += 1;
            return Ok(());
        }

        let existing_imdb = channel
            .imdb_id
            .clone()
            .map(Value::String)
            .or_else(|| at(&info, "imdb_id").cloned())
            .unwrap_or(Value::Null);
        let result = if has_tmdb && !overwrite {
            Some(json!({"tmdb_id": tmdb_id.unwrap_or(0), "imdb_id": existing_imdb}))
        } else {
            let language = self.tmdb.language().to_string();
            let found = self.tmdb.search_movie(&title, year, true, false, &language).await;
            if found.is_none() && has_tmdb {
                Some(json!({"tmdb_id": tmdb_id.unwrap_or(0), "imdb_id": existing_imdb}))
            } else {
                found
            }
        };

        let Some(result) = result.filter(|result| result.get("tmdb_id").is_some_and(|id| !id.is_null())) else {
            info.insert("tmdb_search_failed".into(), json!(true));
            channel
                .update()
                .info(Some(Value::Object(info)))
                .last_metadata_fetch(Some(self.now()))
                .updated_at(Some(self.now()))
                .await
                .map_err(fail)?;
            self.counts.not_found += 1;
            return Ok(());
        };

        let result_tmdb = result["tmdb_id"].clone();
        let mut new_tmdb_id = text(&result_tmdb);
        let mut new_imdb_id = result.get("imdb_id").filter(|id| !empty(Some(id))).map(text);
        let mut info = bag(&channel.info);
        info.insert("tmdb_id".into(), result_tmdb.clone());
        if let Some(imdb) = &new_imdb_id {
            info.insert("imdb_id".into(), result["imdb_id"].clone());
            let _ = imdb;
        }
        let mut group_change: Option<(String, i64)> = None;
        let mut new_year: Option<String> = None;

        let media_type = at(&info, "tmdb_media_type").map(text);
        if let Some(details) = self
            .tmdb
            .movie_details_with_tv_fallback(int_cast(&result_tmdb), media_type.as_deref())
            .await
        {
            let detail = |name: &str| details.get(name).filter(|value| !value.is_null()).cloned();
            info.insert(
                "tmdb_media_type".into(),
                detail("media_type").unwrap_or_else(|| json!("movie")),
            );
            if let Some(imdb) = detail("imdb_id").filter(|id| !empty(Some(id)))
                && new_imdb_id.is_none()
            {
                new_imdb_id = Some(text(&imdb));
                info.insert("imdb_id".into(), imdb);
            }
            if let Some(poster) = detail("poster_url").filter(|url| !empty(Some(url)))
                && fallback::replaceable(&info, "cover_big")
            {
                info.insert("cover_big".into(), poster.clone());
                info = fallback::release(info, &["cover_big"]);
                if fallback::is_fallback(&info, "movie_image") {
                    info.insert("movie_image".into(), poster);
                    info = fallback::release(info, &["movie_image"]);
                }
            }
            if let Some(overview) = detail("overview").filter(|value| !empty(Some(value)))
                && fallback::replaceable(&info, "plot")
            {
                info.insert("plot".into(), overview);
                info = fallback::release(info, &["plot"]);
            }
            if let Some(genres) = detail("genres").filter(|value| !empty(Some(value)))
                && (fallback::replaceable(&info, "genre")
                    || at(&info, "genre").map(text).unwrap_or_default() == "Uncategorized")
            {
                info.insert("genre".into(), genres.clone());
                info = fallback::release(info, &["genre"]);
                if self.options.auto_create_groups
                    && let Some(primary) = primary_genre(&genres)
                    && (channel.group.as_deref().is_none_or(strings::falsy)
                        || channel.group.as_deref() == Some("Uncategorized")
                        || channel.group_internal.as_deref() == Some("Uncategorized"))
                {
                    let group_id = self.vod_group(channel.playlist_id, channel.user_id, &primary).await?;
                    group_change = Some((primary, group_id));
                }
            }
            if let Some(date) = detail("release_date").filter(|value| !empty(Some(value))) {
                if empty(info.get("release_date")) {
                    info.insert("release_date".into(), date.clone());
                }
                if channel.year.as_deref().is_none_or(|year| numbers::int(year) == 0) {
                    let date = text(&date);
                    new_year = Some(String::from_utf8_lossy(&date.as_bytes()[..date.len().min(4)]).into_owned());
                }
            }
            if let Some(vote) = detail("vote_average").filter(|value| !empty(Some(value)))
                && (empty(info.get("rating")) || overwrite)
            {
                info.insert("rating".into(), vote);
            }
            if let Some(count) = detail("vote_count") {
                info.insert("vote_count".into(), count);
            }
            if let Some(backdrop) = detail("backdrop_url").filter(|value| !empty(Some(value))) {
                info.insert("backdrop_path".into(), json!([backdrop]));
                info = fallback::release(info, &["backdrop_path"]);
            }
            if let Some(logo) = detail("logo_url").filter(|value| !empty(Some(value)))
                && (fallback::replaceable(&info, "clearlogo") || overwrite)
            {
                info.insert("clearlogo".into(), logo);
                info = fallback::release(info, &["clearlogo"]);
            }
            if let Some(cast) = detail("cast").filter(|value| !empty(Some(value))) {
                info.insert("cast".into(), joined(&cast));
            }
            if let Some(cast_list) = detail("cast_list").filter(|value| !empty(Some(value))) {
                info.insert("cast_list".into(), cast_list);
            }
            info.insert(
                "related_tmdb".into(),
                detail("recommendations").unwrap_or_else(|| json!([])),
            );
            if let Some(director) = detail("director").filter(|value| !empty(Some(value))) {
                info.insert("director".into(), joined(&director));
            }
            if let Some(trailer) = detail("youtube_trailer").filter(|value| !empty(Some(value))) {
                info.insert("youtube_trailer".into(), trailer);
            }
            if let Some(certification) = detail("certification").filter(|value| !empty(Some(value)))
                && (empty(info.get("mpaa_rating")) || overwrite)
            {
                info.insert("mpaa_rating".into(), certification);
            }
            info.insert(
                "tmdb_certification".into(),
                detail("certification").unwrap_or(Value::Null),
            );
            let studios = detail("studios")
                .filter(|value| !empty(Some(value)))
                .or_else(|| at(&info, "studios").cloned())
                .unwrap_or_else(|| json!([]));
            info.insert("studios".into(), studios);
            if let Some(runtime) = detail("runtime").filter(|value| !empty(Some(value)))
                && (empty(info.get("duration_secs")) || info.get("duration_secs") == Some(&json!(0)))
            {
                let minutes = int_cast(&runtime);
                let seconds = minutes * 60;
                info.insert("duration_secs".into(), json!(seconds));
                info.insert("duration".into(), json!(gmdate_time(seconds)));
                info.insert("episode_run_time".into(), json!(minutes));
            }
        }

        let mut new_logo: Option<String> = None;
        if let Some(cover) = at(&info, "cover_big").filter(|value| !empty(Some(value))).cloned()
            && !fallback::is_fallback(&info, "cover_big")
            && fallback::replaceable_value(&info, "logo", channel.logo.clone().map(Value::String).as_ref())
        {
            new_logo = Some(text(&cover));
            info = fallback::release(info, &["logo"]);
        }
        let new_logo_internal = at(&info, "cover_big")
            .filter(|value| !empty(Some(value)))
            .filter(|_| channel.logo_internal.as_deref().is_none_or(strings::falsy))
            .map(text);

        let now = self.now();
        new_tmdb_id = new_tmdb_id.clone();
        let mut update = channel
            .update()
            .tmdb_id(Some(new_tmdb_id))
            .info(Some(Value::Object(info)))
            .last_metadata_fetch(Some(now));
        if let Some(imdb) = new_imdb_id {
            update = update.imdb_id(Some(imdb));
        }
        if let Some((name, group_id)) = group_change {
            update = update
                .group(Some(name.clone()))
                .group_internal(Some(name))
                .group_id(Some(group_id));
        }
        if let Some(year) = new_year {
            update = update.year(Some(year));
        }
        if let Some(logo) = new_logo {
            update = update.logo(Some(logo));
        }
        if let Some(logo) = new_logo_internal {
            update = update.logo_internal(Some(logo));
        }
        update.updated_at(Some(now)).await.map_err(fail)?;
        self.counts.found += 1;
        Ok(())
    }

    /// `processSingleSeries()`
    async fn series(&mut self, mut series: Series) -> Result<(), Failure> {
        let overwrite = self.options.overwrite_existing;
        let mut metadata = bag(&series.metadata);
        let (existing_tmdb, existing_tvdb, existing_imdb) = movie_db_ids(&series, &metadata);
        let tmdb_set = existing_tmdb.is_some_and(|id| id != 0);
        let tvdb_set = !empty(existing_tvdb.as_ref());

        let cover = series.cover.clone().map(Value::String);
        let mut has_metadata = (series.plot.as_deref().is_some_and(|plot| !strings::falsy(plot))
            && !fallback::replaceable_value(&metadata, "cover", cover.as_ref()))
            || metadata.contains_key("related_tmdb");
        if has_metadata && (self.options.backfill_enrichment || !empty(metadata.get("media_server_id"))) {
            has_metadata = metadata.contains_key("related_tmdb");
        }
        if has_metadata && self.options.backfill_enrichment {
            has_metadata = metadata.contains_key("content_rating") && metadata.contains_key("networks");
        }

        if (tvdb_set || tmdb_set) && has_metadata && !overwrite {
            let tmdb_id = existing_tmdb.unwrap_or(0);
            if tmdb_set && self.episodes_need_enrichment(&series, &metadata).await? {
                self.series_episodes(&mut series, tmdb_id).await?;
            }
            let genre = series.genre.clone().unwrap_or_default();
            let metadata = bag(&series.metadata);
            if tmdb_set
                && !strings::falsy(&genre)
                && !genre.contains(',')
                && genre.len() <= 20
                && metadata.get("tmdb_genre_checked") != Some(&json!(genre))
            {
                let details = self.tmdb.tv_details(tmdb_id).await;
                let mut genre_metadata = metadata.clone();
                if details.is_some() {
                    genre_metadata.insert("tmdb_genre_checked".into(), json!(genre));
                }
                let mut write_genre_metadata = details.is_some();
                if let Some(details) = &details
                    && let Some(genres) = details.get("genres").filter(|genres| !empty(Some(genres)))
                {
                    let tmdb_genres = genre_list(genres);
                    if !in_array(&json!(php_trim(&genre)), &tmdb_genres) {
                        genre_metadata.insert("tmdb_genre_checked".into(), genres.clone());
                        let category = match tmdb_genres.first().map(text).filter(|genre| !strings::falsy(genre)) {
                            Some(primary) if self.options.auto_create_groups => {
                                Some(self.category(series.playlist_id, series.user_id, &primary).await?)
                            }
                            _ => None,
                        };
                        let mut update = series
                            .update()
                            .genre(Some(text(genres)))
                            .metadata(Some(Value::Object(genre_metadata.clone())));
                        if let Some(category_id) = category {
                            update = update
                                .category_id(Some(category_id))
                                .source_category_id(Some(category_id as i32));
                        }
                        update.updated_at(Some(self.now())).await.map_err(fail)?;
                        write_genre_metadata = false;
                    }
                }
                if write_genre_metadata && json_differs(&series.metadata, &Value::Object(genre_metadata.clone())) {
                    series
                        .update()
                        .metadata(Some(Value::Object(genre_metadata)))
                        .updated_at(Some(self.now()))
                        .await
                        .map_err(fail)?;
                }
            }
            self.counts.skipped += 1;
            return Ok(());
        }

        let name = self.clean_title(series.name.as_deref(), true);
        let mut year = series
            .release_date
            .as_deref()
            .filter(|date| !strings::falsy(date))
            .map(|date| numbers::int(&String::from_utf8_lossy(&date.as_bytes()[..date.len().min(4)])))
            .filter(|year| *year != 0);
        if year.is_none() {
            year = extract_year_from_title(&name);
        }
        if name.is_empty() {
            self.counts.skipped += 1;
            return Ok(());
        }
        if !tmdb_set && !empty(metadata.get("tmdb_search_failed")) && !overwrite {
            self.counts.skipped += 1;
            return Ok(());
        }

        let result = if tmdb_set {
            Some(json!({
                "tmdb_id": existing_tmdb.unwrap_or(0),
                "tvdb_id": existing_tvdb.clone().unwrap_or(Value::Null),
                "imdb_id": series.imdb_id.clone().map(Value::String).unwrap_or(Value::Null),
            }))
        } else {
            self.tmdb.search_tv_series(&name, year).await
        };
        let _ = existing_imdb;

        let Some(result) = result.filter(|result| result.get("tmdb_id").is_some_and(|id| !id.is_null())) else {
            metadata.insert("tmdb_search_failed".into(), json!(true));
            series
                .update()
                .metadata(Some(Value::Object(metadata)))
                .last_metadata_fetch(Some(self.now()))
                .updated_at(Some(self.now()))
                .await
                .map_err(fail)?;
            self.counts.not_found += 1;
            return Ok(());
        };

        let result_tmdb = result["tmdb_id"].clone();
        let mut new_tvdb = result.get("tvdb_id").filter(|id| !empty(Some(id))).cloned();
        let mut new_imdb = result.get("imdb_id").filter(|id| !empty(Some(id))).cloned();
        let mut metadata = bag(&series.metadata);
        metadata.insert("tmdb_id".into(), result_tmdb.clone());
        if let Some(tvdb) = &new_tvdb {
            metadata.insert("tvdb_id".into(), tvdb.clone());
        }
        if let Some(imdb) = &new_imdb {
            metadata.insert("imdb_id".into(), imdb.clone());
        }

        let now = self.now();
        let snapshot = series.clone();
        let mut update = series
            .update()
            .tmdb_id(Some(text(&result_tmdb)))
            .last_metadata_fetch(Some(now));
        if let Some(details) = self.tmdb.tv_details(int_cast(&result_tmdb)).await {
            let detail = |name: &str| details.get(name).filter(|value| !value.is_null()).cloned();
            if let Some(tvdb) = detail("tvdb_id").filter(|id| !empty(Some(id)))
                && new_tvdb.is_none()
            {
                metadata.insert("tvdb_id".into(), tvdb.clone());
                new_tvdb = Some(tvdb);
            }
            if let Some(imdb) = detail("imdb_id").filter(|id| !empty(Some(id)))
                && new_imdb.is_none()
            {
                metadata.insert("imdb_id".into(), imdb.clone());
                new_imdb = Some(imdb);
            }
            let cover = snapshot.cover.clone().map(Value::String);
            if let Some(poster) = detail("poster_url").filter(|value| !empty(Some(value)))
                && fallback::replaceable_value(&metadata, "cover", cover.as_ref())
            {
                update = update.cover(Some(text(&poster)));
                metadata = fallback::release(metadata, &["cover"]);
            }
            if let Some(overview) = detail("overview").filter(|value| !empty(Some(value)))
                && snapshot.plot.as_deref().is_none_or(strings::falsy)
            {
                update = update.plot(Some(text(&overview)));
            }
            if let Some(genres) = detail("genres").filter(|value| !empty(Some(value)))
                && (snapshot.genre.as_deref().is_none_or(strings::falsy)
                    || snapshot.genre.as_deref() == Some("Uncategorized"))
            {
                update = update.genre(Some(text(&genres)));
            }
            if self.options.auto_create_groups
                && let Some(genres) = detail("genres").filter(|value| !empty(Some(value)))
                && let Some(primary) = primary_genre(&genres)
            {
                let current = match snapshot.category_id {
                    Some(id) if id != 0 => Category::find(id).await.map_err(fail)?,
                    _ => None,
                };
                if current
                    .as_ref()
                    .is_none_or(|category| category.name.as_deref() == Some("Uncategorized"))
                {
                    let category_id = self.category(snapshot.playlist_id, snapshot.user_id, &primary).await?;
                    update = update
                        .category_id(Some(category_id))
                        .source_category_id(Some(category_id as i32));
                }
            }
            if let Some(date) = detail("first_air_date").filter(|value| !empty(Some(value)))
                && snapshot.release_date.as_deref().is_none_or(strings::falsy)
            {
                update = update.release_date(Some(text(&date)));
            }
            if let Some(vote) = detail("vote_average").filter(|value| !empty(Some(value)))
                && (snapshot.rating.as_deref().is_none_or(strings::falsy) || overwrite)
            {
                update = update.rating(Some(text(&vote)));
            }
            if let Some(count) = detail("vote_count") {
                metadata.insert("vote_count".into(), count);
            }
            if let Some(backdrop) = detail("backdrop_url").filter(|value| !empty(Some(value))) {
                // The editor assigns json_encode([$url]) to the `array`-cast column, which
                // encodes the string again: the column holds a JSON string
                update = update.backdrop_path(Some(Value::String(json::json_encode(&json!([backdrop])))));
                metadata = fallback::release(metadata, &["backdrop_path"]);
            }
            if let Some(logo) = detail("logo_url").filter(|value| !empty(Some(value)))
                && (fallback::replaceable(&metadata, "clearlogo") || overwrite)
            {
                metadata.insert("clearlogo".into(), logo);
                metadata = fallback::release(metadata, &["clearlogo"]);
            }
            if let Some(cast) = detail("cast").filter(|value| !empty(Some(value))) {
                update = update.cast(Some(text(&joined(&cast))));
            }
            if let Some(cast_list) = detail("cast_list").filter(|value| !empty(Some(value))) {
                metadata.insert("cast_list".into(), cast_list);
            }
            metadata.insert("content_rating".into(), detail("certification").unwrap_or(Value::Null));
            let networks = detail("networks")
                .filter(|value| !empty(Some(value)))
                .or_else(|| at(&metadata, "networks").cloned())
                .unwrap_or_else(|| json!([]));
            metadata.insert("networks".into(), networks);
            metadata.insert(
                "related_tmdb".into(),
                detail("recommendations").unwrap_or_else(|| json!([])),
            );
            if let Some(director) = detail("director").filter(|value| !empty(Some(value))) {
                update = update.director(Some(text(&joined(&director))));
            }
            if let Some(trailer) = detail("youtube_trailer").filter(|value| !empty(Some(value))) {
                update = update.youtube_trailer(Some(text(&trailer)));
            }
        }
        if let Some(tvdb) = new_tvdb {
            update = update.tvdb_id(Some(text(&tvdb)));
        }
        if let Some(imdb) = new_imdb {
            update = update.imdb_id(Some(text(&imdb)));
        }
        update
            .metadata(Some(Value::Object(metadata)))
            .updated_at(Some(now))
            .await
            .map_err(fail)?;

        self.series_episodes(&mut series, int_cast(&result_tmdb)).await?;
        self.counts.found += 1;
        Ok(())
    }

    /// `seriesEpisodesNeedEnrichment()`: episodes without a TMDB id (only new ones within a
    /// week of the last check).
    async fn episodes_need_enrichment(&self, series: &Series, metadata: &Map<String, Value>) -> Result<bool, Failure> {
        let mut query = Episode::query().filter(
            Episode::series_id.eq(series.id) & Episode::tmdb_id.is_null() & Episode::is_aio_failover_clone.eq(false),
        );
        if let Some(checked) = at(metadata, "tmdb_episodes_checked_at")
            .filter(|value| !empty(Some(value)))
            .map(text)
            && let Some(checked_at) = iso_wall_clock(&checked)
        {
            let window = app_time::now(self.timezone)
                .checked_sub(laravel::time::SignedDuration::from_hours(24 * EPISODE_RECHECK_DAYS))
                .ok();
            if window.is_some_and(|window| checked_at > window) {
                query = query.filter(Episode::created_at.gt(checked_at));
            }
        }
        query.exists().await.map_err(fail)
    }

    /// `processSeriesEpisodes()`: season covers and trailers, then each episode's TMDB data.
    async fn series_episodes(&mut self, series: &mut Series, tmdb_id: i64) -> Result<(), Failure> {
        let overwrite = self.options.overwrite_existing;
        // Seasons by number (the first by id wins)
        let mut seasons: Vec<Season> = Vec::new();
        for season in Season::query()
            .filter(Season::series_id.eq(series.id))
            .order_by(Season::id)
            .get()
            .await
            .map_err(fail)?
        {
            if !seasons
                .iter()
                .any(|seen| seen.season_number.unwrap_or(0) == season.season_number.unwrap_or(0))
            {
                seasons.push(season);
            }
        }
        let episode_seasons: Vec<Option<i32>> = Episode::query()
            .filter(Episode::series_id.eq(series.id) & Episode::is_aio_failover_clone.eq(false))
            .pluck(Episode::season)
            .await
            .map_err(fail)?;
        let mut numbers: Vec<i64> = seasons
            .iter()
            .map(|season| i64::from(season.season_number.unwrap_or(0)))
            .chain(episode_seasons.into_iter().map(|season| i64::from(season.unwrap_or(0))))
            .filter(|number| *number > 0)
            .collect();
        numbers.sort_unstable();
        numbers.dedup();
        if numbers.is_empty() {
            return self.mark_episodes_checked(series).await;
        }

        let results = self.tmdb.season_results(tmdb_id, &numbers).await;
        let mut all_fetched = true;
        for (number, result) in results {
            if result.get("status").and_then(Value::as_str) == Some("error") {
                all_fetched = false;
                continue;
            }
            let payload = result.get("payload").cloned().unwrap_or(Value::Null);
            let Some(episodes) = payload
                .get("episodes")
                .filter(|episodes| !empty(Some(episodes)))
                .and_then(Value::as_array)
            else {
                continue;
            };

            if let Some(season) = seasons
                .iter_mut()
                .find(|season| i64::from(season.season_number.unwrap_or(0)) == number)
            {
                let snapshot = season.clone();
                let mut update = season.update();
                let mut changed = false;
                if let Some(poster) = payload.get("poster_path").filter(|value| !empty(Some(value))).map(text) {
                    if snapshot.cover.as_deref().is_none_or(strings::falsy) || overwrite {
                        let cover = format!("https://image.tmdb.org/t/p/w500{poster}");
                        changed |= snapshot.cover.as_deref() != Some(cover.as_str());
                        update = update.cover(Some(cover));
                    }
                    if snapshot.cover_big.as_deref().is_none_or(strings::falsy) || overwrite {
                        let cover = format!("https://image.tmdb.org/t/p/original{poster}");
                        changed |= snapshot.cover_big.as_deref() != Some(cover.as_str());
                        update = update.cover_big(Some(cover));
                    }
                }
                let mut season_metadata = bag(&snapshot.metadata);
                if let Some(trailer) = payload.get("youtube_trailer").filter(|value| !empty(Some(value)))
                    && (empty(season_metadata.get("youtube_trailer")) || overwrite)
                {
                    season_metadata.insert("youtube_trailer".into(), trailer.clone());
                    changed |= json_differs(&snapshot.metadata, &Value::Object(season_metadata.clone()));
                    update = update.metadata(Some(Value::Object(season_metadata)));
                }
                if changed {
                    update.updated_at(Some(self.now())).await.map_err(fail)?;
                }
            }

            // The season's episodes by number (the first by id wins)
            let mut season_episodes: Vec<Episode> = Vec::new();
            for episode in Episode::query()
                .filter(
                    Episode::series_id.eq(series.id)
                        & Episode::season.eq(number as i32)
                        & Episode::is_aio_failover_clone.eq(false),
                )
                .order_by(Episode::id)
                .get()
                .await
                .map_err(fail)?
            {
                if !season_episodes
                    .iter()
                    .any(|seen| seen.episode_num == episode.episode_num)
                {
                    season_episodes.push(episode);
                }
            }

            for data in episodes {
                let episode_number = data
                    .get("episode_number")
                    .filter(|value| !value.is_null())
                    .map(int_cast)
                    .unwrap_or(0);
                let Some(episode) = season_episodes
                    .iter_mut()
                    .find(|episode| i64::from(episode.episode_num.unwrap_or(0)) == episode_number)
                else {
                    continue;
                };
                self.enrich_episode(episode, data, overwrite).await?;
            }
        }
        if all_fetched {
            self.mark_episodes_checked(series).await?;
        }
        Ok(())
    }

    /// One episode of `processSeriesEpisodes()`: Eloquent writes only the columns that changed.
    async fn enrich_episode(&self, episode: &mut Episode, data: &Value, overwrite: bool) -> Result<(), Failure> {
        let field = |name: &str| data.get(name).filter(|value| !empty(Some(value))).cloned();
        let original_info = bag(&episode.info);
        let mut info = original_info.clone();
        let mut info_touched = false;
        let mut title = None;
        let mut tmdb_id = None;
        let mut plot = None;
        let mut cover = None;

        if let Some(name) = field("name")
            && (episode.title.as_deref().is_none_or(strings::falsy)
                || overwrite
                || episode.title.as_deref() != Some(text(&name).as_str()))
        {
            title = Some(text(&name));
        }
        if let Some(id) = field("id") {
            if episode.tmdb_id.is_none_or(|existing| existing == 0) || overwrite {
                tmdb_id = Some(int_cast(&id) as i32);
            }
            if empty(info.get("tmdb_id")) || overwrite {
                info.insert("tmdb_id".into(), id);
                info_touched = true;
            }
        }
        if let Some(overview) = field("overview") {
            let plot_is_fallback = fallback::is_fallback(&info, "plot");
            if episode.plot.as_deref().is_none_or(strings::falsy) || plot_is_fallback || overwrite {
                plot = Some(text(&overview));
            }
            if empty(info.get("plot")) || plot_is_fallback || overwrite {
                info.insert("plot".into(), overview);
                info = fallback::release(info, &["plot"]);
                info_touched = true;
            }
        }
        if let Some(still) = field("still_path") {
            let url = format!("https://image.tmdb.org/t/p/original{}", text(&still));
            if episode.cover.as_deref().is_none_or(strings::falsy) || overwrite {
                cover = Some(url.clone());
            }
            info.insert("movie_image".into(), json!(url));
            info = fallback::release(info, &["movie_image"]);
            info_touched = true;
        }
        if let Some(air_date) = field("air_date") {
            info.insert("releasedate".into(), air_date);
            info_touched = true;
        }
        if let Some(vote) = field("vote_average") {
            info.insert("rating".into(), vote);
            info_touched = true;
        }
        if let Some(count) = data.get("vote_count").filter(|value| !value.is_null()) {
            info.insert("vote_count".into(), count.clone());
            info_touched = true;
        }
        if let Some(runtime) = field("runtime") {
            let existing = info.get("duration_secs");
            if empty(existing) || existing == Some(&json!(0)) || overwrite {
                let minutes = int_cast(&runtime);
                let seconds = minutes * 60;
                info.insert("duration_secs".into(), json!(seconds));
                info.insert("duration".into(), json!(gmdate_time(seconds)));
                info_touched = true;
            }
        }

        let mut changed = false;
        let snapshot = episode.clone();
        let mut update = episode.update();
        if let Some(title) = title.filter(|title| snapshot.title.as_deref() != Some(title.as_str())) {
            update = update.title(Some(title));
            changed = true;
        }
        if let Some(id) = tmdb_id.filter(|id| snapshot.tmdb_id != Some(*id)) {
            update = update.tmdb_id(Some(id));
            changed = true;
        }
        if let Some(plot) = plot.filter(|plot| snapshot.plot.as_deref() != Some(plot.as_str())) {
            update = update.plot(Some(plot));
            changed = true;
        }
        if let Some(cover) = cover.filter(|cover| snapshot.cover.as_deref() != Some(cover.as_str())) {
            update = update.cover(Some(cover));
            changed = true;
        }
        if info_touched && json_differs(&snapshot.info, &Value::Object(info.clone())) {
            update = update.info(Some(Value::Object(info)));
            changed = true;
        }
        if changed {
            update.updated_at(Some(self.now())).await.map_err(fail)?;
        }
        Ok(())
    }

    /// `markSeriesEpisodesChecked()`
    async fn mark_episodes_checked(&self, series: &mut Series) -> Result<(), Failure> {
        let mut metadata = bag(&series.metadata);
        metadata.insert(
            "tmdb_episodes_checked_at".into(),
            json!(app_time::iso8601(self.timezone)),
        );
        series
            .update()
            .metadata(Some(Value::Object(metadata)))
            .updated_at(Some(self.now()))
            .await
            .map_err(fail)?;
        Ok(())
    }
}

/// `Series::getMovieDbIds()`: tmdb as an int, tvdb and imdb as they are.
fn movie_db_ids(series: &Series, metadata: &Map<String, Value>) -> (Option<i64>, Option<Value>, Option<Value>) {
    // The editor casts the text columns: tmdb_id and tvdb_id to integers
    let tmdb_column = series.tmdb_id.as_deref().map(|id| json!(numbers::int(id)));
    let tvdb_column = series.tvdb_id.as_deref().map(|id| json!(numbers::int(id)));
    let imdb_column = series.imdb_id.clone().map(Value::String);
    let tmdb = [tmdb_column.as_ref(), at(metadata, "tmdb_id"), at(metadata, "tmdb")]
        .into_iter()
        .flatten()
        .next()
        .map(int_cast);
    let tvdb = [tvdb_column.as_ref(), at(metadata, "tvdb_id"), at(metadata, "tvdb")]
        .into_iter()
        .flatten()
        .next()
        .cloned();
    let imdb = [imdb_column.as_ref(), at(metadata, "imdb_id"), at(metadata, "imdb")]
        .into_iter()
        .flatten()
        .next()
        .cloned();
    (tmdb, tvdb, imdb)
}

/// `Carbon::parse($iso)` bound as a query value: the wall-clock part of an ISO 8601 string,
/// as a pre-shifted model timestamp.
fn iso_wall_clock(iso: &str) -> Option<Timestamp> {
    let wall = iso.get(..19)?.replace('T', " ");
    let civil: laravel::time::civil::DateTime = wall.parse().ok()?;
    civil
        .to_zoned_datetime(laravel::time::tz::TimeZone::UTC)
        .ok()
        .map(|zoned| zoned.timestamp())
}
