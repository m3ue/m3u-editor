//! The Stream Monitor (`M3uProxyStreamMonitor`): the m3u-proxy's streams on the user's
//! playlists, and its network and DVR broadcasts, with their clients, media info, failover
//! state and the programme on now, plus Trigger Failover and Remove Stream.

use std::collections::{HashMap, HashSet};

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel::str::Uuid;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel_rust_wayfinder::{Page, typescript};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::epg::store::ProgrammeCache;
use crate::http::handlers::ui::resource::list::fresh_timestamp;
use crate::http::handlers::ui::resource::toast;
use crate::media::logos::Logos;
use crate::models::{Channel, Epg, EpgChannel, Episode, NetworkProgramme, User};
use crate::playlist::output::m3u::Environment;
use crate::proxy::client::{self, Listing};
use crate::proxy::stream_profile::StreamProfile;
use crate::support::json as php;
use crate::support::numbers::{self, format_bytes};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, carbon};
use crate::xtream::epg::carbon_parse;

pub(super) const PATH: &str = "/m3u-proxy-stream-monitor";

#[derive(Page)]
#[page("proxy/Monitor")]
pub struct Monitor {
    monitor: MonitorData,
    /// Settings > Privacy mode: the URLs stay hidden.
    privacy_mode: bool,
}

/// What the page polls for.
#[typescript]
#[derive(Serialize)]
pub struct MonitorData {
    streams: Vec<MonitorStream>,
    active_streams: i64,
    total_clients: i64,
    total_bandwidth_kbps: f64,
    avg_clients_per_stream: String,
    /// Why the proxy couldn't be asked.
    connection_error: Option<String>,
    /// The proxy's configured URL, for the connection error.
    proxy_url: String,
    /// ISO 8601.
    updated_at: String,
}

/// One stream (or broadcast) of `getActiveStreams()`.
#[typescript]
#[derive(Serialize, Default)]
pub struct MonitorStream {
    stream_id: String,
    source_url: String,
    current_url: String,
    format: String,
    /// "active" or "idle".
    status: String,
    client_count: i64,
    bandwidth_kbps: f64,
    bytes_transferred: String,
    uptime: String,
    started_at: Option<String>,
    process_running: bool,
    title: Option<String>,
    logo: Option<String>,
    /// The input's resolution, codecs, rates (`is_live` when ffmpeg reported them).
    media_info: Option<Value>,
    /// What ffmpeg is producing, while it transcodes.
    output_media_info: Option<Value>,
    clients: Vec<MonitorClient>,
    has_failover: bool,
    error_count: i64,
    segments_served: i64,
    transcoding: bool,
    transcoding_format: Option<String>,
    transcoding_backend: Option<String>,
    playlist_name: Option<String>,
    profiles_enabled: bool,
    provider_profile: Option<String>,
    alias_name: Option<String>,
    failover_urls: Vec<String>,
    failover_resolver_url: Option<String>,
    current_failover_index: i64,
    failover_attempts: i64,
    last_failover_time: Option<String>,
    using_failover: bool,
    /// The failover channel playing instead.
    failover_channel: Option<String>,
    epg: Option<NowNext>,
    broadcast: bool,
    is_dvr: bool,
}

#[typescript]
#[derive(Serialize)]
pub struct MonitorClient {
    ip: String,
    username: Option<String>,
    user_agent: Option<String>,
    connected_at: String,
    duration: String,
    bytes_received: String,
    is_active: bool,
}

/// The programme on now and the one after it.
#[typescript]
#[derive(Serialize)]
pub struct NowNext {
    title: String,
    description: Option<String>,
    /// "7:30 PM" in the app's timezone.
    start: String,
    stop: String,
    /// 0 to 1.
    progress: f64,
    next_title: Option<String>,
    next_start: Option<String>,
}

pub(in crate::http::handlers::ui) async fn authorize(user: &User) -> laravel::Result<()> {
    laravel::abort_if(!user.can_use_proxy(), 403)
}

pub async fn show(user: Authenticated<User>, request: Request) -> laravel::Result<laravel::inertia::Page> {
    authorize(&user).await?;
    let settings = GeneralSettings::load().await?;
    // The sessions a restarted proxy never reported closed, which the sidebar's badge counts
    crate::proxy::history::close_gone(&settings.timezone()).await?;
    Ok(Monitor {
        monitor: monitor_data(&user, &settings, &request).await?,
        privacy_mode: settings.bool("privacy_mode", false),
    }
    .render())
}

