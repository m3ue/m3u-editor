//! `get_vod_info`, `get_series_info` and `get_actor_filmography`: a movie's or series' details
//! (fetched from the provider, and TMDB, on demand), and an actor's credits.

use std::collections::HashMap;

use laravel::db::sqlx::Row;
use laravel::db::sqlx::postgres::PgRow;
use laravel::time::Timestamp;
use serde_json::{Map, Value, json};

use super::streams::{RatingContext, movie_year, raster_logo_url};
use super::{Context, Reply, features};
use crate::media::on_demand::{self, SeriesFetch, VodFetch};
use crate::playlist::output::channels::{self, Options, Sql, Vod, wall_clock};
use crate::playlist::output::m3u::{Environment, php_truthy};
use crate::playlist::output::{Kind, Playlist};
use crate::support::json as php;
use crate::support::{app_time, numbers};

/// Laravel's rendering of an uncaught exception on these routes.
fn server_error() -> Reply {
    Reply::status(500, json!({ "message": "Server Error" }))
}

/// A playlist's `auto_fetch_vod_metadata` / `auto_fetch_series_metadata` (only standard
/// playlists have them; the rest read as off).
async fn auto_fetch(playlist: &Playlist, column: &str) -> laravel::Result<bool> {
    if playlist.kind != Kind::Standard {
        return Ok(false);
    }
    let mut sql = Sql::default();
    sql.push(&format!("select \"{column}\" from \"playlists\" where \"id\" = "))
        .int(playlist.id);
    Ok(sql
        .fetch_all()
        .await?
        .first()
        .and_then(|row| row.try_get::<Option<bool>, _>(0).ok().flatten())
        .unwrap_or(false))
}

/// A VOD channel as `get_vod_info` reads it.
struct VodRow {
    id: i64,
    playlist_id: Option<i64>,
    enabled: bool,
    last_metadata_fetch: Option<Timestamp>,
    dvr_recording_id: Option<i64>,
    channel: channels::OutputChannel,
    imdb_id: Option<String>,
}

async fn vod_row(id: i64) -> laravel::Result<Option<VodRow>> {
    let mut sql = Sql::default();
    sql.push("select * from \"channels\" where \"id\" = ").int(id);
    let rows = sql.fetch_all().await?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    Ok(Some(VodRow {
        id,
        playlist_id: row.try_get("playlist_id")?,
        enabled: row.try_get::<Option<bool>, _>("enabled")?.unwrap_or(false),
        last_metadata_fetch: wall_clock(row, "last_metadata_fetch")?,
        dvr_recording_id: row.try_get("dvr_recording_id")?,
        imdb_id: row.try_get("imdb_id")?,
        channel: channel_from(row)?,
    }))
}

/// The output channel's columns, as `channels.*` gives them.
fn channel_from(row: &PgRow) -> laravel::Result<channels::OutputChannel> {
    Ok(channels::OutputChannel::from_plain_row(row)?)
}

