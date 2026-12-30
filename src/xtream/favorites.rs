//! Favorites (`get_favorites`, `toggle_favorite`, `sync_favorites`): a viewer's favorite
//! channels, movies, series and AIOStreams items, each with the IMDb and TMDB ids other
//! sources of the same title share.

use laravel::broadcast;
use laravel::db::{self, col};
use laravel::model::{create, update};
use laravel::time::Timestamp;
use serde_json::{Value, json};

use super::viewers::{context_viewer, now};
use super::{Context, Reply};
use crate::models::{PlaylistViewer, ViewerFavorite};
use crate::playlist::output::{Playlist, channels};
use crate::support::{json as php, numbers};

const CONTENT_TYPES: [&str; 4] = ["live", "vod", "series", "aiostreams"];

/// The viewer, or the reply that ends the action.
async fn viewer(context: &Context) -> laravel::Result<Result<PlaylistViewer, Reply>> {
    Ok(match context_viewer(context).await? {
        Err(reply) => Err(reply),
        Ok(Some(viewer)) => Ok(viewer),
        Ok(None) => Err(Reply::error(404, "Viewer not found")),
    })
}

/// A `?string` parameter: scalars as PHP coerces them, an array a `TypeError`.
fn optional_string(value: Option<&Value>) -> Result<Option<String>, ()> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(_) | Value::Object(_)) => Err(()),
        Some(Value::Bool(flag)) => Ok(Some(if *flag { "1".into() } else { String::new() })),
        Some(other) => Ok(Some(php::to_string(other))),
    }
}

/// `get_favorites`.
pub async fn favorites(context: &Context) -> laravel::Result<Reply> {
    let viewer = match viewer(context).await? {
        Ok(viewer) => viewer,
        Err(reply) => return Ok(reply),
    };
    let mut query = ViewerFavorite::query().filter(ViewerFavorite::playlist_viewer_id.eq(viewer.id));
    if let Some(kind) = context
        .input
        .str("content_type")
        .filter(|kind| CONTENT_TYPES.contains(kind))
    {
        query = query.filter(ViewerFavorite::content_type.eq(kind));
    }
    if let Some(imdb_id) = context.input.get("imdb_id").filter(|value| php::truthy(value)) {
        // `scopeForImdbId(Builder $query, string $imdbId)`
        let Ok(Some(imdb_id)) = optional_string(Some(imdb_id)) else {
            return Ok(Reply::server_error());
        };
        query = query.filter(ViewerFavorite::imdb_id.eq(imdb_id));
    }
    let found = query.get().await?;
    Ok(Reply::ok(json!(
        found
            .iter()
            .map(|favorite| favorite.listed(&context.timezone))
            .collect::<Vec<_>>()
    )))
}

/// What a favorite is written with besides its key.
struct Attributes {
    content_type: String,
    imdb_id: Option<String>,
    tmdb_id: Option<String>,
    /// An AIOStreams item's metadata (`None` for the catalog's own items).
    aio: Option<AioMetadata>,
}

#[derive(Clone, Default)]
struct AioMetadata {
    aio_integration_id: Option<i32>,
    title: Option<String>,
    thumbnail_url: Option<String>,
    item_type: Option<String>,
}

/// The row a favorite is keyed by: an AIOStreams item, or a type and stream id.
enum Key {
    Aio(String),
    Stream(String, i64),
}

impl Key {
    fn query(&self, viewer_id: i64) -> db::Builder<ViewerFavorite> {
        let query = ViewerFavorite::query().filter(ViewerFavorite::playlist_viewer_id.eq(viewer_id));
        match self {
            Key::Aio(item) => query.filter(ViewerFavorite::aio_item_id.eq(item.clone())),
            Key::Stream(kind, id) => {
                query.filter(ViewerFavorite::content_type.eq(kind.clone()) & ViewerFavorite::stream_id.eq(*id))
            }
        }
    }
}

