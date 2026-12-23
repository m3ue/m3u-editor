//! M3U TV client profiles and Home screens (`TvClientConfigService`, `TvClientSettings`,
//! `TvHomeScreen` and `TvHomeScreenLayout`): the settings the editor manages for the app, the
//! `client_config` capability the panel advertises, and `get_client_config`.

use laravel::model::model;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::{AuthMethod, Context, Login, categories};
use crate::http::input::Input;
use crate::playlist::output::{Kind, Playlist};
use crate::support::app_time;
use crate::support::json::{self, json_encode_ascii};
use crate::support::settings::GeneralSettings;

/// `TvClientSettings::API_VERSION`.
const API_VERSION: i64 = 1;
/// `TvClientConfigService::ACTION`.
pub const ACTION: &str = "get_client_config";
const MODES: [&str; 2] = ["default", "enforced"];

#[model(table = "tv_client_profiles")]
pub struct TvClientProfile {
    pub id: i64,
    pub user_id: i64,
    pub name: Option<String>,
    pub is_default: Option<bool>,
    pub settings: Option<Value>,
}

#[model(table = "tv_home_screens")]
pub struct TvHomeScreen {
    pub id: i64,
    pub playlist_id: Option<i64>,
    pub custom_playlist_id: Option<i64>,
    pub merged_playlist_id: Option<i64>,
    pub playlist_alias_id: Option<i64>,
    pub mode: Option<String>,
    pub sections: Option<Value>,
}

/// What a setting holds (`TvClientSettings::definitions()`): its type and allowed options.
enum Setting {
    Bool,
    Int(&'static [i64]),
    Enum(&'static [&'static str]),
}

const MEDIA_SORT: &[&str] = &[
    "defaultOrder",
    "ratingDesc",
    "releaseDateDesc",
    "releaseDateAsc",
    "recentlyAdded",
    "recentlyUpdated",
    "titleAsc",
    "titleDesc",
];

/// The managed settings, in definition order.
const DEFINITIONS: &[(&str, Setting)] = &[
    (
        "default_start_page",
        Setting::Enum(&["home", "search", "liveTv", "sports", "movies", "series"]),
    ),
    ("home_screen_style", Setting::Enum(&["simplified", "rich"])),
    ("mobile_home_spotlight", Setting::Bool),
    ("live_tv_layout", Setting::Enum(&["list", "grid", "timeline"])),
    (
        "channel_column_layout",
        Setting::Enum(&["logoAndTitle", "logoOnly", "titleOnly"]),
    ),
    ("epg_start_view", Setting::Enum(&["currentTime", "primeTime"])),
    (
        "epg_preview_playback",
        Setting::Enum(&["off", "pauseToPlay", "clickToPreview"]),
    ),
    ("epg_preview_delay_seconds", Setting::Int(&[2, 3, 5, 8, 10])),
    ("guide_sync_indicator", Setting::Enum(&["full", "compact", "off"])),
    ("remember_media_sort", Setting::Bool),
    ("vod_sort_option", Setting::Enum(MEDIA_SORT)),
    ("series_sort_option", Setting::Enum(MEDIA_SORT)),
    (
        "live_tv_sort_option",
        Setting::Enum(&["playlistOrder", "channelNumber", "alphabeticalAsc", "alphabeticalDesc"]),
    ),
    ("vod_favorites_first", Setting::Bool),
    ("series_favorites_first", Setting::Bool),
    ("live_tv_favorites_first", Setting::Bool),
    ("vod_player", Setting::Enum(&["exoPlayerFirst", "mpv"])),
    ("match_refresh_rate", Setting::Bool),
    ("hdr_enabled", Setting::Bool),
    ("deinterlace", Setting::Bool),
    ("prebuffer_live", Setting::Bool),
    ("surround_sound", Setting::Bool),
    ("audio_passthrough", Setting::Bool),
    ("show_playback_diagnostics", Setting::Bool),
    ("hide_overlay_on_start", Setting::Bool),
    ("back_minimizes_player", Setting::Bool),
    ("background_audio", Setting::Bool),
    ("navigation_sound_enabled", Setting::Bool),
    (
        "color_palette",
        Setting::Enum(&["tv", "editor", "proxy", "oled", "dracula", "cyberpunk"]),
    ),
    ("android_home_watch_next", Setting::Bool),
    ("android_home_on_now", Setting::Bool),
    ("android_home_sports", Setting::Bool),
];

