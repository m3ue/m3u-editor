//! The guide actions: `get_short_epg` (what's on now and next), `get_simple_data_table` (a
//! channel's week) and `get_epg_batch` (many channels' day), from the EPG caches, the AED
//! profiles that replace a channel's guide, and network schedules.

use std::collections::HashMap;

use laravel::db::{self, col, sqlx::Row, sqlx::postgres::PgRow};
use laravel::time::civil::{self, Date, DateTime};
use laravel::time::tz::{Offset, TimeZone};
use laravel::time::{Span, Timestamp, ZonedDateTime};
use serde_json::{Map, Value, json};

use super::{Context, Reply};
use crate::dvr::programmes::normalize::{EpisodeNum, season_episode};
use crate::epg::aed::{AedProfile, Extractor};
use crate::epg::artwork;
use crate::epg::store::{ByChannel, ProgrammeCache};
use crate::models::NetworkProgramme;
use crate::playlist::output::Playlist;
use crate::playlist::output::channels::{self, Sql};
use crate::playlist::output::m3u::Environment;
use crate::proxy::client as proxy;
use crate::support::{hash, json as php, numbers, php_url, storage, strings};

fn server_error() -> Reply {
    Reply::server_error()
}

/// A channel as the guide actions read it (`$playlist->channels()` with `epgChannel`).
struct GuideChannel {
    id: i64,
    name: Option<String>,
    title: Option<String>,
    title_custom: Option<String>,
    tvg_shift: i64,
    group_id: Option<i64>,
    aed_profile_id: Option<i64>,
    catchup: Option<String>,
    catchup_channel_id: Option<i64>,
    is_vod: bool,
    user_id: Option<i64>,
    /// The mapped EPG channel's EPG and channel id (`""` for a null one).
    epg_channel: Option<(i64, String)>,
    /// Whether the mapped EPG channel's id is null.
    epg_channel_id_null: bool,
}

impl GuideChannel {
    fn from_row(row: &PgRow) -> laravel::Result<Self> {
        let tvg_shift: Option<String> = row.try_get("tvg_shift")?;
        Ok(Self {
            id: row.try_get("id")?,
            name: row.try_get("name")?,
            title: row.try_get("title")?,
            title_custom: row.try_get("title_custom")?,
            tvg_shift: tvg_shift.as_deref().map_or(0, numbers::int),
            group_id: row.try_get("group_id")?,
            aed_profile_id: row.try_get("aed_profile_id")?,
            catchup: row.try_get("catchup")?,
            catchup_channel_id: row.try_get("catchup_channel_id")?,
            is_vod: row.try_get::<Option<bool>, _>("is_vod")?.unwrap_or(false),
            user_id: row.try_get("user_id")?,
            epg_channel: None,
            epg_channel_id_null: false,
        })
    }

    /// `(string) ($channel->title_custom ?? $channel->title)`.
    fn display_title(&self) -> String {
        self.title_custom
            .clone()
            .or_else(|| self.title.clone())
            .unwrap_or_default()
    }

    /// `supportsCatchup()`: its own catchup, or a usable linked catchup channel's.
    async fn supports_catchup(&self) -> laravel::Result<bool> {
        if self.catchup.as_deref().is_some_and(truthy) {
            return Ok(true);
        }
        let Some(linked_id) = self
            .catchup_channel_id
            .filter(|linked| *linked != self.id && !self.is_vod)
        else {
            return Ok(false);
        };
        #[derive(db::FromRow)]
        struct Linked {
            user_id: Option<i64>,
            is_vod: Option<bool>,
            catchup: Option<String>,
        }
        let linked: Option<Linked> = db::table("channels")
            .filter(col("id").eq(linked_id) & col("is_aio_failover_clone").eq(false))
            .select(["user_id", "is_vod", "catchup"])
            .first()
            .await?;
        Ok(linked.is_some_and(|linked| {
            linked.user_id == self.user_id
                && !linked.is_vod.unwrap_or(false)
                && linked.catchup.as_deref().is_some_and(truthy)
        }))
    }
}

/// A string PHP reads as true.
fn truthy(value: &str) -> bool {
    !value.is_empty() && value != "0"
}

/// `where('channels.id', $streamId)` binds the input as text against a `bigint`: Postgres
/// reads an integer with surrounding spaces, and anything else is a query error.
fn bigint_input(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => {
            let text = text.trim_matches([' ', '\t', '\n', '\r', '\x0B', '\x0C']);
            let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
            (!digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit()))
                .then(|| text.parse().ok())
                .flatten()
        }
        _ => None,
    }
}

/// The playlist's enabled channels among `ids`, in the relation query's row order, with
/// their EPG channels.
async fn guide_channels(playlist: &Playlist, ids: &[i64]) -> laravel::Result<Vec<GuideChannel>> {
    let filter = |sql: &mut Sql| {
        sql.push(" and \"enabled\" = ").bool(true);
        if let [id] = ids {
            sql.push(" and \"channels\".\"id\" = ").int(*id);
        } else {
            sql.push(" and \"channels\".\"id\" in (");
            for (index, id) in ids.iter().enumerate() {
                if index > 0 {
                    sql.push(", ");
                }
                sql.int(*id);
            }
            sql.push(")");
        }
    };
    let rows = channels::relation_query(playlist, &filter).await?.fetch_all().await?;
    let mut found = rows
        .iter()
        .map(GuideChannel::from_row)
        .collect::<laravel::Result<Vec<_>>>()?;

    let epg_channel_ids: Vec<i64> = rows
        .iter()
        .filter_map(|row| row.try_get::<Option<i64>, _>("epg_channel_id").ok().flatten())
        .collect();
    if !epg_channel_ids.is_empty() {
        #[derive(db::FromRow)]
        struct Mapped {
            id: i64,
            epg_id: i64,
            channel_id: Option<String>,
        }
        let mapped: Vec<Mapped> = db::table("epg_channels")
            .filter(col("id").is_in(epg_channel_ids))
            .select(["id", "epg_id", "channel_id"])
            .get()
            .await?;
        for (channel, row) in found.iter_mut().zip(&rows) {
            let epg_channel_id: Option<i64> = row.try_get("epg_channel_id")?;
            let found = mapped.iter().find(|mapped| Some(mapped.id) == epg_channel_id);
            channel.epg_channel_id_null = found.is_some_and(|mapped| mapped.channel_id.is_none());
            channel.epg_channel = found.map(|mapped| (mapped.epg_id, mapped.channel_id.clone().unwrap_or_default()));
        }
    }
    Ok(found)
}

