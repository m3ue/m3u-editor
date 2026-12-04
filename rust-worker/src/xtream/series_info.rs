//! `get_series_info`'s payload: the series' details, its seasons, and their episodes.

use std::cmp::Ordering;
use std::collections::HashMap;

use laravel::db::sqlx::Row;
use laravel::time::Timestamp;
use serde_json::{Map, Value, json};

use super::info::{
    backdrop_paths as php_backdrops, cast_list_with_photos as cast_photos, php_list as list, related_items as related,
};
use super::streams::{RatingContext, content_rating, normalize_release_date, raster_logo_url, release_date};
use super::{Context, dvr_fields, features};
use crate::playlist::output::channels::{Sql, wall_clock};
use crate::playlist::output::m3u::{Environment, php_truthy};
use crate::support::json as php;
use crate::support::{app_time, numbers, php_url};

/// The series' columns the payload reads.
pub struct SeriesRow {
    pub id: i64,
    pub import_batch_no: Option<String>,
    pub name: Option<String>,
    pub cover: Option<String>,
    pub plot: Option<String>,
    pub cast: Option<String>,
    pub director: Option<String>,
    pub genre: Option<String>,
    pub release_date: Option<String>,
    pub rating: Option<String>,
    pub backdrop_path: Option<Value>,
    pub youtube_trailer: Option<String>,
    pub metadata: Option<Value>,
    pub tmdb_id: Option<String>,
    pub imdb_id: Option<String>,
    pub category_id: Option<i64>,
    pub last_modified: Option<Timestamp>,
}

struct Season {
    id: i64,
    season_number: Option<i32>,
    episode_count: Option<i32>,
    cover: Option<String>,
    cover_big: Option<String>,
    metadata: Option<Value>,
}

struct Episode {
    id: i64,
    season_id: Option<i64>,
    season: Option<i32>,
    episode_num: Option<i32>,
    title: Option<String>,
    plot: Option<String>,
    info: Option<Value>,
    container_extension: Option<String>,
    custom_sid: Option<String>,
    added: Option<String>,
    created_at: Option<Timestamp>,
    dvr_recording_id: Option<i64>,
}