/// `get_vod_info`.
pub async fn vod(context: &Context) -> laravel::Result<Reply> {
    let playlist = &context.login.playlist;
    let requested = context
        .input
        .get("vod_id")
        .filter(|value| php::truthy(value) && php::is_numeric(value));
    let Some(requested) = requested else {
        return Ok(Reply::error(
            400,
            "vod_id parameter is required for get_vod_info action",
        ));
    };
    let channel_id = php::int(requested);

    // `$playlist->channels()->where('enabled', true)->where('channels.id', ...)->where('is_vod', true)`
    let push_filter = |sql: &mut Sql| {
        sql.push(" and \"channels\".\"id\" = ").int(channel_id);
    };
    let found = channels::query_with(
        playlist,
        Vod::Only,
        Options {
            ids_only: true,
            filter: Some(&push_filter),
            ..Options::default()
        },
    )
    .await?
    .fetch_all()
    .await?;
    let Some(row) = (if found.is_empty() {
        None
    } else {
        vod_row(channel_id).await?
    }) else {
        return Ok(Reply::error(404, "VOD not found"));
    };

    let prefer_tmdb = context.settings.bool("tmdb_auto_enrich_on_fetch", false);
    let source_playlist = row.playlist_id.unwrap_or(0);
    if row.last_metadata_fetch.is_none() {
        let fetched = on_demand::vod(
            row.id,
            source_playlist,
            row.enabled,
            VodFetch {
                refresh: false,
                skip_tmdb: false,
                prefer_tmdb: false,
            },
            &context.settings,
            &context.timezone,
        )
        .await?;
        match fetched {
            Err(_) => return Ok(server_error()),
            Ok(false) => return Ok(Reply::error(500, "Failed to fetch VOD metadata")),
            Ok(true) => {}
        }
    } else if !auto_fetch(playlist, "auto_fetch_vod_metadata").await? {
        let fetched = on_demand::vod(
            row.id,
            source_playlist,
            row.enabled,
            VodFetch {
                refresh: true,
                skip_tmdb: true,
                prefer_tmdb,
            },
            &context.settings,
            &context.timezone,
        )
        .await?;
        if fetched.is_err() {
            return Ok(server_error());
        }
    }
    if prefer_tmdb && on_demand::tmdb_config(&context.settings).is_some() {
        on_demand::enrich_now(vec![row.id], Vec::new(), &context.settings, &context.timezone).await?;
    }
    let Some(row) = vod_row(channel_id).await? else {
        return Ok(Reply::error(404, "VOD not found"));
    };
    Ok(Reply::ok(vod_payload(context, &row).await?))
}