/// `ViewerFavorite::updateOrCreate($key, $attributes)`.
async fn save(viewer_id: i64, key: &Key, attributes: Attributes, now: Timestamp) -> laravel::Result<()> {
    let aio = attributes.aio.clone().unwrap_or_default();
    match key.query(viewer_id).first().await? {
        Some(existing) => {
            let dirty = existing.favorited_at != now
                || existing.content_type != attributes.content_type
                || existing.imdb_id != attributes.imdb_id
                || existing.tmdb_id != attributes.tmdb_id
                || (attributes.aio.is_some()
                    && (existing.aio_integration_id != aio.aio_integration_id
                        || existing.title != aio.title
                        || existing.thumbnail_url != aio.thumbnail_url
                        || existing.item_type != aio.item_type));
            if !dirty {
                return Ok(());
            }
            if attributes.aio.is_some() {
                update!(ViewerFavorite::query().filter(ViewerFavorite::id.eq(existing.id)) {
                    content_type: attributes.content_type,
                    favorited_at: now,
                    imdb_id: attributes.imdb_id,
                    tmdb_id: attributes.tmdb_id,
                    aio_integration_id: aio.aio_integration_id,
                    title: aio.title,
                    thumbnail_url: aio.thumbnail_url,
                    item_type: aio.item_type,
                    updated_at: Some(now),
                })
                .await?;
            } else {
                update!(ViewerFavorite::query().filter(ViewerFavorite::id.eq(existing.id)) {
                    content_type: attributes.content_type,
                    favorited_at: now,
                    imdb_id: attributes.imdb_id,
                    tmdb_id: attributes.tmdb_id,
                    updated_at: Some(now),
                })
                .await?;
            }
        }
        None => {
            let (aio_item_id, stream_id) = match key {
                Key::Aio(item) => (Some(item.clone()), None),
                Key::Stream(_, id) => (None, Some(*id)),
            };
            create!(ViewerFavorite {
                playlist_viewer_id: viewer_id,
                aio_item_id,
                stream_id,
                content_type: attributes.content_type,
                favorited_at: now,
                imdb_id: attributes.imdb_id,
                tmdb_id: attributes.tmdb_id,
                aio_integration_id: aio.aio_integration_id,
                title: aio.title,
                thumbnail_url: aio.thumbnail_url,
                item_type: aio.item_type,
                created_at: Some(now),
                updated_at: Some(now),
            })
            .await?;
        }
    }
    Ok(())
}

/// `resolveFavoriteCrossReference()`: movies' and series' ids from their own rows (never the
/// client's) when the playlist has them, an AIOStreams item's from its id when it is an IMDb id,
/// else the client's.
async fn cross_reference(
    playlist: &Playlist,
    content_type: &str,
    stream_id: Option<i64>,
    aio_item_id: Option<&str>,
    client_imdb: Option<String>,
    client_tmdb: Option<String>,
) -> laravel::Result<(Option<String>, Option<String>)> {
    match (content_type, stream_id.filter(|id| *id != 0)) {
        ("vod", Some(id)) => {
            #[derive(db::FromRow)]
            struct Ids {
                tmdb_id: Option<String>,
                imdb_id: Option<String>,
                info: Option<Value>,
                movie_data: Option<Value>,
            }
            let found: Option<Ids> = channels::related(playlist)
                .await?
                .filter(col("channels.id").eq(id))
                .select([
                    "channels.tmdb_id",
                    "channels.imdb_id",
                    "channels.info",
                    "channels.movie_data",
                ])
                .first()
                .await?;
            let Some(ids) = found else {
                return Ok((None, None));
            };
            let field = |value: &Option<Value>, key: &str| {
                value
                    .as_ref()
                    .and_then(|value| value.get(key))
                    .filter(|found| !found.is_null())
                    .cloned()
            };
            let tmdb = ids
                .tmdb_id
                .map(|id| json!(numbers::int(&id)))
                .or_else(|| field(&ids.info, "tmdb_id"))
                .or_else(|| field(&ids.info, "tmdb"))
                .or_else(|| field(&ids.movie_data, "tmdb_id"))
                .or_else(|| field(&ids.movie_data, "tmdb"))
                .map(|id| php::int(&id).to_string());
            let imdb = ids
                .imdb_id
                .map(Value::String)
                .or_else(|| field(&ids.info, "imdb_id"))
                .or_else(|| field(&ids.info, "imdb"))
                .or_else(|| field(&ids.movie_data, "imdb_id"))
                .or_else(|| field(&ids.movie_data, "imdb"))
                .map(|id| php::to_string(&id));
            Ok((imdb, tmdb))
        }
        ("series", Some(id)) => {
            #[derive(db::FromRow)]
            struct Ids {
                tmdb_id: Option<String>,
                imdb_id: Option<String>,
                metadata: Option<Value>,
            }
            let found: Option<Ids> = super::streams_series_relation(playlist, channels::is_custom_context(playlist))
                .await?
                .filter(col("series.id").eq(id))
                .select(["series.tmdb_id", "series.imdb_id", "series.metadata"])
                .first()
                .await?;
            let Some(ids) = found else {
                return Ok((None, None));
            };
            let field = |key: &str| {
                ids.metadata
                    .as_ref()
                    .and_then(|value| value.get(key))
                    .filter(|found| !found.is_null())
                    .cloned()
            };
            let tmdb = ids
                .tmdb_id
                .clone()
                .map(Value::String)
                .or_else(|| field("tmdb_id"))
                .or_else(|| field("tmdb"))
                .map(|id| php::int(&id).to_string());
            let imdb = ids
                .imdb_id
                .clone()
                .map(Value::String)
                .or_else(|| field("imdb_id"))
                .or_else(|| field("imdb"))
                .map(|id| php::to_string(&id));
            Ok((imdb, tmdb))
        }
        ("aiostreams", _) => {
            let looks_like_imdb = aio_item_id.is_some_and(|item| {
                item.strip_prefix("tt")
                    .is_some_and(|digits| !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()))
            });
            let imdb = client_imdb
                .filter(|imdb| !imdb.is_empty() && imdb != "0")
                .or_else(|| looks_like_imdb.then(|| aio_item_id.unwrap_or_default().to_owned()));
            Ok((imdb, client_tmdb))
        }
        _ => Ok((None, None)),
    }
}

