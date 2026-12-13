//! The in-app EPG viewer's API (`EpgApiController`): an EPG's channels and cached
//! programmes (`/api/epg/{uuid}/data`), a playlist's group tabs
//! (`/api/epg/playlist/{uuid}/groups`) and its guide (`/api/epg/playlist/{uuid}/data`).
//!
//! A playlist guide only embeds playable stream URLs for a caller it can verify (a signed-in
//! owner, or credentials that log in to it); everyone else gets the metadata-only guide. Its
//! route is in the UI's `web` group for the session (`ui::routes`).

use std::collections::HashMap;

use laravel::prelude::*;
use laravel::time::civil::{self, Date};
use laravel::time::tz::TimeZone;
use laravel::time::{Span, Timestamp, ZonedDateTime};
use serde_json::{Map, Value, json};

use crate::epg::aed::{AedProfile, Extractor};
use crate::epg::store::{self, ProgrammeCache};
use crate::http::exceptions;
use crate::http::input::Input;
use crate::http::middleware::throttle::throttle;
use crate::http::response::php_json;
use crate::models::{Epg, NetworkProgramme};
use crate::playlist::output::channels::{self, OutputChannel, Vod};
use crate::playlist::output::m3u::{self, Environment};
use crate::playlist::output::numbering::{self, Number, Sequence};
use crate::playlist::output::{self, IdChannelBy, Kind, Playlist};
use crate::support::json::{self as php, Key};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, php_url, storage};
use crate::xtream::epg::{carbon_parse_zoned, shift_programmes_at};
use laravel::db::{self, Builder, Condition, col};
use laravel::str::Uuid;

pub(super) fn routes(router: &mut Router) {
    router.get(
        "/api/epg/{uuid}/data",
        |Params(uuid): Params<String>, request: Request| epg_data(uuid, request),
    );
    router.get(
        "/api/epg/playlist/{uuid}/groups",
        |Params(uuid): Params<String>, request: Request| playlist_groups(uuid, request),
    );
}

/// The group's `throttle:60,1,epg-api`, one allowance for all three routes.
async fn limited(request: &Request) -> Option<Response> {
    throttle(request, 60, 1, "epg-api").await
}

/// `$request->get($key)`, `None` when absent. An array or object (which `Str::lower()` and
/// `Carbon::parse()` throw on) is `Err`.
fn scalar<'a>(input: &'a Input, key: &str) -> Result<Option<&'a Value>, ()> {
    match input.get(key) {
        Some(Value::Array(_) | Value::Object(_)) => Err(()),
        other => Ok(other),
    }
}

/// The request's paging and filters.
struct Paging {
    page: i64,
    per_page: i64,
    /// `max(0, ($page - 1) * $perPage)`.
    skip: i64,
    /// `Str::lower($search)` when truthy.
    search: Option<String>,
}

impl Paging {
    fn read(input: &Input) -> Result<Self, ()> {
        let int_or = |key: &str, default: i64| -> Result<i64, ()> { Ok(scalar(input, key)?.map_or(default, php::int)) };
        let page = int_or("page", 1)?;
        let per_page = int_or("per_page", 50)?;
        let search = scalar(input, "search")?
            .filter(|search| php::truthy(search))
            .map(|search| php::to_string(search).to_lowercase());
        Ok(Self {
            page,
            per_page,
            skip: page.saturating_sub(1).saturating_mul(per_page).max(0),
            search,
        })
    }

    /// `->limit($perPage)->offset($skip)`: a negative limit is no limit.
    fn window(&self, query: Builder) -> Builder {
        let query = query.offset(u64::try_from(self.skip).unwrap_or(0));
        match u64::try_from(self.per_page) {
            Ok(per_page) => query.limit(per_page),
            Err(_) => query,
        }
    }

    /// The `pagination` block, from where the page ends (`$end`) and the total.
    fn pagination(&self, end: i64, total: i64, returned: usize) -> Value {
        let has_more = end < total;
        json!({
            "current_page": self.page,
            "per_page": self.per_page,
            "total_channels": total,
            "returned_channels": returned,
            "has_more": has_more,
            "next_page": if has_more { Some(self.page + 1) } else { None },
        })
    }
}

/// `parseDateRange()`: the requested dates (today by default, the end the start), swapped
/// when backwards and widened a day either side when the same. `None` where Carbon throws.
fn date_range(input: &Input, now: Timestamp, timezone: &TimeZone) -> Option<(Date, Date)> {
    let text = |value: Option<&Value>| -> Option<String> {
        match value {
            None | Some(Value::Null) => Some(String::new()),
            Some(Value::String(text)) => Some(text.clone()),
            Some(_) => None,
        }
    };
    let today = now.to_zoned_datetime(timezone.clone()).strftime("%Y-%m-%d").to_string();
    let start_input = match input.get("start_date") {
        None => today,
        value => text(value)?,
    };
    let end_input = match input.get("end_date") {
        None => start_input.clone(),
        value => text(value)?,
    };
    let mut start = carbon_parse_zoned(&start_input, now, timezone)?;
    let mut end = carbon_parse_zoned(&end_input, now, timezone)?;
    if start.timestamp() > end.timestamp() {
        std::mem::swap(&mut start, &mut end);
    }
    let (mut start_date, mut end_date) = (start.date(), end.date());
    if start.timestamp() >= end.timestamp() {
        start_date = start_date.yesterday().ok()?;
        end_date = end_date.tomorrow().ok()?;
    }
    Some((start_date, end_date))
}

fn ymd(date: Date) -> String {
    date.strftime("%Y-%m-%d").to_string()
}

/// `Carbon::parse($date)->startOfDay()` in the app timezone.
fn start_of_day(date: Date, timezone: &TimeZone) -> Option<ZonedDateTime> {
    date.to_datetime(civil::Time::midnight())
        .to_zoned_datetime(timezone.clone())
        .ok()
}

/// `Carbon::parse($date)->endOfDay()` in the app timezone.
fn end_of_day(date: Date, timezone: &TimeZone) -> Option<ZonedDateTime> {
    date.to_datetime(civil::Time::new(23, 59, 59, 999_999_000).ok()?)
        .to_zoned_datetime(timezone.clone())
        .ok()
}