async fn vod_payload(context: &Context, row: &VodRow) -> laravel::Result<Value> {
    let playlist = &context.login.playlist;
    let environment = Environment::new(context.root_url.clone(), context.settings.clone());
    let rating = RatingContext::from(context);
    let channel = &row.channel;
    let info: Map<String, Value> = match &channel.info {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    };
    let get = |key: &str| info.get(key).filter(|value| !value.is_null()).cloned();
    let text_or = |key: &str, default: Value| get(key).unwrap_or(default);

    let logo = channel
        .logo
        .clone()
        .or_else(|| channel.logo_internal.clone())
        .map(Value::String);
    let mut cover = get("cover_big").or_else(|| logo.clone()).unwrap_or(Value::Null);
    let mut movie_image = get("movie_image").or(logo).unwrap_or(Value::Null);
    let mut backdrops = backdrop_paths(info.get("backdrop_path"));
    let mut clear_logo = get("clearlogo").and_then(|value| value.as_str().map(raster_logo_url));
    if playlist.enable_logo_proxy {
        cover = proxy(&environment, &cover, "poster");
        movie_image = proxy(&environment, &movie_image, "poster");
        for value in backdrops.values_mut() {
            *value = proxy(&environment, value, "backdrop");
        }
        clear_logo = clear_logo
            .filter(|logo| php_truthy(logo))
            .and_then(|logo| environment.proxy_image_url(Some(&logo), "title_logo"));
    }

    let year = channel
        .year
        .as_deref()
        .map(|year| json!(numbers::int(year)))
        .unwrap_or(Value::Null);
    let normalized_or_year =
        |value: Option<Value>| super::streams::normalize_release_date(value.as_ref()).unwrap_or_else(|| year.clone());
    let age = get("age")
        .filter(php::truthy)
        .or_else(|| get("tmdb_certification"))
        .unwrap_or(json!(""));
    let raw_rating = get("rating")
        .or_else(|| channel.rating.clone().map(Value::String))
        .unwrap_or(json!(""));
    let mut default_info = json!({
        "kinopoisk_url": text_or("kinopoisk_url", json!("")),
        "tmdb_id": super::streams::channel_tmdb_id(channel).unwrap_or(0),
        "imdb_id": imdb_id(row).map(|id| php::to_string(&id)).unwrap_or_default(),
        "name": channel.title_custom.clone().or_else(|| channel.title.clone()),
        "o_name": get("o_name").or_else(|| channel.name.clone().map(Value::String)).unwrap_or(Value::Null),
        "cover_big": cover,
        "movie_image": movie_image,
        "release_date": normalized_or_year(get("release_date")),
        "episode_run_time": text_or("episode_run_time", json!(0)),
        "youtube_trailer": get("youtube_trailer").unwrap_or(Value::Null),
        "director": text_or("director", json!("")),
        "actors": text_or("actors", json!("")),
        "cast": text_or("cast", json!("")),
        "description": text_or("description", json!("")),
        "plot": text_or("plot", json!("")),
        "age": age,
        "mpaa_rating": channel_content_rating(&info).unwrap_or_default(),
        "rating_count_kinopoisk": text_or("rating_count_kinopoisk", json!(0)),
        "country": text_or("country", json!("")),
        "genre": text_or("genre", json!("")),
        "backdrop_path": php_list(backdrops),
        "duration_secs": text_or("duration_secs", json!(0)),
        "duration": text_or("duration", json!("00:00:00")),
        "bitrate": text_or("bitrate", json!(0)),
        "rating": rating.suppress(raw_rating, info.get("vote_count"), json!("")),
        "releasedate": normalized_or_year(get("releasedate").or_else(|| get("release_date"))),
        "subtitles": get("subtitles").unwrap_or(json!([])),
    });

    if let Some(recording_id) = row.dvr_recording_id {
        let effective = features::effective_playlist(playlist).await?;
        if features::dvr_granted(effective.as_ref(), &context.login).await?
            && let Some(recording) = super::dvr_fields::recording(recording_id).await?
            && super::dvr_fields::visible_to(&recording, &context.login)
        {
            for (key, value) in super::dvr_fields::recorded_fields(&recording, &context.timezone) {
                default_info[key] = value;
            }
            if let Some(url) = super::dvr_fields::edl_url(&recording, context).await? {
                default_info["edl_url"] = json!(url);
            }
        }
    }
    if let Some(cast_list) = info.get("cast_list").filter(|value| php::truthy(value)) {
        default_info["cast_list"] = cast_list_with_photos(cast_list, playlist.enable_logo_proxy, &environment);
    }
    if let Some(logo) = clear_logo.filter(|logo| php_truthy(logo)) {
        default_info["clearlogo"] = json!(logo);
    }
    if row.dvr_recording_id.is_some() {
        default_info["dvr_recording"] = json!(true);
    }
    if let Some(related) = info.get("related_tmdb").filter(|value| php::truthy(value)) {
        let related = related_items(context, related, "movie", row.id).await?;
        if !related.is_empty() {
            default_info["related"] = json!(related);
        }
    }

    let movie_data: Map<String, Value> = match &channel.movie_data {
        Some(Value::Object(map)) => map.clone(),
        _ => Map::new(),
    };
    let movie_get = |key: &str| movie_data.get(key).filter(|value| !value.is_null()).cloned();
    let added = movie_get("added").unwrap_or_else(|| {
        json!(
            channel
                .source_added_at
                .or(channel.created_at)
                .map_or(app_time::instant().as_second(), |at| app_time::from_wall_clock(
                    at,
                    &context.timezone
                )
                .as_second())
                .to_string()
        )
    });
    let title = channel.title_custom.clone().or_else(|| channel.title.clone());
    let default_movie_data = json!({
        "stream_id": row.id,
        "name": title,
        "title": title,
        "year": movie_year(channel),
        "added": added,
        "category_id": channel.group_id.map_or_else(String::new, |id| id.to_string()),
        "category_ids": channel.group_id.map_or_else(Vec::new, |id| vec![id]),
        "container_extension": movie_get("container_extension")
            .or_else(|| channel.container_extension.clone().map(Value::String))
            .unwrap_or(json!("mp4")),
        "custom_sid": movie_get("custom_sid").unwrap_or(json!("")),
        "direct_source": "",
    });

    let mut payload = default_info.clone();
    payload["info"] = default_info;
    payload["movie_data"] = default_movie_data;
    Ok(payload)
}

/// `Channel::getImdbId()`.
fn imdb_id(row: &VodRow) -> Option<Value> {
    let channel = &row.channel;
    row.imdb_id
        .clone()
        .map(Value::String)
        .or_else(|| {
            channel
                .info
                .as_ref()
                .and_then(|info| info.get("imdb_id"))
                .filter(|value| !value.is_null())
                .cloned()
        })
        .or_else(|| {
            channel
                .info
                .as_ref()
                .and_then(|info| info.get("imdb"))
                .filter(|value| !value.is_null())
                .cloned()
        })
        .or_else(|| {
            channel
                .movie_data
                .as_ref()
                .and_then(|data| data.get("imdb_id"))
                .filter(|value| !value.is_null())
                .cloned()
        })
        .or_else(|| {
            channel
                .movie_data
                .as_ref()
                .and_then(|data| data.get("imdb"))
                .filter(|value| !value.is_null())
                .cloned()
        })
}