/// `Epg::find()` and its `is_cached` flag: the uuid of a cached EPG.
async fn cached_epg(epg_id: i64) -> laravel::Result<Option<String>> {
    // `uuid` is a Postgres uuid, read as text
    let mut sql = Sql::default();
    sql.push("select \"uuid\"::text as \"uuid\", \"is_cached\" from \"epgs\" where \"id\" = ")
        .int(epg_id);
    let rows = sql.fetch_all().await?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let is_cached: Option<bool> = row.try_get("is_cached")?;
    let uuid: Option<String> = row.try_get("uuid")?;
    Ok(is_cached.unwrap_or(false).then(|| uuid.unwrap_or_default()))
}

/// Carbon's view of a programme time: its instant and the timezone it prints in.
/// `Carbon::parse($text)` as an instant, `None` where Carbon throws (see `Clock::parse()`).
pub fn carbon_parse(text: &str, now: Timestamp, timezone: &TimeZone) -> Option<Timestamp> {
    Clock { now, timezone }
        .parse(Some(&Value::String(text.to_owned())))
        .map(|at| at.timestamp())
}

/// `Carbon::parse($text)` with the timezone it prints in, `None` where Carbon throws.
pub fn carbon_parse_zoned(text: &str, now: Timestamp, timezone: &TimeZone) -> Option<ZonedDateTime> {
    Clock { now, timezone }.parse(Some(&Value::String(text.to_owned())))
}

/// `EpgCacheService::shiftProgrammes()` at this clock: `None` where Carbon throws.
pub fn shift_programmes_at(
    programmes: Vec<Value>,
    hours: i64,
    now: Timestamp,
    timezone: &TimeZone,
) -> Option<Vec<Value>> {
    shift_programmes(programmes, hours, &Clock { now, timezone })
}

struct Clock<'a> {
    now: Timestamp,
    timezone: &'a TimeZone,
}

impl Clock<'_> {
    fn now(&self) -> ZonedDateTime {
        self.now.to_zoned_datetime(self.timezone.clone())
    }

    /// `Carbon::parse($value)`: a time with an offset keeps it, one without is the app's
    /// timezone, and nothing is now. `None` where Carbon throws.
    fn parse(&self, value: Option<&Value>) -> Option<ZonedDateTime> {
        let text = match value {
            None | Some(Value::Null) => String::new(),
            Some(Value::String(text)) => text.clone(),
            Some(_) => return None,
        };
        let text = text.trim();
        if text.is_empty() || text.eq_ignore_ascii_case("now") {
            return Some(self.now());
        }
        if let Ok(at) = text.parse::<Timestamp>() {
            return Some(at.to_zoned_datetime(offset_zone(text)?));
        }
        if let Ok(local) = text.parse::<DateTime>() {
            return local.to_zoned_datetime(self.timezone.clone()).ok();
        }
        let date = text.parse::<Date>().ok()?;
        date.to_datetime(civil::Time::midnight())
            .to_zoned_datetime(self.timezone.clone())
            .ok()
    }
}

/// The timezone a parsed time's offset prints in: `Z` is UTC, else the fixed offset.
fn offset_zone(text: &str) -> Option<TimeZone> {
    if text.ends_with(['Z', 'z']) {
        return Some(TimeZone::UTC);
    }
    let time = &text[text.find(['T', 't', ' '])?..];
    let sign_at = time.rfind(['+', '-'])?;
    let offset = &time[sign_at + 1..];
    let digits: String = offset.chars().filter(char::is_ascii_digit).collect();
    let (hours, minutes): (i32, i32) = match digits.len() {
        2 => (digits.parse().ok()?, 0),
        4 => (digits[..2].parse().ok()?, digits[2..].parse().ok()?),
        _ => return None,
    };
    let seconds = hours * 3600 + minutes * 60;
    let seconds = if time[sign_at..].starts_with('-') {
        -seconds
    } else {
        seconds
    };
    Some(TimeZone::fixed(Offset::from_seconds(seconds).ok()?))
}

fn start_of_day(at: &ZonedDateTime) -> Option<ZonedDateTime> {
    at.date()
        .to_datetime(civil::Time::midnight())
        .to_zoned_datetime(at.time_zone().clone())
        .ok()
}

/// `endOfDay()`: 23:59:59.999999.
fn end_of_day(at: &ZonedDateTime) -> Option<ZonedDateTime> {
    at.date()
        .to_datetime(civil::Time::new(23, 59, 59, 999_999_000).ok()?)
        .to_zoned_datetime(at.time_zone().clone())
        .ok()
}

fn wall(at: &ZonedDateTime) -> String {
    at.strftime("%Y-%m-%d %H:%M:%S").to_string()
}

fn ymd(at: &ZonedDateTime) -> String {
    at.strftime("%Y-%m-%d").to_string()
}

fn add(at: &ZonedDateTime, span: Span) -> Option<ZonedDateTime> {
    at.checked_add(span).ok()
}

/// `EpgCacheService::shiftProgrammes()`: start and stop moved by the channel's shift, as ISO
/// 8601 strings.
fn shift_programmes(programmes: Vec<Value>, hours: i64, clock: &Clock<'_>) -> Option<Vec<Value>> {
    if hours == 0 {
        return Some(programmes);
    }
    programmes
        .into_iter()
        .map(|mut programme| {
            for key in ["start", "stop"] {
                let Some(value) = programme.get(key).filter(|value| php::truthy(value)).cloned() else {
                    continue;
                };
                let shifted = add(&clock.parse(Some(&value))?, Span::new().hours(hours))?;
                programme[key] = json!(shifted.strftime("%Y-%m-%dT%H:%M:%S%:z").to_string());
            }
            Some(programme)
        })
        .collect()
}

fn take(by_channel: &mut ByChannel, channel_id: &str) -> Vec<Value> {
    by_channel
        .iter_mut()
        .find(|(id, _)| id == channel_id)
        .map(|(_, programmes)| std::mem::take(programmes))
        .unwrap_or_default()
}

/// What every listing of a channel shares.
struct ListingContext<'a> {
    context: &'a Context,
    environment: Environment,
    clock: Clock<'a>,
    disable_catchup: bool,
}

