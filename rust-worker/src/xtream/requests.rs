//! Content requests (`request_search`, `request_submit`, `request_history`, `request_status`,
//! `request_dismiss`, and `ContentRequestService` behind them): a Playlist Auth searching
//! its owner's Radarr and Sonarr integrations and asking for titles, with the per-login rate
//! limit in front of them.

use laravel::cache;
use laravel::db;
use laravel::model::create;
use laravel::prelude::*;
use serde_json::{Map, Value, json};

use super::{Context, Reply, features, request_error, request_success, request_validation_error};
use crate::media::arr::{Arr, EpisodeStatus, Kind};
use crate::media::on_demand;
use crate::media::tmdb::matching::Tmdb;
use crate::models::{ArrIntegration, ArrQueueEvent, MediaRequest, PlaylistAuth};
use crate::playlist::output::{Playlist, items};
use crate::support::{app_time, callbacks, json as php, numbers, php_cache::rate_limiter};

/// `requestRateLimit()`: a login's attempts per minute at each action.
fn rate_limit_for(action: &str) -> Option<i64> {
    match action {
        "request_search" => Some(20),
        "request_submit" => Some(5),
        "request_history" => Some(60),
        "request_status" => Some(120),
        "request_dismiss" => Some(20),
        _ => None,
    }
}

/// `requestRateLimit()`: the 429 once a login used up its minute at a request action, else
/// the attempt counted.
pub async fn rate_limit(context: &Context, action: &str) -> laravel::Result<Option<Reply>> {
    let Some(limit) = rate_limit_for(action) else {
        return Ok(None);
    };
    let Some(auth) = context.login.playlist_auth.as_ref() else {
        return Ok(None);
    };
    let effective = features::effective_playlist(&context.login.playlist).await?;
    if !features::requests_enabled(effective.as_ref(), &context.login).await? {
        return Ok(None);
    }
    let key = format!("xtream-request:{action}:{}", auth.id);
    if rate_limiter::too_many_attempts(&key, limit).await {
        let retry_after = rate_limiter::available_in(&key, context.now).await;
        return Ok(Some(
            request_error("rate_limited", "Too many requests. Please try again later.", 429)
                .with_header("Retry-After", retry_after.to_string()),
        ));
    }
    rate_limiter::hit(&key, 60, context.now).await;
    Ok(None)
}

/// `authorizedRequestPlaylist()` with the Playlist Auth: the playlist whose owner's
/// integrations the login may request from.
async fn authorized(context: &Context) -> laravel::Result<Option<(Playlist, &PlaylistAuth)>> {
    let effective = features::effective_playlist(&context.login.playlist).await?;
    if !features::requests_enabled(effective.as_ref(), &context.login).await? {
        return Ok(None);
    }
    Ok(effective.zip(context.login.playlist_auth.as_ref()))
}

fn access_denied() -> Reply {
    request_error(
        "request_access_denied",
        "Content requests are not available for these credentials.",
        403,
    )
}

/// A validation rule, as the controller's `Validator::make()` rules use them.
#[derive(Clone, Copy)]
enum Rule {
    Required,
    Nullable,
    String,
    Integer,
    Array,
    Min(f64),
    Max(f64),
    In(&'static [&'static str]),
    Distinct,
}

/// PHP's `trim()` of a string with its default characters.
fn php_trim(text: &str) -> &str {
    text.trim_matches([' ', '\t', '\n', '\r', '\0', '\x0B'])
}

/// `FILTER_VALIDATE_INT`.
fn is_integer(value: &Value) -> bool {
    match value {
        Value::Bool(flag) => *flag,
        Value::Number(number) => {
            number.is_i64()
                || number
                    .as_f64()
                    .is_some_and(|float| float.fract() == 0.0 && float.abs() < 9.2e18)
        }
        Value::String(text) => {
            let text = text.trim_matches([' ', '\t', '\n', '\r', '\x0B']);
            let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
            !digits.is_empty()
                && digits.bytes().all(|byte| byte.is_ascii_digit())
                && (digits == "0" || !digits.starts_with('0'))
                && text.parse::<i64>().is_ok()
        }
        _ => false,
    }
}

/// `Validator::make($request->all(), $rules)->errors()->keys()`: the attributes that fail,
/// in rule order (a `.*` rule expanded over the array's keys where it stands).
fn failing_fields(context: &Context, rules: &[(&str, &[Rule])]) -> Vec<String> {
    let mut attributes: Vec<(String, &[Rule])> = Vec::new();
    for (name, rules) in rules {
        match name.strip_suffix(".*") {
            Some(parent) => {
                let keys: Vec<String> = match context.input.get(parent) {
                    Some(Value::Array(items)) => (0..items.len()).map(|index| index.to_string()).collect(),
                    Some(Value::Object(map)) => map.keys().cloned().collect(),
                    _ => Vec::new(),
                };
                attributes.extend(keys.into_iter().map(|key| (format!("{parent}.{key}"), *rules)));
            }
            None => attributes.push(((*name).to_owned(), *rules)),
        }
    }
    attributes
        .into_iter()
        .filter(|(attribute, rules)| !passes(context, attribute, rules))
        .map(|(attribute, _)| attribute)
        .collect()
}

