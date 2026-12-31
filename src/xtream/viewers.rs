//! Viewer profiles and watch progress (`get_viewers`, `create_viewer`, `get_progress`,
//! `update_progress`, `get_series_progress`, `get_recently_watched`), and the viewer a request
//! acts for (`resolveContextViewer()`).

use std::collections::{BTreeMap, HashMap};

use laravel::db::{self, Builder, col};
use laravel::model::{create, update};
use laravel::time::Timestamp;
use serde_json::{Map, Value, json};

use super::{Context, Reply};
use crate::http::input::Input;
use crate::models::{Channel, Episode, PlaylistViewer, Series, ViewerWatchProgress, serialize_date};
use crate::playlist::output::m3u::Environment;
use crate::playlist::output::{Playlist, channels};
use crate::support::{app_time, json as php, numbers, strings};

/// `now()` as the editor writes it into a `timestamp without time zone` column.
pub(super) fn now(context: &Context) -> Timestamp {
    app_time::to_second(context.wall_clock())
}

/// The viewers of the request's playlist.
fn of_playlist(context: &Context) -> Builder<PlaylistViewer> {
    let playlist = &context.login.playlist;
    PlaylistViewer::query().filter(
        PlaylistViewer::viewerable_type.eq(playlist.kind.morph()) & PlaylistViewer::viewerable_id.eq(playlist.id),
    )
}

/// `resolveViewer()`: the playlist's viewer with this ULID, when the login may act for it (a
/// Playlist Auth only for its own, the owner and aliases only for theirs).
async fn viewer_by_ulid(context: &Context, ulid: &str) -> laravel::Result<Option<PlaylistViewer>> {
    let Some(viewer) = of_playlist(context)
        .filter(PlaylistViewer::ulid.eq(ulid))
        .first()
        .await?
    else {
        return Ok(None);
    };
    if context.login.is_guest() {
        let auth_id = context.login.playlist_auth.as_ref().map(|auth| auth.id);
        return Ok((auth_id.is_some() && viewer.playlist_auth_id == auth_id).then_some(viewer));
    }
    Ok(viewer.playlist_auth_id.is_none().then_some(viewer))
}

/// `resolveContextViewer()`: the requested viewer when the login may act for it, else the
/// login's own (`None` where `$request->input('viewer_id')` isn't a string the editor takes).
pub(super) async fn context_viewer(context: &Context) -> laravel::Result<Result<Option<PlaylistViewer>, Reply>> {
    if let Some(requested) = context.input.get("viewer_id").filter(|value| php::truthy(value)) {
        let ulid = match requested {
            Value::String(text) => text.clone(),
            Value::Number(number) => number.to_string(),
            Value::Bool(_) => "1".into(),
            // `resolveViewer(string $viewerUlid)` given an array
            _ => return Ok(Err(Reply::server_error())),
        };
        if let Some(viewer) = viewer_by_ulid(context, &ulid).await? {
            return Ok(Ok(Some(viewer)));
        }
    }
    Ok(Ok(own_viewer(context).await?))
}

/// `resolveOwnViewer()`: a Playlist Auth's viewer (made on first use), else the playlist's
/// admin viewer.
async fn own_viewer(context: &Context) -> laravel::Result<Option<PlaylistViewer>> {
    let playlist = &context.login.playlist;
    if context.login.is_guest()
        && let Some(auth) = &context.login.playlist_auth
    {
        if let Some(viewer) = of_playlist(context)
            .filter(PlaylistViewer::playlist_auth_id.eq(auth.id))
            .first()
            .await?
        {
            return Ok(Some(viewer));
        }
        let now = now(context);
        let viewer = create!(PlaylistViewer {
            ulid: laravel::str::ulid().to_string(),
            name: auth.name.clone().unwrap_or_default(),
            is_admin: false,
            playlist_auth_id: Some(auth.id),
            viewerable_type: playlist.kind.morph(),
            viewerable_id: playlist.id,
            created_at: Some(now),
            updated_at: Some(now),
        })
        .await?;
        return Ok(Some(viewer));
    }
    of_playlist(context)
        .filter(PlaylistViewer::is_admin.eq(true))
        .first()
        .await
}

/// The viewer, or the reply that ends the action.
async fn require_viewer(context: &Context) -> laravel::Result<Result<PlaylistViewer, Reply>> {
    Ok(match context_viewer(context).await? {
        Err(reply) => Err(reply),
        Ok(Some(viewer)) => Ok(viewer),
        Ok(None) => Err(Reply::error(404, "Viewer not found")),
    })
}

/// `get_viewers`: a Playlist Auth's own viewer, or the owner's profiles.
pub async fn viewers(context: &Context) -> laravel::Result<Reply> {
    if context.login.is_guest() {
        return Ok(match context_viewer(context).await? {
            Err(reply) => reply,
            Ok(viewer) => Reply::ok(json!(viewer.iter().map(PlaylistViewer::summary).collect::<Vec<_>>())),
        });
    }
    let viewers = of_playlist(context)
        .filter(PlaylistViewer::playlist_auth_id.is_null())
        .order_by(PlaylistViewer::is_admin.desc())
        .order_by(PlaylistViewer::name.asc())
        .get()
        .await?;
    Ok(Reply::ok(json!(
        viewers.iter().map(PlaylistViewer::summary).collect::<Vec<_>>()
    )))
}

/// `create_viewer`.
pub async fn create_viewer(context: &Context) -> laravel::Result<Reply> {
    let name = strings::trim(&context.input.string("name").unwrap_or_default()).to_owned();
    if name.is_empty() {
        return Ok(Reply::error(400, "name parameter is required"));
    }
    let playlist = &context.login.playlist;
    let now = now(context);
    let viewer = create!(PlaylistViewer {
        ulid: laravel::str::ulid().to_string(),
        name,
        is_admin: false,
        viewerable_type: playlist.kind.morph(),
        viewerable_id: playlist.id,
        created_at: Some(now),
        updated_at: Some(now),
    })
    .await?;
    Ok(Reply::ok(viewer.summary()))
}

/// `(int) $request->input($key)`.
fn int_input(input: &Input, key: &str) -> i64 {
    input.get(key).map_or(0, php::int)
}

/// `$request->input($key) ? (int) $request->input($key) : null`.
fn optional_int(input: &Input, key: &str) -> Option<i64> {
    input.get(key).filter(|value| php::truthy(value)).map(php::int)
}

/// `$request->input($key)` stored in a text column.
fn text_input(input: &Input, key: &str) -> Option<String> {
    input.get(key).filter(|value| !value.is_null()).map(php::to_string)
}