impl ListingContext<'_> {
    /// `epgProgrammeImageUrl()`: proxied when the playlist proxies logos.
    fn image_url(&self, url: &str) -> String {
        let playlist = &self.context.login.playlist;
        if playlist.enable_logo_proxy && !url.starts_with(&self.context.root_url) {
            self.environment.logo_proxy_url(url)
        } else {
            url.to_owned()
        }
    }

    /// `epgProgrammeArtwork()`: the poster, backdrop and still the cached images have.
    fn artwork(&self, programme: &Value, listing: &mut Map<String, Value>) {
        let images = artwork::values(programme.get("images"));
        if let Some(poster) = artwork::poster(&images, programme.get("icon")) {
            listing.insert(
                "poster_url".into(),
                json!(self.image_url(strings::trim(&artwork::text(poster, "url")))),
            );
            listing.insert("poster_width".into(), json!(poster.get("width").map_or(0, php::int)));
            listing.insert("poster_height".into(), json!(poster.get("height").map_or(0, php::int)));
        }
        if let Some(backdrop) = artwork::backdrop(&images) {
            listing.insert(
                "backdrop_url".into(),
                json!(self.image_url(strings::trim(&artwork::text(backdrop, "url")))),
            );
        }
        if let Some(still) = artwork::still(&images) {
            listing.insert(
                "still_url".into(),
                json!(self.image_url(strings::trim(&artwork::text(still, "url")))),
            );
            listing.insert("still_width".into(), json!(still.get("width").map_or(0, php::int)));
            listing.insert("still_height".into(), json!(still.get("height").map_or(0, php::int)));
        }
    }

    /// `epgProgrammeDetails()`: the guide preview's extra metadata, each only when present.
    /// Episode numbers the parser can't read (see [`episode_numbers_throw`]) give no season
    /// or episode.
    fn details(&self, programme: &Value, listing: &mut Map<String, Value>) {
        self.artwork(programme, listing);
        let images = artwork::values(programme.get("images"));
        let icon = artwork::wide(&images)
            .and_then(|wide| wide.get("url").filter(|url| !url.is_null()).cloned())
            .or_else(|| programme.get("icon").filter(|icon| !icon.is_null()).cloned())
            .map(|icon| php::to_string(&icon))
            .unwrap_or_default();
        let icon = strings::trim(&icon);
        if !icon.is_empty() && php_url::is_valid(icon) {
            listing.insert("icon".into(), json!(self.image_url(icon)));
        }
        for key in ["category", "rating"] {
            let value = programme
                .get(key)
                .filter(|value| !value.is_null())
                .map(php::to_string)
                .unwrap_or_default();
            let value = strings::trim(&value);
            if !value.is_empty() {
                listing.insert(key.into(), json!(value));
            }
        }
        self.episode(programme, listing);
        for (source, key) in [
            ("new", "is_new"),
            ("premiere", "premiere"),
            ("previously_shown", "previously_shown"),
        ] {
            if programme.get(source).is_some_and(php::truthy) {
                listing.insert(key.into(), json!(1));
            }
        }
        if let Some(year) = programme.get("production_year").filter(|year| php::truthy(year)) {
            listing.insert("year".into(), json!(php::int(year)));
        }
    }

    /// The season and episode `EpisodeNumberParser::fromProgramme()` reads, when it can.
    fn episode(&self, programme: &Value, listing: &mut Map<String, Value>) {
        if episode_numbers_throw(programme) {
            return;
        }
        let numbers: Vec<(Option<String>, String)> = crate::playlist::output::items(programme.get("episode_nums"))
            .iter()
            .map(|entry| {
                (
                    entry
                        .get("system")
                        .filter(|system| !system.is_null())
                        .map(php::to_string),
                    entry
                        .get("value")
                        .filter(|value| !value.is_null())
                        .map(php::to_string)
                        .unwrap_or_default(),
                )
            })
            .collect();
        let entries: Vec<EpisodeNum<'_>> = numbers
            .iter()
            .map(|(system, value)| EpisodeNum {
                system: system.as_deref(),
                value,
            })
            .collect();
        let raw = programme
            .get("episode_num")
            .filter(|value| !value.is_null())
            .map(php::to_string)
            .unwrap_or_default();
        let (season, episode) = season_episode(&entries, &raw);
        if let Some(season) = season {
            listing.insert("season".into(), json!(season));
        }
        if let Some(episode) = episode {
            listing.insert("episode".into(), json!(episode));
        }
    }
}

/// Whether `EpisodeNumberParser::fromProgramme()` throws on the programme's numbers, in the
/// order it reads them: an entry that isn't an array or has no `system`, an array `system`
/// or xmltv_ns `value`, an onscreen entry without a scalar `value`, or an array raw
/// `episode_num`, each read as an error (PHP's warnings become exceptions in the editor).
fn episode_numbers_throw(programme: &Value) -> bool {
    use crate::dvr::programmes::normalize::{ONSCREEN, xmltv_ns};
    let entries: Vec<&Value> = match programme.get("episode_nums") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items.iter().collect(),
        Some(Value::Object(items)) => items.values().collect(),
        Some(_) => return true,
    };
    let system = |entry: &Value| -> Result<String, ()> {
        let system = entry.as_object().ok_or(())?.get("system").ok_or(())?;
        match system {
            Value::Array(_) | Value::Object(_) => Err(()),
            Value::Null => Ok(String::new()),
            other => Ok(php::to_string(other).to_lowercase()),
        }
    };
    let mut found = false;
    for entry in &entries {
        let Ok(system) = system(entry) else {
            return true;
        };
        if system != "xmltv_ns" {
            continue;
        }
        let value = match entry.get("value") {
            None | Some(Value::Null) => String::new(),
            Some(Value::Array(_) | Value::Object(_)) => return true,
            Some(other) => php::to_string(other),
        };
        if let Some(parsed) = xmltv_ns(strings::trim(&value)) {
            found = parsed != (None, None);
            break;
        }
    }
    if found {
        return false;
    }
    for entry in &entries {
        let Ok(system) = system(entry) else {
            return true;
        };
        if system != "onscreen" {
            continue;
        }
        let value = match entry.get("value") {
            None | Some(Value::Array(_) | Value::Object(_)) => return true,
            Some(Value::Null) => String::new(),
            Some(other) => php::to_string(other),
        };
        if ONSCREEN.is_match(&value) {
            return false;
        }
    }
    matches!(programme.get("episode_num"), Some(Value::Array(_) | Value::Object(_)))
}

/// `$programme[$key] ?? $default` as text.
fn text_or(programme: &Value, key: &str, default: &str) -> String {
    programme
        .get(key)
        .filter(|value| !value.is_null())
        .map_or_else(|| default.to_owned(), php::to_string)
}

/// `$programme[$key] ?? $default` as the value itself.
fn value_or(programme: &Value, key: &str, default: &str) -> Value {
    programme
        .get(key)
        .filter(|value| !value.is_null())
        .cloned()
        .unwrap_or_else(|| json!(default))
}