/// `refreshData()`.
async fn monitor_data(user: &User, settings: &GeneralSettings, request: &Request) -> laravel::Result<MonitorData> {
    let mut connection_error = None;
    let streams = match active_streams(user, settings, request).await? {
        Ok(streams) => streams,
        Err(error) => {
            connection_error = Some(error);
            Vec::new()
        }
    };
    let total_clients: i64 = streams.iter().map(|stream| stream.client_count).sum();
    let total_bandwidth: f64 = streams.iter().map(|stream| stream.bandwidth_kbps).sum();
    Ok(MonitorData {
        active_streams: streams.iter().filter(|stream| stream.status == "active").count() as i64,
        total_clients,
        total_bandwidth_kbps: numbers::round(total_bandwidth, 2),
        avg_clients_per_stream: if streams.is_empty() {
            "0.00".to_owned()
        } else {
            numbers::number_format(total_clients as f64 / streams.len() as f64, 2)
        },
        streams,
        connection_error,
        // `config('proxy.m3u_proxy_url')` is never set, so the panel always showed its own
        // `/m3u-proxy`: the URL the editor actually calls is more help
        proxy_url: client::api_base_url().unwrap_or_else(|| format!("{}/m3u-proxy", crate::http::root_url(request))),
        updated_at: app_time::instant().to_string(),
    })
}

/// The uuids of the user's playlists of every kind (`getAllPlaylistUuids()`).
async fn playlist_uuids(user_id: i64) -> laravel::Result<HashSet<String>> {
    let mut uuids = HashSet::new();
    for table in ["playlists", "custom_playlists", "merged_playlists", "playlist_aliases"] {
        let rows: Vec<Option<String>> = db::table(table)
            .filter(col("user_id").eq(user_id))
            .pluck("uuid")
            .await?;
        uuids.extend(rows.into_iter().flatten());
    }
    Ok(uuids)
}

fn items(body: &Value, key: &str) -> Vec<Value> {
    match body.get(key) {
        Some(Value::Array(items)) => items.clone(),
        Some(Value::Object(items)) => items.values().cloned().collect(),
        _ => Vec::new(),
    }
}

fn metadata<'a>(stream: &'a Value, key: &str) -> Option<&'a Value> {
    stream
        .get("metadata")
        .and_then(|metadata| metadata.get(key))
        .filter(|value| !value.is_null())
}

fn text(value: Option<&Value>) -> Option<String> {
    value.filter(|value| !value.is_null()).map(php::to_string)
}

fn number(value: Option<&Value>) -> i64 {
    value.filter(|value| !value.is_null()).map_or(0, php::int)
}

fn id_of(value: Option<&Value>) -> Option<i64> {
    value.filter(|value| php::truthy(value)).map(php::int)
}

/// `Carbon::parse($value, 'UTC')` of the proxy's timestamps.
fn utc(value: Option<&Value>, now: Timestamp) -> Option<Timestamp> {
    carbon_parse(
        &php::to_string(value.filter(|value| !value.is_null())?),
        now,
        &TimeZone::UTC,
    )
}

fn utc_clock(at: Timestamp) -> String {
    at.to_zoned_datetime(TimeZone::UTC)
        .strftime("%Y-%m-%d %H:%M:%S")
        .to_string()
}

fn kbps(bytes: i64, started: Option<Timestamp>, now: Timestamp) -> f64 {
    let seconds = started.map_or(0.0, |started| carbon::diff_in_seconds(started, now).floor());
    if seconds > 0.0 {
        numbers::round((bytes as f64 * 8.0) / seconds / 1000.0, 2)
    } else {
        0.0
    }
}

/// `array_filter()` of a media info's values: none null or empty.
fn filled(pairs: Vec<(&str, Option<&Value>)>) -> Map<String, Value> {
    pairs
        .into_iter()
        .filter_map(|(key, value)| {
            let value = value.filter(|value| !value.is_null() && value.as_str() != Some(""))?;
            Some((key.to_owned(), value.clone()))
        })
        .collect()
}

/// `getActiveStreams()`: the user's streams and broadcasts, or why the proxy couldn't be asked.
async fn active_streams(
    user: &User,
    settings: &GeneralSettings,
    request: &Request,
) -> laravel::Result<Result<Vec<MonitorStream>, String>> {
    let api_streams = client::listing("/streams", "streams").await;
    let api_clients = client::listing("/clients", "clients").await;
    let api_broadcasts = client::listing("/broadcast", "broadcasts").await;
    let streams_body = match api_streams {
        Listing::Body(body) => body,
        Listing::Failed(error) => return Ok(Err(error)),
    };
    let clients_body = match api_clients {
        Listing::Body(body) => body,
        Listing::Failed(error) => return Ok(Err(error)),
    };

    let now = app_time::instant();
    let timezone = settings.timezone();
    let owned = playlist_uuids(user.id).await?;
    let streams: Vec<Value> = items(&streams_body, "streams")
        .into_iter()
        .filter(|stream| {
            metadata(stream, "playlist_uuid")
                .and_then(Value::as_str)
                .is_some_and(|uuid| owned.contains(uuid))
        })
        .collect();

    let mut rows = Vec::new();
    if !streams.is_empty() {
        let mut clients_by_stream: HashMap<String, Vec<Value>> = HashMap::new();
        for client in items(&clients_body, "clients") {
            let key = text(client.get("stream_id")).unwrap_or_default();
            clients_by_stream.entry(key).or_default().push(client);
        }
        let lookups = Lookups::load(&streams, &timezone, now).await?;
        let environment = Environment::new(crate::http::root_url(request), settings.clone());
        let logos = Logos {
            environment: &environment,
        };
        for stream in &streams {
            rows.push(stream_row(stream, &clients_by_stream, &lookups, &logos, &timezone, now).await?);
        }
    }

    if let Listing::Body(body) = api_broadcasts {
        rows.extend(broadcast_rows(user, &items(&body, "broadcasts"), &timezone, now).await?);
    }
    Ok(Ok(rows))
}