/// `get_progress`.
pub async fn progress(context: &Context) -> laravel::Result<Reply> {
    let content_type = context.input.get("content_type").filter(|value| php::truthy(value));
    let stream_id = int_input(&context.input, "stream_id");
    let (Some(content_type), true) = (content_type, stream_id != 0) else {
        return Ok(Reply::error(400, "content_type and stream_id are required"));
    };
    let content_type = php::to_string(content_type);
    let viewer = match require_viewer(context).await? {
        Ok(viewer) => viewer,
        Err(reply) => return Ok(reply),
    };
    let found = ViewerWatchProgress::query()
        .filter(
            ViewerWatchProgress::playlist_viewer_id.eq(viewer.id)
                & ViewerWatchProgress::content_type.eq(content_type)
                & ViewerWatchProgress::stream_id.eq(stream_id),
        )
        .first()
        .await?;
    // `response()->json(null)` is an empty object
    Ok(Reply::ok(found.map_or_else(
        || json!({}),
        |progress| Value::Object(progress.to_array(&context.timezone)),
    )))
}

/// `update_progress`: the viewer's position in an item, a live channel's watch count, or an
/// AIOStreams item with its metadata; movies and episodes then remember their TMDB id and
/// queue the login's watch history pushes.
pub async fn update_progress(context: &Context) -> laravel::Result<Reply> {
    let content_type = context
        .input
        .get("content_type")
        .filter(|value| php::truthy(value))
        .map(php::to_string);
    let aio_item_id = context
        .input
        .get("aio_item_id")
        .filter(|value| php::truthy(value))
        .map(php::to_string);
    let is_aio = context.input.get("content_type") == Some(&json!("aiostreams"));
    let stream_id = if is_aio {
        0
    } else {
        int_input(&context.input, "stream_id")
    };
    let Some(content_type) = content_type.filter(|_| (is_aio && aio_item_id.is_some()) || (!is_aio && stream_id != 0))
    else {
        return Ok(Reply::error(
            400,
            "content_type and (stream_id or aio_item_id) are required",
        ));
    };
    let viewer = match require_viewer(context).await? {
        Ok(viewer) => viewer,
        Err(reply) => return Ok(reply),
    };

    // A recording resumes against its own id: one this login can list
    if content_type == "dvr_recording" && !can_reach_recording(context, stream_id).await? {
        return Ok(Reply::error(404, "Recording not found"));
    }
    if !is_aio
        && content_type != "dvr_recording"
        && is_outside_playlist(&context.login.playlist, &content_type, stream_id).await?
    {
        return Ok(Reply::error(404, "Item not found"));
    }

    Ok(Reply::ok(
        save_progress(&viewer, &context.input, now(context), &context.timezone).await?,
    ))
}