/// `toggle_favorite`: favorite or unfavorite one item (idempotent), and tell the viewer's
/// other devices.
pub async fn toggle(context: &Context) -> laravel::Result<Reply> {
    let content_type = context
        .input
        .str("content_type")
        .filter(|kind| CONTENT_TYPES.contains(kind));
    let aio_input = context.input.get("aio_item_id");
    let is_aio = content_type == Some("aiostreams");
    let stream_id = if is_aio {
        None
    } else {
        Some(context.input.get("stream_id").map_or(0, php::int))
    };
    let favorited = match context.input.get("favorited") {
        None => true,
        Some(_) => context.input.boolean("favorited"),
    };
    let Some(content_type) = content_type else {
        return Ok(Reply::error(
            400,
            "content_type must be one of live, vod, series, aiostreams",
        ));
    };
    let aio_present = aio_input.is_some_and(php::truthy);
    if (!is_aio && stream_id == Some(0)) || (is_aio && !aio_present) {
        return Ok(Reply::error(400, "stream_id or aio_item_id is required"));
    }
    let viewer = match viewer(context).await? {
        Ok(viewer) => viewer,
        Err(reply) => return Ok(reply),
    };
    // `?string $aioItemId`
    let Ok(aio_item_id) = optional_string(aio_input) else {
        return Ok(Reply::server_error());
    };
    let key = if is_aio {
        Key::Aio(aio_item_id.clone().unwrap_or_default())
    } else {
        Key::Stream(content_type.to_owned(), stream_id.unwrap_or(0))
    };
    let now = now(context);

    let mut aio_metadata = None;
    if favorited {
        let (Ok(client_imdb), Ok(client_tmdb)) = (
            optional_string(context.input.get("imdb_id")),
            optional_string(context.input.get("tmdb_id")),
        ) else {
            return Ok(Reply::server_error());
        };
        let (imdb_id, tmdb_id) = cross_reference(
            &context.login.playlist,
            content_type,
            stream_id,
            aio_item_id.as_deref(),
            client_imdb,
            client_tmdb,
        )
        .await?;
        if is_aio {
            let text = |key: &str| {
                context
                    .input
                    .get(key)
                    .filter(|value| !value.is_null())
                    .map(php::to_string)
            };
            aio_metadata = Some(AioMetadata {
                aio_integration_id: context
                    .input
                    .get("aio_integration_id")
                    .filter(|value| php::truthy(value))
                    .map(|value| php::int(value) as i32),
                title: text("title"),
                thumbnail_url: text("thumbnail_url"),
                item_type: text("item_type"),
            });
        }
        save(
            viewer.id,
            &key,
            Attributes {
                content_type: content_type.to_owned(),
                imdb_id,
                tmdb_id,
                aio: aio_metadata.clone(),
            },
            now,
        )
        .await?;
    } else {
        key.query(viewer.id).delete().await?;
    }

    broadcast_toggle(
        context,
        &viewer,
        content_type,
        stream_id,
        aio_item_id,
        favorited,
        aio_metadata,
    )
    .await;
    Ok(Reply::ok(json!({ "favorited": favorited })))
}