fn passes(context: &Context, attribute: &str, rules: &[Rule]) -> bool {
    let value = context.input.get(attribute);
    let nullable = rules.iter().any(|rule| matches!(rule, Rule::Nullable));
    let numeric = rules.iter().any(|rule| matches!(rule, Rule::Integer));
    // `getSize()`: a number for numeric rules, a count for arrays, else the length
    let size = |value: &Value| match value {
        _ if numeric && php::is_numeric(value) => php::float(value),
        Value::Array(items) => items.len() as f64,
        Value::Object(map) => map.len() as f64,
        other => php::to_string(other).chars().count() as f64,
    };
    for rule in rules {
        if let Rule::Required = rule {
            let filled = match value {
                None | Some(Value::Null) => false,
                Some(Value::String(text)) => !php_trim(text).is_empty(),
                Some(Value::Array(items)) => !items.is_empty(),
                Some(Value::Object(map)) => !map.is_empty(),
                Some(_) => true,
            };
            if !filled {
                return false;
            }
            continue;
        }
        // Other rules skip a missing or blank value, and a null one when nullable
        let Some(value) = value else {
            continue;
        };
        if matches!(value, Value::String(text) if php_trim(text).is_empty()) || (nullable && value.is_null()) {
            continue;
        }
        let ok = match rule {
            Rule::Required | Rule::Nullable => true,
            Rule::String => value.is_string(),
            Rule::Integer => is_integer(value),
            Rule::Array => value.is_array() || value.is_object(),
            Rule::Min(min) => size(value) >= *min,
            Rule::Max(max) => size(value) <= *max,
            Rule::In(allowed) => {
                !(value.is_array() || value.is_object()) && allowed.contains(&php::to_string(value).as_str())
            }
            Rule::Distinct => {
                let (parent, key) = attribute.rsplit_once('.').unwrap_or(("", attribute));
                let siblings: Vec<(String, Value)> = match context.input.get(parent) {
                    Some(Value::Array(items)) => items
                        .iter()
                        .enumerate()
                        .map(|(index, item)| (index.to_string(), item.clone()))
                        .collect(),
                    Some(Value::Object(map)) => map.iter().map(|(key, item)| (key.clone(), item.clone())).collect(),
                    _ => Vec::new(),
                };
                !siblings
                    .iter()
                    .any(|(other, item)| other != key && php::loose_eq(value, item))
            }
        };
        if !ok {
            return false;
        }
    }
    true
}

/// `(int) ($validated[$key] ?? $default)`.
fn int_or(context: &Context, key: &str, default: i64) -> i64 {
    context
        .input
        .get(key)
        .filter(|value| !value.is_null())
        .map_or(default, php::int)
}

/// `array_slice($items, $offset, $length)`.
fn slice<T: Clone>(items: &[T], offset: i64, length: i64) -> Vec<T> {
    let len = items.len() as i64;
    let start = if offset < 0 {
        (len + offset).max(0)
    } else {
        offset.min(len)
    };
    let end = if length < 0 {
        len + length
    } else {
        start.saturating_add(length).min(len)
    };
    if end <= start {
        return Vec::new();
    }
    items[start as usize..end as usize].to_vec()
}

/// `'last_page' => max(1, (int) ceil($total / $perPage))`, or `None` for PHP's division by zero.
fn last_page(total: usize, per_page: i64) -> Option<i64> {
    (per_page != 0).then(|| ((total as f64 / per_page as f64).ceil() as i64).max(1))
}