fn base64(text: &str) -> String {
    hash::base64_encode(text.as_bytes())
}

/// `$programme['id'] ?? $fallback`, as text.
fn programme_id(programme: &Value, fallback: usize) -> String {
    programme
        .get("id")
        .filter(|id| !id.is_null())
        .map_or_else(|| fallback.to_string(), php::to_string)
}

/// `aedProgrammesFor()`: the AED programmes of the channels whose profile (their own, else
/// their group's) replaces the guide: any profile with Override on, or any profile on a
/// channel without an EPG. Keyed by channel id, with the profile id; a profile that resolves
/// no event gives an empty list.
async fn aed_programmes(
    channels: &[GuideChannel],
    playlist: &Playlist,
    window_start: &ZonedDateTime,
    window_end: &ZonedDateTime,
    listing: &ListingContext<'_>,
) -> laravel::Result<Vec<(i64, i64, Vec<Value>)>> {
    let clock = &listing.clock;
    let mut group_ids: Vec<i64> = channels
        .iter()
        .filter_map(|channel| channel.group_id.filter(|id| *id != 0))
        .collect();
    group_ids.dedup();
    #[derive(db::FromRow)]
    struct GroupProfile {
        id: i64,
        aed_profile_id: Option<i64>,
    }
    let group_profiles: HashMap<i64, i64> = if group_ids.is_empty() {
        HashMap::new()
    } else {
        db::table("groups")
            .filter(col("id").is_in(group_ids) & col("aed_profile_id").is_not_null())
            .select(["id", "aed_profile_id"])
            .get::<GroupProfile>()
            .await?
            .into_iter()
            .filter_map(|group| Some((group.id, group.aed_profile_id?)))
            .collect()
    };
    let profile_for = |channel: &GuideChannel| {
        channel
            .aed_profile_id
            .or_else(|| channel.group_id.and_then(|group| group_profiles.get(&group).copied()))
    };
    let mut profile_ids: Vec<i64> = Vec::new();
    for id in channels.iter().filter_map(profile_for).filter(|id| *id != 0) {
        if !profile_ids.contains(&id) {
            profile_ids.push(id);
        }
    }
    if profile_ids.is_empty() {
        return Ok(Vec::new());
    }
    let profiles = AedProfile::find_for_user(profile_ids, playlist.user_id).await?;
    let extractor = Extractor::new(clock.now).with_sports(crate::sports::aed::SportsAed::new(
        &listing.context.settings,
        clock.now,
        clock.timezone.clone(),
        listing.environment.clone(),
    ));

    let mut result = Vec::new();
    for channel in channels {
        let Some(profile) = profile_for(channel).and_then(|id| profiles.iter().find(|profile| profile.id == id)) else {
            continue;
        };
        if !profile.r#override && channel.epg_channel.is_some() {
            continue;
        }
        let days = profile.dummy_epg_days.map_or(playlist.dummy_epg.days, i64::from);
        let made = extractor
            .programmes(profile, &channel.display_title(), window_start, window_end, days)
            .await?
            .unwrap_or_default();
        let programmes = made
            .into_iter()
            .map(|programme| {
                let iso = |at: &ZonedDateTime| {
                    at.with_time_zone(TimeZone::UTC)
                        .strftime("%Y-%m-%dT%H:%M:%S.%6fZ")
                        .to_string()
                };
                json!({
                    "id": format!("aed-{}", hash::md5(&format!("{}-{}", channel.id, programme.start.timestamp().as_second()))),
                    "start": iso(&programme.start),
                    "stop": iso(&programme.stop),
                    "title": programme.title,
                    "desc": programme.desc.unwrap_or_else(|| programme.title.clone()),
                    "icon": programme.icon,
                    "category": programme.category,
                    "lang": "en",
                })
            })
            .collect();
        result.push((channel.id, profile.id, programmes));
    }
    Ok(result)
}

/// The proxy's view of whether the channel is playing, asked only with the proxy on.
async fn now_playing(context: &Context, channel_id: i64) -> bool {
    context.login.playlist.enable_proxy && proxy::is_channel_active(channel_id).await
}

/// `get_short_epg`.
pub async fn short_epg(context: &Context) -> laravel::Result<Reply> {
    let playlist = &context.login.playlist;
    if is_network_playlist(playlist) {
        return network_short_epg(context).await;
    }
    let Some(stream_id) = context.input.get("stream_id").filter(|value| php::truthy(value)) else {
        return Ok(Reply::error(
            400,
            "stream_id parameter is required for get_short_epg action",
        ));
    };
    let limit = context
        .input
        .get("limit")
        .filter(|value| !value.is_null())
        .map_or(4, php::int);
    let Some(stream_id) = bigint_input(stream_id) else {
        return Ok(server_error());
    };
    let Some(channel) = guide_channels(playlist, &[stream_id]).await?.into_iter().next() else {
        return Ok(Reply::error(404, "Channel not found"));
    };

    let listing = ListingContext {
        context,
        environment: Environment::new(context.root_url.clone(), context.settings.clone()),
        clock: Clock {
            now: context.now,
            timezone: &context.timezone,
        },
        disable_catchup: playlist.disable_catchup,
    };
    let now = listing.clock.now();
    let (Some(today), Some(tomorrow_end)) = (
        start_of_day(&now),
        add(&now, Span::new().days(1)).as_ref().and_then(end_of_day),
    ) else {
        return Ok(server_error());
    };

    let aed = aed_programmes(
        std::slice::from_ref(&channel),
        playlist,
        &today,
        &tomorrow_end,
        &listing,
    )
    .await?;
    if let Some((_, profile_id, programmes)) = aed.into_iter().next() {
        let epg_channel_id = match &channel.epg_channel {
            Some((_, id)) if !channel.epg_channel_id_null => id.clone(),
            _ => channel.id.to_string(),
        };
        let Some(listings) = short_listings(
            &listing,
            programmes,
            &channel,
            &format!("aed-{profile_id}"),
            &epg_channel_id,
            limit,
        )
        .await?
        else {
            return Ok(server_error());
        };
        return Ok(Reply::ok(json!({ "epg_listings": listings })));
    }

    let Some((epg_id, epg_channel_id)) = channel.epg_channel.clone() else {
        return Ok(Reply::ok(json!({ "epg_listings": [] })));
    };
    let Some(uuid) = cached_epg(epg_id).await? else {
        return Ok(Reply::ok(json!({ "epg_listings": [] })));
    };
    let cache = ProgrammeCache::open(&storage::local_disk(), &uuid);
    let wanted = [epg_channel_id.clone()];
    let mut programmes = take(&mut cache.programmes(&ymd(&now), &wanted), &epg_channel_id);
    let Some(tomorrow) = add(&now, Span::new().days(1)) else {
        return Ok(server_error());
    };
    programmes.extend(take(&mut cache.programmes(&ymd(&tomorrow), &wanted), &epg_channel_id));

    // A positive shift moves programmes from earlier dates into today, so read those too
    if channel.tvg_shift > 0 {
        let (Some(from), Some(to)) = (
            add(&now, Span::new().hours(-channel.tvg_shift)),
            add(&now, Span::new().days(-1)),
        ) else {
            return Ok(server_error());
        };
        let mut earlier = take(
            &mut cache.programmes_range(from.date(), to.date(), &wanted),
            &epg_channel_id,
        );
        earlier.extend(programmes);
        programmes = earlier;
    }
    let Some(programmes) = shift_programmes(programmes, channel.tvg_shift, &listing.clock) else {
        return Ok(server_error());
    };
    let Some(listings) = short_listings(
        &listing,
        programmes,
        &channel,
        &epg_id.to_string(),
        &epg_channel_id,
        limit,
    )
    .await?
    else {
        return Ok(server_error());
    };
    Ok(Reply::ok(json!({ "epg_listings": listings })))
}

