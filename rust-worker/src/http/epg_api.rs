//! The in-app EPG viewer's API (`EpgApiController`): an EPG's channels and cached
//! programmes (`/api/epg/{uuid}/data`), a playlist's group tabs
//! (`/api/epg/playlist/{uuid}/groups`) and its guide (`/api/epg/playlist/{uuid}/data`).
//!
//! A playlist guide only embeds playable stream URLs for a caller the editor can verify (a
//! panel session that owns the playlist, or credentials that resolve to it). Those requests,
//! and network playlists' guides, go back to the editor; everyone else gets the metadata-only
//! guide served here.

use std::collections::HashMap;

use laravel::db::sqlx::Row as _;
use laravel::db::sqlx::postgres::PgRow;
use laravel::http::header;
use laravel::prelude::*;
use laravel::time::civil::{self, Date};
use laravel::time::tz::TimeZone;
use laravel::time::{Span, Timestamp, ZonedDateTime};
use serde_json::{Map, Value, json};

use super::input::Input;
use super::response::{editor, php_json};
use super::throttle::throttle;
use crate::epg::aed::{AedProfile, Extractor};
use crate::epg::store::{self, ProgrammeCache};
use crate::playlist::output::channels::{self, Options, OutputChannel, Sql, Vod};
use crate::playlist::output::m3u::{self, Environment};
use crate::playlist::output::numbering::{self, Number, Sequence};
use crate::playlist::output::{self, IdChannelBy, Kind, Playlist};
use crate::support::json::{self as php, Key};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, php_url, storage};
use crate::xtream::epg::{carbon_parse_zoned, shift_programmes_at};

