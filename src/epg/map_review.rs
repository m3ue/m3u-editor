//! An EPG map's candidate review (`App\Panel\EpgMaps\ReviewsEpgMap` and its actions: build,
//! apply, change, skip and reset), shared by the panel API and the EPG Map page. `now` is the
//! request's `freshTimestamp()`, as a `timestamp(0)` column stores it.

use laravel::db::{self, Values, col};
use laravel::time::Timestamp;
use serde_json::{Value, json};

use crate::epg::mapping::CandidateOptions;
use crate::jobs::BuildEpgMapCandidates;
use crate::models::{Channel, Epg, EpgChannel, EpgMap, EpgMapCandidate};
use crate::playlist::output::epg as epg_output;
use crate::playlist::sync_reset;
use crate::support::app_time;
use crate::support::strings::falsy;

/// `ReviewsEpgMap::reviewable()`: only the owner of both the map and its EPG reviews a map, and
/// only one with a playlist.
pub async fn reviewable(map: &EpgMap, user_id: i64) -> laravel::Result<bool> {
    let epg_owner = Epg::query().filter(Epg::id.eq(map.epg_id)).value(Epg::user_id).await?;
    Ok(map.user_id == user_id && epg_owner == Some(user_id) && map.playlist_id.is_some())
}

/// `ReviewsEpgMap::candidates()`: the map's candidates `ids` names, in its order (404 for one
/// that isn't the map's).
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
async fn resolve(ids: Vec<i64>, status: &str, now: Timestamp) -> laravel::Result<()> {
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
async fn apply_choices(map: &EpgMap, choices: &[(i64, i64)], now: Timestamp) -> laravel::Result<()> {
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

    let mut mapped = Vec::new();
    for (channel_id, epg_channel_id) in choices {
        if *epg_channel_id == 0 || !valid.contains(epg_channel_id) {
            continue;
        }
        let updated = Channel::query()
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
                    .set("updated_at", now),
            )
            .await?;
        if updated > 0 {
            mapped.push(*channel_id);
        }
    }
    // The playlists' cached guides were built without these channels' programmes, as Unmap
    // clears them for the channels it unmaps
    for chunk in mapped.chunks(500) {
        epg_output::clear_cache_for_channel_ids(chunk).await?;
    }
    Ok(())
}

/// `ApplyEpgMapCandidates`: each pending candidate's top EPG channel applied; how many channels.
pub async fn apply(map: &EpgMap, ids: &[i64], now: Timestamp) -> laravel::Result<usize> {
    // `$choices[$channel_id] = ...`: a later candidate for the same channel replaces the
    // choice, keeping its place
    let mut choices: Vec<(i64, i64)> = Vec::new();
    let mut candidate_ids = Vec::new();
    for candidate in candidates(map, ids).await? {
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
        apply_choices(map, &choices, now).await?;
        resolve(candidate_ids, "applied", now).await?;
    }
    Ok(choices.len())
}

/// `SkipEpgMapCandidates`: the pending candidates marked skipped; how many.
pub async fn skip(map: &EpgMap, ids: &[i64], now: Timestamp) -> laravel::Result<usize> {
    let pending: Vec<i64> = candidates(map, ids)
        .await?
        .into_iter()
        .filter(|candidate| candidate.status == "pending")
        .map(|candidate| candidate.id)
        .collect();
    let skipped = pending.len();
    if skipped > 0 {
        resolve(pending, "skipped", now).await?;
    }
    Ok(skipped)
}

/// What `ChangeEpgMapCandidate` did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Changed {
    Applied,
    /// A manual pick that isn't one of the user's EPG channels.
    InvalidSelection,
    /// A pick that isn't one of the candidate's offered channels.
    InvalidCandidate,
}

impl Changed {
    /// The panel API's `status`.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Applied => "applied",
            Self::InvalidSelection => "invalid_selection",
            Self::InvalidCandidate => "invalid_candidate",
        }
    }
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

/// `ChangeEpgMapCandidate`: the candidate's channel mapped to one of its offered EPG channels,
/// or (`manual`) any of the user's, and the candidate updated to the pick and applied.
pub async fn change(
    map: &EpgMap,
    candidate: i64,
    epg_channel_id: i64,
    manual: bool,
    now: Timestamp,
) -> laravel::Result<Changed> {
    let Some(candidate) = candidates(map, &[candidate]).await?.pop() else {
        return Err(laravel::abort_with(404, "EpgMapCandidate not found."));
    };

    let selected = if manual {
        let epg_channel = EpgChannel::query()
            .filter(EpgChannel::user_id.eq(map.user_id) & EpgChannel::id.eq(epg_channel_id))
            .first()
            .await?;
        let Some(epg_channel) = epg_channel else {
            return Ok(Changed::InvalidSelection);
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
            .clone()
            .map(|alternatives| alternatives.0)
            .unwrap_or_default();
        let Some(selected) = std::iter::once(top).chain(alternatives).find(|offered| {
            offered
                .get("epg_channel_id")
                .is_some_and(|id| loosely_equals(id, epg_channel_id))
        }) else {
            return Ok(Changed::InvalidCandidate);
        };
        selected
    };

    apply_choices(map, &[(candidate.channel_id, epg_channel_id)], now).await?;

    let confidence = match selected.get("confidence") {
        Some(Value::Number(number)) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value as i64))
            .unwrap_or(i64::from(candidate.top_confidence)),
        _ => i64::from(candidate.top_confidence),
    };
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
    Ok(Changed::Applied)
}

/// The `sync_reset` model a map's candidate review is reset under. A reset or a new build marks
/// it, so the builds queued before it skip themselves.
pub const CANDIDATES_RESET: &str = "EpgMapCandidates";

/// `BuildEpgMapCandidates`: the map's candidates cleared and built again in the background.
pub async fn build(map: &EpgMap, now: Timestamp) -> laravel::Result<()> {
    sync_reset::record_reset(CANDIDATES_RESET, map.id).await?;
    EpgMapCandidate::query()
        .filter(EpgMapCandidate::epg_map_id.eq(map.id))
        .delete()
        .await?;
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
        options: CandidateOptions::for_map(map),
        timezone: app_time::timezone(None).iana_name().map(str::to_owned),
        queued_at: Some(sync_reset::now()),
    }
    .dispatch()
    .await?;
    Ok(())
}

/// `ResetEpgMapCandidates`: a stuck build's flag cleared (dirty only, as `update()` writes) and
/// the map's candidates deleted.
pub async fn reset(map: &EpgMap, now: Timestamp) -> laravel::Result<()> {
    // The builds still queued stop, rather than filling the cleared list again
    sync_reset::record_reset(CANDIDATES_RESET, map.id).await?;
    if map.candidates_building {
        EpgMap::query()
            .filter(EpgMap::id.eq(map.id))
            .update_values(Values::new().set("candidates_building", false).set("updated_at", now))
            .await?;
    }
    EpgMapCandidate::query()
        .filter(EpgMapCandidate::epg_map_id.eq(map.id))
        .delete()
        .await?;
    Ok(())
}