/// `shortEpgListings()`: the programme on now and the ones after it, at most `limit`.
/// `None` where a time doesn't parse.
async fn short_listings(
    listing: &ListingContext<'_>,
    programmes: Vec<Value>,
    channel: &GuideChannel,
    epg_id: &str,
    epg_channel_id: &str,
    limit: i64,
) -> laravel::Result<Option<Vec<Value>>> {
    let is_now_playing = now_playing(listing.context, channel.id).await;
    let now = listing.clock.now();
    let mut listings = Vec::new();
    let mut supports_catchup = None;
    for programme in &programmes {
        if listings.len() as i64 >= limit {
            break;
        }
        let (Some(start), Some(end)) = (
            listing.clock.parse(programme.get("start")),
            listing.clock.parse(programme.get("stop")),
        ) else {
            return Ok(None);
        };
        if end <= now {
            continue;
        }
        let is_current = start <= now && end > now;
        let archived = archive(listing, channel, &end, &now, &mut supports_catchup).await?;
        let mut item = Map::new();
        item.insert("id".into(), json!(programme_id(programme, listings.len())));
        item.insert("epg_id".into(), json!(epg_id));
        item.insert("title".into(), value_or(programme, "title", ""));
        item.insert("subtitle".into(), value_or(programme, "subtitle", ""));
        item.insert("lang".into(), value_or(programme, "lang", "en"));
        item.insert("start".into(), json!(wall(&start)));
        item.insert("end".into(), json!(wall(&end)));
        item.insert("description".into(), value_or(programme, "desc", ""));
        item.insert("channel_id".into(), json!(epg_channel_id));
        item.insert(
            "start_timestamp".into(),
            json!(start.timestamp().as_second().to_string()),
        );
        item.insert("stop_timestamp".into(), json!(end.timestamp().as_second().to_string()));
        item.insert("now_playing".into(), json!(i32::from(is_current && is_now_playing)));
        item.insert("has_archive".into(), json!(archived));
        listing.artwork(programme, &mut item);
        listings.push(Value::Object(item));
    }
    Ok(Some(listings))
}

/// `has_archive`: catchup on, the channel supports it, and the programme has ended.
async fn archive(
    listing: &ListingContext<'_>,
    channel: &GuideChannel,
    end: &ZonedDateTime,
    now: &ZonedDateTime,
    supports_catchup: &mut Option<bool>,
) -> laravel::Result<i32> {
    if listing.disable_catchup {
        return Ok(0);
    }
    let supports = match supports_catchup {
        Some(supports) => *supports,
        None => *supports_catchup.insert(channel.supports_catchup().await?),
    };
    Ok(i32::from(supports && end < now))
}

/// `get_simple_data_table`.
pub async fn simple_data_table(context: &Context) -> laravel::Result<Reply> {
    let playlist = &context.login.playlist;
    if is_network_playlist(playlist) {
        return network_simple_data_table(context).await;
    }
    let Some(stream_id) = context.input.get("stream_id").filter(|value| php::truthy(value)) else {
        return Ok(Reply::error(
            400,
            "stream_id parameter is required for get_simple_data_table action",
        ));
    };
    let Some(stream_id) = bigint_input(stream_id) else {
        return Ok(server_error());
    };
    let Some(channel) = guide_channels(playlist, &[stream_id]).await?.into_iter().next() else {
        return Ok(Reply::error(404, "Channel not found"));
    };
    let Some((epg_id, epg_channel_id)) = channel.epg_channel.clone() else {
        return Ok(Reply::ok(json!({ "epg_listings": [] })));
    };
    let Some(uuid) = cached_epg(epg_id).await? else {
        return Ok(Reply::ok(json!({ "epg_listings": [] })));
    };

    let listing = ListingContext {
        context,
        environment: Environment::new(context.root_url.clone(), context.settings.clone()),
        clock: Clock {
            now: context.now,
            timezone: &context.timezone,
        },
        disable_catchup: playlist.disable_catchup,
    };
    let now = listing.clock.now();

    // Eight days, from four days ago
    let cache = ProgrammeCache::open(&storage::local_disk(), &uuid);
    let wanted = [epg_channel_id.clone()];
    let mut programmes = Vec::new();
    for offset in 0..8 {
        let Some(day) = add(&now, Span::new().days(offset - 4)) else {
            return Ok(server_error());
        };
        programmes.extend(take(&mut cache.programmes(&ymd(&day), &wanted), &epg_channel_id));
    }
    let Some(programmes) = shift_programmes(programmes, channel.tvg_shift, &listing.clock) else {
        return Ok(server_error());
    };

    let mut listings = Vec::new();
    if !programmes.is_empty() {
        let is_now_playing = now_playing(context, channel.id).await;
        let mut supports_catchup = None;
        for (index, programme) in programmes.iter().enumerate() {
            let (Some(start), Some(end)) = (
                listing.clock.parse(programme.get("start")),
                listing.clock.parse(programme.get("stop")),
            ) else {
                return Ok(server_error());
            };
            let is_current = start <= now && end > now;
            let archived = archive(&listing, &channel, &end, &now, &mut supports_catchup).await?;
            let mut item = Map::new();
            item.insert("id".into(), json!(programme_id(programme, index)));
            item.insert("epg_id".into(), json!(epg_id.to_string()));
            item.insert("title".into(), json!(base64(&text_or(programme, "title", ""))));
            item.insert("description".into(), json!(base64(&text_or(programme, "desc", ""))));
            item.insert("lang".into(), value_or(programme, "lang", "en"));
            item.insert("start".into(), json!(wall(&start)));
            item.insert("end".into(), json!(wall(&end)));
            let channel_id = if channel.epg_channel_id_null {
                Value::Null
            } else {
                json!(epg_channel_id)
            };
            item.insert("channel_id".into(), channel_id);
            item.insert(
                "start_timestamp".into(),
                json!(start.timestamp().as_second().to_string()),
            );
            item.insert("stop_timestamp".into(), json!(end.timestamp().as_second().to_string()));
            item.insert("now_playing".into(), json!(i32::from(is_current && is_now_playing)));
            item.insert("has_archive".into(), json!(archived));
            listing.artwork(programme, &mut item);
            listings.push(Value::Object(item));
        }
    }
    Ok(Reply::ok(json!({ "epg_listings": listings })))
}