/// `toIso8601String()`.
fn iso8601(at: &ZonedDateTime) -> String {
    at.strftime("%Y-%m-%dT%H:%M:%S%:z").to_string()
}

/// A PHP array keyed by these keys (numeric strings become integer keys, a repeated key
/// keeps its first place with the last value), as `json_encode()` writes it: a list when
/// the keys run 0 to n-1, else an object.
fn php_keyed(entries: impl IntoIterator<Item = (Key, Value)>) -> Value {
    let mut keyed: Vec<(Key, Value)> = Vec::new();
    let mut positions: HashMap<Key, usize> = HashMap::new();
    for (key, value) in entries {
        match positions.get(&key) {
            Some(&position) => keyed[position].1 = value,
            None => {
                positions.insert(key.clone(), keyed.len());
                keyed.push((key, value));
            }
        }
    }
    let is_list = keyed
        .iter()
        .enumerate()
        .all(|(index, (key, _))| *key == Key::Int(index as i64));
    if is_list {
        return Value::Array(keyed.into_iter().map(|(_, value)| value).collect());
    }
    Value::Object(
        keyed
            .into_iter()
            .map(|(key, value)| {
                let key = match key {
                    Key::Int(int) => int.to_string(),
                    Key::Str(text) => text,
                };
                (key, value)
            })
            .collect(),
    )
}

/// Cached programmes as PHP holds them after decoding (`json_decode($data, true)`).
fn decoded(programmes: Vec<Value>) -> Value {
    Value::Array(programmes.into_iter().map(php::decoded_as_array).collect())
}

/// `response()->json([...], 500)` for the controller's own failures.
fn failure(error: &str) -> Response {
    php_json(500, &json!({ "error": error }))
}

// ---------------------------------------------------------------------------------------
// `getData()`
// ---------------------------------------------------------------------------------------

/// The EPG columns `getData()` reads.
struct EpgRow {
    id: i64,
    name: Option<String>,
    uuid: String,
    is_cached: bool,
    is_merged: bool,
    channel_count: Option<i64>,
}

/// `Epg::where('uuid', $uuid)->first()`. `Err` for a uuid that doesn't parse.
async fn find_epg(uuid: &str) -> Result<Option<EpgRow>, laravel::Error> {
    let uuid = Uuid::try_parse(uuid).map_err(|error| laravel::Error::msg(error.to_string()))?;
    Ok(Epg::query()
        .filter(Epg::uuid.eq(uuid))
        .first()
        .await?
        .map(|epg| EpgRow {
            id: epg.id,
            name: Some(epg.name),
            uuid: epg.uuid.to_string(),
            is_cached: epg.is_cached.unwrap_or(false),
            is_merged: epg.is_merged.unwrap_or(false),
            channel_count: Some(i64::from(epg.channel_count)),
        }))
}

/// The search condition on EPG channels' names.
fn channel_search(search: &str) -> Condition {
    let pattern = format!("%{search}%");
    db::expr(db::raw!("LOWER(name)")).like_case_sensitive(pattern.clone())
        | db::expr(db::raw!("LOWER(display_name)")).like_case_sensitive(pattern)
}

/// A merged EPG's sources (`sourceEpgs()` by `sort_order`): their ids and uuids, and
/// whether each is cached.
async fn source_epgs(merged_id: i64) -> laravel::Result<Vec<(i64, String, bool)>> {
    let sources: Vec<Epg> = Epg::query()
        .join("merged_epg_epg", col("epgs.id").eq(col("merged_epg_epg.epg_id")))
        .filter(col("merged_epg_epg.merged_epg_id").eq(merged_id))
        .order_by(col("merged_epg_epg.sort_order").asc())
        .get()
        .await?;
    Ok(sources
        .into_iter()
        .map(|epg| (epg.id, epg.uuid.to_string(), epg.is_cached.unwrap_or(false)))
        .collect())
}

/// An EPG's channels: its own, or a merged EPG's sources' deduplicated by `channel_id`
/// (`DISTINCT ON`, which the builder has no form for), the first source in `sort_order`
/// winning.
fn epg_channels(epg_id: i64, merged_sources: Option<&[i64]>) -> Builder {
    match merged_sources {
        Some(source_ids) => {
            let deduplicated = db::table("epg_channels")
                .select([db::raw!("DISTINCT ON (channel_id) *")])
                .filter(col("epg_id").is_in(source_ids.to_vec()))
                .order_by("channel_id")
                .in_order_of("epg_id", source_ids.to_vec());
            db::table(db::sub(deduplicated, "epg_channels"))
        }
        None => db::table("epg_channels")
            .filter(col("epg_channels.epg_id").eq(epg_id) & col("epg_channels.epg_id").is_not_null()),
    }
}

/// An EPG channel as the listing reads it.
#[derive(db::FromRow)]
struct EpgChannelRow {
    id: i64,
    channel_id: Option<String>,
    display_name: Option<String>,
    name: Option<String>,
    icon: Option<String>,
    lang: Option<String>,
}