/// `resolveProfile()`: a Playlist Auth's own profile, else the owner's default profile.
pub async fn resolve_profile(login: &Login) -> laravel::Result<Option<TvClientProfile>> {
    let auth = login.playlist_auth.as_ref().filter(|_| login.is_guest());
    if let Some(profile_id) = auth.and_then(|auth| auth.tv_client_profile_id)
        && let Some(profile) = TvClientProfile::query().find(profile_id).await?
    {
        return Ok(Some(profile));
    }
    let owner_id = match auth {
        Some(auth) => auth.user_id,
        None => Some(login.playlist.user_id),
    };
    let Some(owner_id) = owner_id else {
        return Ok(None);
    };
    TvClientProfile::query()
        .filter(TvClientProfile::user_id.eq(owner_id) & TvClientProfile::is_default.eq(true))
        .first()
        .await
}

/// `TvHomeScreen::forPlaylist()`.
pub async fn resolve_home_screen(playlist: &Playlist) -> laravel::Result<Option<TvHomeScreen>> {
    let filter = match playlist.kind {
        Kind::Standard => TvHomeScreen::playlist_id.eq(playlist.id),
        Kind::Custom => TvHomeScreen::custom_playlist_id.eq(playlist.id),
        Kind::Merged => TvHomeScreen::merged_playlist_id.eq(playlist.id),
        Kind::Alias => TvHomeScreen::playlist_alias_id.eq(playlist.id),
    };
    TvHomeScreen::query().filter(filter).first().await
}

/// `capability()`: what the panel advertises.
pub fn capability(profile: Option<&TvClientProfile>, home_screen: Option<&TvHomeScreen>) -> Value {
    let settings = profile.map(managed_settings).unwrap_or_default();
    json!({
        "api_version": API_VERSION,
        "revision": revision(&settings, home_screen),
        "action": ACTION,
    })
}

/// `payload()`: the `get_client_config` response.
pub fn payload(profile: Option<&TvClientProfile>, home_screen: Option<&TvHomeScreen>, row_kinds: &[String]) -> Value {
    let settings = profile.map(managed_settings).unwrap_or_default();
    let home = home_screen.map(|home_screen| {
        json!({
            "mode": home_screen.mode,
            "sections": for_row_kinds(layout(home_screen.sections.as_ref()), row_kinds),
        })
    });
    json!({
        "api_version": API_VERSION,
        "profile": profile.and_then(|profile| profile.name.clone()),
        "settings": Value::Object(settings.clone()),
        "home_screen": home,
        "revision": revision(&settings, home_screen),
    })
}

/// `rowKindsFrom()`: the baseline `default` kind and the comma-separated kinds asked for.
pub fn row_kinds_from(row_kinds: Option<&str>) -> Vec<String> {
    let mut kinds = vec!["default".to_owned()];
    for kind in row_kinds.unwrap_or("").split(',').map(str::trim) {
        if !kind.is_empty() && kind != "0" && !kinds.iter().any(|existing| existing == kind) {
            kinds.push(kind.to_owned());
        }
    }
    kinds
}

/// `revision()`: the first 16 hex digits of the SHA-256 of the settings (key-sorted) and the
/// Home screen, as `json_encode()` writes them.
fn revision(settings: &Map<String, Value>, home_screen: Option<&TvHomeScreen>) -> String {
    let mut sorted: Vec<(&String, &Value)> = settings.iter().collect();
    sorted.sort_by(|left, right| left.0.as_bytes().cmp(right.0.as_bytes()));
    let settings = php_array(
        sorted
            .into_iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
    );
    let content = match home_screen {
        None => settings,
        Some(home_screen) => json!({
            "settings": settings,
            "home_screen": {
                "mode": home_screen.mode,
                "sections": layout(home_screen.sections.as_ref()),
            },
        }),
    };
    let digest = Sha256::digest(json_encode_ascii(&content).as_bytes());
    hex::encode(digest)[..16].to_owned()
}

