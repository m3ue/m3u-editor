//! The EPG Maps resource's actions (`App\Panel\EpgMaps\...`).

use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel::time::Timestamp;
use serde_json::{Value, json};

use super::{Boolean, Call, Changes, hand_back};
use crate::epg::mapping::CandidateOptions;
use crate::http::response::php_json;
use crate::jobs::{BuildEpgMapCandidates, StartEpgMap};
use crate::models::{Channel, Epg, EpgChannel, EpgMap, EpgMapCandidate, EpgMapPolicy};
use crate::playlist::sync_reset;
use crate::support::app_time;
use crate::support::strings::falsy;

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
        if !restart && matches!(map.status.as_str(), "processing" | "pending") {
            continue;
        }
        if restart {
            // The old run's queued jobs are skipped, so they don't keep mapping beside this one
            sync_reset::record_reset("EpgMap", map.id).await?;
        }
        Changes::default()
            .status(&map.status, "processing")
            .zero("progress", map.progress)
            .set_if(map.processing, "processing", false)
            .save(call, EpgMap::query().filter(EpgMap::id.eq(map.id)))
            .await?;
        StartEpgMap {
            epg_id: map.epg_id,
            playlist_id: map.playlist_id,
            epg_map_id: map.id,
            // `microtime(true)`, after the restart's reset, for the run's reset guard
            queued_at: Timestamp::now().as_microsecond() as f64 / 1_000_000.0,
        }
        .dispatch()
        .await?;
        started.push(map.id);
    }
    Ok(php_json(200, &json!({ "started": started })))
}

/// `ReviewsEpgMap::reviewable()`: only the owner of both the map and its EPG reviews a map,
/// and only one with a playlist.
async fn reviewable(call: &Call<'_>, id: i64) -> laravel::Result<EpgMap> {
    let Some(map) = EpgMap::query().filter(EpgMap::id.eq(id)).first().await? else {
        return Err(laravel::abort_with(404, "EpgMap not found."));
    };
    let epg_owner = Epg::query().filter(Epg::id.eq(map.epg_id)).value(Epg::user_id).await?;
    if map.user_id != call.user.id || epg_owner != Some(call.user.id) || map.playlist_id.is_none() {
        return Err(laravel::abort_with(403, "This action is unauthorized."));
    }
    Ok(map)
}

/// `ReviewsEpgMap::candidates()`: the map's candidates `ids` names, in its order.
async fn candidates(map: &EpgMap, ids: &[i64]) -> laravel::Result<Vec<EpgMapCandidate>> {
    let mut found = EpgMapCandidate::query()
        .filter(EpgMapCandidate::epg_map_id.eq(map.id) & EpgMapCandidate::id.is_in(ids.iter().copied()))
        .get()
        .await?;
    let mut candidates = Vec::with_capacity(ids.len());
    for id in ids {
        let Some(at) = found.iter().position(|candidate| candidate.id == *id) else {
            return Err(laravel::abort_with(404, "EpgMapCandidate not found."));
        };
        candidates.push(found.swap_remove(at));
    }
    Ok(candidates)
}

/// `ReviewsEpgMap::resolve()`: the candidates marked applied or skipped.
async fn resolve(call: &Call<'_>, ids: Vec<i64>, status: &str) -> laravel::Result<()> {
    let now = call.fresh_timestamp();
    EpgMapCandidate::query()
        .filter(EpgMapCandidate::id.is_in(ids))
        .update_values(
            Values::new()
                .set("status", status.to_owned())
                .set("applied_at", now)
                .set("updated_at", now),
        )
        .await?;
    Ok(())
}