/// `Channel::getContentRating()`.
fn channel_content_rating(info: &Map<String, Value>) -> Option<String> {
    info.get("mpaa_rating")
        .filter(|value| php::truthy(value))
        .or_else(|| info.get("tmdb_certification").filter(|value| !value.is_null()))
        .filter(|value| php::filled(value))
        .map(php::to_string)
}

/// `proxyImageUrl()` on a JSON value (a non-string passes through).
fn proxy(environment: &Environment, value: &Value, profile: &str) -> Value {
    match value {
        Value::String(url) => json!(environment.proxy_image_url(Some(url), profile)),
        other => other.clone(),
    }
}

/// A cast list with each member's photo proxied (`array_map` setting `photo`).
pub(super) fn cast_list_with_photos(cast_list: &Value, proxy_logos: bool, environment: &Environment) -> Value {
    if !proxy_logos {
        return cast_list.clone();
    }
    let map_member = |member: &Value| -> Value {
        let mut member = member.clone();
        if let Value::Object(map) = &mut member {
            let photo = map.get("photo").and_then(Value::as_str).map(str::to_owned);
            map.insert(
                "photo".into(),
                json!(environment.proxy_image_url(photo.as_deref(), "photo")),
            );
        }
        member
    };
    match cast_list {
        Value::Array(items) => Value::Array(items.iter().map(map_member).collect()),
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, value)| (key.clone(), map_member(value)))
                .collect(),
        ),
        other => other.clone(),
    }
}

/// `array_filter()` of a backdrop list (or its JSON text), keyed as PHP keeps it.
pub(super) fn backdrop_paths(value: Option<&Value>) -> Map<String, Value> {
    let decoded = match value {
        Some(Value::String(text)) => serde_json::from_str::<Value>(text).ok(),
        Some(other) => Some(other.clone()),
        None => None,
    };
    let mut paths = Map::new();
    match decoded {
        Some(Value::Array(items)) => {
            for (index, item) in items.into_iter().enumerate() {
                if php::truthy(&item) {
                    paths.insert(index.to_string(), item);
                }
            }
        }
        Some(Value::Object(map)) => {
            for (key, item) in map {
                if php::truthy(&item) {
                    paths.insert(key, item);
                }
            }
        }
        _ => {}
    }
    paths
}

/// A PHP array as `json_encode()` writes it.
pub(super) fn php_list(map: Map<String, Value>) -> Value {
    if map.keys().enumerate().all(|(index, key)| key == &index.to_string()) {
        Value::Array(map.into_iter().map(|(_, value)| value).collect())
    } else {
        Value::Object(map)
    }
}

/// `resolveRelatedLibraryItems()`: TMDB's "more like this" titles this playlist has, up to 12.
pub(super) async fn related_items(
    context: &Context,
    related: &Value,
    exclude_type: &str,
    exclude_id: i64,
) -> laravel::Result<Vec<Value>> {
    let playlist = &context.login.playlist;
    let candidates = crate::playlist::output::items(Some(related));
    let mut movie_ids: Vec<i64> = Vec::new();
    let mut series_ids: Vec<i64> = Vec::new();
    for candidate in &candidates {
        let tmdb_id = candidate.get("tmdb_id").map_or(0, php::int);
        if tmdb_id == 0 {
            continue;
        }
        let list = if candidate.get("media_type").and_then(Value::as_str) == Some("tv") {
            &mut series_ids
        } else {
            &mut movie_ids
        };
        if !list.contains(&tmdb_id) {
            list.push(tmdb_id);
        }
    }

    let movies = library_movies(playlist, &movie_ids).await?;
    let series = library_series(playlist, &series_ids).await?;
    let environment = Environment::new(context.root_url.clone(), context.settings.clone());
    let mut items = Vec::new();
    for candidate in &candidates {
        if items.len() >= 12 {
            break;
        }
        let tmdb_id = candidate.get("tmdb_id").map_or(0, php::int);
        if tmdb_id == 0 {
            continue;
        }
        let is_series = candidate.get("media_type").and_then(Value::as_str) == Some("tv");
        let kind = if is_series { "series" } else { "movie" };
        let found = if is_series {
            series.get(&tmdb_id)
        } else {
            movies.get(&tmdb_id)
        };
        let Some(found) = found.filter(|found| !(kind == exclude_type && found.id == exclude_id)) else {
            continue;
        };
        let mut cover = found.cover.clone();
        if playlist.enable_logo_proxy && cover.as_deref().is_some_and(php_truthy) {
            cover = environment.proxy_image_url(cover.as_deref(), "poster");
        }
        items.push(json!({
            "type": kind,
            "id": found.id,
            "name": found.name,
            "cover": cover,
            "tmdb_id": tmdb_id,
        }));
    }
    Ok(items)
}