/// What the streams' metadata names, loaded once for every stream.
struct Lookups {
    channels: HashMap<i64, Channel>,
    episodes: HashMap<i64, Episode>,
    /// A channel's programmes, by its EPG channel id.
    programmes: HashMap<i64, Vec<Value>>,
    profiles: HashMap<i64, StreamProfile>,
    /// Provider profiles: name and whether it's the primary.
    providers: HashMap<i64, (Option<String>, bool)>,
    aliases: HashMap<String, String>,
    /// Playlists: name and whether provider profiles are on.
    playlists: HashMap<String, (String, bool)>,
}

impl Lookups {
    async fn load(streams: &[Value], timezone: &TimeZone, now: Timestamp) -> laravel::Result<Self> {
        let ids_of = |kind: Option<&str>, key: &str| -> Vec<i64> {
            let mut ids: Vec<i64> = streams
                .iter()
                .filter(|stream| kind.is_none_or(|kind| metadata(stream, "type").and_then(Value::as_str) == Some(kind)))
                .filter_map(|stream| id_of(metadata(stream, key)))
                .collect();
            ids.sort_unstable();
            ids.dedup();
            ids
        };
        let uuids: Vec<String> = streams
            .iter()
            .filter_map(|stream| metadata(stream, "playlist_uuid").and_then(Value::as_str))
            .map(str::to_owned)
            .collect();

        let channels: HashMap<i64, Channel> = Channel::query()
            .filter(Channel::id.is_in(ids_of(Some("channel"), "id")) & Channel::is_aio_failover_clone.eq(false))
            .get()
            .await?
            .into_iter()
            .map(|channel| (channel.id, channel))
            .collect();
        let episodes = Episode::query()
            .filter(Episode::id.is_in(ids_of(Some("episode"), "id")) & Episode::is_aio_failover_clone.eq(false))
            .get()
            .await?
            .into_iter()
            .map(|episode| (episode.id, episode))
            .collect();
        let profiles = StreamProfile::query()
            .filter(StreamProfile::id.is_in(ids_of(None, "profile_id")))
            .get()
            .await?
            .into_iter()
            .map(|profile| (profile.id, profile))
            .collect();
        let providers = db::table("playlist_profiles")
            .select(["id", "name", "is_primary"])
            .filter(col("id").is_in(ids_of(None, "provider_profile_id")))
            .get::<(i64, Option<String>, Option<bool>)>()
            .await?
            .into_iter()
            .map(|(id, name, primary)| (id, (name, primary.unwrap_or(false))))
            .collect();
        let aliases = db::table("playlist_aliases")
            .select(["uuid", "name"])
            .filter(col("uuid").is_in(uuids.clone()))
            .get::<(String, Option<String>)>()
            .await?
            .into_iter()
            .map(|(uuid, name)| (uuid, name.unwrap_or_default()))
            .collect();
        let playlists = db::table("playlists")
            .select(["uuid", "name", "profiles_enabled"])
            .filter(col("uuid").is_in(uuids))
            .get::<(String, Option<String>, Option<bool>)>()
            .await?
            .into_iter()
            .map(|(uuid, name, enabled)| (uuid, (name.unwrap_or_default(), enabled.unwrap_or(false))))
            .collect();

        let programmes = programmes(&channels, timezone, now).await?;
        Ok(Self {
            channels,
            episodes,
            programmes,
            profiles,
            providers,
            aliases,
            playlists,
        })
    }
}

