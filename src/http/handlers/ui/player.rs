//! The in-app player's routes: the stream a Play action opens (`crate::player`), the viewer's
//! progress in it (the panel's `WatchProgressController`), stopping its proxy stream when it
//! closes (`M3uProxyApiController::stopPlayerStream()`) and the player in a tab of its own
//! (`PlayerController::popout()`).

use laravel::db::{self, col};
use laravel::model::create;
use laravel::prelude::*;
use laravel_rust_wayfinder::Page;
use serde_json::{Value, json};

use crate::http::handlers::xtream::input;
use crate::http::input::Input;
use crate::models::{PlaylistViewer, StreamWatchSession, User, ViewerWatchProgress};
use crate::player::{self, PlayerItem};
use crate::playlist::output::{self, Kind};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, json as php};

pub(super) fn routes(route: &mut Router) {
    route.get("/player/items/{kind}/{record}", item);
    route.get("/player/progress", progress);
    route.post("/player/progress", save_progress);
    route.post("/player/stop", stop);
    route.get("/player/popout", popout);
}

async fn user(request: &Request) -> laravel::Result<User> {
    let user: Option<User> = request.user().await?;
    user.or_abort(401)
}

/// What a Play action opens: the user's channel, episode or DVR recording, or the one a Watch
/// History session or a viewer's progress entry is for.
async fn item(Params((kind, record)): Params<(String, i64)>, request: Request) -> laravel::Result<Json<PlayerItem>> {
    let user = user(&request).await?;
    let settings = GeneralSettings::load().await?;
    let item = match kind.as_str() {
        "channel" => player::channel(record, user.id, &settings).await?,
        "episode" => player::episode(record, user.id, &settings).await?,
        "dvr-recording" => player::dvr_recording(record, user.id).await?,
        "watch-session" => {
            let session = StreamWatchSession::query()
                .filter(StreamWatchSession::id.eq(record) & StreamWatchSession::user_id.eq(user.id))
                .first()
                .await?
                .or_abort(404)?;
            match (session.episode_id, session.channel_id) {
                (Some(episode), _) => player::episode(episode, user.id, &settings).await?,
                (None, Some(channel)) => player::channel(channel, user.id, &settings).await?,
                (None, None) => None,
            }
        }
        // The content's own lookups check it's the user's, so the entry's viewer needn't be.
        "watch-progress" => {
            let entry = ViewerWatchProgress::find(record).await?.or_abort(404)?;
            match (entry.content_type.as_str(), entry.stream_id) {
                ("live" | "vod", Some(id)) => player::channel(id, user.id, &settings).await?,
                ("episode", Some(id)) => player::episode(id, user.id, &settings).await?,
                ("dvr_recording", Some(id)) => player::dvr_recording(id, user.id).await?,
                _ => None,
            }
        }
        _ => None,
    };
    Ok(Json(item.or_abort(404)?))
}

/// `WatchProgressController::fetch()`: where the viewer is in the item, or `null`.
async fn progress(request: Request) -> laravel::Result<Response> {
    let user = user(&request).await?;
    let input = input(&request);
    let Some(viewer) = viewer(&user, &input).await? else {
        return Ok(Json(Value::Null).into_response().with_status(StatusCode::UNAUTHORIZED));
    };
    let content_type = input.string("content_type").unwrap_or_default();
    let query = ViewerWatchProgress::query().filter(ViewerWatchProgress::playlist_viewer_id.eq(viewer.id));
    let found = if content_type == "aiostreams" {
        match input.string("aio_item_id").filter(|id| !id.is_empty()) {
            Some(id) => {
                query
                    .filter(
                        ViewerWatchProgress::content_type.eq("aiostreams") & ViewerWatchProgress::aio_item_id.eq(id),
                    )
                    .first()
                    .await?
            }
            None => None,
        }
    } else {
        let stream_id = input.get("stream_id").map_or(0, php::int);
        if content_type.is_empty() || stream_id == 0 {
            None
        } else {
            query
                .filter(
                    ViewerWatchProgress::content_type.eq(content_type) & ViewerWatchProgress::stream_id.eq(stream_id),
                )
                .first()
                .await?
        }
    };
    let timezone = app_time::timezone(None);
    Ok(Json(found.map_or(Value::Null, |progress| {
        json!({
            "position_seconds": progress.position_seconds,
            "duration_seconds": progress.duration_seconds,
            "completed": progress.completed,
            "watch_count": progress.watch_count,
            "last_watched_at": crate::models::serialize_date(Some(progress.last_watched_at), &timezone),
        })
    }))
    .into_response())
}

