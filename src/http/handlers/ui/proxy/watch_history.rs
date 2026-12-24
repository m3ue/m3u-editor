//! Watch History (`StreamWatchSessionResource`): every live channel, movie and episode the
//! user's playlists streamed through m3u-proxy, with who watched it, on what and for how long,
//! its filters and deletes, and a session's page (the panel's slide-over).

use std::collections::{BTreeMap, HashMap};

use laravel::auth::Authenticated;
use laravel::db::{self, col};
use laravel::model::model;
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel_rust_wayfinder::{Page, typescript};
use serde::Serialize;
use serde_json::{Value, json};

use crate::http::handlers::ui::resource::list::{Selected, since};
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Detail, Icon, Row, Table, TableFilter, Tone, toast,
};
use crate::models::User;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, numbers, php_date_format};
use laravel::lang;

/// The watch history's pages.
pub(super) fn routes(route: &mut Router) {
    route.get("/watch-history", index);
    route.delete("/watch-history", destroy_selected);
    route.get("/watch-history/{record}", show);
    route.delete("/watch-history/{record}", destroy);
}

/// A watch session, with what the page shows of it.
#[model(table = "stream_watch_sessions")]
struct Session {
    id: i64,
    user_id: i64,
    playlist_auth_id: Option<i64>,
    playlist_viewer_id: Option<i64>,
    playlist_type: Option<String>,
    playlist_id: Option<i64>,
    content_type: String,
    channel_id: Option<i64>,
    episode_id: Option<i64>,
    title: Option<String>,
    episode_title: Option<String>,
    season_number: Option<i16>,
    episode_number: Option<i16>,
    year: Option<i16>,
    tmdb_id: Option<i64>,
    imdb_id: Option<String>,
    thumbnail_url: Option<String>,
    programme_title: Option<String>,
    proxy_stream_id: String,
    proxy_client_id: String,
    username: Option<String>,
    ip_address: Option<String>,
    user_agent: Option<String>,
    is_transcoded: bool,
    is_timeshift: bool,
    media_info: Option<Value>,
    metadata: Option<Value>,
    started_at: Timestamp,
    last_seen_at: Option<Timestamp>,
    ended_at: Option<Timestamp>,
    duration_seconds: Option<i32>,
    bytes_served: Option<i64>,
    end_reason: Option<String>,
}

impl Session {
    fn is_open(&self) -> bool {
        self.ended_at.is_none()
    }

    /// `watchedSeconds()`: so far for an open session, in total once closed, and unknown when
    /// the proxy never reported the end.
    fn watched_seconds(&self, now: Timestamp) -> Option<i64> {
        if let Some(seconds) = self.duration_seconds {
            return Some(i64::from(seconds));
        }
        if self.ended_at.is_some() {
            return None;
        }
        Some((now.as_second() - self.started_at.as_second()).abs())
    }

    /// `clientName()`: a known player in the user agent, else its product token.
    fn client_name(&self) -> Option<String> {
        let agent = self.user_agent.as_deref().unwrap_or_default();
        if agent.is_empty() {
            return None;
        }
        let lower = agent.to_lowercase();
        let has = |needles: &[&str]| needles.iter().any(|needle| lower.contains(needle));
        let known: [(&[&str], &str); 16] = [
            (&["tivimate"], "TiviMate"),
            (&["smarters"], "IPTV Smarters"),
            (&["kodi"], "Kodi"),
            (&["vlc", "libvlc"], "VLC"),
            (&["exoplayer", "androidx.media3"], "ExoPlayer"),
            (&["mpv", "libmpv"], "mpv"),
            (
                &["applecoremedia", "avfoundation", "apple tv", "appletv", "tvos"],
                "Apple player",
            ),
            (&["plex"], "Plex"),
            (&["emby"], "Emby"),
            (&["jellyfin"], "Jellyfin"),
            (&["channels"], "Channels DVR"),
            (&["lavf", "ffmpeg"], "FFmpeg"),
            (&["edg/"], "Edge"),
            (&["chrome/"], "Chrome"),
            (&["firefox/"], "Firefox"),
            (&["safari/"], "Safari"),
        ];
        if let Some((_, name)) = known.iter().find(|(needles, _)| has(needles)) {
            return Some((*name).to_owned());
        }
        // Otherwise the product token: "SomePlayer/2.1 (Linux)" is "SomePlayer"
        let (token, _) = agent.split_once('/')?;
        let valid = token.len() <= 41
            && token.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
            && token
                .chars()
                .all(|c| c.is_alphanumeric() || c == '_' || c == '.' || c == '-' || c == ' ');
        valid.then(|| token.trim().to_owned()).filter(|token| !token.is_empty())
    }