/// `prefetchEpgProgrammes()`: yesterday's to tomorrow's programmes of each channel's EPG
/// channel, so the programme on now is there across midnight.
async fn programmes(
    channels: &HashMap<i64, Channel>,
    timezone: &TimeZone,
    now: Timestamp,
) -> laravel::Result<HashMap<i64, Vec<Value>>> {
    let ids: Vec<i64> = channels.values().filter_map(|channel| channel.epg_channel_id).collect();
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let epg_channels = EpgChannel::query().filter(EpgChannel::id.is_in(ids)).get().await?;
    let epg_ids: Vec<i64> = epg_channels.iter().map(|channel| channel.epg_id).collect();
    let epgs: HashMap<i64, String> = Epg::query()
        .filter(Epg::id.is_in(epg_ids))
        .get()
        .await?
        .into_iter()
        .map(|epg| (epg.id, epg.uuid.to_string()))
        .collect();

    // Every EPG's channels read together
    let mut wanted: HashMap<String, Vec<String>> = HashMap::new();
    for channel in &epg_channels {
        if let (Some(uuid), Some(xmltv)) = (epgs.get(&channel.epg_id), channel.channel_id.as_ref())
            && !xmltv.is_empty()
        {
            wanted.entry(uuid.clone()).or_default().push(xmltv.clone());
        }
    }
    let today = now.to_zoned_datetime(timezone.clone()).date();
    let (Ok(yesterday), Ok(tomorrow)) = (today.yesterday(), today.tomorrow()) else {
        return Ok(HashMap::new());
    };
    let disk = crate::support::storage::local_disk();
    let mut by_uuid: HashMap<String, Vec<(String, Vec<Value>)>> = HashMap::new();
    for (uuid, mut ids) in wanted {
        ids.sort();
        ids.dedup();
        let cache = ProgrammeCache::open(&disk, &uuid);
        by_uuid.insert(uuid, cache.programmes_range(yesterday, tomorrow, &ids));
    }

    let mut programmes = HashMap::new();
    for channel in &epg_channels {
        let (Some(uuid), Some(xmltv)) = (epgs.get(&channel.epg_id), channel.channel_id.as_ref()) else {
            continue;
        };
        if let Some((_, found)) = by_uuid
            .get(uuid)
            .and_then(|channels| channels.iter().find(|(id, _)| id == xmltv))
        {
            programmes.insert(channel.id, found.clone());
        }
    }
    Ok(programmes)
}

/// "7:30 PM" (`g:i A`) in the app's timezone.
fn clock(at: Timestamp, timezone: &TimeZone) -> String {
    at.to_zoned_datetime(timezone.clone()).strftime("%-I:%M %p").to_string()
}

fn progress(start: Timestamp, stop: Timestamp, now: Timestamp) -> f64 {
    let duration = carbon::diff_in_seconds(start, stop).floor();
    let elapsed = carbon::diff_in_seconds(start, now).floor();
    if duration > 0.0 {
        numbers::round((elapsed / duration).clamp(0.0, 1.0), 4)
    } else {
        0.0
    }
}

/// `resolveCurrentNextFromProgrammes()`.
fn now_next(programmes: &[Value], timezone: &TimeZone, now: Timestamp) -> Option<NowNext> {
    let parse = |value: Option<&Value>| carbon_parse(&php::to_string(value?), now, timezone);
    let index = programmes.iter().position(|programme| {
        match (parse(programme.get("start")), parse(programme.get("stop"))) {
            (Some(start), Some(stop)) => start <= now && stop > now,
            _ => false,
        }
    })?;
    let current = &programmes[index];
    let (start, stop) = (parse(current.get("start"))?, parse(current.get("stop"))?);
    let next = programmes.get(index + 1);
    Some(NowNext {
        title: text(current.get("title")).unwrap_or_else(|| "N/A".to_owned()),
        description: text(current.get("desc")),
        start: clock(start, timezone),
        stop: clock(stop, timezone),
        progress: progress(start, stop, now),
        next_title: next.map(|next| text(next.get("title")).unwrap_or_else(|| "N/A".to_owned())),
        next_start: next
            .and_then(|next| parse(next.get("start")))
            .map(|at| clock(at, timezone)),
    })
}

fn channel_title(channel: &Channel) -> Option<String> {
    // An M3U entry without `tvg-name` saves an empty name (#1909)
    first_filled([&channel.name_custom, &channel.name, &channel.title])
}

/// The first value that isn't blank.
fn first_filled<const N: usize>(values: [&Option<String>; N]) -> Option<String> {
    values
        .into_iter()
        .flatten()
        .map(|value| value.trim())
        .find(|value| !value.is_empty())
        .map(str::to_owned)
}

/// `PlaylistUrlService::getChannelUrl()` without a playlist: a custom channel without a URL
/// plays its first failover.
async fn channel_url(channel: &Channel) -> laravel::Result<String> {
    let url = |channel: &Channel| channel.url_custom.clone().or_else(|| channel.url.clone());
    if channel.is_custom.unwrap_or(false)
        && channel.url.as_deref().is_none_or(str::is_empty)
        && let Some(first) = failovers(channel.id).await?.into_iter().next()
    {
        return Ok(url(&first).unwrap_or_default());
    }
    Ok(url(channel).unwrap_or_default())
}