/// A library title a TMDB id matched.
struct LibraryItem {
    id: i64,
    name: Option<String>,
    cover: Option<String>,
}

/// The playlist's movies with these TMDB ids (the output query's order, the last of a
/// repeated id winning, as `keyBy()` keeps it).
async fn library_movies(playlist: &Playlist, tmdb_ids: &[i64]) -> laravel::Result<HashMap<i64, LibraryItem>> {
    let mut found = HashMap::new();
    if tmdb_ids.is_empty() {
        return Ok(found);
    }
    let texts: Vec<String> = tmdb_ids.iter().map(i64::to_string).collect();
    let push_filter = |sql: &mut Sql| {
        sql.push(" and ");
        sql.in_texts("\"channels\".\"tmdb_id\"", &texts);
    };
    let statement = channels::query_with(
        playlist,
        Vod::Only,
        Options {
            filter: Some(&push_filter),
            ..Options::default()
        },
    )
    .await?;
    for row in statement.fetch_all().await? {
        let Some(tmdb_id) = row.try_get::<Option<String>, _>("tmdb_id")?.map(|id| numbers::int(&id)) else {
            continue;
        };
        let title_custom: Option<String> = row.try_get("title_custom")?;
        let title: Option<String> = row.try_get("title")?;
        let name: Option<String> = row.try_get("name")?;
        let logo: Option<String> = row.try_get("logo")?;
        let logo_internal: Option<String> = row.try_get("logo_internal")?;
        found.insert(
            tmdb_id,
            LibraryItem {
                id: row.try_get("id")?,
                name: title_custom.or(title).or(name),
                cover: logo.filter(|logo| php_truthy(logo)).or(logo_internal),
            },
        );
    }
    Ok(found)
}

/// The playlist's enabled series with these TMDB ids.
async fn library_series(playlist: &Playlist, tmdb_ids: &[i64]) -> laravel::Result<HashMap<i64, LibraryItem>> {
    let mut found = HashMap::new();
    if tmdb_ids.is_empty() {
        return Ok(found);
    }
    let texts: Vec<String> = tmdb_ids.iter().map(i64::to_string).collect();
    let custom = channels::is_custom_context(playlist);
    let mut sql = super::streams::series_relation(playlist, custom).await?;
    sql.push(" and \"series\".\"enabled\" = ").bool(true).push(" and ");
    sql.in_texts("\"series\".\"tmdb_id\"", &texts);
    for row in sql.fetch_all().await? {
        let Some(tmdb_id) = row.try_get::<Option<String>, _>("tmdb_id")?.map(|id| numbers::int(&id)) else {
            continue;
        };
        found.insert(
            tmdb_id,
            LibraryItem {
                id: row.try_get("id")?,
                name: row.try_get("name")?,
                cover: row.try_get("cover")?,
            },
        );
    }
    Ok(found)
}