/// `request_search`.
pub async fn search(context: &Context) -> laravel::Result<Reply> {
    let Some((playlist, _)) = authorized(context).await? else {
        return Ok(access_denied());
    };
    let failing = failing_fields(
        context,
        &[
            (
                "query",
                &[Rule::Required, Rule::String, Rule::Min(2.0), Rule::Max(100.0)],
            ),
            ("type", &[Rule::Nullable, Rule::String, Rule::In(&["movie", "series"])]),
            ("page", &[Rule::Nullable, Rule::Integer, Rule::Min(1.0)]),
            (
                "per_page",
                &[Rule::Nullable, Rule::Integer, Rule::Min(1.0), Rule::Max(50.0)],
            ),
        ],
    );
    if !failing.is_empty() {
        return Ok(validation_error(&failing));
    }
    let term = context.input.string("query").unwrap_or_default();
    let kind = context
        .input
        .get("type")
        .filter(|value| !value.is_null())
        .map(php::to_string);
    let tmdb = on_demand::tmdb_config(&context.settings).map(|config| Tmdb::new(config, 70));
    let found = search_integrations(&playlist, &term, kind.as_deref(), tmdb.as_ref()).await?;
    if found.searched > 0 && found.unavailable == found.searched {
        return Ok(request_error(
            "providers_unavailable",
            "All request providers are temporarily unavailable.",
            503,
        ));
    }
    let page = int_or(context, "page", 1);
    let per_page = int_or(context, "per_page", 20);
    let total = found.results.len();
    let results = slice(&found.results, (page - 1).saturating_mul(per_page), per_page);
    let Some(last_page) = last_page(total, per_page) else {
        return Ok(Reply::server_error());
    };
    Ok(request_success(
        json!({ "results": results }),
        Some(json!({
            "pagination": {
                "current_page": page,
                "per_page": per_page,
                "total": total,
                "last_page": last_page,
            },
            "partial": found.unavailable > 0,
            "unavailable_providers": found.unavailable,
        })),
        200,
    ))
}

fn validation_error(fields: &[String]) -> Reply {
    request_validation_error(&fields.iter().map(String::as_str).collect::<Vec<_>>())
}

/// What `ContentRequestService::search()` found.
struct Found {
    results: Vec<Value>,
    searched: usize,
    unavailable: usize,
}

/// `ContentRequestService::search()`: each integration's titles merged by type and external
/// id, with every integration that offers one listed as a provider.
async fn search_integrations(
    playlist: &Playlist,
    term: &str,
    kind: Option<&str>,
    tmdb: Option<&Tmdb>,
) -> laravel::Result<Found> {
    let mut merged: Vec<(String, Map<String, Value>)> = Vec::new();
    let (mut searched, mut unavailable) = (0, 0);
    for integration in features::guest_arr_integrations(playlist.user_id).await? {
        let media_type = if integration.is_radarr() { "movie" } else { "series" };
        if kind.is_some_and(|kind| kind != media_type) {
            continue;
        }
        searched += 1;
        let (arr, found) = match search_integration(&integration, term).await {
            Ok(searched) => searched,
            Err(error) => {
                unavailable += 1;
                tracing::warn!(
                    integration_id = integration.id,
                    "Content request search failed: {error}"
                );
                continue;
            }
        };
        let external_key = if integration.is_radarr() { "tmdbId" } else { "tvdbId" };
        for item in found {
            let external_id = item.get(external_key).cloned().unwrap_or(Value::Null);
            if !php::truthy(&external_id) {
                continue;
            }
            let external_id = php::to_string(&external_id);
            let key = format!("{media_type}:{external_id}");
            let available = item.get("existsInLibrary") == Some(&Value::Bool(true));
            let seasons = if media_type == "series" {
                resolve_seasons(&arr, &item).await
            } else {
                Vec::new()
            };
            let provider = json!({
                "integration_id": integration.id,
                "integration_name": integration.name,
                "already_available": available,
                "seasons": seasons,
            });
            if let Some((_, result)) = merged.iter_mut().find(|(existing, _)| *existing == key) {
                if let Some(Value::Array(providers)) = result.get_mut("providers") {
                    providers.push(provider);
                }
                continue;
            }
            let details = tmdb_details(tmdb, media_type, &integration, &external_id).await;
            let detail = |name: &str| details.get(name).filter(|value| !value.is_null()).cloned();
            let field = |name: &str| item.get(name).filter(|value| !value.is_null()).cloned();
            let result = json!({
                "type": media_type,
                "external_id": external_id,
                "integration_id": integration.id,
                "integration_name": integration.name,
                "title": field("title").unwrap_or(json!("Unknown")),
                "year": field("year"),
                "overview": field("overview"),
                "poster": field("poster"),
                "fanart": field("fanart"),
                "genres": field("genres").unwrap_or(json!([])),
                "rating": field("rating"),
                "runtime": field("runtime").or_else(|| detail("runtime")),
                "certification": field("certification"),
                "cast_list": detail("cast_list").unwrap_or(json!([])),
                "clearlogo": detail("logo_url"),
                "director": normalize_directors(detail("director")),
                "seasons": seasons,
                "already_available": available,
                "providers": [provider],
            });
            if let Value::Object(result) = result {
                merged.push((key, result));
            }
        }
    }
    Ok(Found {
        results: merged
            .into_iter()
            .map(|(_, result)| apply_default_provider(result))
            .collect(),
        searched,
        unavailable,
    })
}