pub async fn payload(context: &Context, series: &SeriesRow) -> laravel::Result<Value> {
    let playlist = &context.login.playlist;
    let environment = Environment::new(context.root_url.clone(), context.settings.clone());
    let rating = RatingContext::from(context);
    let proxy = playlist.enable_logo_proxy;
    let metadata = series.metadata.as_ref();
    let meta = |key: &str| {
        metadata
            .and_then(|metadata| metadata.get(key))
            .filter(|value| !value.is_null())
            .cloned()
    };

    let seasons = seasons(series.id).await?;
    let episodes = episodes(seasons.iter().map(|season| season.id).collect()).await?;
    let has_dvr_episodes = episodes.iter().any(|episode| episode.dvr_recording_id.is_some());
    let dvr_granted = has_dvr_episodes && {
        let effective = features::effective_playlist(playlist).await?;
        features::dvr_granted(effective.as_ref(), &context.login).await?
    };

    let mut cover = match series.cover.as_deref().filter(|cover| php_truthy(cover)) {
        Some(cover) if php_url::is_valid(cover) => cover.to_owned(),
        Some(cover) => format!("{}/{cover}", context.base_url),
        None => environment.placeholder("poster"),
    };
    let mut backdrops = php_backdrops(series.backdrop_path.as_ref());
    let mut clear_logo = meta("clearlogo").and_then(|value| value.as_str().map(raster_logo_url));
    if proxy {
        cover = environment.proxy_image_url(Some(&cover), "poster").unwrap_or_default();
        for value in backdrops.values_mut() {
            let path = php::to_string(value);
            *value = json!(environment.proxy_image_url(Some(&path), "backdrop"));
        }
        clear_logo = clear_logo
            .filter(|logo| php_truthy(logo))
            .and_then(|logo| environment.proxy_image_url(Some(&logo), "title_logo"));
    }

    // `category->effective_id`: a merged category reports its parent
    let category_id = match series.category_id {
        Some(id) => {
            let mut sql = Sql::default();
            sql.push("select \"id\", \"parent_id\" from \"categories\" where \"id\" = ")
                .int(id);
            let rows = sql.fetch_all().await?;
            match rows.first() {
                Some(row) => row.try_get::<Option<i64>, _>("parent_id")?.unwrap_or(id).to_string(),
                None => id.to_string(),
            }
        }
        None => "all".into(),
    };

    let tmdb = meta("tmdb_id")
        .or_else(|| meta("tmdb"))
        .or_else(|| series.tmdb_id.as_deref().map(|id| json!(numbers::int(id))))
        .unwrap_or(json!(""));
    let last_modified = series
        .last_modified
        .map(|at| json!(app_time::from_wall_clock(at, &context.timezone).as_second()))
        .or_else(|| meta("last_modified"))
        .map(|value| php::to_string(&value))
        .unwrap_or_default();
    let vote_count = meta("vote_count");
    let raw_rating = series.rating.clone().map_or(json!(0), Value::String);
    let five_based = numbers::round(series.rating.as_deref().map_or(0.0, numbers::float) / 2.0, 1);
    // `getMovieDbIds()['imdb']`
    let imdb = series
        .imdb_id
        .clone()
        .map(Value::String)
        .or_else(|| meta("imdb_id"))
        .or_else(|| meta("imdb"))
        .map(|value| php::to_string(&value))
        .unwrap_or_default();
    let tmdb_text = php::to_string(&tmdb);

    let mut info = json!({
        "name": series.name,
        "cover": cover,
        "plot": series.plot.clone().unwrap_or_default(),
        "cast": series.cast.clone().unwrap_or_default(),
        "director": series.director.clone().unwrap_or_default(),
        "genre": series.genre.clone().unwrap_or_default(),
        "releaseDate": release_date(series.release_date.as_deref()),
        "last_modified": last_modified,
        "rating": php::to_string(&rating.suppress(raw_rating, vote_count.as_ref(), json!(""))),
        "rating_5based": rating.suppress(json!(five_based), vote_count.as_ref(), json!(0)),
        "mpaa_rating": content_rating(metadata).unwrap_or_default(),
        "backdrop_path": list(backdrops),
        "tmdb": tmdb_text,
        "tmdb_id": if php::truthy(&tmdb) { php::int(&tmdb) } else { 0 },
        "imdb_id": imdb,
        "youtube_trailer": series.youtube_trailer.clone().unwrap_or_default(),
        "episode_run_time": "0",
        "category_id": category_id,
    });
    if let Some(cast_list) = meta("cast_list").filter(php::truthy) {
        info["cast_list"] = cast_photos(&cast_list, proxy, &environment);
    }
    if let Some(logo) = clear_logo.filter(|logo| php_truthy(logo)) {
        info["clearlogo"] = json!(logo);
    }
    if series.import_batch_no.as_deref() == Some("dvr") {
        info["dvr_recording"] = json!(true);
    }
    if let Some(related_tmdb) = meta("related_tmdb").filter(php::truthy) {
        let items = related(context, &related_tmdb, "series", series.id).await?;
        if !items.is_empty() {
            info["related"] = json!(items);
        }
    }

    let mut by_season: HashMap<i64, Vec<&Episode>> = HashMap::new();
    for episode in &episodes {
        if let Some(season_id) = episode.season_id {
            by_season.entry(season_id).or_default().push(episode);
        }
    }
    let tmdb_cover = meta("cover_tmdb");
    let mut season_list = Vec::new();
    let mut episodes_by_season = Map::new();
    for season in &seasons {
        let season_meta = |key: &str| {
            season
                .metadata
                .as_ref()
                .and_then(|m| m.get(key))
                .filter(|v| !v.is_null())
                .cloned()
        };
        let number = season.season_number;
        let number_text = number.map_or_else(String::new, |number| number.to_string());
        let season_cover = match season.cover.as_deref() {
            Some(cover) if proxy && php_truthy(cover) => json!(environment.proxy_image_url(Some(cover), "poster")),
            other => json!(other),
        };
        let cover_tmdb = match &tmdb_cover {
            Some(cover) if proxy && php::truthy(cover) => {
                json!(environment.proxy_image_url(Some(&php::to_string(cover)), "poster"))
            }
            other => other.clone().unwrap_or(Value::Null),
        };
        let cover_big = match season.cover_big.as_deref() {
            Some(cover) if proxy && php_truthy(cover) => json!(environment.proxy_image_url(Some(cover), "poster")),
            other => json!(other),
        };
        season_list.push(json!({
            "name": season_meta("name").unwrap_or_else(|| json!(format!("Season {number_text}"))),
            "episode_count": season.episode_count.unwrap_or(0),
            "overview": season_meta("overview").unwrap_or(json!("")),
            "air_date": season_meta("air_date").unwrap_or(json!("")),
            "cover": season_cover,
            "cover_tmdb": cover_tmdb,
            "season_number": number.unwrap_or(0),
            "cover_big": cover_big,
            "releaseDate": season_meta("release_date")
                .or_else(|| season_meta("releaseDate"))
                .or_else(|| season_meta("air_date"))
                .unwrap_or(json!("")),
            "duration": season_meta("duration").map_or_else(|| "0".to_owned(), |value| php::to_string(&value)),
            "youtube_trailer": season_meta("youtube_trailer").unwrap_or(json!("")),
        }));

        let mut ordered: Vec<&Episode> = by_season.get(&season.id).cloned().unwrap_or_default();
        // `sortBy('episode_num')`: stable, a null number comparing as 0
        ordered.sort_by(|left, right| {
            let (left, right) = (left.episode_num.unwrap_or(0), right.episode_num.unwrap_or(0));
            left.cmp(&right).then(Ordering::Equal)
        });
        let mut season_episodes = Vec::new();
        for episode in ordered {
            season_episodes
                .push(episode_item(context, episode, &cover_big, dvr_granted, proxy, &environment, &rating).await?);
        }
        if !season_episodes.is_empty() {
            episodes_by_season.insert(number_text, json!(season_episodes));
        }
    }

    Ok(json!({
        "info": info,
        "episodes": if episodes_by_season.is_empty() { json!({}) } else { list(episodes_by_season) },
        "seasons": season_list,
    }))
}