/// What `update_progress` saves for a viewer, which the UI's player shares (the panel's
/// `WatchProgressController::update()`): the body it answers with.
pub async fn save_progress(
    viewer: &PlaylistViewer,
    input: &Input,
    now: Timestamp,
    timezone: &laravel::time::tz::TimeZone,
) -> laravel::Result<Value> {
    let content_type = input
        .get("content_type")
        .filter(|value| php::truthy(value))
        .map(php::to_string)
        .unwrap_or_default();
    let aio_item_id = input
        .get("aio_item_id")
        .filter(|value| php::truthy(value))
        .map(php::to_string);
    let is_aio = input.get("content_type") == Some(&json!("aiostreams"));
    let stream_id = if is_aio { 0 } else { int_input(input, "stream_id") };

    let position = input.get("position_seconds").map_or(0, php::int) as i32;
    let duration = input
        .get("duration_seconds")
        .filter(|value| !value.is_null())
        .map(|value| php::int(value) as i32);
    let series_id = optional_int(input, "series_id");
    let season = optional_int(input, "season_number").map(|season| season as i16);
    let episode = optional_int(input, "episode_number").map(|episode| episode as i16);
    let mut completed = input.boolean("completed");
    if !completed && let Some(duration) = duration.filter(|duration| *duration > 0) {
        completed = f64::from(position) >= f64::from(duration) * 0.9;
    }

    if is_aio {
        let aio_item_id = aio_item_id.unwrap_or_default();
        let aio_integration_id = optional_int(input, "aio_integration_id").map(|id| id as i32);
        let existing = ViewerWatchProgress::query()
            .filter(
                ViewerWatchProgress::playlist_viewer_id.eq(viewer.id)
                    & ViewerWatchProgress::aio_item_id.eq(aio_item_id.clone()),
            )
            .first()
            .await?;
        let values = AioValues {
            aio_integration_id,
            title: text_input(input, "title"),
            episode_title: text_input(input, "episode_title"),
            thumbnail_url: text_input(input, "thumbnail_url"),
            backdrop_url: text_input(input, "backdrop_url"),
            rating: text_input(input, "rating"),
            year: text_input(input, "year"),
            plot: text_input(input, "plot"),
        };
        let body = match existing {
            Some(mut progress) => {
                let dirty = progress.last_watched_at != now
                    || progress.content_type != "aiostreams"
                    || progress.aio_integration_id != values.aio_integration_id
                    || progress.title != values.title
                    || progress.episode_title != values.episode_title
                    || progress.thumbnail_url != values.thumbnail_url
                    || progress.backdrop_url != values.backdrop_url
                    || progress.rating != values.rating
                    || progress.year != values.year
                    || progress.plot != values.plot
                    || progress.season_number != season
                    || progress.episode_number != episode
                    || progress.position_seconds != position
                    || progress.duration_seconds != duration
                    || progress.completed != completed;
                if dirty {
                    update!(ViewerWatchProgress::query().filter(ViewerWatchProgress::id.eq(progress.id)) {
                        last_watched_at: now,
                        content_type: "aiostreams",
                        aio_integration_id: values.aio_integration_id,
                        title: values.title.clone(),
                        episode_title: values.episode_title.clone(),
                        thumbnail_url: values.thumbnail_url.clone(),
                        backdrop_url: values.backdrop_url.clone(),
                        rating: values.rating.clone(),
                        year: values.year.clone(),
                        plot: values.plot.clone(),
                        season_number: season,
                        episode_number: episode,
                        position_seconds: position,
                        duration_seconds: duration,
                        completed,
                        updated_at: Some(now),
                    })
                    .await?;
                    progress.last_watched_at = now;
                    progress.content_type = "aiostreams".into();
                    progress.aio_integration_id = values.aio_integration_id;
                    progress.title = values.title;
                    progress.episode_title = values.episode_title;
                    progress.thumbnail_url = values.thumbnail_url;
                    progress.backdrop_url = values.backdrop_url;
                    progress.rating = values.rating;
                    progress.year = values.year;
                    progress.plot = values.plot;
                    progress.season_number = season;
                    progress.episode_number = episode;
                    progress.position_seconds = position;
                    progress.duration_seconds = duration;
                    progress.completed = completed;
                    progress.updated_at = Some(now);
                }
                Value::Object(progress.to_array(timezone))
            }
            None => {
                let created = create!(ViewerWatchProgress {
                    playlist_viewer_id: viewer.id,
                    aio_item_id: Some(aio_item_id.clone()),
                    last_watched_at: now,
                    content_type: "aiostreams",
                    aio_integration_id: values.aio_integration_id,
                    title: values.title.clone(),
                    episode_title: values.episode_title.clone(),
                    thumbnail_url: values.thumbnail_url.clone(),
                    backdrop_url: values.backdrop_url.clone(),
                    rating: values.rating.clone(),
                    year: values.year.clone(),
                    plot: values.plot.clone(),
                    season_number: season,
                    episode_number: episode,
                    position_seconds: position,
                    duration_seconds: duration,
                    completed,
                    created_at: Some(now),
                    updated_at: Some(now),
                })
                .await?;
                // A new model holds only what it was created with, then its timestamps and id
                let mut body = Map::new();
                body.insert("playlist_viewer_id".into(), json!(viewer.id));
                body.insert("aio_item_id".into(), json!(aio_item_id));
                body.insert("last_watched_at".into(), serialize_date(Some(now), timezone));
                body.insert("content_type".into(), json!("aiostreams"));
                body.insert("aio_integration_id".into(), json!(values.aio_integration_id));
                body.insert("title".into(), raw_input(input, "title"));
                body.insert("episode_title".into(), raw_input(input, "episode_title"));
                body.insert("thumbnail_url".into(), raw_input(input, "thumbnail_url"));
                body.insert("backdrop_url".into(), raw_input(input, "backdrop_url"));
                body.insert("rating".into(), raw_input(input, "rating"));
                body.insert("year".into(), raw_input(input, "year"));
                body.insert("plot".into(), raw_input(input, "plot"));
                body.insert("season_number".into(), json!(season));
                body.insert("episode_number".into(), json!(episode));
                body.insert("position_seconds".into(), json!(position));
                body.insert("duration_seconds".into(), json!(duration));
                body.insert("completed".into(), json!(completed));
                body.insert("updated_at".into(), serialize_date(Some(now), timezone));
                body.insert("created_at".into(), serialize_date(Some(now), timezone));
                body.insert("id".into(), json!(created.id));
                Value::Object(body)
            }
        };
        return Ok(body);
    }

    if content_type == "live" {
        let existing = ViewerWatchProgress::query()
            .filter(
                ViewerWatchProgress::playlist_viewer_id.eq(viewer.id)
                    & ViewerWatchProgress::content_type.eq("live")
                    & ViewerWatchProgress::stream_id.eq(stream_id),
            )
            .first()
            .await?;
        let body = match existing {
            Some(progress) => {
                // `increment('watch_count')`, then `update(['last_watched_at' => now()])`, then
                // `fresh()`
                update!(ViewerWatchProgress::query().filter(ViewerWatchProgress::id.eq(progress.id)) {
                    watch_count += 1,
                    updated_at: Some(now),
                })
                .await?;
                if progress.last_watched_at != now {
                    update!(ViewerWatchProgress::query().filter(ViewerWatchProgress::id.eq(progress.id)) {
                        last_watched_at: now,
                        updated_at: Some(now),
                    })
                    .await?;
                }
                let fresh = ViewerWatchProgress::query()
                    .filter(ViewerWatchProgress::id.eq(progress.id))
                    .first()
                    .await?;
                fresh.map_or(Value::Null, |fresh| Value::Object(fresh.to_array(timezone)))
            }
            None => {
                let created = create!(ViewerWatchProgress {
                    playlist_viewer_id: viewer.id,
                    content_type: "live",
                    stream_id: Some(stream_id),
                    watch_count: 1,
                    last_watched_at: now,
                    created_at: Some(now),
                    updated_at: Some(now),
                })
                .await?;
                json!({
                    "playlist_viewer_id": viewer.id,
                    "content_type": "live",
                    "stream_id": stream_id,
                    "watch_count": 1,
                    "last_watched_at": serialize_date(Some(now), timezone),
                    "updated_at": serialize_date(Some(now), timezone),
                    "created_at": serialize_date(Some(now), timezone),
                    "id": created.id,
                })
            }
        };
        return Ok(body);
    }

    let existing = ViewerWatchProgress::query()
        .filter(
            ViewerWatchProgress::playlist_viewer_id.eq(viewer.id)
                & ViewerWatchProgress::content_type.eq(content_type.clone())
                & ViewerWatchProgress::stream_id.eq(stream_id),
        )
        .first()
        .await?;
    let (mut progress, mut body) = match existing {
        Some(mut progress) => {
            let dirty = progress.last_watched_at != now
                || progress.series_id != series_id
                || progress.season_number != season
                || progress.episode_number != episode
                || progress.position_seconds != position
                || progress.duration_seconds != duration
                || progress.completed != completed;
            if dirty {
                update!(ViewerWatchProgress::query().filter(ViewerWatchProgress::id.eq(progress.id)) {
                    last_watched_at: now,
                    series_id,
                    season_number: season,
                    episode_number: episode,
                    position_seconds: position,
                    duration_seconds: duration,
                    completed,
                    updated_at: Some(now),
                })
                .await?;
                progress.last_watched_at = now;
                progress.series_id = series_id;
                progress.season_number = season;
                progress.episode_number = episode;
                progress.position_seconds = position;
                progress.duration_seconds = duration;
                progress.completed = completed;
                progress.updated_at = Some(now);
            }
            let body = progress.to_array(timezone);
            (progress, body)
        }
        None => {
            let created = create!(ViewerWatchProgress {
                playlist_viewer_id: viewer.id,
                content_type: content_type.clone(),
                stream_id: Some(stream_id),
                last_watched_at: now,
                series_id,
                season_number: season,
                episode_number: episode,
                position_seconds: position,
                duration_seconds: duration,
                completed,
                created_at: Some(now),
                updated_at: Some(now),
            })
            .await?;
            let mut body = Map::new();
            body.insert("playlist_viewer_id".into(), json!(viewer.id));
            body.insert("content_type".into(), json!(content_type));
            body.insert("stream_id".into(), json!(stream_id));
            body.insert("last_watched_at".into(), serialize_date(Some(now), timezone));
            body.insert("series_id".into(), json!(series_id));
            body.insert("season_number".into(), json!(season));
            body.insert("episode_number".into(), json!(episode));
            body.insert("position_seconds".into(), json!(position));
            body.insert("duration_seconds".into(), json!(duration));
            body.insert("completed".into(), json!(completed));
            body.insert("updated_at".into(), serialize_date(Some(now), timezone));
            body.insert("created_at".into(), serialize_date(Some(now), timezone));
            body.insert("id".into(), json!(created.id));
            (created, body)
        }
    };

    // Movies and episodes: their TMDB id, so the row can be relinked if its item is
    // recreated, then the login's watch history pushes
    if content_type != "dvr_recording" {
        if let Some(tmdb_id) = backfill_tmdb_id(&progress, now).await? {
            progress.tmdb_id = Some(tmdb_id);
            body.insert("tmdb_id".into(), json!(tmdb_id));
            body.insert("updated_at".into(), serialize_date(Some(now), timezone));
        }
        let client_providers = crate::media::watch_history::parse_client_providers(input.get("client_scrobblers"));
        crate::jobs::queue_watch_history_pushes(&progress, viewer.playlist_auth_id, &client_providers).await?;
    }
    Ok(Value::Object(body))
}