/// `$channel->failoverChannels`, in their order.
async fn failovers(channel_id: i64) -> laravel::Result<Vec<Channel>> {
    let ids: Vec<i64> = db::table("channel_failovers")
        .filter(col("channel_id").eq(channel_id))
        .order_by(col("sort").asc())
        .pluck("channel_failover_id")
        .await?;
    let mut found: HashMap<i64, Channel> = Channel::query()
        .filter(Channel::id.is_in(ids.clone()))
        .get()
        .await?
        .into_iter()
        .map(|channel| (channel.id, channel))
        .collect();
    Ok(ids.iter().filter_map(|id| found.remove(id)).collect())
}

/// The failover channel the proxy has moved to: by its URL (the dynamic resolver's picks
/// needn't match their slot), else by the failover index.
async fn failover_channel(channel: &Channel, stream: &Value) -> laravel::Result<Option<String>> {
    let current_url = text(stream.get("current_url")).unwrap_or_default();
    let original_url = text(stream.get("original_url")).unwrap_or_default();
    let index = number(stream.get("current_failover_index"));
    let active = index > 0 || number(stream.get("failover_attempts")) > 0;
    if !active || current_url.is_empty() || current_url == original_url {
        return Ok(None);
    }
    let candidates = failovers(channel.id).await?;
    for candidate in &candidates {
        let url = channel_url(candidate).await?;
        if !url.is_empty() && url == current_url {
            return Ok(channel_title(candidate));
        }
    }
    Ok((index > 0)
        .then(|| candidates.get(index as usize - 1))
        .flatten()
        .and_then(channel_title))
}

/// A channel's media info: the live ffmpeg numbers over its stored probe.
fn media_info(channel: &Channel, stream: &Value) -> Option<Value> {
    let mut merged = Map::new();
    if let Some(emby) = crate::xtream::streams::emby_stream_stats(channel.stream_stats.as_ref()) {
        for (key, from) in [
            ("resolution", "resolution"),
            ("video_codec", "video_codec"),
            ("video_profile", "video_profile"),
            ("source_fps", "source_fps"),
            ("video_bitrate_kbps", "ffmpeg_output_bitrate"),
            ("audio_codec", "audio_codec"),
            ("audio_channels", "audio_channels"),
            ("audio_bitrate_kbps", "audio_bitrate"),
            ("audio_language", "audio_language"),
        ] {
            merged.insert(key.to_owned(), emby.get(from).cloned().unwrap_or(Value::Null));
        }
    }
    let live_info = stream.get("media_info").filter(|info| php::truthy(info));
    let live = live_info.map_or_else(Map::new, |info| {
        filled(vec![
            ("resolution", info.get("resolution")),
            ("video_codec", info.get("video_codec")),
            ("source_fps", info.get("fps")),
            ("video_bitrate_kbps", info.get("bitrate_kbps")),
            ("audio_codec", info.get("audio_codec")),
            ("audio_channels", info.get("audio_channels")),
        ])
    });
    let is_live = !live.is_empty();
    merged.extend(live);
    if merged.is_empty() {
        return None;
    }
    if is_live {
        merged.insert("is_live".to_owned(), Value::Bool(true));
    }
    Some(Value::Object(merged))
}

fn output_media_info(stream: &Value) -> Option<Value> {
    let info = stream.get("output_media_info").filter(|info| php::truthy(info))?;
    let output = filled(vec![
        ("resolution", info.get("resolution")),
        ("video_codec", info.get("video_codec")),
        ("fps", info.get("fps")),
        ("bitrate_kbps", info.get("bitrate_kbps")),
        ("audio_codec", info.get("audio_codec")),
        ("audio_channels", info.get("audio_channels")),
        ("container", info.get("container")),
        ("speed", info.get("speed")),
    ]);
    (!output.is_empty()).then_some(Value::Object(output))
}

