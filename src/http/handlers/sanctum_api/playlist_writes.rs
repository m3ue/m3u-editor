//! The token API's playlist routes: `PlaylistController::refreshPlaylist()`, `update()` and
//! `mergeChannels()`, and `EpgController::refreshEpg()`.

use laravel::db::{self, col};
use laravel::prelude::*;
use laravel::str::Uuid;
use laravel::validation::{Sometimes, ValidatesRequest, ValidationError};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};

use super::{Call, forbidden, not_found};
use crate::http::handlers::ui::resource::list::fresh_timestamp;
use crate::http::handlers::ui::resource::rules::UrlIsAllowed;
use crate::http::input::Input;
use crate::http::middleware::throttle::throttle;
use crate::http::response::php_json;
use crate::jobs::MergePlaylistChannels;
use crate::models::{Epg, Group, Playlist};
use crate::playlist::channel_merge::Options;
use crate::playlist::output::{self, Kind};
use crate::support::settings::GeneralSettings;

/// The priority attributes `normalizePriorityAttributes()` keeps.
const PRIORITY_ATTRIBUTES: [&str; 6] = [
    "playlist_priority",
    "group_priority",
    "catchup_support",
    "resolution",
    "codec",
    "keyword_match",
];

/// A 422 in the validator's shape, for one field's message.
fn invalid(field: &str, message: &str) -> Response {
    php_json(422, &json!({ "message": message, "errors": { field: [message] } }))
}

/// The `force` query value (`boolean`, default true): `Err` with the 422 when it isn't one.
fn force(input: &Input) -> Result<bool, Response> {
    match input.get("force") {
        None | Some(Value::Null) => Ok(true),
        Some(Value::Bool(value)) => Ok(*value),
        Some(Value::String(text)) if matches!(text.as_str(), "1" | "true") => Ok(true),
        Some(Value::String(text)) if matches!(text.as_str(), "0" | "false") => Ok(false),
        Some(_) => Err(invalid("force", "The force field must be true or false.")),
    }
}

/// `GET /playlist/{uuid}/sync` (public, `throttle:5,1,playlist-sync`): the playlist's sync, as
/// the UI's "Sync and Process" queues it.
pub(super) async fn sync_playlist(request: Request, uuid: String) -> laravel::Result<Response> {
    if let Some(response) = throttle(&request, 5, 1, "playlist-sync").await {
        return Ok(response);
    }
    let force = match force(&super::super::xtream::input(&request)) {
        Ok(force) => force,
        Err(response) => return Ok(response),
    };
    let resolved = output::resolve(&uuid).await?;
    let Some(resolved) = resolved else {
        return Ok(php_json(404, &json!({ "Error": "Playlist Not Found" })));
    };
    // Only a standard playlist has a source to sync
    let Some(playlist) = Playlist::query()
        .find(resolved.id)
        .await?
        .filter(|_| resolved.kind == Kind::Standard)
    else {
        return Ok(php_json(
            422,
            &json!({ "message": "Only standard playlists can be synced" }),
        ));
    };
    crate::playlist::actions::process_as(&playlist, force, "api_refresh", fresh_timestamp().await?).await?;
    Ok(php_json(
        200,
        &json!({ "message": format!("Playlist \"{}\" is currently being synced...", playlist.name) }),
    ))
}

/// `GET /epg/{uuid}/sync` (public, `throttle:5,1,epg-sync`): the EPG's import, as the UI's
/// "Process" queues it.
pub(super) async fn sync_epg(request: Request, uuid: String) -> laravel::Result<Response> {
    if let Some(response) = throttle(&request, 5, 1, "epg-sync").await {
        return Ok(response);
    }
    let force = match force(&super::super::xtream::input(&request)) {
        Ok(force) => force,
        Err(response) => return Ok(response),
    };
    let epg = match uuid.parse::<Uuid>() {
        Ok(uuid) => Epg::query().filter(Epg::uuid_is(&uuid)).first().await?,
        Err(_) => None,
    };
    let Some(epg) = epg else {
        return Ok(php_json(404, &json!({ "message": "EPG not found" })));
    };
    if epg.is_schedules_direct_disabled() {
        return Ok(php_json(
            409,
            &json!({ "message": format!("EPG \"{}\" can't be synced while SchedulesDirect is disabled.", epg.name) }),
        ));
    }
    crate::epg::actions::process_as(&epg, force, fresh_timestamp().await?).await?;
    Ok(php_json(
        200,
        &json!({ "message": format!("EPG \"{}\" is currently being synced...", epg.name) }),
    ))
}