async fn search_integration<'a>(integration: &'a ArrIntegration, term: &str) -> laravel::Result<(Arr<'a>, Vec<Value>)> {
    let arr = Arr::make(integration)?;
    let found = arr.search(term).await?;
    Ok((arr, found))
}

/// `applyDefaultProvider()`: the result's top-level provider fields from the first
/// integration that doesn't have the title yet; available only when every one has it.
fn apply_default_provider(mut result: Map<String, Value>) -> Value {
    let providers = items(result.get("providers"));
    let available = |provider: &Value| provider.get("already_available") == Some(&Value::Bool(true));
    if let Some(default) = providers
        .iter()
        .find(|provider| !available(provider))
        .or(providers.first())
    {
        for key in ["integration_id", "integration_name", "seasons"] {
            result.insert(key.into(), default.get(key).cloned().unwrap_or(Value::Null));
        }
    }
    result.insert("already_available".into(), json!(providers.iter().all(available)));
    Value::Object(result)
}

/// `normalizeDirectors()`: a comma-joined string or a list of names, as a list.
fn normalize_directors(director: Option<Value>) -> Value {
    match director {
        None => json!([]),
        Some(Value::String(names)) => json!(
            names
                .split(',')
                .map(php_trim)
                .filter(|name| !crate::support::strings::falsy(name))
                .collect::<Vec<_>>()
        ),
        Some(other) => other,
    }
}

/// `Cache::remember()` for a week, where a `null` answer isn't kept.
async fn remember<F>(key: &str, compute: F) -> Option<Value>
where
    F: std::future::Future<Output = Option<Value>>,
{
    if let Ok(Some(cached)) = cache::get::<Value>(key).await
        && !cached.is_null()
    {
        return Some(cached);
    }
    let value = compute.await.filter(|value| !value.is_null())?;
    if let Err(error) = cache::put(key, value.clone(), 7.days()).await {
        tracing::warn!("Content request TMDB cache write failed: {error}");
    }
    Some(value)
}

/// `resolveTmdbDetails()`: TMDB cast, clearlogo, director and runtime for a result (a TVDB id
/// mapped to TMDB's first), or nothing without TMDB.
async fn tmdb_details(
    tmdb: Option<&Tmdb>,
    media_type: &str,
    integration: &ArrIntegration,
    external_id: &str,
) -> Map<String, Value> {
    let Some(tmdb) = tmdb else {
        return Map::new();
    };
    let tmdb_id = if integration.is_radarr() {
        Some(json!(numbers::int(external_id)))
    } else {
        remember(
            &format!("content_request.tmdb.tvdbmap.{external_id}"),
            tmdb.find_tmdb_id(external_id, "tvdb_id"),
        )
        .await
    };
    let Some(tmdb_id) = tmdb_id.filter(php::truthy) else {
        return Map::new();
    };
    let tmdb_id = php::int(&tmdb_id);
    let details = remember(&format!("content_request.tmdb.details.{media_type}.{tmdb_id}"), async {
        if media_type == "series" {
            tmdb.tv_details(tmdb_id).await
        } else {
            tmdb.movie_details(tmdb_id).await
        }
    })
    .await;
    match details {
        Some(Value::Object(details)) => details,
        _ => Map::new(),
    }
}

/// `resolveSeasons()`: a series' seasons and how many of their episodes have files (from the
/// library's episodes when Sonarr has the series, else the lookup's statistics).
async fn resolve_seasons(arr: &Arr<'_>, item: &Value) -> Vec<Value> {
    let library_id = item.get("libraryId").filter(|id| !id.is_null()).map(php::int);
    let mut episode_status = EpisodeStatus::new();
    if let Some(library_id) = library_id.filter(|id| *id != 0)
        && arr.kind == Kind::Sonarr
    {
        match arr.episode_status(library_id).await {
            Ok(status) => episode_status = status,
            Err(error) => tracing::warn!(library_id, "Failed to fetch authoritative episode status: {error}"),
        }
    }
    let mut seasons: Vec<(i64, Value)> = Vec::new();
    for season in items(item.get("seasons")) {
        let Some(number) = season.get("seasonNumber").filter(|number| php::is_numeric(number)) else {
            continue;
        };
        let number = php::int(number);
        if number < 0 || seasons.iter().any(|(existing, _)| *existing == number) {
            continue;
        }
        let statistic = |name: &str| {
            season
                .get("statistics")
                .and_then(|statistics| statistics.get(name))
                .cloned()
                .unwrap_or(Value::Null)
        };
        let entry = match episode_status.get(&number) {
            Some(episodes) => {
                let with_files = episodes.values().filter(|has_file| **has_file).count();
                json!({
                    "season_number": number,
                    "episode_count": episodes.len(),
                    "episode_file_count": with_files,
                    "has_file": with_files > 0,
                })
            }
            None => json!({
                "season_number": number,
                "episode_count": statistic("episodeCount"),
                "episode_file_count": statistic("episodeFileCount"),
                "has_file": php::int(&statistic("episodeFileCount")) > 0,
            }),
        };
        seasons.push((number, entry));
    }
    seasons.sort_by_key(|(number, _)| *number);
    seasons.into_iter().map(|(_, season)| season).collect()
}