/// What an AIOStreams progress update sets.
struct AioValues {
    aio_integration_id: Option<i32>,
    title: Option<String>,
    episode_title: Option<String>,
    thumbnail_url: Option<String>,
    backdrop_url: Option<String>,
    rating: Option<String>,
    year: Option<String>,
    plot: Option<String>,
}

/// `$request->input($key)` as the new model holds it.
fn raw_input(input: &Input, key: &str) -> Value {
    input.get(key).cloned().unwrap_or(Value::Null)
}

/// `canReachDvrRecording()`: the recording is on a DVR setting the playlist uses and is one
/// the login may reach.
async fn can_reach_recording(context: &Context, recording_id: i64) -> laravel::Result<bool> {
    let Some(playlist) = super::features::effective_playlist(&context.login.playlist).await? else {
        return Ok(false);
    };
    let setting_ids = super::features::dvr_setting_ids(&playlist).await?;
    if setting_ids.is_empty() {
        return Ok(false);
    }
    let auth_id = context.login.playlist_auth.as_ref().map(|auth| auth.id);
    let scope = super::features::recording_scope(&context.login.playlist, auth_id, "").await?;
    db::table("dvr_recordings")
        .filter(col("id").eq(recording_id) & col("dvr_setting_id").is_in(setting_ids))
        .when_some(scope, |query, scope| query.filter(scope))
        .exists()
        .await
}

/// Whose items a progress row may point at: what a login's playlist serves or, for the sweeps
/// over a user's playlists, their whole library. A row can name any id, so what it shows, and
/// what it's relinked to, is looked up through this.
enum Library<'a> {
    Playlist(&'a Playlist),
    Owner(i64),
}

impl Library<'_> {
    /// Its channels and movies.
    async fn channels(&self) -> laravel::Result<Builder> {
        Ok(match self {
            Self::Playlist(playlist) => channels::related(playlist).await?,
            Self::Owner(user_id) => db::table("channels")
                .filter(col("channels.user_id").eq(*user_id) & col("channels.is_aio_failover_clone").eq(false)),
        })
    }

    /// The ids of its series.
    async fn series_ids(&self) -> laravel::Result<Builder> {
        let series = match self {
            Self::Playlist(playlist) => {
                super::streams_series_relation(playlist, channels::is_custom_context(playlist)).await?
            }
            Self::Owner(user_id) => db::table("series").filter(col("series.user_id").eq(*user_id)),
        };
        Ok(series.select(["series.id"]))
    }

    /// Its episodes.
    async fn episodes(&self) -> laravel::Result<Builder<Episode>> {
        Ok(Episode::query()
            .filter(Episode::is_aio_failover_clone.eq(false) & Episode::series_id.is_in(self.series_ids().await?)))
    }
}

/// Whether an id names a channel or episode that isn't one of the playlist's. An id that no
/// longer exists isn't outside: its row is relinked to the item's new id (`ensure_linked`).
async fn is_outside_playlist(playlist: &Playlist, content_type: &str, stream_id: i64) -> laravel::Result<bool> {
    let library = Library::Playlist(playlist);
    if content_type == "episode" {
        return Ok(episode(stream_id).await?.is_some()
            && !library
                .episodes()
                .await?
                .filter(Episode::id.eq(stream_id))
                .exists()
                .await?);
    }
    let listed = library
        .channels()
        .await?
        .filter(col("channels.id").eq(stream_id))
        .exists()
        .await?;
    Ok(!listed
        && Channel::query()
            .filter(Channel::id.eq(stream_id) & Channel::is_aio_failover_clone.eq(false))
            .exists()
            .await?)
}

/// `Channel::getTmdbId()` of a movie by id (`null` when the channel is gone).
async fn channel_tmdb_id(channel_id: i64) -> laravel::Result<Option<i64>> {
    #[derive(db::FromRow)]
    struct Ids {
        tmdb_id: Option<String>,
        info: Option<Value>,
        movie_data: Option<Value>,
    }
    let found: Option<Ids> = db::table("channels")
        .filter(col("id").eq(channel_id) & col("is_aio_failover_clone").eq(false))
        .select(["tmdb_id", "info", "movie_data"])
        .first()
        .await?;
    Ok(found.and_then(|ids| {
        let field = |value: &Option<Value>, key: &str| {
            value
                .as_ref()
                .and_then(|value| value.get(key))
                .filter(|found| !found.is_null())
                .cloned()
        };
        ids.tmdb_id
            .map(|id| json!(numbers::int(&id)))
            .or_else(|| field(&ids.info, "tmdb_id"))
            .or_else(|| field(&ids.info, "tmdb"))
            .or_else(|| field(&ids.movie_data, "tmdb_id"))
            .or_else(|| field(&ids.movie_data, "tmdb"))
            .map(|id| php::int(&id))
    }))
}

/// `WatchProgressLinker::backfillTmdbId()`: the item's TMDB id on a row without one, when the
/// item has one. The id it stored.
async fn backfill_tmdb_id(progress: &ViewerWatchProgress, now: Timestamp) -> laravel::Result<Option<i64>> {
    if progress.tmdb_id.is_some_and(|id| id != 0) {
        return Ok(None);
    }
    let tmdb_id = match (progress.content_type.as_str(), progress.stream_id) {
        ("vod", Some(id)) => channel_tmdb_id(id).await?,
        ("episode", Some(id)) => episode(id).await?.and_then(|episode| episode.tmdb_id).map(i64::from),
        _ => None,
    };
    let Some(tmdb_id) = tmdb_id.filter(|id| *id != 0) else {
        return Ok(None);
    };
    update!(ViewerWatchProgress::query().filter(ViewerWatchProgress::id.eq(progress.id)) {
        tmdb_id: Some(tmdb_id),
        updated_at: Some(now),
    })
    .await?;
    Ok(Some(tmdb_id))
}

/// An episode by id (the model's clone scope applied).
async fn episode(id: i64) -> laravel::Result<Option<Episode>> {
    Episode::query()
        .filter(Episode::id.eq(id) & Episode::is_aio_failover_clone.eq(false))
        .first()
        .await
}

/// `get_series_progress`: the viewer's episodes of a series, by season and episode.
pub async fn series_progress(context: &Context) -> laravel::Result<Reply> {
    let series_id = int_input(&context.input, "series_id");
    if series_id == 0 {
        return Ok(Reply::error(400, "series_id is required"));
    }
    let viewer = match require_viewer(context).await? {
        Ok(viewer) => viewer,
        Err(reply) => return Ok(reply),
    };
    let rows = ViewerWatchProgress::query()
        .filter(
            ViewerWatchProgress::playlist_viewer_id.eq(viewer.id)
                & ViewerWatchProgress::content_type.eq("episode")
                & ViewerWatchProgress::series_id.eq(series_id),
        )
        .order_by(ViewerWatchProgress::season_number.asc())
        .order_by(ViewerWatchProgress::episode_number.asc())
        .order_by(ViewerWatchProgress::stream_id.asc())
        .get()
        .await?;
    let listed: Vec<Value> = rows
        .iter()
        .map(|row| {
            json!({
                "stream_id": row.stream_id,
                "season_number": row.season_number,
                "episode_number": row.episode_number,
                "position_seconds": row.position_seconds,
                "duration_seconds": row.duration_seconds,
                "completed": row.completed,
                "last_watched_at": serialize_date(Some(row.last_watched_at), &context.timezone),
            })
        })
        .collect();
    Ok(Reply::ok(json!(listed)))
}