/// The request's JSON body as `T`, or the validator's 422.
async fn validated<T: DeserializeOwned + ValidatesRequest + Send>(
    call: &Call<'_>,
) -> laravel::Result<Result<T, Response>> {
    match call.request.validate::<T>().await {
        Ok(input) => Ok(Ok(input)),
        Err(ValidationError::Invalid(errors)) => {
            let fields: Map<String, Value> = errors
                .errors()
                .iter()
                .map(|(field, messages)| (field.to_string(), json!(messages)))
                .collect();
            let all: Vec<String> = errors
                .errors()
                .iter()
                .flat_map(|(_, messages)| messages.iter().map(ToString::to_string))
                .collect();
            let mut message = all.first().cloned().unwrap_or_default();
            if all.len() > 1 {
                let more = all.len() - 1;
                message.push_str(&format!(" (and {more} more error{})", if more == 1 { "" } else { "s" }));
            }
            Ok(Err(php_json(422, &json!({ "message": message, "errors": fields }))))
        }
        Err(ValidationError::Failed(error)) => Err(error),
    }
}

/// The caller's standard playlist, or the controller's 404, 422 or 403 (naming `what` the
/// endpoint does).
async fn owned_playlist(call: &Call<'_>, uuid: &str, what: &str) -> laravel::Result<Result<Playlist, Response>> {
    let Some(resolved) = output::resolve(uuid).await? else {
        return Ok(Err(not_found("Playlist not found")));
    };
    let playlist = Playlist::query().find(resolved.id).await?;
    let Some(playlist) = playlist.filter(|_| resolved.kind == Kind::Standard) else {
        return Ok(Err(php_json(
            422,
            &json!({ "success": false, "message": format!("Only standard playlists support this {what} endpoint") }),
        )));
    };
    if playlist.user_id != Some(call.user_id) {
        let verb = if what == "update" { "update" } else { "merge" };
        return Ok(Err(forbidden(&format!(
            "You do not have permission to {verb} this playlist"
        ))));
    }
    Ok(Ok(playlist))
}

/// What `PATCH /playlist/{uuid}` takes.
#[laravel::input]
#[validate(anyone)]
pub(super) struct UpdatePlaylist {
    #[validate(required, url, max_length(4000), UrlIsAllowed)]
    url: String,
    #[validate(max_length(255))]
    #[serde(default)]
    username: Sometimes<Option<String>>,
    #[validate(max_length(255))]
    #[serde(default)]
    password: Sometimes<Option<String>>,
    #[serde(default)]
    resync: Sometimes<bool>,
}