/// A failed submission's code, message and status.
fn submit_error(code: &str, message: &str) -> Reply {
    let status = match code {
        "already_requested" | "already_available" => 409,
        "not_found" => 404,
        "provider_unavailable" => 503,
        "submission_failed" => 502,
        _ => 422,
    };
    request_error(code, message, status)
}

/// `request_submit`.
pub async fn submit(context: &Context) -> laravel::Result<Reply> {
    let Some((playlist, auth)) = authorized(context).await? else {
        return Ok(access_denied());
    };
    let failing = failing_fields(
        context,
        &[
            ("type", &[Rule::Required, Rule::String, Rule::In(&["movie", "series"])]),
            ("integration_id", &[Rule::Required, Rule::Integer, Rule::Min(1.0)]),
            ("external_id", &[Rule::Required, Rule::Integer, Rule::Min(1.0)]),
            ("seasons", &[Rule::Nullable, Rule::Array, Rule::Min(1.0)]),
            ("seasons.*", &[Rule::Integer, Rule::Min(0.0), Rule::Distinct]),
        ],
    );
    if !failing.is_empty() {
        return Ok(validation_error(&failing));
    }
    let kind = context.input.string("type").unwrap_or_default();
    let integration_id = int_or(context, "integration_id", 0);
    let external_id = int_or(context, "external_id", 0);
    let seasons = context
        .input
        .get("seasons")
        .filter(|seasons| !seasons.is_null())
        .map(|seasons| items(Some(seasons)));

    let integration = features::guest_arr_integrations(playlist.user_id)
        .await?
        .into_iter()
        .find(|integration| integration.id == integration_id);
    let Some(integration) =
        integration.filter(|integration| kind == if integration.is_radarr() { "movie" } else { "series" })
    else {
        return Ok(submit_error(
            "invalid_integration",
            "The selected integration is not available.",
        ));
    };

    let already_requested = MediaRequest::query()
        .filter(
            MediaRequest::playlist_auth_id.eq(auth.id)
                & MediaRequest::arr_integration_id.eq(integration.id)
                & MediaRequest::external_id.eq(external_id.to_string())
                & MediaRequest::request_type.eq(kind.as_str())
                & MediaRequest::status.is_in(["pending", "approved"]),
        )
        .exists()
        .await?;
    if already_requested {
        return Ok(submit_error(
            "already_requested",
            "This title has already been requested.",
        ));
    }

    // `ArrService::make()` runs outside the provider's try
    let Ok(arr) = Arr::make(&integration) else {
        return Ok(Reply::server_error());
    };
    let is_movie = kind == "movie";
    let external_key = if is_movie { "tmdbId" } else { "tvdbId" };
    let item = match lookup(&arr, external_id).await {
        Ok(None) => return Ok(submit_error("already_available", "This title is already available.")),
        Ok(Some(item)) => item,
        Err(error) => {
            tracing::warn!(
                integration_id = integration.id,
                "Content request lookup failed: {error}"
            );
            return Ok(submit_error(
                "provider_unavailable",
                "The request provider is temporarily unavailable.",
            ));
        }
    };
    let Some(item) = item else {
        return Ok(submit_error("not_found", "The requested title was not found."));
    };

    let field = |name: &str| item.get(name).filter(|value| !value.is_null()).cloned();
    let mut payload = Map::new();
    payload.insert(external_key.into(), json!(external_id));
    payload.insert("title".into(), field("title").unwrap_or(Value::Null));
    payload.insert("titleSlug".into(), field("titleSlug").unwrap_or(Value::Null));
    payload.insert("images".into(), field("images").unwrap_or(json!([])));
    payload.insert("qualityProfileId".into(), json!(integration.quality_profile_id));
    payload.insert("rootFolderPath".into(), json!(integration.root_folder_path));
    payload.insert(
        (if is_movie {
            "searchForMovie"
        } else {
            "searchForMissingEpisodes"
        })
        .into(),
        json!(true),
    );

    if !is_movie && let Some(selected) = &seasons {
        let item_seasons = items(field("seasons").as_ref());
        let number = |season: &Value| php::int(&season.get("seasonNumber").cloned().unwrap_or(Value::Null));
        let available: Vec<String> = item_seasons.iter().map(|season| number(season).to_string()).collect();
        // `array_diff()` compares as strings
        if selected
            .iter()
            .any(|season| !available.contains(&php::to_string(season)))
        {
            return Ok(submit_error(
                "invalid_seasons",
                "One or more selected seasons are unavailable.",
            ));
        }
        // `in_array(..., true)`: only selections sent as integers match
        let monitored = |number: i64| selected.iter().any(|season| season.as_i64() == Some(number));
        payload.insert(
            "seasons".into(),
            Value::Array(
                item_seasons
                    .iter()
                    .map(|season| json!({ "seasonNumber": number(season), "monitored": monitored(number(season)) }))
                    .collect(),
            ),
        );
    }

    let title = field("title").map_or_else(|| "Unknown".to_owned(), |title| php::to_string(&title));
    let now = app_time::to_second(context.wall_clock());
    let auto_approve = auth.auto_approve_requests.unwrap_or(false);
    let created = create!(MediaRequest {
        playlist_auth_id: Some(auth.id),
        arr_integration_id: integration.id,
        title,
        external_id: Some(external_id.to_string()),
        request_type: kind.clone(),
        payload: Value::Object(payload.clone()),
        status: if auto_approve { "approved" } else { "pending" },
        requested_at: now,
        reviewed_at: auto_approve.then_some(now),
        created_at: Some(now),
        updated_at: Some(now),
    })
    .await;
    let request = match created {
        Ok(request) => request,
        Err(error) if db::is_unique_violation(&error) => {
            return Ok(submit_error(
                "already_requested",
                "This title has already been requested.",
            ));
        }
        Err(error) => return Err(error),
    };

    if auto_approve && !arr.add(&payload).await {
        MediaRequest::query()
            .filter(MediaRequest::id.eq(request.id))
            .delete()
            .await?;
        return Ok(submit_error(
            "submission_failed",
            "The request provider could not accept this title.",
        ));
    }
    let status = if auto_approve { "approved" } else { "pending_approval" };
    Ok(request_success(
        json!({
            "status": status,
            "request": request.format(integration.name.as_deref(), &context.timezone),
        }),
        None,
        if auto_approve { 200 } else { 201 },
    ))
}