async fn stream_row(
    stream: &Value,
    clients_by_stream: &HashMap<String, Vec<Value>>,
    lookups: &Lookups,
    logos: &Logos<'_>,
    timezone: &TimeZone,
    now: Timestamp,
) -> laravel::Result<MonitorStream> {
    let stream_id = text(stream.get("stream_id")).unwrap_or_default();
    let mut row = MonitorStream {
        stream_id: stream_id.clone(),
        ..MonitorStream::default()
    };

    let model_id = id_of(metadata(stream, "id"));
    match (metadata(stream, "type").and_then(Value::as_str), model_id) {
        (Some("channel"), Some(id)) => {
            if let Some(channel) = lookups.channels.get(&id) {
                row.title = channel_title(channel);
                row.logo = Some(logos.channel_logo_url(channel).await?);
                row.epg = channel
                    .epg_channel_id
                    .and_then(|id| lookups.programmes.get(&id))
                    .and_then(|programmes| now_next(programmes, timezone, now));
                row.media_info = media_info(channel, stream);
                row.output_media_info = output_media_info(stream);
                row.failover_channel = failover_channel(channel, stream).await?;
            }
        }
        (Some("episode"), Some(id)) => {
            if let Some(episode) = lookups.episodes.get(&id) {
                row.title = episode.title.clone().filter(|title| !title.trim().is_empty());
                row.logo = Some(logos.episode_logo_url(episode).await?);
            }
        }
        _ => {}
    }
    if row.logo.as_deref() == Some("") {
        row.logo = None;
    }

    let started = utc(stream.get("created_at"), now);
    let bytes = number(stream.get("total_bytes_served"));
    row.uptime = started.map_or_else(String::new, |started| carbon::diff_for_humans(started, now));
    row.started_at = started.map(utc_clock);
    row.bytes_transferred = format_bytes(bytes);
    row.bandwidth_kbps = kbps(bytes, started, now);

    row.clients = clients_by_stream
        .get(&stream_id)
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .map(|client| {
            let connected = utc(client.get("created_at"), now);
            let last_access = utc(client.get("last_access"), now);
            MonitorClient {
                ip: text(client.get("ip_address")).unwrap_or_default(),
                username: text(client.get("username")),
                user_agent: text(client.get("user_agent")),
                connected_at: connected.map(utc_clock).unwrap_or_default(),
                duration: connected.map_or_else(String::new, |at| carbon::diff_for_humans(at, now)),
                bytes_received: format_bytes(number(client.get("bytes_served"))),
                is_active: client.get("is_connected").is_some_and(php::truthy)
                    || last_access.is_some_and(|at| carbon::diff_in_seconds(at, now) < 30.0),
            }
        })
        .collect();

    row.transcoding = metadata(stream, "transcoding").is_some_and(php::truthy);
    if row.transcoding
        && let Some(profile) = id_of(metadata(stream, "profile_id")).and_then(|id| lookups.profiles.get(&id))
    {
        row.transcoding_format = Some(match profile.format.as_deref() {
            Some("m3u8") => "HLS".to_owned(),
            format => format.unwrap_or_default().to_ascii_uppercase(),
        });
        row.transcoding_backend = match profile.backend.as_deref() {
            Some("streamlink") => Some("Streamlink".to_owned()),
            Some("ytdlp") => Some("yt-dlp".to_owned()),
            Some("ffmpeg") => Some("FFmpeg".to_owned()),
            _ => None,
        };
    }

    let playlist_uuid = metadata(stream, "playlist_uuid")
        .map(php::to_string)
        .unwrap_or_default();
    if let Some(alias) = lookups.aliases.get(&playlist_uuid) {
        row.alias_name = Some(alias.clone());
    } else if let Some((name, profiles_enabled)) = lookups.playlists.get(&playlist_uuid) {
        row.playlist_name = Some(name.clone());
        row.profiles_enabled = *profiles_enabled;
    }
    if let Some((id, (name, primary))) = id_of(metadata(stream, "provider_profile_id"))
        .and_then(|id| lookups.providers.get(&id).map(|profile| (id, profile)))
    {
        row.provider_profile = Some(if *primary {
            "Primary profile".to_owned()
        } else {
            name.clone().unwrap_or_else(|| format!("Profile #{id}"))
        });
    }

    let client_count = number(stream.get("client_count"));
    let playing = stream.get("is_active").is_some_and(php::truthy) && client_count > 0;
    row.source_url = text(stream.get("original_url")).unwrap_or_default();
    row.current_url = text(stream.get("current_url")).unwrap_or_default();
    row.format = text(stream.get("stream_type")).unwrap_or_default().to_ascii_uppercase();
    row.status = if playing { "active" } else { "idle" }.to_owned();
    row.client_count = client_count;
    row.process_running = playing;
    row.has_failover = stream.get("has_failover").is_some_and(php::truthy);
    row.error_count = number(stream.get("error_count"));
    row.segments_served = number(stream.get("total_segments_served"));
    row.failover_urls = items(stream, "failover_urls").iter().map(php::to_string).collect();
    row.failover_resolver_url = text(stream.get("failover_resolver_url"));
    row.current_failover_index = number(stream.get("current_failover_index"));
    row.failover_attempts = number(stream.get("failover_attempts"));
    row.last_failover_time = utc(stream.get("last_failover_time"), now).map(utc_clock);
    row.using_failover = row.current_failover_index > 0 || row.failover_attempts > 0;
    Ok(row)
}