/// `PATCH /playlist/{uuid}`: the playlist's source URL (an Xtream playlist's `xtream_config`
/// URL and, optionally, its credentials), saved only when it changed, then a resync on request.
pub(super) async fn update(call: &Call<'_>, uuid: &str) -> laravel::Result<Response> {
    let playlist = match owned_playlist(call, uuid, "update").await? {
        Ok(playlist) => playlist,
        Err(response) => return Ok(response),
    };
    let input = match validated::<UpdatePlaylist>(call).await? {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    // The `url` rule takes `file://` too, which would read a file on the server
    if !(input.url.starts_with("http://") || input.url.starts_with("https://")) {
        return Ok(invalid("url", "Must be a valid URL"));
    }
    let url = input.url.trim_end_matches('/').to_owned();
    let xtream = playlist.source_type.as_deref() == Some("xtream");
    let mut values = db::Values::new();
    let mut dirty = false;
    if xtream {
        let mut config = match playlist.xtream_config.clone() {
            Some(Value::Object(config)) => config,
            _ => Map::new(),
        };
        let before = Value::Object(config.clone());
        let url_changed = config.get("url").and_then(Value::as_str) != Some(url.as_str());
        config.insert("url".into(), Value::String(url.clone()));
        if let Some(Some(username)) = input.username.present() {
            config.insert("username".into(), Value::String(username.clone()));
        }
        if let Some(Some(password)) = input.password.present() {
            config.insert("password".into(), Value::String(password.clone()));
        }
        let config = Value::Object(config);
        if config != before {
            values = values.set("xtream_config", config);
            dirty = true;
        }
        let fallbacks_empty = playlist
            .xtream_fallback_urls
            .as_ref()
            .is_some_and(|urls| urls.as_array().is_some_and(Vec::is_empty));
        if url_changed && !fallbacks_empty {
            values = values.set("xtream_fallback_urls", json!([]));
            dirty = true;
        }
    } else {
        if !input.username.is_missing() || !input.password.is_missing() {
            return Ok(php_json(
                422,
                &json!({ "success": false, "message": "Credentials are only supported for Xtream playlists" }),
            ));
        }
        if playlist.url.as_deref() != Some(url.as_str()) {
            values = values.set("url", url.clone());
            dirty = true;
        }
    }

    if dirty {
        let now = fresh_timestamp().await?;
        // The `updating` hook's default sync schedule, then the `updated` listeners
        let interval: Option<String> = db::table("playlists")
            .filter(col("id").eq(playlist.id))
            .value("sync_interval")
            .await?;
        if interval.as_deref().is_none_or(crate::support::strings::falsy) {
            values = values.set("sync_interval", "0 0 * * *");
        }
        db::table("playlists")
            .filter(col("id").eq(playlist.id))
            .update(values.set("updated_at", now))
            .await?;
        crate::playlist::profiles::playlist_updated(playlist.id).await?;
    }

    let resync = dirty && input.resync.present().copied().unwrap_or(false);
    if resync {
        let saved = Playlist::query().find(playlist.id).await?.or_abort(404)?;
        crate::playlist::actions::process_as(&saved, true, "api_save_resync", fresh_timestamp().await?).await?;
    }
    Ok(php_json(
        200,
        &json!({
            "success": true,
            "message": if resync {
                "Playlist updated successfully and resync dispatched"
            } else {
                "Playlist updated successfully"
            },
            "data": {
                "uuid": playlist.uuid,
                "name": playlist.name,
                "url": url,
                "resync_dispatched": resync,
            },
        }),
    ))
}

/// A `group_priorities` entry.
#[laravel::input]
#[validate(anyone)]
pub(super) struct GroupPriority {
    group_id: i64,
    #[validate(min_value(1), max_value(1000))]
    weight: i64,
}

/// A `fallback_alias_rules` entry.
#[laravel::input]
#[validate(anyone)]
pub(super) struct AliasRule {
    #[validate(required, max_length(255))]
    label: String,
    #[serde(default)]
    aliases: Sometimes<Vec<String>>,
}

/// What `POST /playlist/{uuid}/merge-channels` takes: overrides of the playlist's auto-merge
/// settings.
#[laravel::input]
#[validate(anyone)]
pub(super) struct MergeChannels {
    #[serde(default)]
    preferred_playlist_id: Sometimes<Option<i64>>,
    #[serde(default)]
    playlist_id: Sometimes<Option<i64>>,
    #[serde(default)]
    failover_playlists: Sometimes<Vec<Value>>,
    #[serde(default)]
    group_id: Sometimes<Option<i64>>,
    #[serde(default)]
    check_resolution: Sometimes<bool>,
    #[serde(default)]
    by_resolution: Sometimes<bool>,
    #[serde(default)]
    deactivate_failover_channels: Sometimes<bool>,
    #[serde(default)]
    force_complete_remerge: Sometimes<bool>,
    #[serde(default)]
    prefer_catchup_as_primary: Sometimes<bool>,
    #[serde(default)]
    new_channels_only: Sometimes<bool>,
    #[validate(one_of(["hevc", "h264"]))]
    #[serde(default)]
    prefer_codec: Sometimes<Option<String>>,
    #[serde(default)]
    priority_keywords: Sometimes<Vec<String>>,
    #[serde(default)]
    exclude_disabled_groups: Sometimes<bool>,
    #[serde(default)]
    group_priorities: Sometimes<Vec<GroupPriority>>,
    #[serde(default)]
    priority_attributes: Sometimes<Vec<Value>>,
    #[serde(default)]
    fallback_name_matching_enabled: Sometimes<bool>,
    #[validate(one_of(["normalized_name", "alias_rules", "normalized_name_and_alias_rules"]))]
    #[serde(default)]
    fallback_name_matching_mode: Sometimes<String>,
    #[serde(default)]
    fallback_alias_rules: Sometimes<Vec<AliasRule>>,
    #[validate(one_of(["stream_id", "tmdb_id"]))]
    #[serde(default)]
    merge_key: Sometimes<String>,
}

/// `normalizePriorityAttributes()`: the known attributes (strings, or `{attribute}` objects),
/// trimmed, each once.
fn priority_attributes(items: &[Value]) -> Vec<String> {
    let mut normalized: Vec<String> = Vec::new();
    for item in items {
        let candidate = if item.is_object() {
            item.get("attribute")
        } else {
            Some(item)
        };
        if let Some(text) = candidate.and_then(Value::as_str).map(str::trim)
            && PRIORITY_ATTRIBUTES.contains(&text)
            && !normalized.iter().any(|known| known == text)
        {
            normalized.push(text.to_owned());
        }
    }
    normalized
}

/// `normalizeFailoverPlaylistIds()`: positive ids (numbers, numeric text, or
/// `{playlist_failover_id}` objects), each once.
fn failover_ids(items: &[Value]) -> Vec<i64> {
    let mut ids: Vec<i64> = Vec::new();
    for item in items {
        let candidate = if item.is_object() || item.is_array() {
            item.get("playlist_failover_id")
        } else {
            Some(item)
        };
        let id = match candidate {
            Some(Value::Number(number)) => number.as_f64().map(|number| number as i64),
            Some(Value::String(text)) => text.trim().parse::<f64>().ok().map(|number| number as i64),
            _ => None,
        };
        if let Some(id) = id.filter(|id| *id > 0)
            && !ids.contains(&id)
        {
            ids.push(id);
        }
    }
    ids
}

/// The ids of `ids` that are the user's playlists, in the database's order.
async fn users_playlists(user_id: i64, ids: &[i64]) -> laravel::Result<Vec<i64>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    db::table("playlists")
        .filter(col("user_id").eq(user_id) & col("id").is_in(ids.to_vec()))
        .pluck("id")
        .await
}