/// A movie or live channel as recently watched reads it.
#[derive(Clone, db::FromRow)]
struct WatchedChannel {
    id: i64,
    title: Option<String>,
    name: Option<String>,
    logo: Option<String>,
    logo_internal: Option<String>,
    rating: Option<String>,
    year: Option<String>,
    info: Option<Value>,
}

/// A progress row with the items it points at.
struct Watched {
    progress: ViewerWatchProgress,
    channel: Option<WatchedChannel>,
    episode: Option<Episode>,
    series: Option<Series>,
}

impl Watched {
    /// The rows with their items, as far as the library has them.
    async fn load(rows: Vec<ViewerWatchProgress>, library: &Library<'_>) -> laravel::Result<Vec<Self>> {
        let (mut channel_ids, mut episode_ids) = (Vec::new(), Vec::new());
        for row in &rows {
            match row.content_type.as_str() {
                "aiostreams" | "dvr_recording" => {}
                "episode" => episode_ids.extend(row.stream_id),
                _ => channel_ids.extend(row.stream_id),
            }
        }
        let mut channels = HashMap::new();
        if !channel_ids.is_empty() {
            let found: Vec<WatchedChannel> = library
                .channels()
                .await?
                .filter(col("channels.id").is_in(channel_ids))
                .select([
                    "channels.id",
                    "channels.title",
                    "channels.name",
                    "channels.logo",
                    "channels.logo_internal",
                    "channels.rating",
                    "channels.year",
                    "channels.info",
                ])
                .get()
                .await?;
            channels.extend(found.into_iter().map(|channel| (channel.id, channel)));
        }
        let mut episodes = HashMap::new();
        let mut series = HashMap::new();
        if !episode_ids.is_empty() {
            let found = library
                .episodes()
                .await?
                .filter(Episode::id.is_in(episode_ids))
                .get()
                .await?;
            let series_ids: Vec<i64> = found.iter().filter_map(|episode| episode.series_id).collect();
            let shows = Series::query().filter(Series::id.is_in(series_ids)).get().await?;
            episodes.extend(found.into_iter().map(|episode| (episode.id, episode)));
            series.extend(shows.into_iter().map(|series| (series.id, series)));
        }
        Ok(rows
            .into_iter()
            .map(|progress| {
                let is_episode = progress.content_type == "episode";
                let id = progress.stream_id.unwrap_or(0);
                let episode = episodes.get(&id).filter(|_| is_episode).cloned();
                Self {
                    channel: channels.get(&id).filter(|_| !is_episode).cloned(),
                    series: episode
                        .as_ref()
                        .and_then(|episode| episode.series_id)
                        .and_then(|id| series.get(&id))
                        .cloned(),
                    episode,
                    progress,
                }
            })
            .collect())
    }

    /// The row's items again, once it points at another one.
    async fn reload(&mut self, library: &Library<'_>) -> laravel::Result<()> {
        if let Some(fresh) = Self::load(vec![self.progress.clone()], library).await?.pop() {
            *self = fresh;
        }
        Ok(())
    }

    /// `isResolvableWatchProgressRow()`.
    fn resolvable(&self) -> bool {
        match self.progress.content_type.as_str() {
            "vod" => self.channel.is_some(),
            "episode" => self.episode.is_some(),
            _ => true,
        }
    }
}

/// The item a stale row's TMDB id (or, for an episode, its series and numbers) points at now
/// (`findChannel()` and `findEpisode()`).
enum Replacement {
    Channel(i64),
    Episode(Box<Episode>),
}

impl Replacement {
    fn id(&self) -> i64 {
        match self {
            Replacement::Channel(id) => *id,
            Replacement::Episode(episode) => episode.id,
        }
    }
}

async fn find_replacement(
    progress: &ViewerWatchProgress,
    library: &Library<'_>,
) -> laravel::Result<Option<Replacement>> {
    let tmdb_id = progress.tmdb_id.filter(|id| *id != 0);
    match progress.content_type.as_str() {
        "vod" => {
            let Some(tmdb_id) = tmdb_id else {
                return Ok(None);
            };
            let found: Option<(i64,)> = library
                .channels()
                .await?
                .filter(col("channels.is_vod").eq(true) & col("channels.tmdb_id").eq(tmdb_id.to_string()))
                .select(["channels.id"])
                .first()
                .await?;
            Ok(found.map(|(id,)| Replacement::Channel(id)))
        }
        "episode" => {
            let mut found = match tmdb_id {
                Some(tmdb_id) => {
                    library
                        .episodes()
                        .await?
                        .filter(Episode::tmdb_id.eq(tmdb_id as i32))
                        .first()
                        .await?
                }
                None => None,
            };
            if found.is_none()
                && let (Some(series_id), Some(season), Some(number)) = (
                    progress.series_id.filter(|id| *id != 0),
                    progress.season_number,
                    progress.episode_number,
                )
            {
                found = library
                    .episodes()
                    .await?
                    .filter(
                        Episode::series_id.eq(series_id)
                            & Episode::season.eq(i32::from(season))
                            & Episode::episode_num.eq(i32::from(number)),
                    )
                    .first()
                    .await?;
            }
            Ok(found.map(|episode| Replacement::Episode(Box::new(episode))))
        }
        _ => Ok(None),
    }
}

/// `WatchProgressLinker::ensureLinked()`: a movie or episode row whose item is gone from the
/// library points at the item that replaced it (by TMDB id, or for an episode its series and
/// numbers).
async fn ensure_linked(watched: &mut Watched, library: &Library<'_>, now: Timestamp) -> laravel::Result<()> {
    let progress = &mut watched.progress;
    match progress.content_type.as_str() {
        "episode" if watched.episode.is_some() => {
            // `repairSeriesId()`
            let series_id = watched
                .episode
                .as_ref()
                .and_then(|episode| episode.series_id)
                .unwrap_or(0);
            if series_id != 0 && progress.series_id != Some(series_id) {
                update!(ViewerWatchProgress::query().filter(ViewerWatchProgress::id.eq(progress.id)) {
                    series_id: Some(series_id),
                    updated_at: Some(now),
                })
                .await?;
                progress.series_id = Some(series_id);
                progress.updated_at = Some(now);
            }
        }
        "vod" if watched.channel.is_none() => {
            let Some(Replacement::Channel(found)) = find_replacement(progress, library).await? else {
                return Ok(());
            };
            if conflicts(progress, found).await? {
                return Ok(());
            }
            update!(ViewerWatchProgress::query().filter(ViewerWatchProgress::id.eq(progress.id)) {
                stream_id: Some(found),
                updated_at: Some(now),
            })
            .await?;
            progress.stream_id = Some(found);
            progress.updated_at = Some(now);
            watched.reload(library).await?;
        }
        "episode" => {
            let Some(Replacement::Episode(found)) = find_replacement(progress, library).await? else {
                return Ok(());
            };
            if conflicts(progress, found.id).await? {
                return Ok(());
            }
            let season = progress.season_number.or(found.season.map(|season| season as i16));
            let number = progress
                .episode_number
                .or(found.episode_num.map(|number| number as i16));
            update!(ViewerWatchProgress::query().filter(ViewerWatchProgress::id.eq(progress.id)) {
                stream_id: Some(found.id),
                series_id: found.series_id,
                season_number: season,
                episode_number: number,
                updated_at: Some(now),
            })
            .await?;
            progress.stream_id = Some(found.id);
            progress.series_id = found.series_id;
            progress.season_number = season;
            progress.episode_number = number;
            progress.updated_at = Some(now);
            watched.reload(library).await?;
        }
        _ => {}
    }
    Ok(())
}