async fn epg_data(uuid: String, request: Request) -> laravel::Result<Response> {
    let input = super::xtream::input(&request);
    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    let now = app_time::instant();
    if let Some(response) = limited(&request).await {
        return Ok(response);
    }
    // `firstOrFail()`: a uuid Postgres can't read fails the query
    let epg = match find_epg(&uuid).await {
        Ok(Some(epg)) => epg,
        Ok(None) => return Ok(exceptions::model_not_found(&request, "Epg", &[])),
        Err(_) => return Ok(exceptions::server_error(&request)),
    };
    let (Ok(paging), Some((start, end))) = (Paging::read(&input), date_range(&input, now, &timezone)) else {
        return Ok(exceptions::server_error(&request));
    };
    if !epg.is_cached && !epg.is_merged {
        return Ok(php_json(
            500,
            &json!({
                "error": "Failed to retrieve EPG cache. Please try generating the EPG cache.",
                "suggestion": "Try using the \"Generate Cache\" button to regenerate the data.",
            }),
        ));
    }

    let sources = if epg.is_merged {
        source_epgs(epg.id).await?
    } else {
        Vec::new()
    };
    let source_ids: Vec<i64> = sources.iter().map(|(id, _, _)| *id).collect();

    // The page of EPG channels, by name then channel id
    let rows: Vec<EpgChannelRow> = if epg.is_merged && source_ids.is_empty() {
        Vec::new()
    } else {
        let query = epg_channels(epg.id, epg.is_merged.then_some(source_ids.as_slice()))
            .when_some(paging.search.as_deref(), |query, search| {
                query.filter(channel_search(search))
            })
            .order_by("name")
            .order_by("channel_id");
        paging.window(query).get().await?
    };

    let placeholder = format!("{}/placeholder.png", crate::http::root_url(&request));
    let mut channel_ids: Vec<String> = Vec::new();
    let mut channels: Vec<(Key, Value)> = Vec::new();
    for (index, row) in rows.into_iter().enumerate() {
        let EpgChannelRow {
            id,
            channel_id,
            display_name,
            name,
            icon,
            lang,
        } = row;
        channel_ids.push(channel_id.clone().unwrap_or_default());
        channels.push((
            Key::from_php_string(channel_id.as_deref().unwrap_or_default()),
            json!({
                "id": channel_id,
                "database_id": id,
                "display_name": display_name.or(name).map_or_else(|| json!(channel_id), Value::from),
                "icon": icon.unwrap_or_else(|| placeholder.clone()),
                "lang": lang.unwrap_or_else(|| "en".to_owned()),
                "sort_index": paging.skip + index as i64,
            }),
        ));
    }

    let disk = storage::local_disk();
    let mut programmes: Vec<(Key, Value)> = Vec::new();
    if epg.is_merged {
        let mut seen: Vec<String> = Vec::new();
        for (_, source_uuid, cached) in &sources {
            if !cached {
                continue;
            }
            let cache = ProgrammeCache::open(&disk, source_uuid);
            for (channel_id, list) in cache.programmes_range(start, end, &channel_ids) {
                if seen.contains(&channel_id) {
                    continue;
                }
                seen.push(channel_id.clone());
                programmes.push((Key::from_php_string(&channel_id), decoded(list)));
            }
        }
    } else {
        let cache = ProgrammeCache::open(&disk, &epg.uuid);
        for (channel_id, list) in cache.programmes_range(start, end, &channel_ids) {
            programmes.push((Key::from_php_string(&channel_id), decoded(list)));
        }
    }

    let metadata = if epg.is_merged {
        None
    } else {
        store::metadata(&disk, &epg.uuid).map(php::decoded_as_array)
    };
    let meta = |key: &str| {
        metadata
            .as_ref()
            .and_then(|metadata| metadata.get(key))
            .filter(|value| !value.is_null())
            .cloned()
    };

    let total = if epg.is_merged {
        match (&paging.search, source_ids.is_empty()) {
            (Some(search), false) => {
                let count = epg_channels(epg.id, Some(&source_ids))
                    .filter(channel_search(search))
                    .count()
                    .await?;
                i64::try_from(count).unwrap_or(i64::MAX)
            }
            _ => epg.channel_count.unwrap_or(0),
        }
    } else {
        let count = epg_channels(epg.id, None)
            .when_some(paging.search.as_deref(), |query, search| {
                query.filter(channel_search(search))
            })
            .count()
            .await?;
        i64::try_from(count).unwrap_or(i64::MAX)
    };

    let channels = php_keyed(channels);
    let returned = match &channels {
        Value::Array(items) => items.len(),
        Value::Object(items) => items.len(),
        _ => 0,
    };
    let end_of_page = (paging.page - 1).saturating_mul(paging.per_page) + paging.per_page;
    let mut body = Map::new();
    body.insert(
        "epg".into(),
        json!({ "id": epg.id, "name": epg.name, "uuid": epg.uuid }),
    );
    body.insert("date_range".into(), json!({ "start": ymd(start), "end": ymd(end) }));
    body.insert("pagination".into(), paging.pagination(end_of_page, total, returned));
    body.insert("channels".into(), channels);
    body.insert("programmes".into(), php_keyed(programmes));
    body.insert(
        "cache_info".into(),
        json!({
            "cached": true,
            "cache_created": meta("cache_created"),
            "total_programmes": meta("total_programmes").unwrap_or_else(|| json!(0)),
            "programme_date_range": meta("programme_date_range"),
        }),
    );
    Ok(php_json(200, &Value::Object(body)))
}

// ---------------------------------------------------------------------------------------
// `getGroupsForPlaylist()`
// ---------------------------------------------------------------------------------------

async fn playlist_groups(uuid: String, request: Request) -> laravel::Result<Response> {
    if let Some(response) = limited(&request).await {
        return Ok(response);
    }
    let Some(playlist) = output::resolve(&uuid).await? else {
        return Ok(php_json(404, &json!({ "error": "Playlist Not Found" })));
    };
    let input = super::xtream::input(&request);
    let include_vod = input.boolean("vod") && playlist.numbering.include_vod_in_m3u;
    let effective_group = || db::raw!("COALESCE(\"channels\".\"group\", \"channels\".\"group_internal\")");
    let groups: Vec<Option<String>> = channels::related(&playlist)
        .await?
        .select([effective_group().alias("effective_group")])
        .when(!include_vod, |query| query.filter(col("channels.is_vod").eq(false)))
        .filter(col("channels.enabled").eq(true))
        .filter(db::expr(effective_group()).is_not_null() & db::expr(effective_group()).ne(""))
        .group_by([effective_group()])
        .order_by(db::raw!(
            "LOWER(COALESCE(\"channels\".\"group\", \"channels\".\"group_internal\"))"
        ))
        .get()
        .await?;
    Ok(php_json(200, &json!({ "groups": groups })))
}

// ---------------------------------------------------------------------------------------
// `getDataForPlaylist()`
// ---------------------------------------------------------------------------------------

/// `htmlspecialchars($text)`: ENT_QUOTES | ENT_SUBSTITUTE | ENT_HTML401.
fn html_escape(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#039;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            other => escaped.push(other),
        }
    }
    escaped
}

/// `int|string|null` as JSON.
fn number_json(number: Option<&Number>) -> Value {
    match number {
        None => Value::Null,
        Some(Number::Whole(number)) => json!(number),
        Some(Number::Sub(text)) => json!(text),
    }
}