    /// `details()`: "Live TV · On air: News at Six", "Movie · 1999 · tt0133093" or
    /// "Series · S02E03 · Title".
    fn details(&self) -> Option<String> {
        let parts: Vec<Option<String>> = match self.content_type.as_str() {
            "live" => vec![
                Some(lang::get!("Live TV")),
                self.programme_title
                    .as_ref()
                    .map(|title| lang::get!("On air: :title", title = title)),
            ],
            "vod" => vec![
                Some(lang::get!("Movie")),
                self.year.map(|year| year.to_string()),
                self.imdb_id.clone(),
            ],
            "episode" => vec![
                Some(lang::get!("Series")),
                match (self.season_number, self.episode_number) {
                    (Some(season), Some(episode)) => Some(format!("S{season:02}E{episode:02}")),
                    _ => None,
                },
                self.episode_title.clone(),
            ],
            _ => Vec::new(),
        };
        join_parts(parts)
    }

    /// `watchedBy()`: the guest, with the username it signed in as when that differs.
    fn watched_by(&self, auth: Option<&String>) -> String {
        match (auth, self.username.as_ref()) {
            (Some(name), Some(username)) if username != name => format!("{name} ({username})"),
            (Some(name), _) => name.clone(),
            (None, Some(username)) => username.clone(),
            (None, None) => lang::get!("Unknown"),
        }
    }

    /// `client()`: the player and the address it watched from.
    fn client(&self) -> Option<String> {
        join_parts(vec![self.client_name(), self.ip_address.clone()])
    }

    /// `flags()`: watching now, transcoded, catch-up, failover, and the media's resolution and
    /// codecs.
    fn flags(&self) -> Vec<String> {
        let media = |key: &str| {
            self.media_info
                .as_ref()
                .and_then(|media| media.get(key))
                .filter(|value| !value.is_null())
                .map(crate::support::json::to_string)
        };
        let failover = self
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.get("is_failover"))
            .is_some_and(|value| value.as_bool().unwrap_or(false) || value.as_i64().unwrap_or(0) != 0);
        [
            self.is_open().then(|| lang::get!("Watching now")),
            self.is_transcoded.then(|| lang::get!("Transcoded")),
            self.is_timeshift.then(|| lang::get!("Catch-up")),
            failover.then(|| lang::get!("Failover")),
            media("resolution"),
            media("video_codec").map(|codec| codec.to_uppercase()),
            media("audio_codec").map(|codec| codec.to_uppercase()),
        ]
        .into_iter()
        .flatten()
        .filter(|flag| !flag.is_empty())
        .collect()
    }

    /// `watchedFor()`: "Watching for 5m 3s", "Watched for 1h 5m", or the length unknown.
    fn watched_for(&self, now: Timestamp) -> String {
        let Some(seconds) = self.watched_seconds(now) else {
            return lang::get!("Length unknown");
        };
        let length = if seconds < 60 {
            lang::get!(":count s", count = seconds)
        } else {
            short_interval(seconds)
        };
        if self.is_open() {
            lang::get!("Watching for :length", length = length)
        } else {
            lang::get!("Watched for :length", length = length)
        }
    }
}