/// `get_actor_filmography`.
pub async fn filmography(context: &Context) -> laravel::Result<Reply> {
    let person = context
        .input
        .get("person_id")
        .filter(|value| php::truthy(value) && php::is_numeric(value));
    let name = context.input.string("name").unwrap_or_default().trim().to_owned();
    if person.is_none() && name.is_empty() {
        return Ok(Reply::error(
            400,
            "person_id or name parameter is required for get_actor_filmography action",
        ));
    }
    let Some(config) = on_demand::tmdb_config(&context.settings) else {
        return Ok(Reply::error(404, "Actor not found"));
    };
    let mut person_id = person.map_or(0, php::int);
    if person_id <= 0 {
        person_id = crate::media::tmdb::people::search_person_id(&config, &name)
            .await?
            .unwrap_or(0);
    }
    if person_id <= 0 {
        return Ok(Reply::error(404, "Actor not found"));
    }
    let Some(mut person) = crate::media::tmdb::people::person_details(&config, person_id).await? else {
        return Ok(Reply::error(404, "Actor not found"));
    };
    let playlist = &context.login.playlist;
    let environment = Environment::new(context.root_url.clone(), context.settings.clone());
    if playlist.enable_logo_proxy
        && let Some(photo) = person
            .get("photo")
            .and_then(Value::as_str)
            .filter(|photo| !photo.is_empty())
            .map(str::to_owned)
    {
        person["photo"] = json!(environment.proxy_image_url(Some(&photo), "photo"));
    }
    let credits = crate::media::tmdb::people::combined_credits(&config, person_id).await?;
    let credits = filmography_library(context, credits, &environment).await?;
    Ok(Reply::ok(json!({ "person": person, "credits": credits })))
}

/// `resolveFilmographyLibraryMeta()`: each credit marked with the library title it matches.
async fn filmography_library(
    context: &Context,
    credits: Vec<Value>,
    environment: &Environment,
) -> laravel::Result<Vec<Value>> {
    let playlist = &context.login.playlist;
    let mut movie_ids = Vec::new();
    let mut series_ids = Vec::new();
    for credit in &credits {
        let tmdb_id = credit.get("tmdb_id").map_or(0, php::int);
        if tmdb_id == 0 {
            continue;
        }
        let list = if credit.get("media_type").and_then(Value::as_str) == Some("tv") {
            &mut series_ids
        } else {
            &mut movie_ids
        };
        if !list.contains(&tmdb_id) {
            list.push(tmdb_id);
        }
    }
    let movies = library_movies(playlist, &movie_ids).await?;
    let series = library_series(playlist, &series_ids).await?;
    Ok(credits
        .into_iter()
        .map(|mut credit| {
            let tmdb_id = credit.get("tmdb_id").map_or(0, php::int);
            let is_series = credit.get("media_type").and_then(Value::as_str) == Some("tv");
            let found = (tmdb_id != 0)
                .then(|| {
                    if is_series {
                        series.get(&tmdb_id)
                    } else {
                        movies.get(&tmdb_id)
                    }
                })
                .flatten();
            if playlist.enable_logo_proxy
                && let Some(poster) = credit
                    .get("poster_url")
                    .and_then(Value::as_str)
                    .filter(|url| !url.is_empty())
                    .map(str::to_owned)
            {
                credit["poster_url"] = json!(environment.proxy_image_url(Some(&poster), "poster"));
            }
            credit["in_library"] = json!(found.is_some());
            credit["local_id"] = found.map_or(Value::Null, |found| json!(found.id));
            credit
        })
        .collect())
}

/// A series as `get_series_info` reads it.
struct SeriesInfoRow {
    id: i64,
    playlist_id: Option<i64>,
    enabled: bool,
    import_batch_no: Option<String>,
    name: Option<String>,
    cover: Option<String>,
    plot: Option<String>,
    cast: Option<String>,
    director: Option<String>,
    genre: Option<String>,
    release_date: Option<String>,
    rating: Option<String>,
    backdrop_path: Option<Value>,
    youtube_trailer: Option<String>,
    metadata: Option<Value>,
    tmdb_id: Option<String>,
    imdb_id: Option<String>,
    category_id: Option<i64>,
    last_modified: Option<Timestamp>,
}