/// The title to request: `None` when the library already has it, else the lookup's match.
async fn lookup(arr: &Arr<'_>, external_id: i64) -> laravel::Result<Option<Option<Value>>> {
    if arr.check_exists(external_id).await?.is_some() {
        return Ok(None);
    }
    let (prefix, external_key) = match arr.kind {
        Kind::Radarr => ("tmdb:", "tmdbId"),
        Kind::Sonarr => ("tvdb:", "tvdbId"),
    };
    let found = arr
        .search(&format!("{prefix}{external_id}"))
        .await?
        .into_iter()
        .find(|result| result.get(external_key).map_or(0, php::int) == external_id);
    Ok(Some(found))
}

/// `request_history`.
pub async fn history(context: &Context) -> laravel::Result<Reply> {
    let Some((_, auth)) = authorized(context).await? else {
        return Ok(access_denied());
    };
    let failing = failing_fields(
        context,
        &[
            ("page", &[Rule::Nullable, Rule::Integer, Rule::Min(1.0)]),
            (
                "per_page",
                &[Rule::Nullable, Rule::Integer, Rule::Min(1.0), Rule::Max(50.0)],
            ),
        ],
    );
    if !failing.is_empty() {
        return Ok(validation_error(&failing));
    }
    let page = int_or(context, "page", 1);
    let per_page = int_or(context, "per_page", 20);
    let of_auth = || MediaRequest::query().filter(MediaRequest::playlist_auth_id.eq(auth.id));
    let total = of_auth().count().await? as usize;
    // `offset()` and `limit()` ignore what they can't use
    let mut query = of_auth().order_by(MediaRequest::requested_at.desc());
    let offset = (page - 1).saturating_mul(per_page).max(0);
    if offset > 0 {
        query = query.offset(offset as u64);
    }
    if per_page >= 0 {
        query = query.limit(per_page as u64);
    }
    let requests = query.get().await?;
    let mut ids: Vec<i64> = requests.iter().map(|request| request.arr_integration_id).collect();
    ids.dedup();
    let integrations = ArrIntegration::query()
        .filter(ArrIntegration::id.is_in(ids))
        .get()
        .await?;
    let name = |id: i64| {
        integrations
            .iter()
            .find(|integration| integration.id == id)
            .and_then(|integration| integration.name.as_deref())
    };
    let formatted: Vec<Value> = requests
        .iter()
        .map(|request| request.format(name(request.arr_integration_id), &context.timezone))
        .collect();
    let Some(last_page) = last_page(total, per_page) else {
        return Ok(Reply::server_error());
    };
    Ok(request_success(
        json!({ "requests": formatted }),
        Some(json!({
            "pagination": {
                "current_page": page,
                "per_page": per_page,
                "total": total,
                "last_page": last_page,
            },
        })),
        200,
    ))
}