/// `Channel::resolveTvgId()`, without the output's fallbacks.
fn tvg_id(channel: &OutputChannel, by: IdChannelBy, number: Option<&Number>) -> Value {
    match by {
        IdChannelBy::ChannelId => json!(channel.id),
        IdChannelBy::Number => number_json(number),
        IdChannelBy::Name => json!(channel.name_custom.clone().or_else(|| channel.name.clone())),
        IdChannelBy::Title => json!(channel.title_custom.clone().or_else(|| channel.title.clone())),
        IdChannelBy::TvgId => json!(
            channel
                .stream_id_custom
                .clone()
                .or_else(|| channel.stream_id.clone())
                .or_else(|| channel.source_id.clone())
        ),
    }
}

/// The page's channel filters: the search over names and titles, and the group tab.
#[derive(Clone)]
struct ChannelFilter {
    search: Option<String>,
    group: Option<String>,
}

impl ChannelFilter {
    fn condition(&self) -> Condition {
        let mut condition = db::all(Vec::<Condition>::new());
        if let Some(search) = &self.search {
            let pattern = format!("%{search}%");
            condition &= db::any([
                db::expr(db::raw!("LOWER(channels.name)")).like_case_sensitive(pattern.clone()),
                db::expr(db::raw!("LOWER(channels.name_custom)")).like_case_sensitive(pattern.clone()),
                db::expr(db::raw!("LOWER(channels.title)")).like_case_sensitive(pattern.clone()),
                db::expr(db::raw!("LOWER(channels.title_custom)")).like_case_sensitive(pattern),
            ]);
        }
        if let Some(group) = &self.group {
            condition &=
                db::raw!("LOWER(COALESCE(\"channels\".\"group\", \"channels\".\"group_internal\")) = LOWER({group})");
        }
        condition
    }
}

/// An EPG's channel ids and the page's channels mapped to each, in first-seen order.
type EpgChannelMap = Vec<(String, Vec<i64>)>;

/// A channel that gets made-up programmes: the playlist's dummy EPG or an AED profile.
struct DummyChannel {
    channel_id: i64,
    display_name: Option<String>,
    title: Option<String>,
    raw_title: Option<String>,
    aed_profile_id: Option<i64>,
    icon: String,
    group: Option<String>,
}

/// `getDataForPlaylist()`, in the `web` group (the editor gives the route `StartSession`), so
/// a signed-in owner gets playable URLs.
pub(crate) async fn playlist_data(Params(uuid): Params<String>, request: Request) -> laravel::Result<Response> {
    if let Some(response) = limited(&request).await {
        return Ok(response);
    }
    let input = super::xtream::input(&request);
    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    let now = app_time::instant();
    let Some(playlist) = output::resolve(&uuid).await? else {
        return Ok(php_json(404, &json!({ "Error": "Playlist Not Found" })));
    };
    let root_url = crate::http::root_url(&request);
    let paging = Paging::read(&input);
    let dates = date_range(&input, now, &timezone);
    if playlist.kind == Kind::Standard && playlist.is_network_playlist {
        // `parseDateRange()` throws before the `try`; a search that isn't text throws in it
        let (Ok(paging), Some((start, end))) = (paging, dates) else {
            return Ok(exceptions::server_error(&request));
        };
        return Ok(php_json(
            200,
            &network_guide(&playlist, &paging, start, end, now, &timezone, &root_url).await?,
        ));
    }
    let viewer = viewer(&request, &input, &playlist, now, &timezone).await?;
    let group = scalar(&input, "group");
    let (Ok(paging), Ok(group), Some((start, end))) = (paging, group, dates) else {
        return Ok(exceptions::server_error(&request));
    };
    let group = group.filter(|group| php::truthy(group)).map(php::to_string);
    let environment = Environment::new(root_url.clone(), settings.clone());
    match guide(
        &playlist,
        &input,
        paging,
        group,
        start,
        end,
        now,
        &timezone,
        &environment,
        &settings,
        viewer,
    )
    .await?
    {
        Some(body) => Ok(php_json(200, &body)),
        None => Ok(failure("Failed to retrieve EPG data")),
    }
}

/// The credentials a verified caller's stream URLs embed: a signed-in owner's (its name and
/// the playlist's internal password), else request credentials that log in to this very
/// playlist. Anyone else gets the metadata-only guide.
async fn viewer(
    request: &Request,
    input: &Input,
    playlist: &Playlist,
    now: Timestamp,
    timezone: &TimeZone,
) -> laravel::Result<Option<(String, String)>> {
    let user: Option<crate::models::User> = request.user().await.ok().flatten();
    if let Some(user) = user.filter(|user| user.id == playlist.user_id) {
        let password = crate::xtream::login::internal_auth_password(
            &playlist.uuid,
            match playlist.default_auth_mode {
                output::DefaultAuthMode::Disabled => Some("disabled"),
                output::DefaultAuthMode::Custom => Some("custom"),
                output::DefaultAuthMode::Uuid => None,
            },
            playlist.internal_auth_secret.as_deref(),
        );
        return Ok(Some((user.name, password)));
    }
    let text = |key: &str| input.get(key).filter(|value| php::truthy(value)).map(php::to_string);
    let (username, password) = match (text("username"), text("password")) {
        (Some(username), Some(password)) => (username, password),
        // The playlist viewer's guide: the login its session signed in to this playlist with
        _ => match request
            .session()
            .ok()
            .and_then(|session| crate::http::handlers::ui::guest::session::credentials(session, &playlist.uuid))
        {
            Some(credentials) => credentials,
            None => return Ok(None),
        },
    };
    let login = crate::xtream::login::credentials(&username, &password, app_time::wall_clock(now, timezone)).await?;
    Ok(login
        .filter(|login| login.playlist.kind == playlist.kind && login.playlist.id == playlist.id)
        .map(|login| (login.username, login.password)))
}

/// What a page's playable URLs need: the viewer's credentials, each channel's own stream
/// profile, its playlist's Xtream output and the in-app default profiles.
struct Player {
    username: String,
    password: String,
    channel_profiles: HashMap<i64, i64>,
    xtream_outputs: HashMap<i64, Option<String>>,
    default_live: Option<i64>,
    default_vod: Option<i64>,
}