/// A map as PHP holds it: `[]` when empty, as `json_encode()` writes an empty array.
fn php_array(map: Map<String, Value>) -> Value {
    if map.is_empty() { json!([]) } else { Value::Object(map) }
}

/// `TvClientProfile::managedSettings()`: `TvClientSettings::normalize()` of its settings.
fn managed_settings(profile: &TvClientProfile) -> Map<String, Value> {
    normalize_settings(profile.settings.as_ref())
}

/// `TvClientSettings::normalize()`: the settings whose mode and value are valid.
pub fn normalize_settings(settings: Option<&Value>) -> Map<String, Value> {
    let mut normalized = Map::new();
    for (key, definition) in DEFINITIONS {
        let Some(Value::Object(entry)) = settings.and_then(|settings| settings.get(*key)) else {
            continue;
        };
        let Some(mode) = entry
            .get("mode")
            .and_then(Value::as_str)
            .filter(|mode| MODES.contains(mode))
        else {
            continue;
        };
        let Some(value) = cast_value(definition, entry.get("value")) else {
            continue;
        };
        normalized.insert((*key).to_owned(), json!({ "mode": mode, "value": value }));
    }
    normalized
}

/// `castValue()`.
fn cast_value(definition: &Setting, value: Option<&Value>) -> Option<Value> {
    let value = value.filter(|value| !value.is_null() && value.as_str() != Some(""))?;
    match definition {
        Setting::Bool => filter_bool(value).map(Value::Bool),
        Setting::Int(options) => {
            if !json::is_numeric(value) {
                return None;
            }
            let int = json::int(value);
            options.contains(&int).then(|| json!(int))
        }
        Setting::Enum(options) => value
            .as_str()
            .filter(|text| options.contains(text))
            .map(|text| json!(text)),
    }
}