/// One episode's entry. `$coverBig` is the season's (the loop's leftover variable).
async fn episode_item(
    context: &Context,
    episode: &Episode,
    season_cover_big: &Value,
    dvr_granted: bool,
    proxy: bool,
    environment: &Environment,
    rating: &RatingContext,
) -> laravel::Result<Value> {
    let info: Map<String, Value> = match &episode.info {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    };
    let image = |key: &str| info.get(key).filter(|value| php::truthy(value)).cloned();
    let mut movie_image = Value::Null;
    if let Some(image) = image("movie_image") {
        movie_image = if proxy {
            json!(environment.proxy_image_url(Some(&php::to_string(&image)), "poster"))
        } else {
            image
        };
    }
    if let Some(image) = image("cover_big") {
        movie_image = if proxy {
            json!(environment.proxy_image_url(Some(&php::to_string(&image)), "poster"))
        } else {
            image
        };
    }

    let recording = match episode.dvr_recording_id.filter(|_| dvr_granted) {
        Some(id) => dvr_fields::recording(id)
            .await?
            .filter(|recording| dvr_fields::visible_to(recording, &context.login)),
        None => None,
    };
    let edl_url = match &recording {
        Some(recording) => dvr_fields::edl_url(recording, context).await?,
        None => None,
    };

    let mut episode_info = info.clone();
    episode_info.remove("dvr_fallback");
    if let Some(value) = episode_info.get("rating").cloned() {
        episode_info.insert(
            "rating".into(),
            rating.suppress(value, info.get("vote_count"), json!("")),
        );
    }
    if let Some(value) = episode_info.get("release_date").cloned() {
        episode_info.insert(
            "release_date".into(),
            normalize_release_date(Some(&value)).unwrap_or(Value::Null),
        );
    }
    episode_info.insert("movie_image".into(), movie_image.clone());
    episode_info.insert(
        "cover_big".into(),
        if season_cover_big.is_null() {
            movie_image
        } else {
            season_cover_big.clone()
        },
    );
    episode_info.insert("plot".into(), json!(episode.plot));

    // `($episode->added ?? $episode->created_at)?->timestamp ?? time()`: `getAddedAttribute()`
    // reads a numeric `added` as a Unix time and anything else as a date, unreadable text as
    // missing
    let added = episode
        .added
        .as_deref()
        .and_then(|added| added_timestamp(added, &context.timezone))
        .or_else(|| {
            episode
                .created_at
                .map(|created| app_time::from_wall_clock(created, &context.timezone).as_second())
        })
        .unwrap_or_else(|| app_time::instant().as_second());
    let number = episode.episode_num;
    let mut item = json!({
        "id": episode.id.to_string(),
        "episode_num": number,
        "title": episode.title.clone().unwrap_or_else(|| format!("Episode {}", number.map_or_else(String::new, |n| n.to_string()))),
        "container_extension": episode.container_extension.clone().unwrap_or_else(|| "mp4".into()),
        "info": Value::Object(episode_info),
        "added": added.to_string(),
        "season": episode.season,
        "custom_sid": episode.custom_sid.clone().unwrap_or_default(),
        "stream_id": episode.id,
        "direct_source": "",
    });
    if episode.dvr_recording_id.is_some() {
        item["dvr_recording"] = json!(true);
    }
    if let Some(recording) = &recording {
        for (key, value) in dvr_fields::recorded_fields(recording, &context.timezone) {
            item[key] = value;
        }
    }
    if let Some(url) = edl_url {
        item["edl_url"] = json!(url);
    }
    Ok(item)
}