impl Player {
    async fn load(
        credentials: (String, String),
        page: &[OutputChannel],
        settings: &GeneralSettings,
    ) -> laravel::Result<Self> {
        let ids: Vec<i64> = page.iter().map(|channel| channel.id).collect();
        let channel_profiles = db::table("channels")
            .select(["id", "stream_profile_id"])
            .filter(col("id").is_in(ids) & col("stream_profile_id").is_not_null())
            .get::<(i64, i64)>()
            .await?
            .into_iter()
            .collect();
        let playlist_ids: Vec<i64> = page.iter().filter_map(|channel| channel.playlist_id).collect();
        let xtream_outputs = db::table("playlists")
            .select(["id", "xtream", "xtream_config"])
            .filter(col("id").is_in(playlist_ids))
            .get::<(i64, bool, Option<Value>)>()
            .await?
            .into_iter()
            .map(|(id, xtream, config)| {
                // `$playlist->xtream_config['output'] ?? 'ts'`, for Xtream playlists only
                let output = xtream.then(|| {
                    config
                        .as_ref()
                        .and_then(|config| config.get("output"))
                        .filter(|output| !output.is_null())
                        .map_or_else(|| "ts".to_owned(), php::to_string)
                });
                (id, output)
            })
            .collect();
        let profile_id = |key: &str| settings.value(key).filter(|id| php::truthy(id)).map(php::int);
        Ok(Self {
            username: credentials.0,
            password: credentials.1,
            channel_profiles,
            xtream_outputs,
            default_live: profile_id("default_stream_profile_id"),
            default_vod: profile_id("default_vod_stream_profile_id"),
        })
    }

    /// `getFloatingPlayerAttributes()`'s url and format: `getProxyUrl()` for the in-app
    /// player, with the channel's profile (else the in-app default) deciding the format.
    async fn url(&self, channel: &OutputChannel) -> laravel::Result<(String, String)> {
        let profile_id = self.channel_profiles.get(&channel.id).copied().or(if channel.is_vod {
            self.default_vod
        } else {
            self.default_live
        });
        let profile = crate::proxy::stream_profile::unwrap(
            crate::proxy::stream_profile::StreamProfile::find_some(profile_id).await?,
            channel.stream_stats.as_ref(),
        )
        .await?;
        let profile_format = match &profile {
            Some(profile) => profile.format.clone(),
            None if channel.is_vod => Some(channel.container_extension.clone().unwrap_or_else(|| "mkv".into())),
            None => None,
        };

        let original = channel
            .url_custom
            .clone()
            .or_else(|| channel.url.clone())
            .unwrap_or_default();
        let path = php_url::path(&original).unwrap_or_default();
        let detected = if path.ends_with(".m3u8") {
            "m3u8".to_owned()
        } else if path.ends_with(".mpd") {
            "mpd".to_owned()
        } else if path.ends_with(".ts") {
            "ts".to_owned()
        } else if channel.is_vod {
            channel.container_extension.clone().unwrap_or_else(|| "mkv".into())
        } else if let Some(Some(output)) = channel.playlist_id.and_then(|id| self.xtream_outputs.get(&id)) {
            output.clone()
        } else {
            channel.container_extension.clone().unwrap_or_else(|| "ts".into())
        };
        let format = profile_format
            .filter(|format| php::truthy(&json!(format)))
            .unwrap_or(detected);
        let kind = if channel.is_vod { "movie" } else { "live" };
        let path = format!(
            "/{kind}/{}/{}/{}.{format}",
            crate::support::url::urlencode(&self.username),
            crate::support::url::urlencode(&self.password),
            channel.id
        );
        Ok((format!("{}?proxy=true&player=true", path.trim_end_matches('.')), format))
    }
}

/// `getDataForNetworkPlaylist()`: the playlist's enabled networks as channels, with their
/// scheduled programmes.
async fn network_guide(
    playlist: &Playlist,
    paging: &Paging,
    start: Date,
    end: Date,
    now: Timestamp,
    timezone: &TimeZone,
    root_url: &str,
) -> laravel::Result<Value> {
    let networks = db::table("networks")
        .filter(col("network_playlist_id").eq(playlist.id) & col("enabled").eq(true))
        .when_some(paging.search.clone(), |query, search| {
            query.filter(db::expr(db::raw!("LOWER(name)")).like_case_sensitive(format!("%{search}%")))
        });
    let total = i64::try_from(networks.clone().count().await?).unwrap_or(i64::MAX);
    let page = paging
        .window(
            networks
                .select([
                    "id",
                    "name",
                    "channel_number",
                    "group_name",
                    "logo",
                    "uuid",
                    "broadcast_enabled",
                    "broadcast_requested",
                    "broadcast_started_at",
                    "broadcast_pid",
                ])
                .order_by(col("channel_number").asc())
                .order_by(col("name").asc()),
        )
        .get::<GuideNetwork>()
        .await?;

    // `Carbon::parse($date)->startOfDay()` and `endOfDay()`, bound as wall-clock text
    let from = start.to_datetime(civil::Time::midnight());
    let until = end.to_datetime(civil::Time::new(23, 59, 59, 0).unwrap_or(civil::Time::midnight()));
    let wall = |at: civil::DateTime| at.to_zoned_datetime(timezone.clone()).ok().map(|at| iso8601(&at));
    let mut channels: Vec<(Key, Value)> = Vec::new();
    let mut programmes: Vec<(Key, Value)> = Vec::new();
    for network in &page {
        let number = network.channel_number.map_or(network.id, i64::from);
        let uuid = network.uuid.map(|uuid| uuid.to_string()).unwrap_or_default();
        let broadcasting = network.broadcast_started_at.is_some() && network.broadcast_pid.is_some();
        let url = if network.broadcast_enabled && (broadcasting || network.broadcast_requested) {
            format!("{root_url}/network/{uuid}/live.m3u8")
        } else {
            format!("{root_url}/network/{uuid}/stream.ts")
        };
        // `broadcast_initial_offset` isn't a column (it's `..._seconds`), so it's always 0
        let offset = match network.broadcast_started_at.filter(|_| broadcasting) {
            Some(started) => {
                let started_at = started.to_zoned_datetime(timezone.clone())?;
                let elapsed = now.as_duration().as_secs_f64() - started_at.timestamp().as_duration().as_secs_f64();
                json!({
                    "started_at": iso8601(&started_at),
                    "initial_offset": 0,
                    "broadcast_elapsed": elapsed as i64,
                    "actual_media_position": elapsed as i64,
                })
            }
            None => Value::Null,
        };
        let group = network
            .group_name
            .clone()
            .filter(|name| !name.is_empty() && name != "0")
            .unwrap_or_else(|| "Networks".into());
        channels.push((
            Key::Int(network.id),
            json!({
                "id": number,
                "database_id": null,
                "url": url,
                "format": "hls",
                "tvg_id": format!("network_{}", network.id),
                "display_name": network.name,
                "title": network.name,
                "channel_number": number,
                "group": group,
                "icon": network.logo.clone().unwrap_or_else(|| format!("{root_url}/placeholder.png")),
                "has_epg": true,
                "epg_channel_id": format!("network_{}", network.id),
                "tvg_shift": 0,
                "sort_index": number,
                "is_network": true,
                "is_broadcasting": broadcasting,
                "broadcast_offset": offset,
            }),
        ));

        let rows = NetworkProgramme::query()
            .filter(
                NetworkProgramme::network_id.eq(network.id)
                    & NetworkProgramme::end_time.ge(from)
                    & NetworkProgramme::start_time.le(until),
            )
            .order_by(NetworkProgramme::start_time.asc())
            .get()
            .await?;
        let contents = network_contents(&rows).await?;
        let mut made = Vec::new();
        for programme in rows {
            let content = contents.get(&(programme.contentable_type.clone(), programme.contentable_id));
            let (title, icon) = match content {
                Some((title, icon)) => (title.clone().unwrap_or_else(|| "Unknown Program".into()), icon.clone()),
                None => ("Unknown Program".to_owned(), None),
            };
            made.push(json!({
                "start": wall(programme.start_time),
                "stop": wall(programme.end_time),
                "title": title,
                "desc": "",
                "icon": icon,
                "category": "Network Content",
            }));
        }
        programmes.push((Key::Int(network.id), Value::Array(made)));
    }

    let returned = channels.len();
    let pagination = paging.pagination(paging.skip.saturating_add(paging.per_page), total, returned);
    Ok(json!({
        "playlist": {
            "id": playlist.id,
            "name": playlist.name,
            "uuid": playlist.uuid,
            "type": super::dispatcharr::class_name(playlist.kind),
            "is_network_playlist": true,
        },
        "date_range": { "start": ymd(start), "end": ymd(end) },
        "pagination": pagination,
        "channels": php_keyed(channels),
        "programmes": php_keyed(programmes),
        "cache_info": { "cached": false, "epg_count": 0, "channels_with_epg": returned },
    }))
}