pub(super) fn routes(router: &mut Router) {
    router.get(
        "/api/epg/{uuid}/data",
        |Params(uuid): Params<String>, request: Request| epg_data(uuid, request),
    );
    router.get(
        "/api/epg/playlist/{uuid}/groups",
        |Params(uuid): Params<String>, request: Request| playlist_groups(uuid, request),
    );
    router.get(
        "/api/epg/playlist/{uuid}/data",
        |Params(uuid): Params<String>, request: Request| playlist_data(uuid, request),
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
    fn push_window(&self, sql: &mut Sql) {
        if self.per_page >= 0 {
            sql.push(&format!(" limit {}", self.per_page));
        }
        sql.push(&format!(" offset {}", self.skip));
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

/// `Epg::where('uuid', $uuid)->first()`. `Err` for a uuid Postgres rejects.
async fn find_epg(uuid: &str) -> Result<Option<EpgRow>, laravel::Error> {
    let mut sql = Sql::default();
    sql.push("select id, name, uuid::text as uuid, is_cached, is_merged, channel_count from epgs where uuid = cast(")
        .text(uuid)
        .push(" as uuid) limit 1");
    let rows = sql.fetch_all().await?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    Ok(Some(EpgRow {
        id: row.try_get("id")?,
        name: row.try_get("name")?,
        uuid: row.try_get::<Option<String>, _>("uuid")?.unwrap_or_default(),
        is_cached: row.try_get::<Option<bool>, _>("is_cached")?.unwrap_or(false),
        is_merged: row.try_get::<Option<bool>, _>("is_merged")?.unwrap_or(false),
        channel_count: row
            .try_get::<Option<i32>, _>("channel_count")
            .map(|count| count.map(i64::from))
            .or_else(|_| row.try_get::<Option<i64>, _>("channel_count"))?,
    }))
}

/// The search condition on EPG channels' names.
fn push_channel_search(sql: &mut Sql, search: &str) {
    let pattern = format!("%{search}%");
    sql.push(" and (LOWER(name) LIKE ")
        .text(pattern.clone())
        .push(" or LOWER(display_name) LIKE ")
        .text(pattern)
        .push(")");
}

/// A merged EPG's sources (`sourceEpgs()` by `sort_order`): their ids and uuids, and
/// whether each is cached.
async fn source_epgs(merged_id: i64) -> laravel::Result<Vec<(i64, String, bool)>> {
    let mut sql = Sql::default();
    sql.push("select epgs.id, epgs.uuid::text as uuid, epgs.is_cached from epgs inner join merged_epg_epg on epgs.id = merged_epg_epg.epg_id where merged_epg_epg.merged_epg_id = ")
        .int(merged_id)
        .push(" order by merged_epg_epg.sort_order asc");
    sql.fetch_all()
        .await?
        .iter()
        .map(|row| {
            Ok((
                row.try_get("id")?,
                row.try_get::<Option<String>, _>("uuid")?.unwrap_or_default(),
                row.try_get::<Option<bool>, _>("is_cached")?.unwrap_or(false),
            ))
        })
        .collect()
}

/// The `DISTINCT ON (channel_id)` subquery over the sources' channels, the first source in
/// `sort_order` winning.
fn push_dedupe_subquery(sql: &mut Sql, source_ids: &[i64]) {
    let ids = source_ids.iter().map(ToString::to_string).collect::<Vec<_>>().join(",");
    let priority = source_ids
        .iter()
        .enumerate()
        .map(|(index, id)| format!("WHEN {id} THEN {index}"))
        .collect::<Vec<_>>()
        .join(" ");
    sql.push(&format!(
        "(SELECT DISTINCT ON (channel_id) * FROM epg_channels WHERE epg_id IN ({ids}) ORDER BY channel_id, CASE epg_id {priority} ELSE 999 END) as epg_channels"
    ));
}

async fn epg_data(uuid: String, request: Request) -> laravel::Result<Response> {
    let input = super::xtream::input(&request);
    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    let now = app_time::instant();
    // Everything that goes back to the editor is decided before the throttle counts
    let Ok(Some(epg)) = find_epg(&uuid).await else {
        return Ok(editor(&request));
    };
    let (Ok(paging), Some((start, end))) = (Paging::read(&input), date_range(&input, now, &timezone)) else {
        return Ok(editor(&request));
    };
    if let Some(response) = limited(&request).await {
        return Ok(response);
    }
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
    let rows: Vec<PgRow> = if epg.is_merged && source_ids.is_empty() {
        Vec::new()
    } else {
        let mut sql = Sql::default();
        sql.push("select * from ");
        if epg.is_merged {
            push_dedupe_subquery(&mut sql, &source_ids);
            sql.push(" where true");
        } else {
            sql.push("epg_channels where epg_channels.epg_id = ")
                .int(epg.id)
                .push(" and epg_channels.epg_id is not null");
        }
        if let Some(search) = &paging.search {
            push_channel_search(&mut sql, search);
        }
        sql.push(" order by name asc, channel_id asc");
        paging.push_window(&mut sql);
        sql.fetch_all().await?
    };

    let placeholder = format!("{}/placeholder.png", super::root_url(&request));
    let mut channel_ids: Vec<String> = Vec::new();
    let mut channels: Vec<(Key, Value)> = Vec::new();
    for (index, row) in rows.iter().enumerate() {
        let channel_id: Option<String> = row.try_get("channel_id")?;
        let display_name: Option<String> = row.try_get("display_name")?;
        let name: Option<String> = row.try_get("name")?;
        let icon: Option<String> = row.try_get("icon")?;
        let lang: Option<String> = row.try_get("lang")?;
        let id: i64 = row.try_get("id")?;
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
                let mut sql = Sql::default();
                sql.push("select count(*) as aggregate from ");
                push_dedupe_subquery(&mut sql, &source_ids);
                sql.push(" where true");
                push_channel_search(&mut sql, search);
                count(sql).await?
            }
            _ => epg.channel_count.unwrap_or(0),
        }
    } else {
        let mut sql = Sql::default();
        sql.push("select count(*) as aggregate from epg_channels where epg_channels.epg_id = ")
            .int(epg.id)
            .push(" and epg_channels.epg_id is not null");
        if let Some(search) = &paging.search {
            push_channel_search(&mut sql, search);
        }
        count(sql).await?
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

async fn count(sql: Sql) -> laravel::Result<i64> {
    Ok(sql
        .fetch_all()
        .await?
        .first()
        .map(|row| row.try_get::<i64, _>("aggregate"))
        .transpose()?
        .unwrap_or(0))
}

// ---------------------------------------------------------------------------------------
// `getGroupsForPlaylist()`
// ---------------------------------------------------------------------------------------

const EFFECTIVE_GROUP: &str = "COALESCE(\"channels\".\"group\", \"channels\".\"group_internal\")";

async fn playlist_groups(uuid: String, request: Request) -> laravel::Result<Response> {
    if let Some(response) = limited(&request).await {
        return Ok(response);
    }
    let Some(playlist) = output::resolve(&uuid).await? else {
        return Ok(php_json(404, &json!({ "error": "Playlist Not Found" })));
    };
    let input = super::xtream::input(&request);
    let include_vod = input.boolean("vod") && playlist.numbering.include_vod_in_m3u;
    let filter = move |sql: &mut Sql| {
        if !include_vod {
            sql.push(" and \"channels\".\"is_vod\" = ").bool(false);
        }
        sql.push(" and \"channels\".\"enabled\" = ").bool(true);
        sql.push(&format!(
            " and {EFFECTIVE_GROUP} IS NOT NULL and {EFFECTIVE_GROUP} != ''"
        ));
    };
    let mut sql = Sql::default();
    channels::relation_select(
        &playlist,
        &format!("{EFFECTIVE_GROUP} as effective_group"),
        "",
        &mut sql,
        &filter,
    )
    .await?;
    sql.push(&format!(
        " group by {EFFECTIVE_GROUP} order by LOWER({EFFECTIVE_GROUP})"
    ));
    let groups = sql
        .fetch_all()
        .await?
        .iter()
        .map(|row| row.try_get::<Option<String>, _>("effective_group"))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(php_json(200, &json!({ "groups": groups })))
}

// ---------------------------------------------------------------------------------------
// `getDataForPlaylist()`
// ---------------------------------------------------------------------------------------

/// Whether the editor might know the caller: `AUTO_LOGIN` signs every request in, any cookie
/// may carry a panel session, and credentials may resolve to the playlist. Each of those can
/// make the guide playable, which only the editor builds.
fn caller_may_be_verified(request: &Request, input: &Input) -> bool {
    let auto_login = crate::config::editor()
        .auto_login
        .as_deref()
        .is_some_and(crate::xtream::features::php_env_truthy);
    let has_cookie = request.headers().contains_key(header::COOKIE);
    let truthy = |key: &str| input.get(key).is_some_and(php::truthy);
    auto_login || has_cookie || (truthy("username") && truthy("password"))
}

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
    fn push(&self, sql: &mut Sql) {
        if let Some(search) = &self.search {
            let pattern = format!("%{search}%");
            sql.push(" and (LOWER(channels.name) LIKE ").text(pattern.clone());
            for column in ["name_custom", "title", "title_custom"] {
                sql.push(&format!(" or LOWER(channels.{column}) LIKE "))
                    .text(pattern.clone());
            }
            sql.push(")");
        }
        if let Some(group) = &self.group {
            sql.push(" and LOWER(COALESCE(\"channels\".\"group\", \"channels\".\"group_internal\")) = LOWER(")
                .text(group.clone())
                .push(")");
        }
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

async fn playlist_data(uuid: String, request: Request) -> laravel::Result<Response> {
    let input = super::xtream::input(&request);
    if caller_may_be_verified(&request, &input) {
        return Ok(editor(&request));
    }
    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    let now = app_time::instant();
    let playlist = output::resolve(&uuid).await?;
    if playlist
        .as_ref()
        .is_some_and(|playlist| playlist.kind == Kind::Standard && playlist.is_network_playlist)
    {
        return Ok(editor(&request));
    }
    let paging = Paging::read(&input);
    let group = scalar(&input, "group");
    let dates = date_range(&input, now, &timezone);
    // A playlist that isn't found answers before the paging and dates are read
    let (Ok(paging), Ok(group), Some((start, end))) = (paging, group, dates) else {
        if playlist.is_none() {
            if let Some(response) = limited(&request).await {
                return Ok(response);
            }
            return Ok(php_json(404, &json!({ "Error": "Playlist Not Found" })));
        }
        return Ok(editor(&request));
    };
    let Some(playlist) = playlist else {
        if let Some(response) = limited(&request).await {
            return Ok(response);
        }
        return Ok(php_json(404, &json!({ "Error": "Playlist Not Found" })));
    };
    let group = group.filter(|group| php::truthy(group)).map(php::to_string);
    if let Some(response) = limited(&request).await {
        return Ok(response);
    }
    let root_url = super::root_url(&request);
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
    )
    .await?
    {
        Some(body) => Ok(php_json(200, &body)),
        None => Ok(failure("Failed to retrieve EPG data")),
    }
}

/// The metadata-only guide (`$isPlayable` false). `None` where the controller's `catch`
/// answers with its 500.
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
) -> laravel::Result<Option<Value>> {
    let vod = input.boolean("vod");
    let custom = channels::is_custom_context(playlist);
    let filter = ChannelFilter {
        search: paging.search.clone(),
        group,
    };

    // The page of channels
    let page_filter = filter.clone();
    let push_page_filter = move |sql: &mut Sql| page_filter.push(sql);
    let mut page_sql = channels::query_with(
        playlist,
        Vod::PerPlaylist,
        Options {
            filter: Some(&push_page_filter),
            ..Options::default()
        },
    )
    .await?;
    paging.push_window(&mut page_sql);
    let page: Vec<OutputChannel> = page_sql
        .fetch_all()
        .await?
        .iter()
        .map(|row| OutputChannel::from_row(row, custom))
        .collect::<Result<_, _>>()?;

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
                "url": null,
                "format": null,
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
                "playable": false,
            }),
        ));
    }

    // The total, with the same filters (and live channels only unless asked for VOD)
    let count_filter = filter.clone();
    let push_count_filter = move |sql: &mut Sql| {
        count_filter.push(sql);
        if !vod {
            sql.push(" and \"channels\".\"is_vod\" = ").bool(false);
        }
    };
    let ids_sql = channels::query_with(
        playlist,
        Vod::PerPlaylist,
        Options {
            ids_only: true,
            filter: Some(&push_count_filter),
            ..Options::default()
        },
    )
    .await?;
    // `count()` over the same statement (its binds keep their numbers)
    let total = count(Sql {
        text: format!("select count(*) as aggregate from ({}) as counted", ids_sql.text),
        binds: ids_sql.binds,
    })
    .await?;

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
    body.insert("playable".into(), json!(false));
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
    let mut sql = Sql::default();
    sql.push("select uuid::text as uuid, is_cached from epgs where id = ")
        .int(epg_id);
    let rows = sql.fetch_all().await?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let cached = row.try_get::<Option<bool>, _>("is_cached")?.unwrap_or(false);
    Ok(cached
        .then(|| row.try_get::<Option<String>, _>("uuid"))
        .transpose()?
        .flatten())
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
