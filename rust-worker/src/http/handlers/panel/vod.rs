//! The VOD table's own actions (`App\Panel\Vod\...`); the ones it shares with the Channels
//! table are in `channels.rs`.

use laravel::prelude::*;
use serde_json::json;

use super::{Boolean, Call};
use crate::http::response::php_json;
use crate::models::{Channel, Playlist, PlaylistPolicy};
use crate::playlist::rules;

/// The selected VOD channels (`ids`), or one playlist's (`playlist_id`).
#[laravel::input]
#[validate(anyone)]
struct Scoped {
    ids: Option<Vec<i64>>,
    playlist_id: Option<i64>,
    #[serde(default)]
    #[validate(Boolean)]
    overwrite_existing: bool,
}

/// `vod/process` (`ProcessVod`): queues the metadata fetch once its scope is the user's.
pub(super) async fn process(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Scoped = call.input().await?;
    scope(call, &input).await?;
    call.queue().await
}

/// `vod/sync-strm` (`SyncVodStrm`): queues the STRM sync once its scope is the user's.
pub(super) async fn sync_strm(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Scoped = call.input().await?;
    scope(call, &input).await?;
    call.queue().await
}

async fn scope(call: &Call<'_>, input: &Scoped) -> laravel::Result<()> {
    let channels = Channel::query().filter(Channel::is_aio_failover_clone.eq(false));
    call.scope(
        channels,
        Channel::id,
        Channel::user_id,
        (input.ids.as_deref(), false, input.playlist_id),
        "Channel not found.",
    )
    .await
}

/// `SortVodByReleaseDate`: the playlists, and newest (`DESC`) or oldest (`ASC`) first.
#[laravel::input]
#[validate(anyone)]
struct ReleaseSort {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
    #[validate(required, one_of("ASC", "DESC"))]
    sort: String,
}

/// `vod/sort-release-date` (`SortVodByReleaseDate`): each playlist's VOD channels numbered by
/// release date.
pub(super) async fn sort_release_date(call: &Call<'_>) -> laravel::Result<Response> {
    let input: ReleaseSort = call.input().await?;
    let playlists = call
        .authorized(
            Playlist::query(),
            &input.ids,
            PlaylistPolicy::update,
            "Playlist not found.",
        )
        .await?;
    let mut sorted = Vec::with_capacity(playlists.len());
    for playlist in playlists {
        rules::sort_playlist_vod_by_release_date(playlist.id, &input.sort).await?;
        sorted.push(playlist.id);
    }
    Ok(php_json(200, &json!({ "sorted": sorted })))
}