/// `filter_var($value, FILTER_VALIDATE_BOOLEAN, FILTER_NULL_ON_FAILURE)`.
fn filter_bool(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(bool) => Some(*bool),
        Value::Number(number) => match number.as_f64() {
            Some(1.0) => Some(true),
            Some(0.0) => Some(false),
            _ => None,
        },
        Value::String(text) => match text.trim().to_ascii_lowercase().as_str() {
            "1" | "true" | "on" | "yes" => Some(true),
            "0" | "false" | "off" | "no" | "" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

/// `filter_var($value, FILTER_VALIDATE_BOOLEAN)` (false on failure).
fn to_bool(value: &Value) -> bool {
    filter_bool(value).unwrap_or(false)
}

/// `TvHomeScreenLayout::SECTIONS`: each section's custom row kind, category type and
/// default `home`.
pub const SECTIONS: &[(&str, Option<&str>, bool)] = &[
    ("live_tv", Some("category"), true),
    ("sports", Some("sports_fixtures"), true),
    ("movies", Some("category"), true),
    ("series", Some("category"), true),
    ("aiostreams", None, false),
    ("dvr", None, true),
    ("requests", None, false),
];

/// `TvHomeScreen::layout()`: `TvHomeScreenLayout::normalize()` of the sections.
pub fn layout(sections: Option<&Value>) -> Vec<Value> {
    let mut normalized: Vec<(String, Value)> = Vec::new();
    for section in php_values(sections) {
        let Some(key) = section.get("section").and_then(Value::as_str) else {
            continue;
        };
        let Some(definition) = SECTIONS.iter().find(|(name, ..)| *name == key) else {
            continue;
        };
        if normalized.iter().any(|(existing, _)| existing == key) {
            continue;
        }
        normalized.push((key.to_owned(), normalize_section(definition, &section)));
    }
    let mut ordered = Vec::new();
    // `$normalized[$key] ??= default`: saved sections keep their order, missing ones follow
    let mut result = normalized;
    for (key, home_default, ..) in SECTIONS.iter().map(|(key, _, home)| (*key, *home, ())) {
        if !result.iter().any(|(existing, _)| existing == key) {
            result.push((key.to_owned(), default_section(key, home_default)));
        }
    }
    for (_, section) in result {
        ordered.push(section);
    }
    ordered
}

/// `forRowKinds()`: each section's rows of the kinds the client knows.
fn for_row_kinds(sections: Vec<Value>, row_kinds: &[String]) -> Vec<Value> {
    sections
        .into_iter()
        .map(|mut section| {
            if let Some(Value::Array(rows)) = section.get_mut("rows") {
                rows.retain(|row| {
                    row.get("kind")
                        .and_then(Value::as_str)
                        .is_some_and(|kind| row_kinds.iter().any(|known| known == kind))
                });
            }
            section
        })
        .collect()
}

fn default_section(key: &str, home: bool) -> Value {
    json!({ "section": key, "nav": true, "home": home, "rows": [default_row()] })
}

fn default_row() -> Value {
    json!({ "id": "default", "kind": "default" })
}

fn normalize_section(definition: &(&str, Option<&str>, bool), section: &Value) -> Value {
    let (key, custom_kind, home_default) = *definition;
    let mut rows = Vec::new();
    let mut has_default = false;
    for row in php_values(section.get("rows")) {
        if !row.is_object() {
            continue;
        }
        if row.get("kind").and_then(Value::as_str) == Some("default") {
            if !has_default {
                rows.push(default_row());
                has_default = true;
            }
            continue;
        }
        if let Some(row) = normalize_custom_row(custom_kind, &row) {
            rows.push(row);
        }
    }
    if !has_default {
        rows.insert(0, default_row());
    }
    json!({
        "section": key,
        "nav": section.get("nav").filter(|value| !value.is_null()).is_none_or(to_bool),
        "home": section.get("home").filter(|value| !value.is_null()).map_or(home_default, to_bool),
        "rows": rows,
    })
}

fn normalize_custom_row(custom_kind: Option<&str>, row: &Value) -> Option<Value> {
    let kind = row.get("kind").and_then(Value::as_str)?;
    let title = row
        .get("title")
        .filter(|value| !value.is_null())
        .map(json::to_string)
        .unwrap_or_default();
    let title = title.trim();
    if Some(kind) != custom_kind || title.is_empty() {
        return None;
    }
    let params = row.get("params").cloned().unwrap_or(Value::Null);
    let params = match kind {
        "category" => {
            let category = params.get("category_id").filter(|value| json::filled(value))?;
            json!({ "category_id": json::to_string(category) })
        }
        "sports_fixtures" => normalize_sports_params(&params)?,
        _ => return None,
    };
    let id = row
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty() && *id != "default")
        .map_or_else(|| laravel::str::uuid().to_string(), str::to_owned);
    let mut normalized = json!({
        "id": id,
        "kind": kind,
        "title": limit(title, 100),
        "params": params,
    });
    if let Some(window) = normalize_window(row.get("window")) {
        normalized["window"] = window;
    }
    Some(normalized)
}

fn normalize_sports_params(params: &Value) -> Option<Value> {
    let mut leagues: Vec<String> = Vec::new();
    for league in php_values(params.get("leagues")) {
        if let Some(league) = league.as_str().filter(|league| !league.is_empty())
            && !leagues.iter().any(|existing| existing == league)
        {
            leagues.push(league.to_owned());
        }
    }
    if leagues.is_empty() {
        return None;
    }
    let range = params
        .get("range")
        .and_then(Value::as_str)
        .filter(|range| ["today", "next_3_days"].contains(range))
        .unwrap_or("today");
    let limit = params
        .get("limit")
        .filter(|value| json::is_numeric(value))
        .map_or(12, json::int);
    Some(json!({ "leagues": leagues, "range": range, "limit": limit.clamp(1, 30) }))
}

fn normalize_window(window: Option<&Value>) -> Option<Value> {
    let window = window.filter(|window| window.is_object() || window.is_array())?;
    let from = to_month_day(window.get("from"))?;
    let to = to_month_day(window.get("to"))?;
    Some(json!({ "from": from, "to": to }))
}

/// `toMonthDay()`: an `MM-DD`, or the month and day of a `YYYY-MM-DD` date.
fn to_month_day(value: Option<&Value>) -> Option<String> {
    let text = value?.as_str()?;
    let month_day = if text.len() >= 10
        && text.as_bytes()[..4].iter().all(u8::is_ascii_digit)
        && text.as_bytes()[4] == b'-'
        && text.as_bytes()[5..7].iter().all(u8::is_ascii_digit)
        && text.as_bytes()[7] == b'-'
        && text.as_bytes()[8..10].iter().all(u8::is_ascii_digit)
        && (text.len() == 10 || matches!(text.as_bytes()[10], b' ' | b'T'))
    {
        &text[5..10]
    } else {
        text
    };
    is_month_day(month_day).then(|| month_day.to_owned())
}

fn is_month_day(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() != 5
        || bytes[2] != b'-'
        || !bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| index == 2 || byte.is_ascii_digit())
    {
        return false;
    }
    let month = (bytes[0] - b'0') * 10 + (bytes[1] - b'0');
    let day = (bytes[3] - b'0') * 10 + (bytes[4] - b'0');
    (1..=12).contains(&month) && (1..=31).contains(&day)
}