/// The filled parts joined with " · ", none when none are.
fn join_parts(parts: Vec<Option<String>>) -> Option<String> {
    let line = parts
        .into_iter()
        .flatten()
        .filter(|part| !part.trim().is_empty())
        .collect::<Vec<_>>()
        .join(" · ");
    (!line.is_empty()).then_some(line)
}

/// `CarbonInterval::seconds($seconds)->cascade()->forHumans(['short' => true, 'parts' => 2])`:
/// the two largest units that aren't zero ("1h 5m", "2w 3d").
fn short_interval(seconds: i64) -> String {
    const UNITS: [(i64, &str); 7] = [
        (12 * 4 * 7 * 86_400, "yrs"),
        (4 * 7 * 86_400, "mos"),
        (7 * 86_400, "w"),
        (86_400, "d"),
        (3_600, "h"),
        (60, "m"),
        (1, "s"),
    ];
    let mut rest = seconds;
    let mut parts = Vec::new();
    for (size, unit) in UNITS {
        let count = rest / size;
        rest %= size;
        if count > 0 && parts.len() < 2 {
            let unit = match (unit, count) {
                ("yrs", 1) => "yr",
                ("mos", 1) => "mo",
                (unit, _) => unit,
            };
            parts.push(format!("{count}{unit}"));
        }
    }
    parts.join(" ")
}

/// `endReason()`.
fn end_reason(reason: Option<&str>) -> Option<String> {
    reason.map(|reason| match reason {
        "disconnected" => lang::get!("The player disconnected"),
        "stream_stopped" => lang::get!("The stream stopped"),
        "no_disconnect" => lang::get!("The proxy never reported the end"),
        other => other.to_owned(),
    })
}

/// `canAccess()`: the proxy, and watch history tracking, on.
pub(in crate::http::handlers::ui) async fn access(user: &User) -> laravel::Result<GeneralSettings> {
    laravel::abort_if(!user.can_use_proxy(), 403)?;
    let settings = GeneralSettings::load().await?;
    laravel::abort_if(!settings.bool("proxy_track_watch_history", false), 403)?;
    Ok(settings)
}

/// The user's sessions.
fn owned(user: &User) -> db::Builder<Session> {
    Session::query().filter(Session::user_id.eq(user.id))
}

/// Each id's name in a table.
async fn names(table: &str, ids: Vec<i64>) -> laravel::Result<HashMap<i64, String>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<(i64, String)> = db::table(table)
        .select(["id", "name"])
        .filter(col("id").is_in(ids))
        .get()
        .await?;
    Ok(rows.into_iter().collect())
}

/// The page.
#[derive(Page)]
#[page("watch-history/Index")]
pub struct Index {
    table: Table,
}

/// The table's query, with its filters.
#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct HistoryQuery {
    search: Option<String>,
    sort: Option<String>,
    direction: Option<resource::Direction>,
    #[default = 1]
    #[validate(min_value(1))]
    page: usize,
    playlist_auth_id: Option<String>,
    watching_now: Option<String>,
    is_transcoded: Option<String>,
    started_from: Option<String>,
    started_until: Option<String>,
}

const SEARCHABLE: &[&str] = &["title", "episode_title", "programme_title", "username", "ip_address"];

const SORTABLE: &[&str] = &["duration_seconds", "started_at"];

pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<HistoryQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    let settings = access(&user).await?;
    let timezone = settings.timezone();
    let date_format = settings.string("date_format").unwrap_or_else(|| "M j, Y H:i:s".into());
    let auths: Vec<(i64, String)> = db::table("playlist_auths")
        .select(["id", "name"])
        .filter(col("user_id").eq(user.id))
        .order_by(col("name").asc())
        .get()
        .await?;
    let yes_no = || {
        vec![
            Choice::new("1", &lang::get!("Yes")),
            Choice::new("0", &lang::get!("No")),
        ]
    };
    let filters = vec![
        TableFilter::new(
            "playlist_auth_id",
            "Playlist Auth",
            auths
                .iter()
                .map(|(id, name)| Choice::new(&id.to_string(), name))
                .collect(),
            query.playlist_auth_id.clone(),
        ),
        TableFilter::new("watching_now", "Watching now", yes_no(), query.watching_now.clone()),
        TableFilter::new("is_transcoded", "Transcoded", yes_no(), query.is_transcoded.clone()),
        TableFilter::date("started_from", "Started from", query.started_from.clone()),
        TableFilter::date("started_until", "Started until", query.started_until.clone()),
    ];
    let mut builder = owned(&user);
    if let Some(auth) = filters[0].value.as_deref().and_then(|id| id.parse::<i64>().ok()) {
        builder = builder.filter(Session::playlist_auth_id.eq(auth));
    }
    match filters[1].value.as_deref() {
        Some("1") => builder = builder.filter(col("ended_at").is_null()),
        Some("0") => builder = builder.filter(col("ended_at").is_not_null()),
        _ => {}
    }
    if let Some(value @ ("1" | "0")) = filters[2].value.as_deref() {
        builder = builder.filter(Session::is_transcoded.eq(value == "1"));
    }
    // `whereDate('started_at', '>=' / '<=', $date)`: from the day's start, to the next day's
    if let Some(from) = filters[3].date_value() {
        builder = builder.filter(col("started_at").ge(from.at(0, 0, 0, 0)));
    }
    if let Some(until) = filters[4].date_value().and_then(|until| until.tomorrow().ok()) {
        builder = builder.filter(col("started_at").lt(until.at(0, 0, 0, 0)));
    }
    let table_query = resource::TableQuery {
        search: query.search.clone(),
        sort: query.sort.clone().or_else(|| Some("started_at".to_owned())),
        direction: query.direction.or(Some(resource::Direction::Desc)),
        page: query.page,
    };
    let (sessions, sort, pagination) = resource::paginate(builder, &table_query, SEARCHABLE, SORTABLE, "id").await?;
    let auth_names = names(
        "playlist_auths",
        sessions.iter().filter_map(|session| session.playlist_auth_id).collect(),
    )
    .await?;
    let now = Timestamp::now();
    let wall_now = app_time::wall_clock(now, &timezone);
    let rows = sessions
        .into_iter()
        .map(|session| {
            let started = since(session.started_at, now, &timezone);
            let started_at = php_date_format::format(
                &session.started_at.to_zoned_datetime(laravel::time::tz::TimeZone::UTC),
                &date_format,
            );
            Row::new(session.id.to_string())
                .cell("thumbnail_url", json!(session.thumbnail_url))
                .cell("title", session.title.clone().unwrap_or_else(|| lang::get!("Unknown")))
                .description("title", session.details().unwrap_or_default())
                .cell(
                    "watched_by",
                    session.watched_by(session.playlist_auth_id.and_then(|id| auth_names.get(&id))),
                )
                .cell("client", json!(session.client()))
                .cell("flags", json!(session.flags()))
                .cell("duration_seconds", session.watched_for(wall_now))
                .cell("started_at", format!("{} {started}", lang::get!("Started")))
                .tooltip("started_at", started_at)
                .actions(if session.channel_id.is_some() || session.episode_id.is_some() {
                    &["play", "view", "delete"][..]
                } else {
                    &["view", "delete"][..]
                })
        })
        .collect();
    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::image("thumbnail_url", "Poster"),
            Column::text("title", "Title"),
            Column::text("watched_by", "Watched By").toggleable(),
            Column::text("client", "Player").toggleable(),
            Column::badge("flags", "Stream")
                .colors(&[
                    (&lang::get!("Watching now"), Tone::Success),
                    (&lang::get!("Transcoded"), Tone::Warning),
                    ("*", Tone::Gray),
                ])
                .toggleable(),
            Column::text("duration_seconds", "Watched For").sortable().toggleable(),
            Column::text("started_at", "Started").sortable().toggleable(),
        ],
        rows,
        search: table_query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: Vec::new(),
        row_actions: vec![
            Action::play("play", "Play", "/player/items/watch-session/{key}"),
            Action::visit("view", "View", "/watch-history/{key}")
                .icon(Icon::Eye)
                .icon_only(),
            Action::delete("delete", "Delete", "/watch-history/{key}")
                .icon_only()
                .confirm("Delete", Some("Are you sure you would like to do this?"), "Delete"),
        ],
        bulk_actions: vec![Action::delete("delete", "Delete selected", "/watch-history").confirm(
            "Delete selected",
            Some("Are you sure you would like to do this?"),
            "Delete",
        )],
        record_action: Some("view".to_owned()),
        poll: Some(30),
        select_all: None,
        filters,
        empty: "No watch history yet".to_owned(),
    };
    Ok(Index { table }.render())
}