/// `ReviewsEpgMap::applyChoices()`: each channel (still unmapped, the map's user's, on its
/// playlist and eligible for mapping) gets its chosen EPG channel, when that is one of the
/// user's channels of the map's EPG (a merged EPG's sources).
async fn apply_choices(call: &Call<'_>, map: &EpgMap, choices: &[(i64, i64)]) -> laravel::Result<()> {
    let is_merged = Epg::query()
        .filter(Epg::id.eq(map.epg_id))
        .value(Epg::is_merged)
        .await?
        .flatten()
        .unwrap_or(false);
    let matchable = if is_merged {
        db::table("merged_epg_epg")
            .filter(col("merged_epg_id").eq(map.epg_id))
            .pluck::<i64>("epg_id")
            .await?
    } else {
        vec![map.epg_id]
    };
    let valid = EpgChannel::query()
        .filter(
            EpgChannel::user_id.eq(map.user_id)
                & EpgChannel::epg_id.is_in(matchable)
                & EpgChannel::id.is_in(choices.iter().map(|(_, epg_channel_id)| *epg_channel_id)),
        )
        .pluck(EpgChannel::id)
        .await?;

    for (channel_id, epg_channel_id) in choices {
        if *epg_channel_id == 0 || !valid.contains(epg_channel_id) {
            continue;
        }
        Channel::query()
            .filter(
                Channel::id.eq(*channel_id)
                    & Channel::user_id.eq(map.user_id)
                    & col("playlist_id").eq(map.playlist_id)
                    & col("is_vod").eq(false)
                    & Channel::epg_map_enabled.eq(true)
                    & Channel::epg_channel_id.is_null(),
            )
            .update_values(
                Values::new()
                    .set("epg_channel_id", *epg_channel_id)
                    .set("updated_at", call.fresh_timestamp()),
            )
            .await?;
    }
    Ok(())
}

/// `POST /internal/panel/epg-maps/candidates/apply` (`ApplyEpgMapCandidates`).
pub(super) async fn apply(call: &Call<'_>) -> laravel::Result<Response> {
    let Review { map, ids } = call.input().await?;
    let map = reviewable(call, map).await?;
    // `$choices[$channel_id] = ...`: a later candidate for the same channel replaces the
    // choice, keeping its place
    let mut choices: Vec<(i64, i64)> = Vec::new();
    let mut candidate_ids = Vec::new();
    for candidate in candidates(&map, &ids).await? {
        let (true, Some(epg_channel_id)) = (candidate.status == "pending", candidate.epg_channel_id) else {
            continue;
        };
        match choices
            .iter_mut()
            .find(|(channel_id, _)| *channel_id == candidate.channel_id)
        {
            Some(choice) => choice.1 = epg_channel_id,
            None => choices.push((candidate.channel_id, epg_channel_id)),
        }
        candidate_ids.push(candidate.id);
    }

    if !choices.is_empty() {
        apply_choices(call, &map, &choices).await?;
        resolve(call, candidate_ids, "applied").await?;
    }
    Ok(php_json(200, &json!({ "applied": choices.len() })))
}

/// `POST /internal/panel/epg-maps/candidates/skip` (`SkipEpgMapCandidates`).
pub(super) async fn skip(call: &Call<'_>) -> laravel::Result<Response> {
    let Review { map, ids } = call.input().await?;
    let map = reviewable(call, map).await?;
    let pending: Vec<i64> = candidates(&map, &ids)
        .await?
        .into_iter()
        .filter(|candidate| candidate.status == "pending")
        .map(|candidate| candidate.id)
        .collect();
    let skipped = pending.len();
    if skipped > 0 {
        resolve(call, pending, "skipped").await?;
    }
    Ok(php_json(200, &json!({ "skipped": skipped })))
}

/// PHP's loose `==` of a JSON value and an integer (`Collection::firstWhere()`).
fn loosely_equals(value: &Value, id: i64) -> bool {
    match value {
        Value::Number(number) => number.as_f64() == Some(id as f64),
        Value::String(text) => text.trim().parse::<f64>().ok() == Some(id as f64),
        Value::Bool(flag) => *flag == (id != 0),
        _ => false,
    }
}