/// `WatchProgressController::update()`: a live channel's tune-in, or the position in a movie,
/// episode, recording or AIOStreams item (`crate::xtream::viewers::save_progress`).
async fn save_progress(request: Request) -> laravel::Result<Response> {
    let user = user(&request).await?;
    let input = input(&request);
    let is_aio = input.string("content_type").as_deref() == Some("aiostreams");
    let valid = if is_aio {
        input.string("aio_item_id").is_some_and(|id| !id.is_empty())
    } else {
        input.string("content_type").is_some_and(|kind| !kind.is_empty())
            && input.get("stream_id").map_or(0, php::int) != 0
    };
    if !valid {
        return Ok(Json(json!({"error": "content_type and stream_id are required"}))
            .into_response()
            .with_status(StatusCode::BAD_REQUEST));
    }
    let Some(viewer) = viewer(&user, &input).await? else {
        return Ok(Json(json!({"error": "Unauthenticated"}))
            .into_response()
            .with_status(StatusCode::UNAUTHORIZED));
    };
    if !is_aio && belongs_to_another_user(&user, &input).await? {
        return Ok(Json(json!({"error": "Item not found"}))
            .into_response()
            .with_status(StatusCode::NOT_FOUND));
    }
    let timezone = app_time::timezone(None);
    let now = app_time::to_second(app_time::now(&timezone));
    let saved = crate::xtream::viewers::save_progress(&viewer, &input, now, &timezone).await?;
    Ok(Json(saved).into_response())
}

/// Whether the item is another user's: its title and artwork show up in the viewer's history
/// once its progress is saved.
async fn belongs_to_another_user(user: &User, input: &Input) -> laravel::Result<bool> {
    let table = match input.string("content_type").as_deref() {
        Some("episode") => "episodes",
        Some("dvr_recording") => "dvr_recordings",
        _ => "channels",
    };
    db::table(table)
        .filter(col("id").eq(input.get("stream_id").map_or(0, php::int)) & col("user_id").ne(user.id))
        .exists()
        .await
}

/// The signed-in user's viewer for the item's playlist (made on first watch): the playlist
/// sent, else the item's own (a recording's channel's), else for AIOStreams the playlist the
/// integration is attached to. Only the user's own playlists.
async fn viewer(user: &User, input: &Input) -> laravel::Result<Option<PlaylistViewer>> {
    let content_type = input.string("content_type").unwrap_or_default();
    let playlist = if content_type == "aiostreams" {
        aiostreams_playlist(input.get("aio_integration_id").map_or(0, php::int)).await?
    } else {
        let stream_id = input.get("stream_id").map_or(0, php::int);
        let playlist_id = match input.get("playlist_id").map_or(0, php::int) {
            0 => content_playlist(&content_type, stream_id).await?,
            id => Some(id),
        };
        match playlist_id {
            Some(id) => output::find(Kind::Standard, id).await?,
            None => None,
        }
    };
    let Some(playlist) = playlist.filter(|playlist| playlist.user_id == user.id) else {
        return Ok(None);
    };
    let existing = PlaylistViewer::query()
        .filter(
            PlaylistViewer::viewerable_type.eq(playlist.kind.morph())
                & PlaylistViewer::viewerable_id.eq(playlist.id)
                & PlaylistViewer::is_admin.eq(true),
        )
        .first()
        .await?;
    if let Some(viewer) = existing {
        return Ok(Some(viewer));
    }
    let now = app_time::to_second(app_time::now(&app_time::timezone(None)));
    Ok(Some(
        create!(PlaylistViewer {
            ulid: laravel::str::ulid().to_string(),
            name: user.name.clone(),
            is_admin: true,
            viewerable_type: playlist.kind.morph().to_owned(),
            viewerable_id: playlist.id,
            created_at: Some(now),
            updated_at: Some(now),
        })
        .await?,
    ))
}

/// `resolvePlaylistFromContent()`: an episode's playlist, a recording's channel's, else the
/// channel's.
async fn content_playlist(content_type: &str, stream_id: i64) -> laravel::Result<Option<i64>> {
    match content_type {
        "episode" => {
            db::table("episodes")
                .filter(col("id").eq(stream_id))
                .value("playlist_id")
                .await
        }
        "dvr_recording" => {
            let channel: Option<Option<i64>> = db::table("dvr_recordings")
                .filter(col("id").eq(stream_id))
                .value("channel_id")
                .await?;
            match channel.flatten() {
                Some(channel) => {
                    let playlist: Option<Option<i64>> = db::table("channels")
                        .filter(col("id").eq(channel))
                        .value("playlist_id")
                        .await?;
                    Ok(playlist.flatten())
                }
                None => Ok(None),
            }
        }
        _ => {
            let playlist: Option<Option<i64>> = db::table("channels")
                .filter(col("id").eq(stream_id))
                .value("playlist_id")
                .await?;
            Ok(playlist.flatten())
        }
    }
}

/// `AioStreamsBrowse::resolveViewer()`: the viewer an AIOStreams integration's progress is saved
/// under (its playlist's admin viewer, which the first watch makes), or none yet.
pub(in crate::http::handlers::ui) async fn aiostreams_viewer(
    integration_id: i64,
) -> laravel::Result<Option<PlaylistViewer>> {
    let Some(playlist) = aiostreams_playlist(integration_id).await? else {
        return Ok(None);
    };
    PlaylistViewer::query()
        .filter(
            PlaylistViewer::viewerable_type.eq(playlist.kind.morph())
                & PlaylistViewer::viewerable_id.eq(playlist.id)
                & PlaylistViewer::is_admin.eq(true),
        )
        .first()
        .await
}