async fn series_info_row(id: i64) -> laravel::Result<Option<SeriesInfoRow>> {
    let mut sql = Sql::default();
    sql.push("select * from \"series\" where \"id\" = ").int(id);
    let rows = sql.fetch_all().await?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    Ok(Some(SeriesInfoRow {
        id,
        playlist_id: row.try_get("playlist_id")?,
        enabled: row.try_get::<Option<bool>, _>("enabled")?.unwrap_or(false),
        import_batch_no: row.try_get("import_batch_no")?,
        name: row.try_get("name")?,
        cover: row.try_get("cover")?,
        plot: row.try_get("plot")?,
        cast: row.try_get("cast")?,
        director: row.try_get("director")?,
        genre: row.try_get("genre")?,
        release_date: row.try_get("release_date")?,
        rating: row.try_get("rating")?,
        backdrop_path: row.try_get("backdrop_path")?,
        youtube_trailer: row.try_get("youtube_trailer")?,
        metadata: row.try_get("metadata")?,
        tmdb_id: row.try_get("tmdb_id")?,
        imdb_id: row.try_get("imdb_id")?,
        category_id: row.try_get("category_id")?,
        last_modified: wall_clock(row, "last_modified")?,
    }))
}

/// `get_series_info`.
pub async fn series(context: &Context) -> laravel::Result<Reply> {
    let playlist = &context.login.playlist;
    let Some(requested) = context
        .input
        .get("series_id")
        .filter(|value| php::truthy(value))
        .cloned()
    else {
        return Ok(Reply::error(
            400,
            "series_id parameter is required for get_series_info action",
        ));
    };
    let series_id = match php::to_string(&requested).trim().parse::<i64>() {
        Ok(id) => id,
        Err(_) => return Err(laravel::Error::msg("invalid input syntax for type bigint")),
    };

    // `$playlist->series()->where('enabled', true)->where('series.id', ...)`
    let custom = channels::is_custom_context(playlist);
    let mut sql = super::streams::series_relation(playlist, custom).await?;
    sql.push(" and \"series\".\"enabled\" = ")
        .bool(true)
        .push(" and \"series\".\"id\" = ")
        .int(series_id);
    if sql.fetch_all().await?.is_empty() {
        return Ok(Reply::error(404, "Series not found or not enabled"));
    }
    let Some(row) = series_info_row(series_id).await? else {
        return Ok(Reply::error(404, "Series not found or not enabled"));
    };

    let metadata = |row: &SeriesInfoRow, key: &str| {
        row.metadata
            .as_ref()
            .and_then(|m| m.get(key))
            .filter(|v| !v.is_null())
            .cloned()
    };
    let is_media_server = metadata(&row, "media_server_id").is_some_and(|value| php::truthy(&value));
    let is_dvr = row.import_batch_no.as_deref() == Some("dvr");
    if !is_media_server && !is_dvr {
        let auto = auto_fetch(playlist, "auto_fetch_series_metadata").await?;
        let fetched = on_demand::series(
            row.id,
            row.playlist_id.unwrap_or(0),
            row.enabled,
            SeriesFetch {
                refresh: !auto,
                dispatch_tmdb: auto,
                prefer_tmdb: context.settings.bool("tmdb_auto_enrich_on_fetch", false),
            },
            &context.settings,
            &context.timezone,
        )
        .await?;
        if fetched.is_err() {
            return Ok(server_error());
        }
    }
    if context.settings.bool("tmdb_auto_enrich_on_fetch", false) && on_demand::tmdb_config(&context.settings).is_some()
    {
        on_demand::enrich_now(Vec::new(), vec![row.id], &context.settings, &context.timezone).await?;
    }
    let Some(row) = series_info_row(series_id).await? else {
        return Ok(Reply::error(404, "Series not found or not enabled"));
    };
    Ok(Reply::ok(super::series_info::payload(context, &row.into()).await?))
}

impl From<SeriesInfoRow> for super::series_info::SeriesRow {
    fn from(row: SeriesInfoRow) -> Self {
        Self {
            id: row.id,
            import_batch_no: row.import_batch_no,
            name: row.name,
            cover: row.cover,
            plot: row.plot,
            cast: row.cast,
            director: row.director,
            genre: row.genre,
            release_date: row.release_date,
            rating: row.rating,
            backdrop_path: row.backdrop_path,
            youtube_trailer: row.youtube_trailer,
            metadata: row.metadata,
            tmdb_id: row.tmdb_id,
            imdb_id: row.imdb_id,
            category_id: row.category_id,
            last_modified: row.last_modified,
        }
    }
}