/// A session's page.
#[derive(Page)]
#[page("watch-history/Show")]
pub struct Show {
    title: String,
    actions: Vec<Action>,
    sections: Vec<DetailSection>,
}

/// A titled group of a page's details.
#[typescript]
#[derive(Clone, Debug, Serialize)]
pub struct DetailSection {
    label: String,
    details: Vec<Detail>,
}

/// A detail, `-` when it's empty.
fn text(label: &str, value: Option<String>) -> Detail {
    Detail::text(
        label,
        value
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "-".to_owned()),
    )
}

/// A JSON object's entries as text (`KeyValueEntry`), a nested value as its JSON.
fn entries(value: Option<&Value>) -> BTreeMap<String, String> {
    match value {
        Some(Value::Object(map)) => map
            .iter()
            .map(|(key, value)| {
                let text = match value {
                    Value::String(text) => text.clone(),
                    Value::Number(_) => value.to_string(),
                    other => crate::support::json::json_encode_ascii(other),
                };
                (key.clone(), text)
            })
            .collect(),
        _ => BTreeMap::new(),
    }
}

pub async fn show(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
) -> laravel::Result<laravel::inertia::Page> {
    let settings = access(&user).await?;
    let timezone = settings.timezone();
    let date_format = settings.string("date_format").unwrap_or_else(|| "M j, Y H:i:s".into());
    let session = owned(&user).find(id).await?.or_abort(404)?;
    let date =
        |at: Timestamp| php_date_format::format(&at.to_zoned_datetime(laravel::time::tz::TimeZone::UTC), &date_format);
    let auth = match session.playlist_auth_id {
        Some(id) => names("playlist_auths", vec![id]).await?.remove(&id),
        None => None,
    };
    let viewer = match session.playlist_viewer_id {
        Some(id) => names("playlist_viewers", vec![id]).await?.remove(&id),
        None => None,
    };
    let playlist_table = match session.playlist_type.as_deref() {
        Some("playlist" | "App\\Models\\Playlist") => Some("playlists"),
        Some("custom_playlist" | "App\\Models\\CustomPlaylist") => Some("custom_playlists"),
        Some("merged_playlist" | "App\\Models\\MergedPlaylist") => Some("merged_playlists"),
        Some("playlist_alias" | "App\\Models\\PlaylistAlias") => Some("playlist_aliases"),
        _ => None,
    };
    let playlist = match (playlist_table, session.playlist_id) {
        (Some(table), Some(id)) => names(table, vec![id]).await?.remove(&id),
        _ => None,
    };
    let privacy_mode = settings.bool("privacy_mode", false);
    let private = |value: Option<String>| {
        if privacy_mode {
            value.map(|_| "••••••".to_owned())
        } else {
            value
        }
    };
    let wall_now = app_time::wall_clock(Timestamp::now(), &timezone);

    let mut what = vec![text("Title", session.title.clone()), text("Details", session.details())];
    if session.content_type == "live" {
        what.push(text("On air when started", session.programme_title.clone()));
    }
    what.extend([
        text("Playlist", playlist),
        text("TMDB ID", session.tmdb_id.map(|id| id.to_string())),
        text("IMDb ID", session.imdb_id.clone()),
    ]);
    let who = vec![
        text("Playlist Auth", auth),
        text("Viewer", viewer),
        text("Username", private(session.username.clone())),
        text("IP Address", private(session.ip_address.clone())),
        text("Player", session.client_name()),
        text("User Agent", session.user_agent.clone()),
    ];
    let when = vec![
        Detail::text("Started", date(session.started_at)),
        Detail::text(
            "Ended",
            session.ended_at.map_or_else(|| lang::get!("Watching now"), date),
        ),
        Detail::text("Watched For", session.watched_for(wall_now)),
        text(
            "Data Sent",
            session.bytes_served.map(|bytes| numbers::file_size(bytes, 1)),
        ),
        text("Ended Because", end_reason(session.end_reason.as_deref())),
        text("Last Seen", session.last_seen_at.map(date)),
    ];
    let flags = session.flags();
    let mut stream = vec![text("Stream", (!flags.is_empty()).then(|| flags.join(", ")))];
    stream.extend(
        entries(session.media_info.as_ref())
            .into_iter()
            .map(|(key, value)| Detail::text(&format!("{}: {key}", lang::get!("Media")), value)),
    );
    stream.extend([
        Detail::text("Proxy Stream ID", session.proxy_stream_id.clone()),
        Detail::text("Proxy Client ID", session.proxy_client_id.clone()),
    ]);
    stream.extend(
        entries(session.metadata.as_ref())
            .into_iter()
            .map(|(key, value)| Detail::text(&format!("{}: {key}", lang::get!("Proxy Metadata")), value)),
    );
    Ok(Show {
        title: session.title.clone().unwrap_or_else(|| lang::get!("Unknown")),
        actions: vec![
            Action::visit("back", "Back to Watch History", "/watch-history").icon(Icon::ArrowLeft),
            Action::delete("delete", "Delete", format!("/watch-history/{}?to=index", session.id)).confirm(
                "Delete",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        ],
        sections: vec![
            DetailSection {
                label: "What".to_owned(),
                details: what,
            },
            DetailSection {
                label: "Who".to_owned(),
                details: who,
            },
            DetailSection {
                label: "When".to_owned(),
                details: when,
            },
            DetailSection {
                label: "Stream".to_owned(),
                details: stream,
            },
        ],
    }
    .render())
}

pub async fn destroy(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Query(after): Query<resource::list::AfterDelete>,
) -> laravel::Result<Redirect> {
    access(&user).await?;
    let session = owned(&user).find(id).await?.or_abort(404)?;
    Session::query().filter(Session::id.eq(session.id)).delete().await?;
    toast("success", "Deleted", None)?;
    Ok(match after.to.as_deref() {
        Some("index") => Redirect::to("/watch-history"),
        _ => Redirect::back(),
    })
}

pub async fn destroy_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    access(&user).await?;
    let ids: Vec<i64> = input.keys.iter().filter_map(|key| key.parse().ok()).collect();
    owned(&user).filter(Session::id.is_in(ids)).delete().await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

#[cfg(test)]
mod tests {
    use super::short_interval;

    #[test]
    fn intervals_read_as_carbons_short_two_parts() {
        assert_eq!(short_interval(65), "1m 5s");
        assert_eq!(short_interval(3_900), "1h 5m");
        assert_eq!(short_interval(3_605), "1h 5s");
        assert_eq!(short_interval(90_000), "1d 1h");
        assert_eq!(short_interval(8 * 86_400), "1w 1d");
    }
}