/// `$selected[$key] ?? $fallback` for a text column.
fn text_or(selected: &Value, key: &str, fallback: &str) -> String {
    match selected.get(key) {
        None | Some(Value::Null) => fallback.to_owned(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    }
}

/// `POST /internal/panel/epg-maps/candidates/change` (`ChangeEpgMapCandidate`).
pub(super) async fn change(call: &Call<'_>) -> laravel::Result<Response> {
    let input: Change = call.input().await?;
    if input.epg_channel_id < 1 {
        return Err(hand_back());
    }
    let map = reviewable(call, input.map).await?;
    let Some(candidate) = candidates(&map, &[input.candidate]).await?.pop() else {
        return Err(laravel::abort_with(404, "EpgMapCandidate not found."));
    };
    let epg_channel_id = input.epg_channel_id;

    let selected = if input.manual {
        let epg_channel = EpgChannel::query()
            .filter(EpgChannel::user_id.eq(map.user_id) & EpgChannel::id.eq(epg_channel_id))
            .first()
            .await?;
        let Some(epg_channel) = epg_channel else {
            return Ok(php_json(200, &json!({ "status": "invalid_selection" })));
        };
        let display_name = epg_channel
            .display_name
            .filter(|name| !falsy(name))
            .unwrap_or_else(|| epg_channel.name.clone());
        json!({
            "display_name": display_name,
            "confidence": 100,
            "reason": "Manual selection",
            "normalized_value": epg_channel.name,
        })
    } else {
        let top = json!({
            "epg_channel_id": candidate.epg_channel_id,
            "display_name": candidate.top_matched_value,
            "confidence": candidate.top_confidence,
            "reason": candidate.top_reason,
            "normalized_value": candidate.top_normalized_value,
        });
        let alternatives = candidate
            .alternatives
            .map(|alternatives| alternatives.0)
            .unwrap_or_default();
        let Some(selected) = std::iter::once(top).chain(alternatives).find(|offered| {
            offered
                .get("epg_channel_id")
                .is_some_and(|id| loosely_equals(id, epg_channel_id))
        }) else {
            return Ok(php_json(200, &json!({ "status": "invalid_candidate" })));
        };
        selected
    };

    apply_choices(call, &map, &[(candidate.channel_id, epg_channel_id)]).await?;

    let confidence = match selected.get("confidence") {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value as i64))
            .unwrap_or(i64::from(candidate.top_confidence)),
        _ => i64::from(candidate.top_confidence),
    };
    let now = call.fresh_timestamp();
    EpgMapCandidate::query()
        .filter(EpgMapCandidate::id.eq(candidate.id))
        .update_values(
            Values::new()
                .set("epg_channel_id", epg_channel_id)
                .set("top_confidence", confidence)
                .set("top_reason", text_or(&selected, "reason", &candidate.top_reason))
                .set(
                    "top_matched_value",
                    text_or(&selected, "display_name", &candidate.top_matched_value),
                )
                .set(
                    "top_normalized_value",
                    text_or(&selected, "normalized_value", &candidate.top_normalized_value),
                )
                .set("status", "applied".to_owned())
                .set("applied_at", now)
                .set("updated_at", now),
        )
        .await?;
    Ok(php_json(200, &json!({ "status": "applied" })))
}

/// `POST /internal/panel/epg-maps/candidates/build` (`BuildEpgMapCandidates`).
pub(super) async fn build(call: &Call<'_>) -> laravel::Result<Response> {
    let Map { map } = call.input().await?;
    let map = reviewable(call, map).await?;
    EpgMapCandidate::query()
        .filter(EpgMapCandidate::epg_map_id.eq(map.id))
        .delete()
        .await?;
    let now = call.fresh_timestamp();
    EpgMap::query()
        .filter(EpgMap::id.eq(map.id))
        .update_values(
            Values::new()
                .set("candidates_building", true)
                .set("candidates_built_at", now)
                .set("candidates_progress", 0.0)
                .set("updated_at", now),
        )
        .await?;
    BuildEpgMapCandidates {
        options: CandidateOptions::for_map(&map),
        timezone: app_time::timezone(None).iana_name().map(str::to_owned),
    }
    .dispatch()
    .await?;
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
    Changes::default()
        .set_if(map.candidates_building, "candidates_building", false)
        .save(call, EpgMap::query().filter(EpgMap::id.eq(map.id)))
        .await?;
    EpgMapCandidate::query()
        .filter(EpgMapCandidate::epg_map_id.eq(map.id))
        .delete()
        .await?;
    Ok(php_json(200, &json!({ "reset": map.id })))
}