/// A network as its guide reads it.
#[derive(laravel::db::FromRow)]
struct GuideNetwork {
    id: i64,
    name: String,
    channel_number: Option<i32>,
    group_name: Option<String>,
    logo: Option<String>,
    uuid: Option<Uuid>,
    broadcast_enabled: bool,
    broadcast_requested: bool,
    broadcast_started_at: Option<civil::DateTime>,
    broadcast_pid: Option<i32>,
}

/// The programmes' contentables (`morphTo`, failover clones hidden): a movie's title (else
/// name) and logo, an episode's title. Neither has an overview, description or poster.
async fn network_contents(
    programmes: &[NetworkProgramme],
) -> laravel::Result<HashMap<(String, i64), (Option<String>, Option<String>)>> {
    let ids = |class: &str| -> Vec<i64> {
        programmes
            .iter()
            .filter(|programme| programme.contentable_type == class)
            .map(|programme| programme.contentable_id)
            .collect()
    };
    let mut found = HashMap::new();
    let movies = ids("App\\Models\\Channel");
    if !movies.is_empty() {
        for (id, title, name, logo) in db::table("channels")
            .select(["id", "title", "name", "logo"])
            .filter(col("id").is_in(movies) & col("is_aio_failover_clone").eq(false))
            .get::<(i64, Option<String>, Option<String>, Option<String>)>()
            .await?
        {
            found.insert(("App\\Models\\Channel".to_owned(), id), (title.or(name), logo));
        }
    }
    let episodes = ids("App\\Models\\Episode");
    if !episodes.is_empty() {
        for (id, title) in db::table("episodes")
            .select(["id", "title"])
            .filter(col("id").is_in(episodes) & col("is_aio_failover_clone").eq(false))
            .get::<(i64, Option<String>)>()
            .await?
        {
            found.insert(("App\\Models\\Episode".to_owned(), id), (title, None));
        }
    }
    Ok(found)
}