/// `resolveAiostreamsViewer()`'s playlist: the one of the integration's owner it's attached to
/// (a playlist, custom or merged playlist), else the owner's first playlist.
async fn aiostreams_playlist(integration_id: i64) -> laravel::Result<Option<output::Playlist>> {
    let owner: Option<i64> = db::table("media_server_integrations")
        .filter(col("id").eq(integration_id))
        .value("user_id")
        .await?;
    let Some(owner) = owner else { return Ok(None) };
    for (kind, table) in [
        (Kind::Standard, "playlists"),
        (Kind::Custom, "custom_playlists"),
        (Kind::Merged, "merged_playlists"),
    ] {
        let id: Option<i64> = db::table(table)
            .filter(col("user_id").eq(owner) & col("aiostreams_integration_id").eq(integration_id))
            .order_by(col("id").asc())
            .value("id")
            .await?;
        if let Some(id) = id {
            return output::find(kind, id).await;
        }
    }
    let first: Option<i64> = db::table("playlists")
        .filter(col("user_id").eq(owner))
        .order_by(col("id").asc())
        .value("id")
        .await?;
    match first {
        Some(id) => output::find(Kind::Standard, id).await,
        None => Ok(None),
    }
}

/// `stopPlayerStream()`: stops the proxy's stream for a closed player (keeping it for other
/// clients), when the channel or episode is the user's. Always 204, so it can't probe ids.
async fn stop(request: Request) -> laravel::Result<Response> {
    let input = input(&request);
    let id = input.get("id").map_or(0, php::int);
    let field = match input.string("type").as_deref() {
        Some("channel") => "channel_id",
        Some("episode") => "episode_id",
        _ => "",
    };
    if id < 1 || field.is_empty() {
        return Ok(Response::new("").with_status(StatusCode::UNPROCESSABLE_ENTITY));
    }
    let user: Option<User> = request.user().await?;
    if let Some(user) = user {
        let table = if field == "channel_id" { "channels" } else { "episodes" };
        let owned = db::table(table)
            .filter(col("id").eq(id) & col("user_id").eq(user.id))
            .exists()
            .await?;
        if owned {
            let client_id = input.string("client_id");
            crate::proxy::client::stop_by_metadata(field, &id.to_string(), false, client_id.as_deref()).await;
        }
    }
    Ok(Response::new("").with_status(StatusCode::NO_CONTENT))
}

/// The player in a tab of its own (`PlayerController::popout()`), carrying on the floating
/// player's stream under the same client id.
#[derive(Page)]
#[page("player/Popout")]
pub struct Popout {
    item: PlayerItem,
    /// The floating player's client id, so the proxy sees one uninterrupted client.
    client_id: Option<String>,
}

/// An `http(s)` URL or a path on this host.
fn allowed_url(value: &str) -> bool {
    value.starts_with('/')
        || ((value.starts_with("http://") || value.starts_with("https://"))
            && crate::support::url::host(value).is_some())
}

async fn popout(request: Request) -> laravel::Result<laravel::inertia::Page> {
    user(&request).await?;
    let input = input(&request);
    let text = |key: &str| input.string(key).unwrap_or_default();
    let number = |key: &str| Some(input.get(key).map_or(0, php::int)).filter(|value| *value != 0);
    let url = Some(text("url"))
        .filter(|url| !url.is_empty() && allowed_url(url))
        .or_abort(404)?;
    let format = Some(text("format"))
        .filter(|format| ["ts", "mpegts", "hls", "m3u8", "mp4", "m4v", "mkv", "webm", "mov"].contains(&format.as_str()))
        .unwrap_or_else(|| "ts".to_owned());
    let logo = Some(text("logo")).filter(|logo| !logo.is_empty() && allowed_url(logo));
    let edl_url = Some(text("edl_url")).filter(|edl| !edl.is_empty() && edl.starts_with('/'));
    let content_type = Some(text("content_type"))
        .filter(|kind| ["live", "vod", "episode", "dvr_recording", "aiostreams"].contains(&kind.as_str()))
        .unwrap_or_default();
    // An AIOStreams title's watch details, so the tab saves its progress too (the save checks
    // the integration is the user's)
    let aiostreams = input
        .string("aiostreams")
        .filter(|_| content_type == "aiostreams")
        .and_then(|details| serde_json::from_str(&details).ok());
    let title = input
        .string("display_title")
        .or_else(|| input.string("title"))
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| "Channel Player".to_owned());
    let kind = match content_type.as_str() {
        "episode" => "episode",
        "aiostreams" => "aiostreams",
        _ => "channel",
    };
    let client_id = input.string("client_id").filter(|id| {
        !id.is_empty() && id.len() <= 128 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    });
    Ok(Popout {
        item: PlayerItem {
            id: client_id.clone().unwrap_or_else(|| "popout".to_owned()),
            stream_id: number("stream_id"),
            content_type,
            playlist_id: number("playlist_id"),
            series_id: number("series_id"),
            season_number: number("season_number"),
            title: text("title"),
            display_title: title,
            logo,
            url,
            format,
            kind: kind.to_owned(),
            edl_url,
            aiostreams,
        },
        client_id,
    }
    .render())
}