/// What a relink sweep found (`preview()`) or did (`pruneOrphaned()`).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct RelinkCounts {
    pub checked: usize,
    pub backfilled: usize,
    pub relinked: usize,
    pub deleted: usize,
}

/// `resolveOrphanAction()`: what a sweep does with a row `ensure_linked()` couldn't fix.
async fn orphan_action(progress: &ViewerWatchProgress, library: &Library<'_>) -> laravel::Result<&'static str> {
    Ok(match find_replacement(progress, library).await? {
        Some(found) if conflicts(progress, found.id()).await? => "delete",
        Some(_) => "relink",
        None if progress.stream_id.is_none() => "keep",
        None => "delete",
    })
}

/// `WatchProgressLinker::pruneOrphaned()` (or, without `apply`, `preview()`) over the movie and
/// episode rows of the viewers given, each with its playlist's owner: backfill the TMDB id of a
/// row that resolves, relink a stale one, and delete one that can't be relinked (keeping a row
/// added by hand for a title not in the library yet).
pub async fn relink_watch_progress(
    viewers: &HashMap<i64, i64>,
    apply: bool,
    now: Timestamp,
) -> laravel::Result<RelinkCounts> {
    let mut counts = RelinkCounts::default();
    let ids: Vec<i64> = viewers.keys().copied().collect();
    let mut after = 0;
    loop {
        // Keyset pages rather than every row at once (`cursor()`)
        let page = ViewerWatchProgress::query()
            .filter(
                ViewerWatchProgress::content_type.is_in(vec!["vod", "episode"])
                    & ViewerWatchProgress::playlist_viewer_id.is_in(ids.clone())
                    & ViewerWatchProgress::id.gt(after),
            )
            .order_by(ViewerWatchProgress::id.asc())
            .limit(500)
            .get()
            .await?;
        let Some(last) = page.last() else {
            break;
        };
        after = last.id;
        counts.checked += page.len();
        let mut by_owner: BTreeMap<i64, Vec<ViewerWatchProgress>> = BTreeMap::new();
        for progress in page {
            if let Some(&user_id) = viewers.get(&progress.playlist_viewer_id) {
                by_owner.entry(user_id).or_default().push(progress);
            }
        }
        for (user_id, rows) in by_owner {
            let library = Library::Owner(user_id);
            for watched in Watched::load(rows, &library).await? {
                relink(watched, &library, apply, now, &mut counts).await?;
            }
        }
    }
    Ok(counts)
}

/// One row of the sweep.
async fn relink(
    mut watched: Watched,
    library: &Library<'_>,
    apply: bool,
    now: Timestamp,
    counts: &mut RelinkCounts,
) -> laravel::Result<()> {
    if watched.resolvable() {
        let missing_tmdb = watched.progress.tmdb_id.is_none_or(|id| id == 0);
        if missing_tmdb && (!apply || backfill_tmdb_id(&watched.progress, now).await?.is_some()) {
            counts.backfilled += 1;
        }
        return Ok(());
    }
    if !apply {
        match orphan_action(&watched.progress, library).await? {
            "relink" => counts.relinked += 1,
            "delete" => counts.deleted += 1,
            _ => {}
        }
        return Ok(());
    }
    ensure_linked(&mut watched, library, now).await?;
    if watched.resolvable() {
        counts.relinked += 1;
    } else if orphan_action(&watched.progress, library).await? != "keep" {
        ViewerWatchProgress::query()
            .filter(ViewerWatchProgress::id.eq(watched.progress.id))
            .delete()
            .await?;
        counts.deleted += 1;
    }
    Ok(())
}

/// `conflictsWithExistingRow()`: the viewer already has a row for that item.
async fn conflicts(progress: &ViewerWatchProgress, stream_id: i64) -> laravel::Result<bool> {
    ViewerWatchProgress::query()
        .filter(
            ViewerWatchProgress::playlist_viewer_id.eq(progress.playlist_viewer_id)
                & ViewerWatchProgress::content_type.eq(progress.content_type.clone())
                & ViewerWatchProgress::stream_id.eq(stream_id)
                & ViewerWatchProgress::id.ne(progress.id),
        )
        .exists()
        .await
}

/// `extractFirstUrl()`: the first entry of a list (or of a JSON-encoded one), or the text.
fn first_url(value: Option<&Value>) -> Option<Value> {
    match value? {
        Value::Array(items) => items.first().cloned().filter(|first| !first.is_null()),
        Value::Object(items) => items.get("0").cloned().filter(|first| !first.is_null()),
        Value::String(text) if php::truthy(&json!(text)) => match serde_json::from_str::<Value>(text) {
            Ok(Value::Array(items)) => items.first().cloned().filter(|first| !first.is_null()),
            Ok(Value::Object(items)) => items.get("0").cloned().filter(|first| !first.is_null()),
            _ => Some(json!(text)),
        },
        _ => None,
    }
}

/// `$array[$key] ?? null` of a decoded JSON column.
fn field(value: Option<&Value>, key: &str) -> Option<Value> {
    value
        .filter(|value| value.is_object())
        .and_then(|value| value.get(key))
        .filter(|found| !found.is_null())
        .cloned()
}

/// `get_recently_watched`.
pub async fn recently_watched(context: &Context) -> laravel::Result<Reply> {
    let viewer = match require_viewer(context).await? {
        Ok(viewer) => viewer,
        Err(reply) => return Ok(reply),
    };
    let kind = context.input.get("type").cloned().unwrap_or(Value::Null);
    let limit = context.input.get("limit").map_or(20, php::int).min(100);
    let typed = kind
        .as_str()
        .filter(|kind| ["live", "vod", "episode", "dvr_recording"].contains(kind));
    let include_up_next = context.input.boolean("include_up_next") && (!php::truthy(&kind) || typed == Some("episode"));
    let candidate_limit = (limit * 5).clamp(100, 500);

    let mut query = ViewerWatchProgress::query()
        .filter(ViewerWatchProgress::playlist_viewer_id.eq(viewer.id))
        .order_by(ViewerWatchProgress::last_watched_at.desc());
    query = match typed {
        Some(kind) => query.filter(ViewerWatchProgress::content_type.eq(kind)),
        None => query.filter(ViewerWatchProgress::content_type.ne("dvr_recording")),
    };
    let rows = query.limit(candidate_limit as u64).get().await?;

    let playlist = &context.login.playlist;
    let now = now(context);
    let library = Library::Playlist(playlist);
    let mut results = Watched::load(rows, &library).await?;
    for watched in &mut results {
        ensure_linked(watched, &library, now).await?;
    }

    let environment = Environment::new(context.root_url.clone(), context.settings.clone());
    let proxy = |url: Value| -> Value {
        match &url {
            Value::String(text) if playlist.enable_logo_proxy => {
                json!(environment.proxy_image_url(Some(text), "backdrop"))
            }
            _ => url,
        }
    };
    let mut enriched: Vec<Map<String, Value>> = Vec::new();
    for watched in results.iter().filter(|watched| watched.resolvable()) {
        enriched.push(entry(watched, &context.timezone, &proxy));
    }
    let mut enriched = take(enriched, limit);

    if include_up_next {
        let source: Vec<&Watched> = take(results.iter().filter(|watched| watched.resolvable()).collect(), limit);
        enriched = up_next(enriched, &source, viewer.id, &context.timezone, &proxy, limit).await?;
    }
    Ok(Reply::ok(json!(enriched)))
}

/// `Collection::take()`: the first `limit` items, or with a negative limit the last.
fn take<T>(mut items: Vec<T>, limit: i64) -> Vec<T> {
    if limit >= 0 {
        items.truncate(limit as usize);
        items
    } else {
        let keep = limit.unsigned_abs() as usize;
        let skip = items.len().saturating_sub(keep);
        items.split_off(skip)
    }
}

/// One recently watched entry: the row with its item's titles and artwork.
fn entry(
    watched: &Watched,
    timezone: &laravel::time::tz::TimeZone,
    proxy: &(dyn Fn(Value) -> Value + Sync),
) -> Map<String, Value> {
    let progress = &watched.progress;
    let mut data = progress.to_array(timezone);
    let text = |value: &Option<String>| value.clone().map_or(Value::Null, Value::String);
    match progress.content_type.as_str() {
        "episode" => {
            let episode = watched.episode.as_ref();
            let series = watched.series.as_ref();
            let info = episode
                .and_then(|episode| episode.info.as_ref())
                .filter(|info| info.is_object());
            let mut backdrop = None;
            if let Some(image) = field(info, "movie_image").filter(php::truthy) {
                backdrop = Some(image);
            }
            if let Some(image) = field(info, "cover_big").filter(php::truthy) {
                backdrop = Some(image);
            }
            if !backdrop.as_ref().is_some_and(php::truthy) {
                backdrop = first_url(series.and_then(|series| series.backdrop_path.as_ref()));
            }
            let backdrop = backdrop.map(|url| if php::truthy(&url) { proxy(url) } else { url });
            let series_name = series.and_then(|series| series.name.clone());
            let episode_title = episode.and_then(|episode| episode.title.clone());
            data.insert("title".into(), text(&series_name.clone().or(episode_title.clone())));
            data.insert("episode_title".into(), text(&episode_title));
            data.insert("series_name".into(), text(&series_name));
            data.insert(
                "season_number".into(),
                progress
                    .season_number
                    .map(|season| json!(season))
                    .or_else(|| episode.and_then(|episode| episode.season).map(|season| json!(season)))
                    .unwrap_or(Value::Null),
            );
            data.insert(
                "episode_number".into(),
                progress
                    .episode_number
                    .map(|number| json!(number))
                    .or_else(|| {
                        episode
                            .and_then(|episode| episode.episode_num)
                            .map(|number| json!(number))
                    })
                    .unwrap_or(Value::Null),
            );
            data.insert(
                "thumbnail_url".into(),
                text(
                    &episode
                        .and_then(|episode| episode.cover.clone())
                        .or_else(|| series.and_then(|series| series.cover.clone())),
                ),
            );
            data.insert("backdrop_url".into(), backdrop.unwrap_or(Value::Null));
            data.insert(
                "rating".into(),
                info.and_then(|info| info.get("rating"))
                    .filter(|rating| !rating.is_null())
                    .map_or(Value::Null, |rating| json!(php::to_string(rating))),
            );
            data.insert("runtime".into(), field(info, "duration").unwrap_or(Value::Null));
        }
        "vod" => {
            let channel = watched.channel.as_ref();
            let info = channel
                .and_then(|channel| channel.info.as_ref())
                .filter(|info| info.is_object());
            let paths = match field(info, "backdrop_path") {
                Some(Value::String(text)) => serde_json::from_str::<Value>(&text)
                    .ok()
                    .filter(|decoded| !decoded.is_null()),
                other => other,
            };
            // `array_filter()` keeps the keys, so a dropped first entry leaves no `[0]`
            let first = match &paths {
                Some(Value::Array(items)) => items.first().cloned(),
                Some(Value::Object(items)) => items.get("0").cloned(),
                _ => None,
            }
            .filter(php::truthy)
            .map(proxy);
            data.insert(
                "title".into(),
                text(&channel.and_then(|channel| channel.title.clone().or(channel.name.clone()))),
            );
            data.insert("episode_title".into(), Value::Null);
            data.insert("series_name".into(), Value::Null);
            data.insert("season_number".into(), Value::Null);
            data.insert("episode_number".into(), Value::Null);
            data.insert(
                "thumbnail_url".into(),
                text(&channel.and_then(|channel| channel.logo.clone().or(channel.logo_internal.clone()))),
            );
            data.insert("backdrop_url".into(), first.unwrap_or(Value::Null));
            data.insert(
                "rating".into(),
                text(&channel.and_then(|channel| channel.rating.clone())),
            );
            data.insert("runtime".into(), field(info, "duration").unwrap_or(Value::Null));
            data.insert(
                "plot".into(),
                field(info, "plot")
                    .or_else(|| field(info, "description"))
                    .or_else(|| field(info, "desc"))
                    .unwrap_or(Value::Null),
            );
            data.insert(
                "genre".into(),
                field(info, "genre")
                    .or_else(|| field(info, "category_name"))
                    .unwrap_or(Value::Null),
            );
            // `year` casts to an integer
            data.insert(
                "year".into(),
                channel
                    .and_then(|channel| channel.year.as_deref())
                    .map(|year| json!(numbers::int(year)))
                    .or_else(|| field(info, "releasedate"))
                    .or_else(|| field(info, "year"))
                    .unwrap_or(Value::Null),
            );
        }
        "aiostreams" => {
            data.insert("title".into(), text(&progress.title));
            data.insert("episode_title".into(), text(&progress.episode_title));
            data.insert("series_name".into(), Value::Null);
            data.insert("season_number".into(), json!(progress.season_number));
            data.insert("episode_number".into(), json!(progress.episode_number));
            data.insert("thumbnail_url".into(), text(&progress.thumbnail_url));
            data.insert("backdrop_url".into(), text(&progress.backdrop_url));
            data.insert("rating".into(), text(&progress.rating));
            data.insert(
                "runtime".into(),
                runtime(progress.duration_seconds).map_or(Value::Null, Value::String),
            );
            data.insert("plot".into(), text(&progress.plot));
            data.insert("year".into(), text(&progress.year));
            data.insert("aio_item_id".into(), text(&progress.aio_item_id));
            data.insert("aio_integration_id".into(), json!(progress.aio_integration_id));
        }
        "dvr_recording" => {}
        _ => {
            let channel = watched.channel.as_ref();
            data.insert(
                "title".into(),
                text(&channel.and_then(|channel| channel.title.clone().or(channel.name.clone()))),
            );
            data.insert("episode_title".into(), Value::Null);
            data.insert("series_name".into(), Value::Null);
            data.insert("season_number".into(), Value::Null);
            data.insert("episode_number".into(), Value::Null);
            data.insert(
                "thumbnail_url".into(),
                text(&channel.and_then(|channel| channel.logo.clone().or(channel.logo_internal.clone()))),
            );
            data.insert("backdrop_url".into(), Value::Null);
            data.insert("rating".into(), Value::Null);
            data.insert("runtime".into(), Value::Null);
        }
    }
    data
}

/// `formatRuntimeFromSeconds()`: `1h 30m`, `2h` or `45 min`.
fn runtime(seconds: Option<i32>) -> Option<String> {
    let seconds = seconds.filter(|seconds| *seconds > 0)?;
    let minutes = (f64::from(seconds) / 60.0).round() as i64;
    if minutes >= 60 {
        let (hours, rest) = (minutes / 60, minutes % 60);
        return Some(if rest > 0 {
            format!("{hours}h {rest}m")
        } else {
            format!("{hours}h")
        });
    }
    Some(format!("{minutes} min"))
}

/// `appendUpNextEntries()`: for each series whose latest watched episode is finished, its
/// next episode when the viewer hasn't started it, placed at the finished one's time.
async fn up_next(
    mut enriched: Vec<Map<String, Value>>,
    source: &[&Watched],
    viewer_id: i64,
    timezone: &laravel::time::tz::TimeZone,
    proxy: &(dyn Fn(Value) -> Value + Sync),
    limit: i64,
) -> laravel::Result<Vec<Map<String, Value>>> {
    let mut latest: Vec<&Watched> = Vec::new();
    for watched in source {
        let progress = &watched.progress;
        let Some(series_id) = progress.series_id.filter(|id| *id != 0) else {
            continue;
        };
        if progress.content_type == "episode" && !latest.iter().any(|seen| seen.progress.series_id == Some(series_id)) {
            latest.push(watched);
        }
    }

    let mut candidates: Vec<(Episode, &Watched)> = Vec::new();
    for watched in latest {
        if !watched.progress.completed {
            continue;
        }
        let Some(current) = &watched.episode else {
            continue;
        };
        let Some(next) = next_in_series(current).await? else {
            continue;
        };
        // `$candidates[$next->id] = ...`: a repeat keeps its place with the later source
        match candidates.iter_mut().find(|(candidate, _)| candidate.id == next.id) {
            Some(slot) => slot.1 = watched,
            None => candidates.push((next, watched)),
        }
    }
    if candidates.is_empty() {
        return Ok(enriched);
    }

    let ids: Vec<i64> = candidates.iter().map(|(next, _)| next.id).collect();
    let tracked = ViewerWatchProgress::query()
        .filter(
            ViewerWatchProgress::playlist_viewer_id.eq(viewer_id)
                & ViewerWatchProgress::content_type.eq("episode")
                & ViewerWatchProgress::stream_id.is_in(ids),
        )
        .get()
        .await?;
    candidates.retain(|(next, _)| !tracked.iter().any(|row| row.stream_id == Some(next.id)));

    for (next, source) in &candidates {
        enriched.push(up_next_entry(next, source, timezone, proxy));
    }

    // `sortByDesc('last_watched_at')`: the ISO strings, ties kept in order
    let key = |entry: &Map<String, Value>| {
        entry
            .get("last_watched_at")
            .filter(|at| !at.is_null())
            .map(php::to_string)
            .unwrap_or_default()
    };
    enriched.sort_by_key(|entry| std::cmp::Reverse(key(entry)));
    Ok(take(enriched, limit))
}

/// `Episode::nextInSeries()`: the next enabled episode in playback order.
async fn next_in_series(current: &Episode) -> laravel::Result<Option<Episode>> {
    match current.upcoming_in_series() {
        Some(upcoming) => upcoming.first().await,
        None => Ok(None),
    }
}

/// `buildUpNextEntry()`: the episode after `source`'s, so of the same series.
fn up_next_entry(
    next: &Episode,
    source: &Watched,
    timezone: &laravel::time::tz::TimeZone,
    proxy: &(dyn Fn(Value) -> Value + Sync),
) -> Map<String, Value> {
    let series = source.series.as_ref();
    let info = next.info.as_ref().filter(|info| info.is_object());
    let mut backdrop = field(info, "movie_image").or_else(|| field(info, "cover_big"));
    if !backdrop.as_ref().is_some_and(php::truthy) {
        backdrop = first_url(series.and_then(|series| series.backdrop_path.as_ref()));
    }
    let backdrop = match backdrop {
        Some(url) if php::truthy(&url) => proxy(url),
        other => other.unwrap_or(Value::Null),
    };
    let series_name = series.and_then(|series| series.name.clone());
    let mut entry = Map::new();
    entry.insert("id".into(), Value::Null);
    entry.insert("playlist_viewer_id".into(), json!(source.progress.playlist_viewer_id));
    entry.insert("content_type".into(), json!("episode"));
    entry.insert("stream_id".into(), json!(next.id));
    entry.insert("series_id".into(), json!(next.series_id));
    entry.insert("season_number".into(), json!(next.season));
    entry.insert("episode_number".into(), json!(next.episode_num));
    entry.insert("position_seconds".into(), json!(0));
    entry.insert(
        "duration_seconds".into(),
        field(info, "duration").unwrap_or(Value::Null),
    );
    entry.insert("completed".into(), json!(false));
    entry.insert("watch_count".into(), json!(0));
    entry.insert(
        "last_watched_at".into(),
        serialize_date(Some(source.progress.last_watched_at), timezone),
    );
    entry.insert("up_next".into(), json!(true));
    entry.insert("title".into(), json!(series_name.clone().or(next.title.clone())));
    entry.insert("episode_title".into(), json!(next.title));
    entry.insert("series_name".into(), json!(series_name));
    entry.insert(
        "thumbnail_url".into(),
        json!(
            next.cover
                .clone()
                .or_else(|| series.and_then(|series| series.cover.clone()))
        ),
    );
    entry.insert("backdrop_url".into(), backdrop);
    entry.insert(
        "rating".into(),
        info.and_then(|info| info.get("rating"))
            .filter(|rating| !rating.is_null())
            .map_or(Value::Null, |rating| json!(php::to_string(rating))),
    );
    entry.insert("runtime".into(), field(info, "duration").unwrap_or(Value::Null));
    entry
}