/// `get_epg_batch`.
pub async fn batch(context: &Context) -> laravel::Result<Reply> {
    let playlist = &context.login.playlist;
    if is_network_playlist(playlist) {
        return Ok(Reply::error(400, "Batch EPG not supported for network playlists"));
    }
    let Some(stream_ids) = context.input.get("stream_ids").filter(|value| php::truthy(value)) else {
        return Ok(Reply::error(400, "stream_ids parameter is required"));
    };
    let Value::String(stream_ids) = stream_ids else {
        return Ok(server_error());
    };
    let stream_ids: Vec<i64> = stream_ids.split(',').take(100).map(numbers::int).collect();

    let listing = ListingContext {
        context,
        environment: Environment::new(context.root_url.clone(), context.settings.clone()),
        clock: Clock {
            now: context.now,
            timezone: &context.timezone,
        },
        disable_catchup: playlist.disable_catchup,
    };
    let now = listing.clock.now();
    let date_input = context.input.get("date").cloned().unwrap_or_else(|| json!(ymd(&now)));
    let Value::String(date) = &date_input else {
        return Ok(server_error());
    };
    let include_details = context.input.boolean("details");

    let channels = guide_channels(playlist, &stream_ids).await?;

    let Some(date_at) = listing.clock.parse(Some(&date_input)) else {
        return Ok(server_error());
    };
    let Some(day_start) = start_of_day(&date_at) else {
        return Ok(server_error());
    };
    let Some(next_day) = add(&day_start, Span::new().days(1)) else {
        return Ok(server_error());
    };
    let next_date = ymd(&next_day);
    let Some(window_end) = end_of_day(&next_day) else {
        return Ok(server_error());
    };
    let aed = aed_programmes(&channels, playlist, &day_start, &window_end, &listing).await?;

    // Channels by EPG, each EPG's cache read once
    struct EpgGroup {
        uuid: String,
        epg_id: i64,
        /// Channel id and its EPG channel id, in channel order.
        channel_map: Vec<(i64, String)>,
    }
    let mut groups: Vec<EpgGroup> = Vec::new();
    for channel in &channels {
        let Some((epg_id, epg_channel_id)) = &channel.epg_channel else {
            continue;
        };
        // A mapping with no XMLTV id has nothing to read (the channel gets no listings)
        if channel.epg_channel_id_null || aed.iter().any(|(id, _, _)| *id == channel.id) {
            continue;
        }
        let index = match groups.iter().position(|group| group.epg_id == *epg_id) {
            Some(index) => index,
            None => {
                let Some(uuid) = cached_epg(*epg_id).await? else {
                    continue;
                };
                groups.push(EpgGroup {
                    uuid,
                    epg_id: *epg_id,
                    channel_map: Vec::new(),
                });
                groups.len() - 1
            }
        };
        let map = &mut groups[index].channel_map;
        match map.iter_mut().find(|(id, _)| *id == channel.id) {
            Some(entry) => entry.1 = epg_channel_id.clone(),
            None => map.push((channel.id, epg_channel_id.clone())),
        }
    }

    let channel_by_id = |id: i64| channels.iter().find(|channel| channel.id == id);
    let mut result = Map::new();

    for (stream_id, profile_id, programmes) in aed {
        let Some(channel) = channel_by_id(stream_id) else {
            continue;
        };
        let epg_channel_id = match &channel.epg_channel {
            Some((_, id)) if !channel.epg_channel_id_null => id.clone(),
            _ => stream_id.to_string(),
        };
        let Some(listings) = batch_listings(
            &listing,
            programmes,
            channel,
            &day_start,
            &window_end,
            &format!("aed-{profile_id}"),
            &epg_channel_id,
            include_details,
        )
        .await?
        else {
            return Ok(server_error());
        };
        result.insert(stream_id.to_string(), json!({ "epg_listings": listings }));
    }

    for group in &groups {
        let cache = ProgrammeCache::open(&storage::local_disk(), &group.uuid);
        let epg_channel_ids: Vec<String> = group.channel_map.iter().map(|(_, id)| id.clone()).collect();
        let mut programmes = cache.programmes(date, &epg_channel_ids);
        for (channel_id, next) in cache.programmes(&next_date, &epg_channel_ids) {
            match programmes.iter_mut().find(|(id, _)| *id == channel_id) {
                Some((_, existing)) => existing.extend(next),
                None => programmes.push((channel_id, next)),
            }
        }

        // A positive shift moves programmes from earlier dates into the day, so read those
        // for the positively shifted channels
        let mut positive_shifts: Vec<(String, i64)> = Vec::new();
        for (stream_id, epg_channel_id) in &group.channel_map {
            let shift = channel_by_id(*stream_id).map_or(0, |channel| channel.tvg_shift);
            if shift > 0 {
                match positive_shifts.iter_mut().find(|(id, _)| id == epg_channel_id) {
                    Some(entry) => entry.1 = entry.1.max(shift),
                    None => positive_shifts.push((epg_channel_id.clone(), shift)),
                }
            }
        }
        let mut earlier = ByChannel::new();
        if let Some(max_shift) = positive_shifts.iter().map(|(_, shift)| *shift).max() {
            let (Some(from), Some(to)) = (
                add(&date_at, Span::new().hours(-max_shift)),
                add(&date_at, Span::new().days(-1)),
            ) else {
                return Ok(server_error());
            };
            let ids: Vec<String> = positive_shifts.iter().map(|(id, _)| id.clone()).collect();
            earlier = cache.programmes_range(from.date(), to.date(), &ids);
        }

        for (stream_id, epg_channel_id) in &group.channel_map {
            let Some(channel) = channel_by_id(*stream_id) else {
                continue;
            };
            let own = programmes
                .iter()
                .find(|(id, _)| id == epg_channel_id)
                .map(|(_, programmes)| programmes.clone())
                .unwrap_or_default();
            let Some(mut channel_programmes) = shift_programmes(own, channel.tvg_shift, &listing.clock) else {
                return Ok(server_error());
            };

            // Only the earlier programmes that now reach into the day
            let earlier_own = earlier
                .iter()
                .find(|(id, _)| id == epg_channel_id)
                .map(|(_, programmes)| programmes.clone())
                .unwrap_or_default();
            if channel.tvg_shift > 0 && !earlier_own.is_empty() {
                let Some(shifted) = shift_programmes(earlier_own, channel.tvg_shift, &listing.clock) else {
                    return Ok(server_error());
                };
                let mut shifted_in = Vec::new();
                for programme in shifted {
                    let Some(stop) = programme.get("stop").filter(|stop| php::truthy(stop)) else {
                        continue;
                    };
                    let Some(stop) = listing.clock.parse(Some(stop)) else {
                        return Ok(server_error());
                    };
                    if stop > day_start {
                        shifted_in.push(programme);
                    }
                }
                shifted_in.extend(channel_programmes);
                channel_programmes = shifted_in;
            }

            let Some(listings) = batch_listings(
                &listing,
                channel_programmes,
                channel,
                &day_start,
                &window_end,
                &group.epg_id.to_string(),
                epg_channel_id,
                include_details,
            )
            .await?
            else {
                return Ok(server_error());
            };
            result.insert(stream_id.to_string(), json!({ "epg_listings": listings }));
        }
    }

    // Channels without EPG data still get an entry
    for stream_id in &stream_ids {
        result
            .entry(stream_id.to_string())
            .or_insert_with(|| json!({ "epg_listings": [] }));
    }
    Ok(Reply::ok(super::info::php_list(result)))
}