/// The proxy's network and DVR broadcasts of the user's networks and recordings.
async fn broadcast_rows(
    user: &User,
    broadcasts: &[Value],
    timezone: &TimeZone,
    now: Timestamp,
) -> laravel::Result<Vec<MonitorStream>> {
    if broadcasts.is_empty() {
        return Ok(Vec::new());
    }
    let networks: HashMap<String, (i64, String)> = db::table("networks")
        .select(["uuid", "id", "name"])
        .filter(col("user_id").eq(user.id) & col("uuid").is_not_null())
        .get::<(Uuid, i64, Option<String>)>()
        .await?
        .into_iter()
        .map(|(uuid, id, name)| (uuid.to_string(), (id, name.unwrap_or_default())))
        .collect();
    let recordings: HashMap<String, Option<String>> = db::table("dvr_recordings")
        .select(["uuid", "title"])
        .filter(col("user_id").eq(user.id))
        .get::<(Uuid, Option<String>)>()
        .await?
        .into_iter()
        .map(|(uuid, title)| (uuid.to_string(), title))
        .collect();

    let mut rows = Vec::new();
    for broadcast in broadcasts {
        let network_id = text(broadcast.get("network_id")).unwrap_or_default();
        if !networks.contains_key(&network_id) && !recordings.contains_key(&network_id) {
            continue;
        }
        let is_dvr = metadata(broadcast, "type").and_then(Value::as_str) == Some("dvr");
        let started = utc(broadcast.get("started_at"), now);
        let running = broadcast.get("status").and_then(Value::as_str) == Some("running");
        let bytes = number(broadcast.get("bytes_written"));
        let mut row = MonitorStream {
            stream_id: format!("broadcast:{network_id}"),
            source_url: text(broadcast.get("stream_url")).unwrap_or_default(),
            current_url: text(broadcast.get("stream_url")).unwrap_or_default(),
            format: "HLS".to_owned(),
            status: if running { "active" } else { "idle" }.to_owned(),
            bandwidth_kbps: kbps(bytes, started, now),
            bytes_transferred: format_bytes(bytes),
            uptime: started.map_or_else(|| "N/A".to_owned(), |at| carbon::diff_for_humans(at, now)),
            started_at: started.map(utc_clock),
            process_running: running,
            segments_served: number(broadcast.get("current_segment_number")),
            broadcast: true,
            is_dvr,
            ..MonitorStream::default()
        };
        if is_dvr {
            let recording = text(metadata(broadcast, "recording_id")).unwrap_or_else(|| network_id.clone());
            row.title = Some(
                recordings
                    .get(&recording)
                    .cloned()
                    .flatten()
                    .or_else(|| text(metadata(broadcast, "title")))
                    .unwrap_or_else(|| "DVR Recording".to_owned()),
            );
        } else {
            match networks.get(&network_id) {
                Some((id, name)) => {
                    row.title = Some(name.clone());
                    row.epg = network_now_next(*id, timezone, now).await?;
                }
                None => row.title = Some(format!("Network {network_id}")),
            }
        }
        rows.push(row);
    }
    Ok(rows)
}

/// `resolveCurrentNextFromNetwork()`: the network's schedule now.
async fn network_now_next(network_id: i64, timezone: &TimeZone, now: Timestamp) -> laravel::Result<Option<NowNext>> {
    let column = app_time::column(now, timezone);
    let Some(current) = NetworkProgramme::query()
        .filter(
            NetworkProgramme::network_id.eq(network_id)
                & NetworkProgramme::start_time.le(column)
                & NetworkProgramme::end_time.gt(column),
        )
        .first()
        .await?
    else {
        return Ok(None);
    };
    let next = NetworkProgramme::query()
        .filter(NetworkProgramme::network_id.eq(network_id) & NetworkProgramme::start_time.gt(column))
        .order_by(NetworkProgramme::start_time.asc())
        .first()
        .await?;
    let instant = |at: laravel::time::civil::DateTime| {
        at.to_zoned_datetime(timezone.clone())
            .map_or(now, |zoned| zoned.timestamp())
    };
    let (start, stop) = (instant(current.start_time), instant(current.end_time));
    Ok(Some(NowNext {
        title: current.title,
        description: current.description,
        start: clock(start, timezone),
        stop: clock(stop, timezone),
        progress: progress(start, stop, now),
        next_title: next.as_ref().map(|next| next.title.clone()),
        next_start: next.map(|next| clock(instant(next.start_time), timezone)),
    }))
}

#[laravel::input]
#[validate(anyone)]
pub struct StreamAction {
    stream_id: String,
}

/// `authorizeStreamAction()`: a broadcast of the user's network, or a stream on one of the
/// user's playlists.
async fn owns(user: &User, stream_id: &str) -> laravel::Result<bool> {
    if let Some(uuid) = stream_id.strip_prefix("broadcast:") {
        let Ok(uuid) = uuid.parse::<Uuid>() else {
            return Ok(false);
        };
        return db::table("networks")
            .filter(col("uuid").eq(uuid) & col("user_id").eq(user.id))
            .exists()
            .await;
    }
    let Listing::Body(body) = client::listing("/streams", "streams").await else {
        return Ok(false);
    };
    let owned = playlist_uuids(user.id).await?;
    Ok(items(&body, "streams").iter().any(|stream| {
        text(stream.get("stream_id")).as_deref() == Some(stream_id)
            && metadata(stream, "playlist_uuid")
                .and_then(Value::as_str)
                .is_some_and(|uuid| owned.contains(uuid))
    }))
}