/// `Str::limit($value, $limit, '')`.
fn limit(value: &str, limit: usize) -> String {
    if value.chars().count() <= limit {
        return value.to_owned();
    }
    value.chars().take(limit).collect::<String>().trim_end().to_owned()
}

/// `(array) $value` iterated: a list's items, an object's values.
fn php_values(value: Option<&Value>) -> Vec<Value> {
    match value {
        Some(Value::Array(items)) => items.clone(),
        Some(Value::Object(map)) => map.values().cloned().collect(),
        _ => Vec::new(),
    }
}

/// `TvHomeScreenCategories::for()`: the categories a playlist's app sees, for picking Home
/// screen rows. Answers `get_*_categories` as the playlist itself (`handleAs()` with
/// `owner_auth`, or `alias_auth` for an alias), so Custom, Merged and Alias playlists and
/// Dynamic Groups come back with exactly the ids the app gets.
pub async fn home_screen_categories(
    playlist: Playlist,
    category_type: &str,
    root_url: String,
) -> laravel::Result<Vec<(String, String)>> {
    let action = match category_type {
        "live" => "get_live_categories",
        "vod" => "get_vod_categories",
        "series" => "get_series_categories",
        _ => return Ok(Vec::new()),
    };
    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    let environment = crate::playlist::output::m3u::Environment::new(root_url.clone(), settings.clone());
    let method = if playlist.kind == Kind::Alias {
        AuthMethod::AliasAuth
    } else {
        AuthMethod::OwnerAuth
    };
    let context = Context {
        login: Login {
            playlist,
            method,
            username: String::new(),
            password: String::new(),
            playlist_auth: None,
        },
        input: Input::new(&format!("action={action}"), None, &[], true),
        settings,
        timezone,
        now: app_time::instant(),
        root_url,
        base_url: environment.base_url,
    };
    let reply = match category_type {
        "live" => categories::channel_categories(&context, false).await,
        "vod" => categories::channel_categories(&context, true).await,
        _ => categories::series_categories(&context).await,
    };
    let reply = match reply {
        Ok(reply) if reply.status == 200 => reply,
        Ok(_) => return Ok(Vec::new()),
        Err(error) => {
            laravel::report(error);
            return Ok(Vec::new());
        }
    };

    let mut options: Vec<(String, String)> = Vec::new();
    for category in reply.body.as_array().into_iter().flatten() {
        let Some(category) = category.as_object() else { continue };
        let id = category.get("category_id").map(json::to_string).unwrap_or_default();
        // `all` is the placeholder a playlist without categories returns.
        if id.is_empty() || id == "all" {
            continue;
        }
        let name = category
            .get("category_name")
            .map(json::to_string)
            .unwrap_or_else(|| id.clone());
        match options.iter_mut().find(|(key, _)| *key == id) {
            Some(existing) => existing.1 = name,
            None => options.push((id, name)),
        }
    }
    Ok(options)
}