/// The request with this id, when it's the login's own.
async fn own_request(auth: &PlaylistAuth, id: i64) -> laravel::Result<Option<MediaRequest>> {
    MediaRequest::query()
        .filter(MediaRequest::id.eq(id) & MediaRequest::playlist_auth_id.eq(auth.id))
        .first()
        .await
}

fn request_id_rules() -> [(&'static str, &'static [Rule]); 1] {
    [("request_id", &[Rule::Required, Rule::Integer, Rule::Min(1.0)])]
}

fn not_found() -> Reply {
    request_error("request_not_found", "The request was not found.", 404)
}

/// `request_status`.
pub async fn status(context: &Context) -> laravel::Result<Reply> {
    let Some((_, auth)) = authorized(context).await? else {
        return Ok(access_denied());
    };
    let failing = failing_fields(context, &request_id_rules());
    if !failing.is_empty() {
        return Ok(validation_error(&failing));
    }
    let Some(request) = own_request(auth, int_or(context, "request_id", 0)).await? else {
        return Ok(not_found());
    };
    let integration = ArrIntegration::query()
        .filter(ArrIntegration::id.eq(request.arr_integration_id))
        .first()
        .await?;
    let name = integration.as_ref().and_then(|integration| integration.name.clone());
    let mut formatted = request.format(name.as_deref(), &context.timezone);
    let Some(integration) = integration.filter(|integration| {
        request.status == "approved"
            && integration.enabled.unwrap_or(false)
            && integration.guest_enabled.unwrap_or(false)
    }) else {
        return Ok(request_success(json!({ "request": formatted }), None, 200));
    };

    let queue = match Arr::make(&integration) {
        Ok(arr) => arr.queue().await,
        Err(error) => Err(error),
    };
    let queue_item = match queue {
        Ok(queue) => queue.into_iter().find(|item| match &request.external_id {
            Some(external_id) => item
                .get("externalId")
                .filter(|id| !id.is_null())
                .is_some_and(|id| php::to_string(id) == *external_id),
            None => {
                let title = php::to_string(&item.get("title").cloned().unwrap_or(Value::Null));
                php_trim(&title).to_lowercase() == php_trim(&request.title).to_lowercase()
            }
        }),
        Err(error) => {
            tracing::warn!(
                integration_id = integration.id,
                "Content request status lookup failed: {error}"
            );
            None
        }
    };

    let (mut status, progress, quality, protocol, size, time_left, can_persist_completed) = match &queue_item {
        Some(item) => {
            let field = |name: &str| item.get(name).cloned().unwrap_or(Value::Null);
            let status = match field("trackedDownloadState").as_str() {
                Some("importPending") => "import_pending".to_owned(),
                Some("importing") => "importing".to_owned(),
                Some("imported") => "imported".to_owned(),
                Some("failedPending") => "failed".to_owned(),
                _ => php::to_string(&field("status")),
            };
            let can_persist = match &request.external_id {
                None => true,
                Some(external_id) => php::to_string(&field("externalId")) == *external_id,
            };
            (
                status,
                field("progress"),
                field("quality"),
                field("protocol"),
                field("size"),
                field("timeLeft"),
                can_persist,
            )
        }
        None => {
            let matching = match &request.external_id {
                Some(external_id) => ArrQueueEvent::external_id.eq(external_id.as_str()),
                None => ArrQueueEvent::title.eq(request.title.as_str()),
            };
            let event = ArrQueueEvent::query()
                .filter(
                    ArrQueueEvent::arr_integration_id.eq(integration.id)
                        & ArrQueueEvent::last_event_at.ge(request.requested_at)
                        & matching,
                )
                .order_by(ArrQueueEvent::last_event_at.desc())
                .first()
                .await?;
            let Some(event) = event else {
                return Ok(request_success(json!({ "request": formatted }), None, 200));
            };
            (
                event.status,
                json!(event.progress),
                json!(event.quality),
                Value::Null,
                json!(event.size),
                Value::Null,
                true,
            )
        }
    };

    if matches!(status.as_str(), "completed" | "imported") {
        if can_persist_completed && requested_seasons_available(&request, &integration).await {
            status = "completed".into();
            if let Some(completed) = complete(&request, context).await? {
                formatted = completed.format(name.as_deref(), &context.timezone);
            }
        } else {
            // An import for a season the request didn't ask for mustn't complete it
            status = "downloading".into();
        }
    }

    if let Value::Object(map) = &mut formatted {
        map.insert("status".into(), json!(status));
        map.insert("progress".into(), progress);
        map.insert("quality".into(), quality);
        map.insert("protocol".into(), protocol);
        map.insert("size".into(), size);
        map.insert("time_left".into(), time_left);
    }
    Ok(request_success(json!({ "request": formatted }), None, 200))
}

