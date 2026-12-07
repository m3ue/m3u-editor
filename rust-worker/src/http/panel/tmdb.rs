//! The TMDB metadata fetch the Playlists, VOD Groups and Categories resources share
//! (`App\Panel\Tmdb\...`).

use laravel::prelude::*;
use serde::Serialize;
use serde_json::json;

use super::{Boolean, Call, hand_back, request_job};
use crate::http::response::php_json;
use crate::models::{Category, CategoryPolicy, Channel, Group, GroupPolicy, Playlist, PlaylistPolicy, Series};

/// `FetchTmdbMetadata`'s input: what to fetch (`vod` or `series`) for which records
/// (`playlist` ids, `groups`: VOD group or series category ids, `items`: VOD channel or
/// series ids, or `all` the user's playlists, which takes no ids).
#[laravel::input]
#[validate(anyone)]
struct Fetch {
    #[validate(min_items(1), distinct)]
    ids: Option<Vec<i64>>,
    #[validate(required, one_of("vod", "series"))]
    r#type: String,
    #[validate(required, one_of("playlist", "groups", "items", "all"))]
    scope: String,
    #[serde(default)]
    #[validate(Boolean)]
    overwrite_existing: bool,
}

#[derive(Serialize)]
struct Fetching {
    fetching: Vec<i64>,
}

/// `POST /internal/panel/tmdb/fetch` (`FetchTmdbMetadata`): the editor's `FetchTmdbIds`,
/// once for the groups, or per playlist.
pub(super) async fn fetch(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Fetch = call.input().await?;
    let is_vod = input.r#type == "vod";
    let user_id = call.user.id;
    let overwrite = input.overwrite_existing;

    if input.scope == "all" {
        let scope = if is_vod {
            "all_vod_playlists"
        } else {
            "all_series_playlists"
        };
        request_job(
            "fetch_tmdb_ids",
            json!({ (scope): true, "overwrite_existing": overwrite, "user_id": user_id }),
        )
        .await?;
        return Ok(php_json(200, &Fetching { fetching: Vec::new() }));
    }
    let Some(ids) = input.ids else {
        return Err(hand_back());
    };

    if input.scope == "items" {
        let scope = if is_vod {
            let channels = Channel::query().filter(Channel::is_aio_failover_clone.eq(false));
            call.owned(channels, Channel::id, Channel::user_id, &ids, "Channel not found.")
                .await?;
            "vod_channel_ids"
        } else {
            call.owned(Series::query(), Series::id, Series::user_id, &ids, "Series not found.")
                .await?;
            "series_ids"
        };
        request_job(
            "fetch_tmdb_ids",
            json!({ (scope): ids, "overwrite_existing": overwrite, "user_id": user_id }),
        )
        .await?;
        return Ok(php_json(200, &Fetching { fetching: ids }));
    }

    if input.scope == "groups" {
        let ids: Vec<i64> = if is_vod {
            let groups = call.authorized(Group::query(), &ids, GroupPolicy::update, "Group not found.");
            groups.await?.iter().map(|group| group.id).collect()
        } else {
            let categories = call.authorized(Category::query(), &ids, CategoryPolicy::update, "Category not found.");
            categories.await?.iter().map(|category| category.id).collect()
        };
        let scope = if is_vod { "vod_group_ids" } else { "series_category_ids" };
        request_job(
            "fetch_tmdb_ids",
            json!({ (scope): ids, "overwrite_existing": overwrite, "user_id": user_id }),
        )
        .await?;
        return Ok(php_json(200, &Fetching { fetching: ids }));
    }

    let playlists = call
        .authorized(Playlist::query(), &ids, PlaylistPolicy::update, "Playlist not found.")
        .await?;
    let scope = if is_vod {
        "vod_playlist_id"
    } else {
        "series_playlist_id"
    };
    let mut fetching = Vec::with_capacity(playlists.len());
    for playlist in playlists {
        request_job(
            "fetch_tmdb_ids",
            json!({ (scope): playlist.id, "overwrite_existing": overwrite, "user_id": user_id }),
        )
        .await?;
        fetching.push(playlist.id);
    }
    Ok(php_json(200, &Fetching { fetching }))
}