async fn seasons(series_id: i64) -> laravel::Result<Vec<Season>> {
    let mut sql = Sql::default();
    sql.push("select * from \"seasons\" where \"seasons\".\"series_id\" = ")
        .int(series_id)
        .push(" and \"seasons\".\"series_id\" is not null order by \"season_number\" asc");
    let mut seasons = Vec::new();
    for row in sql.fetch_all().await? {
        seasons.push(Season {
            id: row.try_get("id")?,
            season_number: row.try_get("season_number")?,
            episode_count: row.try_get("episode_count")?,
            cover: row.try_get("cover")?,
            cover_big: row.try_get("cover_big")?,
            metadata: row.try_get("metadata")?,
        });
    }
    Ok(seasons)
}

async fn episodes(season_ids: Vec<i64>) -> laravel::Result<Vec<Episode>> {
    if season_ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut ids = season_ids;
    ids.sort_unstable();
    ids.dedup();
    let mut sql = Sql::default();
    sql.push(&format!(
        "select * from \"episodes\" where \"episodes\".\"season_id\" in ({}) and \"episodes\".\"is_aio_failover_clone\" = ",
        ids.iter().map(i64::to_string).collect::<Vec<_>>().join(", ")
    ))
    .bool(false);
    let mut episodes = Vec::new();
    for row in sql.fetch_all().await? {
        episodes.push(Episode {
            id: row.try_get("id")?,
            season_id: row.try_get("season_id")?,
            season: row.try_get("season")?,
            episode_num: row.try_get("episode_num")?,
            title: row.try_get("title")?,
            plot: row.try_get("plot")?,
            info: row.try_get("info")?,
            container_extension: row.try_get("container_extension")?,
            custom_sid: row.try_get("custom_sid")?,
            added: row.try_get("added")?,
            created_at: wall_clock(&row, "created_at")?,
            dvr_recording_id: row.try_get("dvr_recording_id")?,
        });
    }
    Ok(episodes)
}

/// `Episode::getAddedAttribute()` as a Unix time: blank and `"0"` are missing, numeric text is
/// a Unix time, and a date (with or without a time or an offset) reads in the app's timezone.
fn added_timestamp(added: &str, timezone: &laravel::time::tz::TimeZone) -> Option<i64> {
    if added.is_empty() || added == "0" {
        return None;
    }
    if let Some(seconds) = crate::support::numbers::numeric(added) {
        return Some(seconds as i64);
    }
    let text = added.trim();
    if let Ok(at) = text.parse::<laravel::time::Timestamp>() {
        return Some(at.as_second());
    }
    let civil = text.parse::<laravel::time::civil::DateTime>().ok().or_else(|| {
        text.parse::<laravel::time::civil::Date>()
            .ok()
            .map(|date| date.to_datetime(laravel::time::civil::Time::midnight()))
    })?;
    civil
        .to_zoned_datetime(timezone.clone())
        .ok()
        .map(|zoned| zoned.timestamp().as_second())
}