/// `requestedSeasonsAreAvailable()`: for a series request scoped to seasons, whether every
/// one it monitors has episode files in Sonarr's library.
async fn requested_seasons_available(request: &MediaRequest, integration: &ArrIntegration) -> bool {
    if request.request_type != "series" {
        return true;
    }
    let monitored: Vec<i64> = items(request.payload.get("seasons"))
        .iter()
        .filter(|season| season.get("monitored").is_some_and(php::truthy))
        .map(|season| php::int(&season.get("seasonNumber").cloned().unwrap_or(Value::Null)))
        .collect();
    let Some(external_id) = request.external_id.as_deref().filter(|_| !monitored.is_empty()) else {
        return true;
    };
    seasons_have_files(integration, external_id, &monitored)
        .await
        .unwrap_or_else(|error| {
            tracing::warn!(
                integration_id = integration.id,
                "Content request season availability check failed: {error}"
            );
            false
        })
}

async fn seasons_have_files(integration: &ArrIntegration, external_id: &str, seasons: &[i64]) -> laravel::Result<bool> {
    let arr = Arr::make(integration)?;
    if arr.kind != Kind::Sonarr {
        return Ok(true);
    }
    let Some(exists) = arr.check_exists(numbers::int(external_id)).await? else {
        return Ok(false);
    };
    let status = arr.episode_status(exists.id).await?;
    Ok(seasons.iter().all(|season| {
        status
            .get(season)
            .is_some_and(|episodes| episodes.values().any(|has_file| *has_file))
    }))
}

/// `completeRequest()`: the request moved from approved to completed, when it still was;
/// the editor then broadcasts the change and notifies the requester. The refreshed request,
/// or `None` when another check got there first.
async fn complete(request: &MediaRequest, context: &Context) -> laravel::Result<Option<MediaRequest>> {
    let now = app_time::to_second(context.wall_clock());
    let updated = laravel::model::update!(MediaRequest::query()
        .filter(MediaRequest::id.eq(request.id) & MediaRequest::status.eq("approved")) {
        status: "completed",
        updated_at: Some(now),
    })
    .await?;
    if updated != 1 {
        return Ok(None);
    }
    callbacks::push(
        "default",
        "App\\Jobs\\RustWorker\\MediaRequestCompleted@handle",
        json!({ "request_id": request.id }),
    )
    .await?;
    MediaRequest::query()
        .filter(MediaRequest::id.eq(request.id))
        .first()
        .await
}

/// `request_dismiss`.
pub async fn dismiss(context: &Context) -> laravel::Result<Reply> {
    let Some((_, auth)) = authorized(context).await? else {
        return Ok(access_denied());
    };
    let failing = failing_fields(context, &request_id_rules());
    if !failing.is_empty() {
        return Ok(validation_error(&failing));
    }
    let request_id = int_or(context, "request_id", 0);
    let Some(request) = own_request(auth, request_id).await? else {
        return Ok(not_found());
    };
    if !request.is_dismissible() {
        return Ok(request_error(
            "request_not_dismissible",
            "Only completed or rejected requests can be dismissed.",
            409,
        ));
    }
    MediaRequest::query()
        .filter(MediaRequest::id.eq(request.id))
        .delete()
        .await?;
    Ok(request_success(
        json!({ "dismissed": true, "request_id": request_id }),
        None,
        200,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_integers_as_filter_var_does() {
        for valid in [
            json!(5),
            json!("12"),
            json!(" 7 "),
            json!("+3"),
            json!("-0"),
            json!(2.0),
            json!(true),
        ] {
            assert!(is_integer(&valid), "{valid}");
        }
        for invalid in [
            json!("012"),
            json!("1.5"),
            json!(2.5),
            json!(false),
            json!(null),
            json!("abc"),
            json!([1]),
        ] {
            assert!(!is_integer(&invalid), "{invalid}");
        }
    }

    #[test]
    fn slices_as_array_slice_does() {
        let items = [1, 2, 3, 4, 5];
        assert_eq!(slice(&items, 0, 2), vec![1, 2]);
        assert_eq!(slice(&items, 4, 2), vec![5]);
        assert_eq!(slice(&items, 9, 2), Vec::<i32>::new());
        assert_eq!(slice(&items, -2, 20), vec![4, 5]);
        assert_eq!(slice(&items, -20, 20), vec![1, 2, 3, 4, 5]);
    }

    #[test]
    fn splits_comma_joined_directors() {
        assert_eq!(normalize_directors(Some(json!("A, B,,0 , C"))), json!(["A", "B", "C"]));
        assert_eq!(normalize_directors(None), json!([]));
        assert_eq!(normalize_directors(Some(json!(["X"]))), json!(["X"]));
    }
}
