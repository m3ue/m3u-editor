//! The TMDB metadata fetch the Playlists, VOD Groups and Categories resources share
//! (`App\Panel\Tmdb\...`).

use laravel::prelude::*;
use serde::Serialize;
use serde_json::json;

use super::{Boolean, Call, hand_back};
use crate::http::response::php_json;
use crate::jobs::{ReclassifyTmdbGenres, RunFollowUps};
use crate::media::on_demand;
use crate::media::tmdb::matching::Tmdb;
use crate::media::tmdb::selection;
use crate::models::{
    Category, CategoryPolicy, Channel, ChannelPolicy, Group, GroupPolicy, Playlist, PlaylistPolicy, Series,
    SeriesPolicy,
};
use crate::playlist::follow_ups::{FollowUp, TmdbLookup};
use crate::support::settings::GeneralSettings;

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
        fetch_tmdb(json!({ (scope): true, "overwrite_existing": overwrite, "user_id": user_id })).await?;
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
        fetch_tmdb(json!({ (scope): ids, "overwrite_existing": overwrite, "user_id": user_id })).await?;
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
        fetch_tmdb(json!({ (scope): ids, "overwrite_existing": overwrite, "user_id": user_id })).await?;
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
        fetch_tmdb(json!({ (scope): playlist.id, "overwrite_existing": overwrite, "user_id": user_id })).await?;
        fetching.push(playlist.id);
    }
    Ok(php_json(200, &Fetching { fetching }))
}

/// `FetchTmdbIds::dispatch()` with these arguments.
async fn fetch_tmdb(arguments: serde_json::Value) -> laravel::Result<()> {
    let lookup: TmdbLookup = serde_json::from_value(arguments)?;
    RunFollowUps {
        steps: vec![FollowUp::TmdbLookup(lookup)],
    }
    .dispatch()
    .await?;
    Ok(())
}

/// `ApplyTmdbMatch`'s input: the VOD channel (`vod`) or series (`series`) and the TMDB title
/// picked for it.
#[laravel::input]
#[validate(anyone)]
struct Apply {
    #[validate(required, one_of("vod", "series"))]
    r#type: String,
    #[validate(required)]
    id: i64,
    #[validate(required)]
    tmdb_id: i64,
}

/// `POST /internal/panel/tmdb/apply` (`ApplyTmdbMatch`): the manual TMDB search's pick, with
/// its full metadata. `applied` is false when TMDB can't be read (or has no API key).
pub(super) async fn apply(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Apply = call.input().await?;
    let ids = [input.id];
    let now = call.fresh_timestamp();
    let tmdb = on_demand::tmdb_config(&GeneralSettings::load().await?).map(|config| Tmdb::new(config, 0));
    let applied = if input.r#type == "vod" {
        let channel = call
            .authorized(channels(), &ids, ChannelPolicy::update, "Channel not found.")
            .await?
            .remove(0);
        match &tmdb {
            Some(tmdb) => selection::apply_vod(tmdb, channel, input.tmdb_id, now).await?,
            None => None,
        }
    } else {
        let series = call
            .authorized(Series::query(), &ids, SeriesPolicy::update, "Series not found.")
            .await?
            .remove(0);
        match &tmdb {
            Some(tmdb) => selection::apply_series(tmdb, series, input.tmdb_id, now).await?,
            None => None,
        }
    };
    Ok(php_json(200, &applied.unwrap_or_else(|| json!({ "applied": false }))))
}

/// `Channel::query()`: the channels, without AIOStreams failover clones.
fn channels() -> laravel::db::Builder<Channel> {
    Channel::query().filter(Channel::is_aio_failover_clone.eq(false))
}

/// `ReclassifyTmdbGenres`: the playlist whose VOD groups (`vod`) or categories (`series`) to
/// reclassify.
#[laravel::input]
#[validate(anyone)]
struct Reclassify {
    #[validate(required, one_of("vod", "series"))]
    r#type: String,
    #[validate(required)]
    playlist_id: i64,
}

/// `POST /internal/panel/tmdb/reclassify` (`ReclassifyTmdbGenres`): queues the reclassify once
/// the playlist is the user's.
pub(super) async fn reclassify(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Reclassify = call.input().await?;
    call.authorized(
        Playlist::query(),
        &[input.playlist_id],
        PlaylistPolicy::update,
        "Playlist not found.",
    )
    .await?;
    ReclassifyTmdbGenres {
        kind: input.r#type,
        playlist_id: input.playlist_id,
        user_id: call.user.id,
    }
    .dispatch()
    .await?;
    Ok(php_json(200, &json!({ "queued": true })))
}