/// The programmes by start with the gaps of more than a minute before, between and after
/// them filled with dummy slots (in the app timezone); none where a time doesn't parse.
fn fill_gaps(
    listing: &ListingContext<'_>,
    mut programmes: Vec<Value>,
    channel: &GuideChannel,
    day_start: &ZonedDateTime,
    window_end: &ZonedDateTime,
) -> Option<Vec<Value>> {
    let mut filled = Vec::new();
    if programmes.is_empty() {
        dummy_slots(&mut filled, channel, day_start, window_end)?;
        return Some(filled);
    }
    programmes.sort_by_key(crate::epg::store::start_text);
    let timezone = listing.clock.timezone;
    let longer_than_a_minute = |from: &ZonedDateTime, to: &ZonedDateTime| {
        to.timestamp().as_nanosecond() - from.timestamp().as_nanosecond() > 60_000_000_000
    };
    let mut last_end = day_start.clone();
    for programme in programmes {
        let start = listing
            .clock
            .parse(programme.get("start"))?
            .with_time_zone(timezone.clone());
        let stop = listing
            .clock
            .parse(programme.get("stop"))?
            .with_time_zone(timezone.clone());
        if start > last_end && longer_than_a_minute(&last_end, &start) {
            dummy_slots(&mut filled, channel, &last_end, &start)?;
        }
        filled.push(programme);
        if stop > last_end {
            last_end = stop;
        }
    }
    if *window_end > last_end && longer_than_a_minute(&last_end, window_end) {
        dummy_slots(&mut filled, channel, &last_end, window_end)?;
    }
    Some(filled)
}

/// Hour-long "No information available" slots from `from` up to `to`.
fn dummy_slots(out: &mut Vec<Value>, channel: &GuideChannel, from: &ZonedDateTime, to: &ZonedDateTime) -> Option<()> {
    let title = channel.name.clone().unwrap_or_else(|| "Unknown Channel".into());
    let mut current = from.clone();
    while current < *to {
        let next = add(&current, Span::new().hours(1))?;
        let chunk_end = if next > *to { to.clone() } else { next };
        out.push(json!({
            "id": format!("dummy-{}", hash::md5(&format!("{}{}", channel.id, current.timestamp().as_second()))),
            "title": title,
            "desc": "No information available",
            "start": wall(&current),
            "stop": wall(&chunk_end),
            "lang": "en",
        }));
        current = chunk_end;
    }
    Some(())
}

/// `epgBatchListings()`: the programmes by start, with hour-long "No information available"
/// slots filling the two days wherever nothing airs for more than a minute.
#[allow(clippy::too_many_arguments)]
async fn batch_listings(
    listing: &ListingContext<'_>,
    programmes: Vec<Value>,
    channel: &GuideChannel,
    day_start: &ZonedDateTime,
    window_end: &ZonedDateTime,
    epg_id: &str,
    epg_channel_id: &str,
    include_details: bool,
) -> laravel::Result<Option<Vec<Value>>> {
    let Some(programmes) = fill_gaps(listing, programmes, channel, day_start, window_end) else {
        return Ok(None);
    };

    let is_now_playing = now_playing(listing.context, channel.id).await;
    let now = listing.clock.now();
    let mut supports_catchup = None;
    let mut listings = Vec::new();
    for (index, programme) in programmes.iter().enumerate() {
        let (Some(start), Some(end)) = (
            listing.clock.parse(programme.get("start")),
            listing.clock.parse(programme.get("stop")),
        ) else {
            return Ok(None);
        };
        let is_current = start <= now && end > now;
        let archived = archive(listing, channel, &end, &now, &mut supports_catchup).await?;
        let mut item = Map::new();
        item.insert("id".into(), json!(programme_id(programme, index)));
        item.insert("epg_id".into(), json!(epg_id));
        item.insert("title".into(), json!(base64(&text_or(programme, "title", ""))));
        item.insert("subtitle".into(), json!(base64(&text_or(programme, "subtitle", ""))));
        item.insert("description".into(), json!(base64(&text_or(programme, "desc", ""))));
        item.insert("lang".into(), value_or(programme, "lang", "en"));
        item.insert("start".into(), json!(wall(&start)));
        item.insert("end".into(), json!(wall(&end)));
        item.insert("channel_id".into(), json!(epg_channel_id));
        item.insert(
            "start_timestamp".into(),
            json!(start.timestamp().as_second().to_string()),
        );
        item.insert("stop_timestamp".into(), json!(end.timestamp().as_second().to_string()));
        item.insert("now_playing".into(), json!(i32::from(is_current && is_now_playing)));
        item.insert("has_archive".into(), json!(archived));
        if include_details {
            listing.details(programme, &mut item);
        }
        listings.push(Value::Object(item));
    }
    Ok(Some(listings))
}