/// `ViewerFavoriteEvent`: on the viewer's TV channel (the playlist's, or its Playlist Auth's).
async fn broadcast_toggle(
    context: &Context,
    viewer: &PlaylistViewer,
    content_type: &str,
    stream_id: Option<i64>,
    aio_item_id: Option<String>,
    favorited: bool,
    aio: Option<AioMetadata>,
) {
    let playlist = &context.login.playlist;
    let suffix = viewer.playlist_auth_id.map_or_else(String::new, |id| format!(".{id}"));
    let channel = format!("tv.{}.{}{suffix}", playlist.kind.morph(), playlist.uuid);
    let aio = aio.unwrap_or_default();
    let payload = json!({
        "viewer_id": viewer.ulid,
        "content_type": content_type,
        "stream_id": stream_id,
        "aio_item_id": aio_item_id,
        "favorited": favorited,
        "title": aio.title,
        "thumbnail_url": aio.thumbnail_url,
        "item_type": aio.item_type,
        "aio_integration_id": aio.aio_integration_id,
    });
    if let Err(error) = broadcast::private(channel).send_now("favorite.toggled", payload).await {
        tracing::warn!("Failed to broadcast a favorite toggle: {error}");
    }
}

/// `sync_favorites`: the client's local favorites added to the viewer's (nothing removed),
/// then all of them.
pub async fn sync(context: &Context) -> laravel::Result<Reply> {
    let viewer = match viewer(context).await? {
        Ok(viewer) => viewer,
        Err(reply) => return Ok(reply),
    };
    let items: Vec<Value> = match context.input.get("favorites") {
        None => Vec::new(),
        Some(Value::Array(items)) => items.clone(),
        Some(Value::Object(items)) => items.values().cloned().collect(),
        Some(_) => return Ok(Reply::error(400, "favorites must be an array")),
    };
    let now = now(context);
    for item in items {
        let Value::Object(item) = item else {
            continue;
        };
        let Some(content_type) = item
            .get("content_type")
            .and_then(Value::as_str)
            .filter(|kind| CONTENT_TYPES.contains(kind))
        else {
            continue;
        };
        let is_aio = content_type == "aiostreams";
        let aio_input = item.get("aio_item_id").filter(|value| !value.is_null());
        let stream_id = if is_aio {
            None
        } else {
            item.get("stream_id").filter(|value| !value.is_null()).map(php::int)
        };
        if (!is_aio && !stream_id.is_some_and(|id| id != 0)) || (is_aio && !aio_input.is_some_and(php::truthy)) {
            continue;
        }
        let Ok(aio_item_id) = optional_string(aio_input) else {
            return Ok(Reply::server_error());
        };
        let key = if is_aio {
            Key::Aio(aio_item_id.clone().unwrap_or_default())
        } else {
            Key::Stream(content_type.to_owned(), stream_id.unwrap_or(0))
        };
        let string = |key: &str| item.get(key).and_then(Value::as_str).map(str::to_owned);
        let (imdb_id, tmdb_id) = cross_reference(
            &context.login.playlist,
            content_type,
            stream_id,
            aio_item_id.as_deref(),
            string("imdb_id"),
            string("tmdb_id"),
        )
        .await?;
        let aio = is_aio.then(|| AioMetadata {
            aio_integration_id: item
                .get("aio_integration_id")
                .filter(|value| !value.is_null())
                .map(|value| php::int(value) as i32),
            title: string("title"),
            thumbnail_url: string("thumbnail_url"),
            item_type: string("item_type"),
        });
        save(
            viewer.id,
            &key,
            Attributes {
                content_type: content_type.to_owned(),
                imdb_id,
                tmdb_id,
                aio,
            },
            now,
        )
        .await?;
    }
    let all = ViewerFavorite::query()
        .filter(ViewerFavorite::playlist_viewer_id.eq(viewer.id))
        .get()
        .await?;
    Ok(Reply::ok(json!(
        all.iter()
            .map(|favorite| favorite.listed(&context.timezone))
            .collect::<Vec<_>>()
    )))
}