/// `POST /playlist/{uuid}/merge-channels`: the same merge the UI's "Merge Same ID" queues, from
/// the playlist's auto-merge settings with the request's overrides.
pub(super) async fn merge_channels(call: &Call<'_>, uuid: &str) -> laravel::Result<Response> {
    let playlist = match owned_playlist(call, uuid, "merge").await? {
        Ok(playlist) => playlist,
        Err(response) => return Ok(response),
    };
    let input = match validated::<MergeChannels>(call).await? {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    let user_id = call.user_id;

    // The `exists` rules, scoped to the user (and the group to this playlist)
    for (field, id) in [
        (
            "preferred_playlist_id",
            input.preferred_playlist_id.present().copied().flatten(),
        ),
        ("playlist_id", input.playlist_id.present().copied().flatten()),
    ] {
        if let Some(id) = id
            && users_playlists(user_id, &[id]).await?.is_empty()
        {
            return Ok(invalid(
                field,
                &format!("The selected {} is invalid.", field.replace('_', " ")),
            ));
        }
    }
    if let Some(Some(group_id)) = input.group_id.present()
        && Group::query()
            .filter(Group::id.eq(*group_id) & Group::user_id.eq(user_id) & Group::playlist_id.eq(playlist.id))
            .first()
            .await?
            .is_none()
    {
        return Ok(invalid("group_id", "The selected group id is invalid."));
    }
    if let Some(priorities) = input.group_priorities.present() {
        for (index, priority) in priorities.iter().enumerate() {
            let owned = Group::query()
                .filter(Group::id.eq(priority.group_id) & Group::user_id.eq(user_id))
                .first()
                .await?
                .is_some();
            if !owned {
                let field = format!("group_priorities.{index}.group_id");
                return Ok(invalid(
                    &field,
                    &format!("The selected {} is invalid.", field.replace('_', " ")),
                ));
            }
        }
    }
    if let Some(keywords) = input.priority_keywords.present() {
        for (index, keyword) in keywords.iter().enumerate() {
            if keyword.chars().count() > 255 {
                let field = format!("priority_keywords.{index}");
                return Ok(invalid(
                    &field,
                    &format!(
                        "The {} field must not be greater than 255 characters.",
                        field.replace('_', " ")
                    ),
                ));
            }
        }
    }

    // The stored settings, then the request's overrides
    let mut config = match &playlist.auto_merge_config {
        Some(Value::Object(config)) => config.clone(),
        _ => Map::new(),
    };
    if let Some(Value::Array(items)) = config.get("priority_attributes") {
        let normalized = priority_attributes(items);
        config.insert("priority_attributes".into(), json!(normalized));
    }
    let overrides: [(&str, Option<Value>); 12] = [
        (
            "force_complete_remerge",
            input.force_complete_remerge.present().map(|value| json!(value)),
        ),
        (
            "prefer_catchup_as_primary",
            input.prefer_catchup_as_primary.present().map(|value| json!(value)),
        ),
        (
            "new_channels_only",
            input.new_channels_only.present().map(|value| json!(value)),
        ),
        ("prefer_codec", input.prefer_codec.present().map(|value| json!(value))),
        (
            "priority_keywords",
            input.priority_keywords.present().map(|value| json!(value)),
        ),
        (
            "exclude_disabled_groups",
            input.exclude_disabled_groups.present().map(|value| json!(value)),
        ),
        (
            "group_priorities",
            input.group_priorities.present().map(|items| {
                items
                    .iter()
                    .map(|item| json!({ "group_id": item.group_id, "weight": item.weight }))
                    .collect()
            }),
        ),
        (
            "priority_attributes",
            input
                .priority_attributes
                .present()
                .map(|items| json!(priority_attributes(items))),
        ),
        (
            "fallback_name_matching_enabled",
            input.fallback_name_matching_enabled.present().map(|value| json!(value)),
        ),
        (
            "fallback_name_matching_mode",
            input.fallback_name_matching_mode.present().map(|value| json!(value)),
        ),
        (
            "fallback_alias_rules",
            input.fallback_alias_rules.present().map(|items| {
                items
                    .iter()
                    .map(|rule| {
                        let mut entry = json!({ "label": rule.label });
                        if let Some(aliases) = rule.aliases.present() {
                            entry["aliases"] = json!(aliases);
                        }
                        entry
                    })
                    .collect()
            }),
        ),
        ("merge_key", input.merge_key.present().map(|value| json!(value))),
    ];
    for (key, value) in overrides {
        if let Some(value) = value {
            config.insert(key.into(), value);
        }
    }
    if let Some(value) = input.check_resolution.present().or(input.by_resolution.present()) {
        config.insert("check_resolution".into(), json!(value));
    }
    if let Some(items) = input.failover_playlists.present() {
        let requested = failover_ids(items);
        let valid = users_playlists(user_id, &requested).await?;
        let invalid_ids: Vec<i64> = requested.iter().copied().filter(|id| !valid.contains(id)).collect();
        if !invalid_ids.is_empty() {
            return Ok(php_json(
                422,
                &json!({
                    "success": false,
                    "message": "One or more failover playlist IDs are invalid for this user",
                    "data": { "invalid_failover_playlist_ids": invalid_ids },
                }),
            ));
        }
        config.insert("failover_playlists".into(), json!(valid));
    }
    let setting = |key: &str| config.get(key).filter(|value| !value.is_null());
    let flag = |key: &str, default: bool| setting(key).map_or(default, crate::support::json::truthy);

    // The preferred playlist: the request's, else the stored one, if it's the user's
    let (preferred, from_request) = match (input.preferred_playlist_id.present(), input.playlist_id.present()) {
        (Some(id), _) | (None, Some(id)) => (*id, true),
        (None, None) => (
            setting("preferred_playlist_id")
                .filter(|id| crate::support::json::truthy(id))
                .map(crate::support::json::int),
            false,
        ),
    };
    let mut preferred_id = None;
    if let Some(id) = preferred.filter(|id| *id != 0) {
        preferred_id = users_playlists(user_id, &[id]).await?.first().copied();
        if preferred_id.is_none() && from_request {
            return Ok(php_json(
                422,
                &json!({ "success": false, "message": "The preferred_playlist_id is invalid or does not belong to your account" }),
            ));
        }
    }
    let effective_preferred = preferred_id.unwrap_or(playlist.id);

    let stored_failovers = failover_ids(
        setting("failover_playlists")
            .and_then(Value::as_array)
            .map_or(&[][..], Vec::as_slice),
    );
    let failover_playlist_ids = users_playlists(user_id, &stored_failovers).await?;

    // The current playlist first, then its failovers
    let mut playlists = vec![json!({ "playlist_failover_id": playlist.id })];
    playlists.extend(
        failover_playlist_ids
            .iter()
            .filter(|id| **id != playlist.id)
            .map(|id| json!({ "playlist_failover_id": id })),
    );

    let check_resolution = flag("check_resolution", false);
    let deactivate_failover_channels = input
        .deactivate_failover_channels
        .present()
        .copied()
        .unwrap_or(playlist.auto_merge_deactivate_failover);
    let force_complete_remerge = flag("force_complete_remerge", false);
    let prefer_catchup_as_primary = flag("prefer_catchup_as_primary", false);
    let new_channels_only = flag("new_channels_only", true);
    let group_id = input.group_id.present().copied().flatten();
    let weighted_config = weighted_config(&config);
    let fallback_enabled = flag("fallback_name_matching_enabled", false);
    let merge_key = match setting("merge_key").and_then(Value::as_str) {
        Some("tmdb_id") => "tmdb_id",
        _ => "stream_id",
    };

    let options = Options {
        user_id,
        auto_merge_playlist_id: None,
        playlists,
        playlist_id: effective_preferred,
        check_resolution,
        deactivate_failover_channels,
        force_complete_remerge,
        prefer_catchup_as_primary,
        group_id,
        weighted_config: weighted_config.clone(),
        new_channels_only: Some(new_channels_only),
        regex_patterns: setting("regex_patterns")
            .filter(|patterns| crate::support::json::truthy(patterns))
            .and_then(Value::as_array)
            .cloned(),
        fallback_merge_config: fallback_enabled.then(|| {
            json!({
                "enabled": true,
                "mode": setting("fallback_name_matching_mode").cloned().unwrap_or_else(|| json!("normalized_name")),
                "alias_rules": setting("fallback_alias_rules").cloned().unwrap_or_else(|| json!([])),
            })
        }),
        content_type: if merge_key == "tmdb_id" { "vod" } else { "live" }.to_owned(),
        merge_key: merge_key.to_owned(),
        scrubber_aware_master_selection: false,
    };
    MergePlaylistChannels {
        playlist_id: effective_preferred,
        merges: vec![options],
        timezone: Some(GeneralSettings::load().await?.timezone_name()),
        context: json!({ "sync_run_id": null, "user_id": user_id, "chain": null }),
    }
    .dispatch()
    .await?;

    Ok(php_json(
        200,
        &json!({
            "success": true,
            "message": "Channel merge job has been queued",
            "data": {
                "playlist_uuid": playlist.uuid,
                "preferred_playlist_id": effective_preferred,
                "failover_playlist_ids": failover_playlist_ids,
                "group_id": group_id,
                "check_resolution": check_resolution,
                "deactivate_failover_channels": deactivate_failover_channels,
                "force_complete_remerge": force_complete_remerge,
                "prefer_catchup_as_primary": prefer_catchup_as_primary,
                "new_channels_only": new_channels_only,
                "weighted_config_enabled": weighted_config.is_some(),
                "fallback_name_matching_enabled": fallback_enabled,
                "merge_key": merge_key,
            },
        }),
    ))
}

/// `buildMergeWeightedConfig()`: none unless a weighted option is set.
fn weighted_config(config: &Map<String, Value>) -> Option<Value> {
    let attributes = config
        .get("priority_attributes")
        .and_then(Value::as_array)
        .map(|items| priority_attributes(items))
        .unwrap_or_default();
    let keywords: Vec<&str> = config
        .get("priority_keywords")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .filter(|keyword| !keyword.trim().is_empty())
        .collect();
    let numeric = |value: &Value| match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    };
    let priorities: Vec<Value> = config
        .get("group_priorities")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let group_id = numeric(item.get("group_id")?)?;
            let weight = numeric(item.get("weight")?)?;
            Some(json!({ "group_id": group_id as i64, "weight": weight as i64 }))
        })
        .collect();
    let codec = config
        .get("prefer_codec")
        .and_then(Value::as_str)
        .filter(|codec| matches!(*codec, "hevc" | "h264"));
    let exclude_disabled = config
        .get("exclude_disabled_groups")
        .cloned()
        .unwrap_or(Value::Bool(false));
    let weighted = !attributes.is_empty()
        || !priorities.is_empty()
        || !keywords.is_empty()
        || codec.is_some()
        || crate::support::json::truthy(&exclude_disabled);
    weighted.then(|| {
        json!({
            "priority_attributes": attributes,
            "group_priorities": priorities,
            "priority_keywords": keywords,
            "prefer_codec": codec,
            "exclude_disabled_groups": exclude_disabled,
        })
    })
}