/// The guide, with playable URLs for a verified `viewer`. `None` where the controller's
/// `catch` answers with its 500.
#[allow(clippy::too_many_arguments)]
async fn guide(
    playlist: &Playlist,
    input: &Input,
    paging: Paging,
    group: Option<String>,
    start: Date,
    end: Date,
    now: Timestamp,
    timezone: &TimeZone,
    environment: &Environment,
    settings: &GeneralSettings,
    viewer: Option<(String, String)>,
) -> laravel::Result<Option<Value>> {
    let vod = input.boolean("vod");
    let custom = channels::is_custom_context(playlist);
    let filter = ChannelFilter {
        search: paging.search.clone(),
        group,
    };

    // The page of channels
    let page: Vec<OutputChannel> = paging
        .window(
            channels::query(playlist, Vod::PerPlaylist)
                .await?
                .filter(filter.condition()),
        )
        .get()
        .await?;
    let playable = viewer.is_some();
    let player = match viewer {
        Some(credentials) => Some(Player::load(credentials, &page, settings).await?),
        None => None,
    };

    // Each page numbered as in the full output
    let page_numbers = if numbering::is_positional(playlist)
        && (paging.skip > 0 || filter.search.is_some() || filter.group.is_some())
    {
        let wanted: HashMap<i64, ()> = page.iter().map(|channel| (channel.id, ())).collect();
        Some(numbering::numbers_in_sequence(playlist, Vod::PerPlaylist, &wanted, custom).await?)
    } else {
        None
    };
    let mut sequence = Sequence::new(&playlist.numbering);

    let override_profiles: Vec<i64> = laravel::db::table("aed_profiles")
        .filter(laravel::db::col("override").eq(true) & laravel::db::col("user_id").eq(playlist.user_id))
        .pluck::<i64>("id")
        .await?;
    let root_url = &environment.root_url;
    let placeholder = format!("{root_url}/placeholder.png");
    let proxied = |url: String| -> String {
        if playlist.enable_logo_proxy && php_url::is_valid(&url) && !url.starts_with(root_url.as_str()) {
            environment.internal_logo_proxy_url(&url)
        } else {
            url
        }
    };

    // EPG id to (EPG channel id to the page's channels), in first-seen order
    let mut epg_channel_map: Vec<(i64, EpgChannelMap)> = Vec::new();
    let mut dummy_channels: Vec<DummyChannel> = Vec::new();
    let mut entries: Vec<(Key, Value)> = Vec::new();
    let mut shifts: HashMap<i64, i64> = HashMap::new();
    let mut with_epg = 0;
    for (index, channel) in page.iter().enumerate() {
        let own = m3u::own_number(channel, custom);
        let number = match &page_numbers {
            Some(numbers) => numbers.get(&channel.id).cloned().flatten().or(own),
            None => sequence.next(own),
        };
        let aed_profile_id = channel.aed_profile_id.or(channel.group_aed_profile_id);
        let has_aed_override = aed_profile_id.is_some_and(|id| id != 0 && override_profiles.contains(&id));

        if let Some(epg_id) = channel.epg_id.filter(|_| !has_aed_override) {
            let key = channel.epg_channel_key.clone().unwrap_or_default();
            let mapped = match epg_channel_map.iter_mut().find(|(id, _)| *id == epg_id) {
                Some((_, mapped)) => mapped,
                None => {
                    epg_channel_map.push((epg_id, Vec::new()));
                    &mut epg_channel_map.last_mut().expect("just pushed").1
                }
            };
            match mapped.iter_mut().find(|(id, _)| *id == key) {
                Some((_, ids)) => ids.push(channel.id),
                None => mapped.push((key, vec![channel.id])),
            }
        } else if playlist.dummy_epg.enabled || aed_profile_id.is_some_and(|id| id != 0) {
            let icon = channel
                .logo
                .clone()
                .or_else(|| channel.logo_internal.clone())
                .filter(|icon| m3u::php_truthy(icon))
                .unwrap_or_else(|| placeholder.clone());
            let raw_title = channel.title_custom.clone().or_else(|| channel.title.clone());
            dummy_channels.push(DummyChannel {
                channel_id: channel.id,
                display_name: crate::playlist::output::epg::dummy_title(channel, &playlist.dummy_epg, number.as_ref())
                    .or_else(|| raw_title.clone()),
                title: channel.name_custom.clone().or_else(|| channel.name.clone()),
                raw_title,
                aed_profile_id,
                icon: proxied(html_escape(&icon)),
                group: channel.group.clone().or_else(|| channel.group_internal.clone()),
            });
        }

        // The channel's icon: its logo override, else the EPG's or its own
        let mut icon = String::new();
        if let Some(logo) = channel.logo.clone().filter(|logo| m3u::php_truthy(logo)) {
            icon = logo;
        } else if channel.logo_type.as_deref() == Some("epg")
            && (channel.epg_icon.as_deref().is_some_and(m3u::php_truthy)
                || channel.epg_icon_custom.as_deref().is_some_and(m3u::php_truthy))
        {
            icon = channel
                .epg_icon_custom
                .clone()
                .or_else(|| channel.epg_icon.clone())
                .unwrap_or_default();
        } else if channel.logo_type.as_deref() == Some("channel")
            && channel.logo_internal.as_deref().is_some_and(m3u::php_truthy)
        {
            let logo = channel
                .logo
                .clone()
                .or_else(|| channel.logo_internal.clone())
                .unwrap_or_default();
            icon = if php_url::is_valid(&logo) {
                logo
            } else {
                placeholder.clone()
            };
        }
        if !m3u::php_truthy(&icon) {
            icon = placeholder.clone();
        }
        let icon = proxied(icon);

        let tvg_shift = channel.tvg_shift.as_deref().map_or(0, crate::support::numbers::int);
        shifts.insert(channel.id, tvg_shift);
        let has_epg = channel.epg_id.is_some();
        if has_epg {
            with_epg += 1;
        }
        let (url, format) = match &player {
            Some(player) => {
                let (url, format) = player.url(channel).await?;
                (json!(url), json!(format))
            }
            None => (Value::Null, Value::Null),
        };
        let title = channel.name_custom.clone().or_else(|| channel.name.clone());
        let display_title = channel
            .title_custom
            .clone()
            .or_else(|| channel.title.clone())
            .or_else(|| title.clone())
            .unwrap_or_default();
        entries.push((
            Key::Int(channel.id),
            json!({
                "id": channel.id,
                "database_id": channel.id,
                "stream_id": channel.id,
                "content_type": if channel.is_vod { "vod" } else { "live" },
                "playlist_id": playlist.id,
                "url": url,
                "format": format,
                "tvg_id": tvg_id(channel, playlist.numbering.id_channel_by, number.as_ref()),
                "display_name": channel.title_custom.clone().or_else(|| channel.title.clone()),
                "display_title": display_title,
                "title": title,
                "channel_number": number_json(number.as_ref()),
                "group": channel.group.clone().or_else(|| channel.group_internal.clone()),
                "icon": icon,
                "has_epg": has_epg,
                "epg_channel_id": channel.epg_channel_id,
                "tvg_shift": tvg_shift,
                "sort_index": paging.skip + index as i64,
                "playable": playable,
            }),
        ));
    }

    // The total, with the same filters (and live channels only unless asked for VOD)
    let total = channels::scope(playlist, Vod::PerPlaylist)
        .await?
        .filter(filter.condition())
        .when(!vod, |query| query.filter(col("channels.is_vod").eq(false)))
        .count()
        .await?;
    let total = i64::try_from(total).unwrap_or(i64::MAX);

    // The cached programmes of the page's mapped channels, shifted per channel
    let disk = storage::local_disk();
    let mut programmes: Vec<(Key, Value)> = Vec::new();
    for (epg_id, mapped) in &epg_channel_map {
        let Some(uuid) = cached_epg_uuid(*epg_id).await? else {
            continue;
        };
        let wanted: Vec<String> = mapped.iter().map(|(key, _)| key.clone()).collect();
        if wanted.is_empty() {
            continue;
        }
        let cache = ProgrammeCache::open(&disk, &uuid);
        'epg: for (epg_channel_id, list) in cache.programmes_range(start, end, &wanted) {
            let Some((_, channel_ids)) = mapped.iter().find(|(key, _)| *key == epg_channel_id) else {
                continue;
            };
            for channel_id in channel_ids {
                let shift = shifts.get(channel_id).copied().unwrap_or(0);
                // A time Carbon can't read ends this EPG (the controller logs and moves on)
                let Some(shifted) = shift_programmes_at(list.clone(), shift, now, timezone) else {
                    break 'epg;
                };
                programmes.push((Key::Int(*channel_id), decoded(shifted)));
            }
        }
    }

    // Made-up programmes: AED events, else repeating dummy slots
    if !dummy_channels.is_empty() {
        let mut profile_ids: Vec<i64> = Vec::new();
        for id in dummy_channels
            .iter()
            .filter_map(|channel| channel.aed_profile_id)
            .filter(|id| *id != 0)
        {
            if !profile_ids.contains(&id) {
                profile_ids.push(id);
            }
        }
        let profiles = AedProfile::find_many(profile_ids, None).await?;
        let extractor = Extractor::new(now).with_sports(crate::sports::aed::SportsAed::new(
            settings,
            now,
            timezone.clone(),
            environment.clone(),
        ));
        let (Some(window_start), Some(window_end)) = (start_of_day(start, timezone), end_of_day(end, timezone)) else {
            return Ok(None);
        };
        // `max(1, ceil(now()->diffInDays($end)))`
        let days_ahead = (window_end.timestamp().as_millisecond() - now.as_millisecond()) as f64 / 86_400_000.0;
        let aed_days = (days_ahead.ceil() as i64).max(1);
        let length = Span::new().minutes(playlist.dummy_epg.length);
        for channel in &dummy_channels {
            let category_fallback = playlist
                .dummy_epg
                .category
                .then(|| channel.group.clone().filter(|group| m3u::php_truthy(group)))
                .flatten();
            let mut made: Vec<Value> = Vec::new();
            let profile = channel
                .aed_profile_id
                .and_then(|id| profiles.iter().find(|profile| profile.id == id));
            if let Some(profile) = profile {
                let title = channel
                    .raw_title
                    .clone()
                    .or_else(|| channel.title.clone())
                    .unwrap_or_default();
                let aed = extractor
                    .programmes(profile, &title, &window_start, &window_end, aed_days)
                    .await?;
                for programme in aed.unwrap_or_default() {
                    let mut entry = Map::new();
                    entry.insert("start".into(), json!(iso8601(&programme.start)));
                    entry.insert("stop".into(), json!(iso8601(&programme.stop)));
                    entry.insert("title".into(), json!(programme.title));
                    entry.insert(
                        "desc".into(),
                        programme.desc.map_or_else(|| json!(channel.display_name), Value::from),
                    );
                    entry.insert(
                        "icon".into(),
                        json!(programme.icon.unwrap_or_else(|| channel.icon.clone())),
                    );
                    if let Some(category) = programme.category.filter(|category| m3u::php_truthy(category)) {
                        entry.insert("category".into(), json!(category));
                    } else if let Some(group) = &category_fallback {
                        entry.insert("category".into(), json!(group));
                    }
                    made.push(Value::Object(entry));
                }
            } else {
                // Without a positive length the slots never end (PHP runs until its time
                // limit): the controller's 500
                if playlist.dummy_epg.length <= 0 {
                    return Ok(None);
                }
                let mut current = window_start.clone();
                while current.timestamp() < window_end.timestamp() {
                    let Ok(stop) = current.checked_add(length) else {
                        return Ok(None);
                    };
                    let mut entry = Map::new();
                    entry.insert("start".into(), json!(iso8601(&current)));
                    entry.insert("stop".into(), json!(iso8601(&stop)));
                    entry.insert("title".into(), json!(channel.title));
                    entry.insert("desc".into(), json!(channel.display_name));
                    entry.insert("icon".into(), json!(channel.icon));
                    if let Some(group) = &category_fallback {
                        entry.insert("category".into(), json!(group));
                    }
                    made.push(Value::Object(entry));
                    current = stop;
                }
            }
            programmes.push((Key::Int(channel.channel_id), Value::Array(made)));
        }
    }

    let returned = entries.len();
    let unique_epgs = epg_channel_map.len();
    let mut body = Map::new();
    body.insert(
        "playlist".into(),
        json!({
            "id": playlist.id,
            "name": playlist.name,
            "uuid": playlist.uuid,
            "type": super::dispatcharr::class_name(playlist.kind),
        }),
    );
    body.insert("playable".into(), json!(playable));
    body.insert("date_range".into(), json!({ "start": ymd(start), "end": ymd(end) }));
    body.insert(
        "pagination".into(),
        paging.pagination(paging.skip.saturating_add(paging.per_page), total, returned),
    );
    body.insert("channels".into(), php_keyed(entries));
    body.insert("programmes".into(), php_keyed(programmes));
    body.insert(
        "cache_info".into(),
        json!({
            "cached": true,
            "epg_count": unique_epgs,
            "channels_with_epg": with_epg,
        }),
    );
    Ok(Some(Value::Object(body)))
}

/// `Epg::find($id)` when it's cached: its uuid.
async fn cached_epg_uuid(epg_id: i64) -> laravel::Result<Option<String>> {
    Ok(Epg::query()
        .find(epg_id)
        .await?
        .filter(|epg| epg.is_cached.unwrap_or(false))
        .map(|epg| epg.uuid.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_like_php_arrays() {
        let list = php_keyed([(Key::Int(0), json!("a")), (Key::Int(1), json!("b"))]);
        assert_eq!(list, json!(["a", "b"]));
        let object = php_keyed([
            (Key::from_php_string("12"), json!(1)),
            (Key::from_php_string("abc"), json!(2)),
            (Key::from_php_string("12"), json!(3)),
        ]);
        assert_eq!(serde_json::to_string(&object).unwrap(), r#"{"12":3,"abc":2}"#);
        assert_eq!(php_keyed(Vec::new()), json!([]));
    }

    #[test]
    fn escapes_like_htmlspecialchars() {
        assert_eq!(html_escape("a&b<'\">"), "a&amp;b&lt;&#039;&quot;&gt;");
    }
}