fn is_network_playlist(playlist: &Playlist) -> bool {
    playlist.kind == crate::playlist::output::Kind::Standard && playlist.is_network_playlist
}

/// `$playlist->networks()->where('enabled', true)->where('id', $streamId)->first()`.
async fn network(playlist_id: i64, stream_id: i64) -> laravel::Result<Option<i64>> {
    let mut sql = Sql::default();
    sql.push("select * from \"networks\" where \"networks\".\"network_playlist_id\" = ")
        .int(playlist_id)
        .push(" and \"networks\".\"network_playlist_id\" is not null and \"enabled\" = ")
        .bool(true)
        .push(" and \"id\" = ")
        .int(stream_id)
        .push(" limit 1");
    let rows = sql.fetch_all().await?;
    rows.first()
        .map(|row| row.try_get("id"))
        .transpose()
        .map_err(Into::into)
}

/// The network a stream id names, or the reply that ends the action.
async fn requested_network(context: &Context, action: &str) -> laravel::Result<Result<i64, Reply>> {
    let Some(stream_id) = context.input.get("stream_id").filter(|value| php::truthy(value)) else {
        return Ok(Err(Reply::error(
            400,
            &format!("stream_id parameter is required for {action} action"),
        )));
    };
    let Some(stream_id) = bigint_input(stream_id) else {
        return Ok(Err(server_error()));
    };
    Ok(match network(context.login.playlist.id, stream_id).await? {
        Some(id) => Ok(id),
        None => Err(Reply::error(404, "Network not found")),
    })
}

/// `getNetworkShortEpg()`: the network's programmes from now on, at most `limit`.
async fn network_short_epg(context: &Context) -> laravel::Result<Reply> {
    let network_id = match requested_network(context, "get_short_epg").await? {
        Ok(id) => id,
        Err(reply) => return Ok(reply),
    };
    let limit = context
        .input
        .get("limit")
        .filter(|value| !value.is_null())
        .map_or(4, php::int);
    let now = wall_clock_now(context);
    let mut query = NetworkProgramme::query()
        .filter(NetworkProgramme::network_id.eq(network_id) & NetworkProgramme::end_time.gt(now))
        .order_by(NetworkProgramme::start_time.asc());
    if limit >= 0 {
        query = query.limit(limit as u64);
    }
    let programmes = query.get().await?;
    network_listings(context, network_id, programmes).await
}

/// `getNetworkSimpleDataTable()`: the network's programmes starting today.
async fn network_simple_data_table(context: &Context) -> laravel::Result<Reply> {
    let network_id = match requested_network(context, "get_simple_data_table").await? {
        Ok(id) => id,
        Err(reply) => return Ok(reply),
    };
    let today = wall_clock_now(context).date().to_datetime(civil::Time::midnight());
    let tomorrow = today
        .checked_add(Span::new().days(1))
        .map_err(|error| laravel::Error::msg(error.to_string()))?;
    let programmes = NetworkProgramme::query()
        .filter(
            NetworkProgramme::network_id.eq(network_id)
                & NetworkProgramme::start_time.ge(today)
                & NetworkProgramme::start_time.lt(tomorrow),
        )
        .order_by(NetworkProgramme::start_time.asc())
        .get()
        .await?;
    network_listings(context, network_id, programmes).await
}

/// `now()` as the wall-clock time a `timestamp without time zone` column compares with.
fn wall_clock_now(context: &Context) -> DateTime {
    let local = context.now.to_zoned_datetime(context.timezone.clone()).datetime();
    local.with().subsec_nanosecond(0).build().unwrap_or(local)
}

async fn network_listings(
    context: &Context,
    network_id: i64,
    programmes: Vec<NetworkProgramme>,
) -> laravel::Result<Reply> {
    let now = context.now.to_zoned_datetime(context.timezone.clone()).datetime();
    let mut listings = Vec::new();
    for programme in programmes {
        let is_current = programme.start_time <= now && programme.end_time > now;
        let description = match programme.description.clone().filter(|description| truthy(description)) {
            Some(description) => description,
            None => content_description(&programme).await?.unwrap_or_default(),
        };
        let timestamp = |at: DateTime| {
            at.to_zoned_datetime(context.timezone.clone())
                .map(|zoned| zoned.timestamp().as_second().to_string())
                .unwrap_or_default()
        };
        listings.push(json!({
            "id": programme.id.to_string(),
            "epg_id": network_id.to_string(),
            "title": base64(&programme.title),
            "lang": "en",
            "start": programme.start_time.strftime("%Y-%m-%d %H:%M:%S").to_string(),
            "end": programme.end_time.strftime("%Y-%m-%d %H:%M:%S").to_string(),
            "description": base64(&description),
            "channel_id": format!("network-{network_id}"),
            "start_timestamp": timestamp(programme.start_time),
            "stop_timestamp": timestamp(programme.end_time),
            "now_playing": i32::from(is_current),
            "has_archive": 0,
        }));
    }
    Ok(Reply::ok(json!({ "epg_listings": listings })))
}

/// `buildNetworkEpgListing()`'s fallback description: the scheduled item's plot.
async fn content_description(programme: &NetworkProgramme) -> laravel::Result<Option<String>> {
    let (table, has_movie_data) = match programme.contentable_type.as_str() {
        "App\\Models\\Episode" => ("episodes", false),
        "App\\Models\\Channel" => ("channels", true),
        _ => return Ok(None),
    };
    let mut sql = Sql::default();
    sql.push(&format!(
        "select info{} from \"{table}\" where id = ",
        if has_movie_data { ", movie_data" } else { "" }
    ))
    .int(programme.contentable_id);
    let rows = sql.fetch_all().await?;
    let Some(row) = rows.first() else {
        return Ok(None);
    };
    let info: Option<Value> = row.try_get("info")?;
    let movie_data: Option<Value> = if has_movie_data {
        row.try_get("movie_data")?
    } else {
        None
    };
    let field = |value: Option<&Value>, key: &str| {
        value
            .and_then(|value| value.get(key))
            .filter(|found| !found.is_null())
            .cloned()
    };
    let movie_info = movie_data.as_ref().and_then(|data| data.get("info"));
    Ok(field(info.as_ref(), "plot")
        .or_else(|| field(info.as_ref(), "description"))
        .or_else(|| field(movie_info, "plot"))
        .or_else(|| field(movie_info, "description"))
        .map(|description| php::to_string(&description)))
}
