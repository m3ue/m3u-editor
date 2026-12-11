//! The EPG Maps resource's actions (`App\Panel\EpgMaps\...`).

use laravel::prelude::*;
use serde_json::json;

use super::{Boolean, Call, hand_back};
use crate::epg::{map_actions, map_review};
use crate::http::response::php_json;
use crate::models::{EpgMap, EpgMapPolicy};

/// `RunEpgMaps`: the maps, and whether this is a restart (`['sometimes', 'boolean']`).
#[laravel::input]
#[validate(anyone)]
struct Run {
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
    #[serde(default)]
    #[validate(Boolean)]
    restart: bool,
}

/// `ReviewsEpgMap`: the map under review and its candidates.
#[laravel::input]
#[validate(anyone)]
struct Review {
    map: i64,
    #[validate(required, min_items(1), distinct)]
    ids: Vec<i64>,
}

/// `ChangeEpgMapCandidate`: the candidate and the EPG channel chosen for it.
#[laravel::input]
#[validate(anyone)]
struct Change {
    map: i64,
    candidate: i64,
    epg_channel_id: i64,
    #[serde(default)]
    #[validate(Boolean)]
    manual: bool,
}

/// `BuildEpgMapCandidates` and `ResetEpgMapCandidates`: the map.
#[laravel::input]
#[validate(anyone)]
struct Map {
    map: i64,
}

/// `POST /internal/panel/epg-maps/run` (`RunEpgMaps`).
pub(super) async fn run(call: &Call<'_>) -> laravel::Result<Response> {
    let Run { ids, restart } = call.input().await?;
    let maps = call
        .authorized(EpgMap::query(), &ids, EpgMapPolicy::update, "EpgMap not found.")
        .await?;
    let mut started = Vec::with_capacity(maps.len());
    for map in maps {
        if map_actions::run(&map, restart, call.fresh_timestamp()).await? {
            started.push(map.id);
        }
    }
    Ok(php_json(200, &json!({ "started": started })))
}

/// `ReviewsEpgMap::reviewable()` for the panel: 404 for no map, 403 for one the user may not
/// review.
async fn reviewable(call: &Call<'_>, id: i64) -> laravel::Result<EpgMap> {
    let Some(map) = EpgMap::query().filter(EpgMap::id.eq(id)).first().await? else {
        return Err(laravel::abort_with(404, "EpgMap not found."));
    };
    if !map_review::reviewable(&map, call.user.id).await? {
        return Err(laravel::abort_with(403, "This action is unauthorized."));
    }
    Ok(map)
}

/// `POST /internal/panel/epg-maps/candidates/apply` (`ApplyEpgMapCandidates`).
pub(super) async fn apply(call: &Call<'_>) -> laravel::Result<Response> {
    let Review { map, ids } = call.input().await?;
    let map = reviewable(call, map).await?;
    let applied = map_review::apply(&map, &ids, call.fresh_timestamp()).await?;
    Ok(php_json(200, &json!({ "applied": applied })))
}

/// `POST /internal/panel/epg-maps/candidates/skip` (`SkipEpgMapCandidates`).
pub(super) async fn skip(call: &Call<'_>) -> laravel::Result<Response> {
    let Review { map, ids } = call.input().await?;
    let map = reviewable(call, map).await?;
    let skipped = map_review::skip(&map, &ids, call.fresh_timestamp()).await?;
    Ok(php_json(200, &json!({ "skipped": skipped })))
}

/// `POST /internal/panel/epg-maps/candidates/change` (`ChangeEpgMapCandidate`).
pub(super) async fn change(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Change = call.input().await?;
    if input.epg_channel_id < 1 {
        return Err(hand_back());
    }
    let map = reviewable(call, input.map).await?;
    let changed = map_review::change(
        &map,
        input.candidate,
        input.epg_channel_id,
        input.manual,
        call.fresh_timestamp(),
    )
    .await?;
    Ok(php_json(200, &json!({ "status": changed.as_str() })))
}

/// `POST /internal/panel/epg-maps/candidates/build` (`BuildEpgMapCandidates`).
pub(super) async fn build(call: &Call<'_>) -> laravel::Result<Response> {
    let Map { map } = call.input().await?;
    let map = reviewable(call, map).await?;
    map_review::build(&map, call.fresh_timestamp()).await?;
    Ok(php_json(200, &json!({ "building": map.id })))
}

/// `POST /internal/panel/epg-maps/candidates/reset` (`ResetEpgMapCandidates`).
pub(super) async fn reset(call: &Call<'_>) -> laravel::Result<Response> {
    let Map { map } = call.input().await?;
    let Some(map) = call
        .authorized(EpgMap::query(), &[map], EpgMapPolicy::update, "EpgMap not found.")
        .await?
        .pop()
    else {
        return Err(laravel::abort_with(404, "EpgMap not found."));
    };
    map_review::reset(&map, call.fresh_timestamp()).await?;
    Ok(php_json(200, &json!({ "reset": map.id })))
}