async fn authorized(user: &User, stream_id: &str) -> laravel::Result<bool> {
    authorize(user).await?;
    if stream_id.is_empty() || !owns(user, stream_id).await? {
        tracing::warn!(
            user_id = user.id,
            stream_id,
            "Unauthorized stream-monitor action blocked"
        );
        toast("error", "Not authorized to manage this stream.", None)?;
        return Ok(false);
    }
    Ok(true)
}

fn notify(success: bool, message: String) -> laravel::Result<()> {
    toast(if success { "success" } else { "error" }, &message, None)
}

/// Trigger Failover.
pub async fn failover(user: Authenticated<User>, Valid(input): Valid<StreamAction>) -> laravel::Result<Redirect> {
    if authorized(&user, &input.stream_id).await? {
        let id = &input.stream_id;
        let success = client::trigger_failover(id).await;
        notify(
            success,
            if success {
                format!("Failover triggered for stream {id}.")
            } else {
                format!("Failed to trigger failover for stream {id}.")
            },
        )?;
    }
    Ok(Redirect::back())
}

/// Remove Stream: the stream stopped, or a network's broadcast (`stopBroadcast()`, which
/// resets the network's broadcast state).
pub async fn stop(user: Authenticated<User>, Valid(input): Valid<StreamAction>) -> laravel::Result<Redirect> {
    if !authorized(&user, &input.stream_id).await? {
        return Ok(Redirect::back());
    }
    let id = &input.stream_id;
    if let Some(network) = id.strip_prefix("broadcast:") {
        let success = client::stop_dvr_broadcast(network).await;
        if success && let Ok(uuid) = network.parse::<Uuid>() {
            db::table("networks")
                .filter(col("uuid").eq(uuid))
                .update(
                    Values::new()
                        .set("broadcast_started_at", None::<laravel::time::civil::DateTime>)
                        .set("broadcast_pid", None::<i32>)
                        .set("broadcast_programme_id", None::<i64>)
                        .set("broadcast_initial_offset_seconds", None::<i32>)
                        .set("broadcast_requested", false)
                        // A fresh broadcast next time
                        .set("broadcast_segment_sequence", 0)
                        .set("broadcast_discontinuity_sequence", 0)
                        .set("broadcast_fail_count", 0)
                        .set("broadcast_last_exit_code", None::<i16>)
                        .set("broadcast_restart_locked", false)
                        .set("broadcast_transcode_session_id", None::<String>)
                        .set("updated_at", fresh_timestamp().await?),
                )
                .await?;
        }
        notify(
            success,
            if success {
                format!("Broadcast for network {network} stopped successfully.")
            } else {
                format!("Failed to stop broadcast for network {network}.")
            },
        )?;
        return Ok(Redirect::back());
    }
    let success = client::stop_stream(id).await;
    notify(
        success,
        if success {
            format!("Stream {id} stopped successfully.")
        } else {
            format!("Failed to stop stream {id}.")
        },
    )?;
    Ok(Redirect::back())
}

pub(super) fn routes(route: &mut Router) {
    route.get(PATH, show);
    route.post(&format!("{PATH}/failover"), failover);
    route.post(&format!("{PATH}/stop"), stop);
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{filled, first_filled, progress};

    #[test]
    fn drops_empty_media_info_values() {
        let info = json!({"resolution": "1920x1080", "video_codec": "", "fps": null});
        let kept = filled(vec![
            ("resolution", info.get("resolution")),
            ("video_codec", info.get("video_codec")),
            ("fps", info.get("fps")),
        ]);
        assert_eq!(kept.len(), 1);
    }

    #[test]
    fn titles_a_channel_by_its_first_name_that_isnt_blank() {
        let title = Some("Owner Indigo Studio".to_owned());
        assert_eq!(first_filled([&None, &Some(String::new()), &title]), title);
        let name = Some("Indigo".to_owned());
        assert_eq!(first_filled([&Some("  ".to_owned()), &name, &title]), name);
        assert_eq!(first_filled([&None, &None, &None]), None);
    }

    #[test]
    fn clamps_programme_progress() {
        let start = laravel::time::Timestamp::from_second(1_000).expect("start");
        let stop = laravel::time::Timestamp::from_second(2_000).expect("stop");
        let now = laravel::time::Timestamp::from_second(1_250).expect("now");
        assert_eq!(progress(start, stop, now), 0.25);
        assert_eq!(progress(start, stop, stop), 1.0);
    }
}
