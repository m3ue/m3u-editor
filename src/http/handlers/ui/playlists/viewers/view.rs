//! A viewer's page (`ViewPlaylistViewer`): its watch progress (`WatchProgressRelationManager`),
//! one tab per content type, with each entry's poster, details, progress and plays, Edit
//! progress, Mark as watched and unwatched, and the deletes.

use std::collections::HashMap;

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel_rust_wayfinder::{Page, typescript};
use serde::Serialize;
use serde_json::Value;

use super::find;
use crate::http::base_url::root_url;
use crate::http::handlers::ui::content::tmdb::client as tmdb_client;
use crate::http::handlers::ui::resource::list::{Selected, fresh_timestamp, since};
use crate::http::handlers::ui::resource::{
    self, Action, Column, Field, Icon, Row, Table, TableFilter, TableQuery, TableTab, Tone, Variant, toast,
};
use crate::media::logos::Logos;
use crate::models::{Channel, Episode, Series, User, ViewerWatchProgress};
use crate::playlist::output::m3u::Environment;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, json as php};
use crate::xtream::manual_progress;
use laravel::lang;

pub(super) fn routes(route: &mut Router) {
    route.get("/playlist-viewers/{record}", show);
    route.post("/playlist-viewers/{record}/progress", add_progress);
    route.get("/playlist-viewers/{record}/progress/episodes", progress_episodes);
    route.get("/playlist-viewers/{record}/progress/duration", progress_duration);
    route.put("/watch-progress/{record}", update);
    route.delete("/watch-progress/{record}", destroy);
    route.delete("/watch-progress", destroy_selected);
    route.post("/watch-progress/mark-watched", mark_watched);
    route.post("/watch-progress/mark-unwatched", mark_unwatched);
}

#[derive(Page)]
#[page("playlist-viewers/Show")]
pub struct Show {
    title: String,
    table: Table,
    /// Add Progress, on the VOD and Series tabs.
    add_progress: Option<AddProgress>,
}

/// Add Progress (`addProgressAction()`): a movie or episode searched on TMDB, with its position.
#[typescript]
#[derive(Serialize)]
pub struct AddProgress {
    url: String,
    search_url: String,
    episodes_url: String,
    duration_url: String,
    /// `movie` on the VOD tab, `tv` on the Series tab.
    media_type: String,
    /// Why it can't be used (no TMDB API key), when it can't.
    unavailable: Option<String>,
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct ProgressQuery {
    search: Option<String>,
    sort: Option<String>,
    direction: Option<resource::Direction>,
    #[default = 1]
    #[validate(min_value(1))]
    page: usize,
    #[serde(rename = "activeTab")]
    active_tab: Option<String>,
    completed: Option<String>,
}

/// The tabs: content type, label and icon.
const TABS: [(&str, &str, Icon); 5] = [
    ("live", "Live TV", Icon::Tv),
    ("vod", "VOD", Icon::Film),
    ("episode", "Series", Icon::Play),
    ("dvr_recording", "DVR", Icon::Database),
    ("aiostreams", "AIOStreams", Icon::Play),
];

/// `isUnlinked()`: a movie or episode added for a title the playlist doesn't have.
fn is_unlinked(progress: &ViewerWatchProgress) -> bool {
    matches!(progress.content_type.as_str(), "vod" | "episode") && progress.stream_id.is_none()
}

/// `formatSeconds()`.
fn format_seconds(seconds: i64) -> String {
    if seconds <= 0 {
        return "0:00".to_owned();
    }
    let (hours, minutes, secs) = (seconds / 3600, (seconds % 3600) / 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes}:{secs:02}")
    }
}

/// `parseTimestamp()`: "h:mm:ss", "m:ss" or minutes.
fn parse_timestamp(value: &str) -> i64 {
    let value = value.trim();
    if !value.contains(':') {
        return value.parse::<i64>().unwrap_or(0) * 60;
    }
    value
        .split(':')
        .fold(0, |seconds, part| seconds * 60 + part.parse::<i64>().unwrap_or(0))
}

/// `TIMESTAMP_PATTERN`: `^\d+(:[0-5]?\d){0,2}$`.
fn is_timestamp(value: &str) -> bool {
    let mut parts = value.split(':');
    let Some(first) = parts.next() else {
        return false;
    };
    let rest: Vec<&str> = parts.collect();
    !first.is_empty()
        && first.bytes().all(|byte| byte.is_ascii_digit())
        && rest.len() <= 2
        && rest.iter().all(|part| {
            let bytes = part.as_bytes();
            match bytes {
                [digit] => digit.is_ascii_digit(),
                [tens, digit] => (b'0'..=b'5').contains(tens) && digit.is_ascii_digit(),
                _ => false,
            }
        })
}

fn percent(progress: &ViewerWatchProgress) -> i64 {
    match progress.duration_seconds.filter(|duration| *duration > 0) {
        None => {
            if progress.completed {
                100
            } else {
                0
            }
        }
        Some(duration) => {
            ((f64::from(progress.position_seconds) / f64::from(duration) * 100.0).round() as i64).min(100)
        }
    }
}

fn position_label(progress: &ViewerWatchProgress) -> String {
    let position = format_seconds(i64::from(progress.position_seconds));
    match progress.duration_seconds.filter(|duration| *duration > 0) {
        None => position,
        Some(duration) => format!(
            "{position} / {} ({}%)",
            format_seconds(i64::from(duration)),
            percent(progress)
        ),
    }
}

fn season_episode(season: Option<i64>, episode: Option<i64>) -> Option<String> {
    match (
        season.filter(|season| *season != 0),
        episode.filter(|episode| *episode != 0),
    ) {
        (Some(season), Some(episode)) => Some(format!("S{season:02}E{episode:02}")),
        _ => None,
    }
}

fn filled(value: &Option<String>) -> Option<String> {
    value.clone().filter(|value| !value.trim().is_empty())
}

/// An `info` key as text.
fn info(info: &Option<Value>, key: &str) -> Option<String> {
    info.as_ref()
        .and_then(|info| info.get(key))
        .filter(|value| !value.is_null())
        .map(php::to_string)
        .filter(|value| !value.is_empty())
}

/// A recording, as the progress rows show it.
#[derive(db::FromRow)]
struct Recording {
    id: i64,
    title: Option<String>,
    season: Option<i32>,
    episode: Option<i32>,
    subtitle: Option<String>,
    epg_programme_data: Option<Value>,
}

impl Recording {
    /// `getEpgProgrammeIconAttribute()`: an accessor over the programme data, not a column.
    fn programme_icon(&self) -> Option<String> {
        self.epg_programme_data
            .as_ref()
            .and_then(|data| data.get("icon"))
            .and_then(Value::as_str)
            .filter(|icon| !icon.is_empty())
            .map(str::to_owned)
    }

    /// `getDisplayTitleAttribute()`.
    fn display_title(&self) -> String {
        let mut title = self.title.clone().unwrap_or_default();
        if let (Some(season), Some(episode)) = (self.season, self.episode) {
            title.push_str(&format!(" S{season:02}E{episode:02}"));
        }
        if let Some(subtitle) = filled(&self.subtitle) {
            title.push_str(&format!(" - {subtitle}"));
        }
        title
    }
}

/// What the rows link to, loaded for a page.
#[derive(Default)]
struct Linked {
    channels: HashMap<i64, Channel>,
    playlists: HashMap<i64, String>,
    episodes: HashMap<i64, Episode>,
    series: HashMap<i64, Series>,
    recordings: HashMap<i64, Recording>,
    /// A recording filed into the library: its episode's series, by recording id
    /// (`vodEpisode.series`)
    recording_series: HashMap<i64, Series>,
    /// A recording filed into the library as a movie, by recording id (`vodChannel`)
    recording_channels: HashMap<i64, Channel>,
}

impl Linked {
    /// The items the entries point at, of the user's library (an entry can name any id).
    async fn load(rows: &[ViewerWatchProgress], tab: &str, user_id: i64) -> laravel::Result<Self> {
        let mut linked = Self::default();
        let ids: Vec<i64> = rows.iter().filter_map(|row| row.stream_id).collect();
        if ids.is_empty() {
            return Ok(linked);
        }
        match tab {
            "episode" => {
                let episodes = Episode::query()
                    .filter(Episode::id.is_in(ids) & Episode::user_id.eq(user_id))
                    .get()
                    .await?;
                let series_ids: Vec<i64> = episodes.iter().filter_map(|episode| episode.series_id).collect();
                if !series_ids.is_empty() {
                    linked.series = Series::query()
                        .filter(Series::id.is_in(series_ids))
                        .get()
                        .await?
                        .into_iter()
                        .map(|series| (series.id, series))
                        .collect();
                }
                linked.episodes = episodes.into_iter().map(|episode| (episode.id, episode)).collect();
            }
            "dvr_recording" => {
                let recordings: Vec<Recording> = db::table("dvr_recordings")
                    .select(["id", "title", "season", "episode", "subtitle", "epg_programme_data"])
                    .filter(col("id").is_in(ids.clone()) & col("user_id").eq(user_id))
                    .get()
                    .await?;
                linked.recordings = recordings
                    .into_iter()
                    .map(|recording| (recording.id, recording))
                    .collect();

                // What the library filed each recording as, for its poster (each `hasOne`, so the
                // first by id)
                let episodes = Episode::query()
                    .filter(Episode::dvr_recording_id.is_in(ids.clone()) & Episode::user_id.eq(user_id))
                    .order_by(Episode::id.asc())
                    .get()
                    .await?;
                let series_ids: Vec<i64> = episodes.iter().filter_map(|episode| episode.series_id).collect();
                if !series_ids.is_empty() {
                    let series: HashMap<i64, Series> = Series::query()
                        .filter(Series::id.is_in(series_ids))
                        .get()
                        .await?
                        .into_iter()
                        .map(|series| (series.id, series))
                        .collect();
                    for episode in episodes.iter().rev() {
                        if let (Some(recording), Some(series)) = (
                            episode.dvr_recording_id,
                            episode.series_id.and_then(|id| series.get(&id)),
                        ) {
                            linked.recording_series.insert(recording, series.clone());
                        }
                    }
                }
                let channels = Channel::query()
                    .filter(Channel::dvr_recording_id.is_in(ids) & Channel::user_id.eq(user_id))
                    .order_by(Channel::id.asc())
                    .get()
                    .await?;
                for channel in channels.into_iter().rev() {
                    if let Some(recording) = channel.dvr_recording_id {
                        linked.recording_channels.insert(recording, channel);
                    }
                }
            }
            "aiostreams" => {}
            _ => {
                let channels = Channel::query()
                    .filter(Channel::id.is_in(ids) & Channel::user_id.eq(user_id))
                    .get()
                    .await?;
                let playlist_ids: Vec<i64> = channels.iter().filter_map(|channel| channel.playlist_id).collect();
                if !playlist_ids.is_empty() {
                    let names: Vec<(i64, String)> = db::table("playlists")
                        .select(["id", "name"])
                        .filter(col("id").is_in(playlist_ids))
                        .get()
                        .await?;
                    linked.playlists = names.into_iter().collect();
                }
                linked.channels = channels.into_iter().map(|channel| (channel.id, channel)).collect();
            }
        }
        Ok(linked)
    }
}

/// `dvrPosterUrl()`: the series a recording was filed under (its cover), else the movie it
/// was filed as, else the programme's icon.
async fn recording_poster(
    id: i64,
    recording: Option<&Recording>,
    linked: &Linked,
    logos: &Logos<'_>,
) -> laravel::Result<Option<String>> {
    if let Some(series) = linked
        .recording_series
        .get(&id)
        .filter(|series| filled(&series.cover).is_some())
    {
        return Ok(Some(logos.series_logo_url(series).await?));
    }
    if let Some(channel) = linked.recording_channels.get(&id) {
        return Ok(Some(logos.channel_logo_url(channel).await?));
    }
    Ok(recording.and_then(Recording::programme_icon))
}

/// The row's title, details line, plot and poster (`displayTitle()`, `subtitle()`, `plot()`
/// and `posterUrl()`).
async fn describe(
    progress: &ViewerWatchProgress,
    linked: &Linked,
    logos: &Logos<'_>,
) -> laravel::Result<(String, Option<String>, Option<String>, Option<String>)> {
    let stream = progress.stream_id.unwrap_or(0);
    let unlinked = is_unlinked(progress);
    let join = |parts: Vec<Option<String>>| {
        let line: Vec<String> = parts.into_iter().flatten().filter(|part| !part.is_empty()).collect();
        (!line.is_empty()).then(|| line.join(" · "))
    };
    let season = progress.season_number.map(i64::from);
    let episode_number = progress.episode_number.map(i64::from);
    Ok(match progress.content_type.as_str() {
        "aiostreams" => {
            let id = progress.aio_item_id.clone().unwrap_or_default();
            let poster = if id.starts_with("tt") {
                Some(format!(
                    "https://images.metahub.space/poster/medium/{}/img",
                    id.split(':').next().unwrap_or_default()
                ))
            } else {
                progress.thumbnail_url.clone()
            };
            (
                filled(&progress.title)
                    .or_else(|| progress.aio_item_id.clone())
                    .unwrap_or_else(|| lang::get!("Unknown")),
                join(vec![
                    Some(lang::get!(if season.unwrap_or(0) != 0 { "Series" } else { "Movie" })),
                    season_episode(season, episode_number),
                    progress.episode_title.clone(),
                ]),
                progress.plot.clone(),
                poster,
            )
        }
        "episode" => {
            let found = linked.episodes.get(&stream).filter(|_| !unlinked);
            let series = found
                .and_then(|episode| episode.series_id)
                .and_then(|id| linked.series.get(&id));
            let title = if unlinked {
                progress.title.clone().unwrap_or_else(|| lang::get!("Unknown"))
            } else {
                series
                    .and_then(|series| series.name.clone())
                    .or_else(|| found.and_then(|episode| episode.title.clone()))
                    .unwrap_or_else(|| format!("Episode #{stream}"))
            };
            let poster = if unlinked {
                progress.thumbnail_url.clone()
            } else {
                match (series, found) {
                    (Some(series), _) if filled(&series.cover).is_some() => Some(logos.series_logo_url(series).await?),
                    (_, Some(episode)) => Some(logos.episode_logo_url(episode).await?),
                    _ => None,
                }
            };
            (
                title,
                join(vec![
                    Some(lang::get!("Series")),
                    season_episode(
                        season.or_else(|| found.and_then(|episode| episode.season).map(i64::from)),
                        episode_number.or_else(|| found.and_then(|episode| episode.episode_num).map(i64::from)),
                    ),
                    if unlinked {
                        progress.episode_title.clone()
                    } else {
                        found.and_then(|episode| episode.title.clone())
                    },
                ]),
                if unlinked {
                    progress.plot.clone()
                } else {
                    found
                        .and_then(|episode| info(&episode.info, "plot"))
                        .or_else(|| series.and_then(|series| series.plot.clone()))
                },
                poster,
            )
        }
        "dvr_recording" => {
            let recording = linked.recordings.get(&stream);
            (
                recording
                    .map(Recording::display_title)
                    .unwrap_or_else(|| format!("Recording #{stream}")),
                Some(lang::get!("DVR Recording")),
                None,
                recording_poster(stream, recording, linked, logos).await?,
            )
        }
        kind => {
            let channel = linked.channels.get(&stream).filter(|_| !unlinked);
            let title = if unlinked {
                progress.title.clone().unwrap_or_else(|| lang::get!("Unknown"))
            } else {
                channel
                    .and_then(|channel| channel.title.clone().or_else(|| channel.name.clone()))
                    .unwrap_or_else(|| format!("Stream #{stream}"))
            };
            let poster = match channel {
                _ if unlinked => progress.thumbnail_url.clone(),
                Some(channel) => Some(logos.channel_logo_url(channel).await?),
                None => None,
            };
            let details = if kind == "vod" {
                join(vec![
                    Some(lang::get!("Movie")),
                    if unlinked {
                        progress.year.clone()
                    } else {
                        channel.and_then(|channel| channel.year.clone())
                    },
                    channel.and_then(|channel| {
                        filled(&channel.imdb_id)
                            .or_else(|| info(&channel.info, "imdb_id"))
                            .or_else(|| info(&channel.info, "imdb"))
                            .or_else(|| info(&channel.movie_data, "imdb_id"))
                            .or_else(|| info(&channel.movie_data, "imdb"))
                    }),
                ])
            } else {
                join(vec![
                    channel
                        .and_then(|channel| channel.playlist_id)
                        .and_then(|id| linked.playlists.get(&id).cloned()),
                ])
            };
            let plot = if kind != "vod" {
                None
            } else if unlinked {
                progress.plot.clone()
            } else {
                channel.and_then(|channel| info(&channel.info, "plot").or_else(|| info(&channel.info, "description")))
            };
            (title, details, plot, poster)
        }
    })
}

pub async fn show(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<ProgressQuery>,
    request: Request,
) -> laravel::Result<laravel::inertia::Page> {
    let viewer = find(&user, id).await?;
    let tab = query
        .active_tab
        .clone()
        .filter(|tab| TABS.iter().any(|(name, _, _)| name == tab))
        .unwrap_or_else(|| "live".to_owned());
    let live = tab == "live";
    let of_viewer = || ViewerWatchProgress::query().filter(ViewerWatchProgress::playlist_viewer_id.eq(viewer.id));
    let mut tabs = Vec::new();
    for (name, label, icon) in TABS {
        let count = of_viewer()
            .filter(ViewerWatchProgress::content_type.eq(name))
            .count()
            .await? as i64;
        tabs.push(TableTab::new(name, label, Some(icon), Some(count)));
    }

    let completed = TableFilter::new(
        "completed",
        "Completed",
        vec![resource::Choice::new("1", "Yes"), resource::Choice::new("0", "No")],
        query.completed.clone().filter(|_| !live),
    );
    let mut records = of_viewer()
        .filter(ViewerWatchProgress::content_type.eq(tab.as_str()))
        .order_by(ViewerWatchProgress::last_watched_at.desc());
    match completed.value.as_deref() {
        Some("1") => records = records.filter(ViewerWatchProgress::completed.eq(true)),
        Some("0") => records = records.filter(ViewerWatchProgress::completed.eq(false)),
        _ => {}
    }
    let mut page_query = TableQuery {
        search: query.search.clone(),
        sort: query.sort.clone(),
        direction: query.direction,
        page: query.page,
    };
    if let Some(search) = page_query.search().map(str::to_owned) {
        records = records.filter(search_condition(&tab, &search, user.id));
        page_query.search = None;
    }
    let (rows, sort, pagination) = resource::paginate(
        records,
        &page_query,
        &[],
        &["completed", "watch_count", "last_watched_at"],
        "id",
    )
    .await?;

    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    let environment = Environment::new(root_url(&request), settings);
    let logos = Logos {
        environment: &environment,
    };
    let linked = Linked::load(&rows, &tab, user.id).await?;
    let now = app_time::instant();
    let mut table_rows = Vec::with_capacity(rows.len());
    for progress in &rows {
        let (title, details, plot, poster) = describe(progress, &linked, &logos).await?;
        let playable = progress.content_type != "aiostreams" && progress.stream_id.is_some();
        let plays = if live {
            lang::choice!(i64::from(progress.watch_count), ":count tune-in", ":count tune-ins")
        } else {
            lang::choice!(i64::from(progress.watch_count), ":count play", ":count plays")
        };
        let mut row = Row::new(progress.id.to_string())
            .cell("poster", poster)
            .cell("title", title)
            .cell(
                "link_status",
                is_unlinked(progress).then(|| lang::get!("Not in playlist")),
            )
            .cell("plot", plot.map(|plot| crate::support::strings::str_limit(&plot, 180)))
            .cell("progress", percent(progress))
            .cell("completed", position_label(progress))
            .cell("watch_count", plays)
            .cell(
                "last_watched_at",
                format!(
                    "{} {}",
                    lang::get!("Last watched"),
                    since(progress.last_watched_at, now, &timezone)
                ),
            )
            .value("position", format_seconds(i64::from(progress.position_seconds)))
            .value(
                "duration",
                progress
                    .duration_seconds
                    .map(|duration| format_seconds(i64::from(duration))),
            )
            .value("completed", progress.completed)
            .actions(match (live, playable) {
                (true, true) => &["play", "delete"][..],
                (true, false) => &["delete"][..],
                (false, true) => &["play", "edit", "delete"][..],
                (false, false) => &["edit", "delete"][..],
            });
        if let Some(details) = details {
            row = row.description("title", details);
        }
        table_rows.push(row);
    }

    let mut columns = vec![
        Column::image("poster", "Poster"),
        Column::text("title", "Title"),
        Column::badge("link_status", "Link Status")
            .colors(&[("*", Tone::Warning)])
            .tooltip("Added for a title that isn't in this playlist yet. Use \"Relink Watch Progress\" once it is."),
    ];
    if matches!(tab.as_str(), "vod" | "episode" | "aiostreams") {
        columns.push(Column::text("plot", "Plot"));
    }
    if !live {
        columns.push(Column::progress("progress", "Progress"));
        columns.push(Column::text("completed", "Position / Duration").sortable());
    }
    columns.push(Column::text("watch_count", if live { "Tunes In" } else { "Plays" }).sortable());
    columns.push(Column::text("last_watched_at", "Last Watched").sortable());

    let mut bulk_actions = Vec::new();
    if !live {
        bulk_actions.push(
            Action::post("mark_watched", "Mark as watched", "/watch-progress/mark-watched").icon(Icon::CircleCheck),
        );
        bulk_actions.push(
            Action::post("mark_unwatched", "Mark as unwatched", "/watch-progress/mark-unwatched").icon(Icon::RotateCcw),
        );
    }
    bulk_actions.push(Action::delete("delete", "Delete selected", "/watch-progress").confirm(
        "Delete selected",
        Some("Are you sure you would like to do this?"),
        "Delete",
    ));

    let active = tab.clone();
    let table = Table {
        tabs,
        active_tab: Some(tab),
        columns,
        rows: table_rows,
        search: page_query_search(&query),
        searchable: true,
        sort,
        pagination,
        header_actions: Vec::new(),
        row_actions: vec![
            Action::play("play", "Play", "/player/items/watch-progress/{key}"),
            Action::put("edit", "Edit progress", "/watch-progress/{key}")
                .icon(Icon::Pencil)
                .icon_only()
                .confirm("Edit progress", None, "Save")
                .field(
                    Field::text("position", "Position")
                        .placeholder("42:09")
                        .help("h:mm:ss, m:ss or minutes"),
                )
                .field(Field::text("duration", "Duration").placeholder("1:26:03"))
                .field(Field::toggle("completed", "Completed"))
                .rules_from::<ProgressForm>(),
            Action::delete("delete", "Delete", "/watch-progress/{key}")
                .icon(Icon::Trash2)
                .icon_only()
                .variant(Variant::Destructive)
                .confirm("Delete", Some("Are you sure you would like to do this?"), "Delete"),
        ],
        bulk_actions,
        empty: "No watch progress".to_owned(),
        record_action: Some("edit".to_owned()),
        poll: None,
        select_all: None,
        filters: if live { Vec::new() } else { vec![completed] },
    };
    let add_progress = match active.as_str() {
        "vod" | "episode" => Some(AddProgress {
            url: format!("/playlist-viewers/{}/progress", viewer.id),
            search_url: "/tmdb/search".to_owned(),
            episodes_url: format!("/playlist-viewers/{}/progress/episodes", viewer.id),
            duration_url: format!("/playlist-viewers/{}/progress/duration", viewer.id),
            media_type: if active == "episode" { "tv" } else { "movie" }.to_owned(),
            unavailable: tmdb_client()
                .await?
                .is_none()
                .then(|| lang::get!("Add a TMDB API key in Settings to search titles.")),
        }),
        _ => None,
    };
    Ok(Show {
        title: viewer.name,
        table,
        add_progress,
    }
    .render())
}

fn page_query_search(query: &ProgressQuery) -> Option<String> {
    query.search.clone().filter(|search| !search.trim().is_empty())
}

/// `applySearch()`: the linked titles of the user's library, or the entry's own for unlinked and
/// AIOStreams ones.
fn search_condition(tab: &str, search: &str, user_id: i64) -> db::Condition {
    let channels = || {
        Channel::query()
            .filter(Channel::user_id.eq(user_id))
            .filter(db::any([col("title").contains(search), col("name").contains(search)]))
            .select_column(Channel::id)
    };
    match tab {
        "live" => ViewerWatchProgress::stream_id.is_in(channels()),
        "vod" => db::any([
            ViewerWatchProgress::stream_id.is_in(channels()),
            col("title").contains(search),
        ]),
        "episode" => {
            let series = Series::query()
                .filter(Series::user_id.eq(user_id) & col("name").contains(search))
                .select_column(Series::id);
            let episodes = Episode::query()
                .filter(Episode::user_id.eq(user_id))
                .filter(db::any([
                    col("title").contains(search),
                    Episode::series_id.is_in(series),
                ]))
                .select_column(Episode::id);
            db::any([
                ViewerWatchProgress::stream_id.is_in(episodes),
                col("title").contains(search),
                col("episode_title").contains(search),
            ])
        }
        "dvr_recording" => {
            let recordings = db::table("dvr_recordings")
                .filter(col("user_id").eq(user_id) & col("title").contains(search))
                .select(["id"]);
            ViewerWatchProgress::stream_id.is_in(recordings)
        }
        _ => db::any([col("title").contains(search), col("aio_item_id").contains(search)]),
    }
}

/// The user's entries the ids name (`OwnsViewers`): each through a viewer of the user's.
async fn owned(user: &User, ids: &[i64]) -> laravel::Result<Vec<ViewerWatchProgress>> {
    let entries = ViewerWatchProgress::query()
        .filter(ViewerWatchProgress::id.is_in(ids.iter().copied()))
        .get()
        .await?;
    let mut viewers: Vec<i64> = entries.iter().map(|entry| entry.playlist_viewer_id).collect();
    viewers.dedup();
    for viewer in viewers {
        find(user, viewer).await?;
    }
    Ok(entries)
}

fn keys(input: &Selected) -> Vec<i64> {
    input.keys.iter().filter_map(|key| key.parse().ok()).collect()
}

#[laravel::input]
#[validate(anyone)]
pub struct ProgressForm {
    #[validate(required, label = "Position")]
    position: String,
    duration: Option<String>,
    #[serde(default)]
    completed: bool,
}

/// Edit progress: the position clamped to a known duration (`progressAttributes()`).
pub async fn update(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<ProgressForm>,
) -> laravel::Result<Redirect> {
    let entry = owned(&user, &[id]).await?.into_iter().next().or_abort(404)?;
    let (position, duration) = progress_attributes(&input.position, input.duration.as_deref())?;
    ViewerWatchProgress::query()
        .filter(ViewerWatchProgress::id.eq(entry.id))
        .update_values(
            Values::new()
                .set("position_seconds", position)
                .set("duration_seconds", duration)
                .set("completed", input.completed)
                .set("updated_at", fresh_timestamp().await?),
        )
        .await?;
    toast("success", "Watch progress updated", None)?;
    Ok(Redirect::back())
}

pub async fn destroy(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let entry = owned(&user, &[id]).await?.into_iter().next().or_abort(404)?;
    ViewerWatchProgress::query()
        .filter(ViewerWatchProgress::id.eq(entry.id))
        .delete()
        .await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

pub async fn destroy_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    let entries = owned(&user, &keys(&input)).await?;
    let ids: Vec<i64> = entries.iter().map(|entry| entry.id).collect();
    ViewerWatchProgress::query()
        .filter(ViewerWatchProgress::id.is_in(ids))
        .delete()
        .await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

/// `MarkWatchProgress`: watched completes each entry at its duration (its position kept when
/// the duration is unknown), unwatched restarts it.
async fn mark(user: &User, input: &Selected, watched: bool) -> laravel::Result<Redirect> {
    let entries = owned(user, &keys(input)).await?;
    let ids: Vec<i64> = entries.iter().map(|entry| entry.id).collect();
    let now = fresh_timestamp().await?;
    let selected = || ViewerWatchProgress::query().filter(ViewerWatchProgress::id.is_in(ids.iter().copied()));
    if watched {
        selected()
            .filter(ViewerWatchProgress::duration_seconds.is_not_null())
            .update_values(
                Values::new()
                    .set("completed", true)
                    .set("position_seconds", col("duration_seconds"))
                    .set("updated_at", now),
            )
            .await?;
        selected()
            .filter(ViewerWatchProgress::duration_seconds.is_null())
            .update_values(Values::new().set("completed", true).set("updated_at", now))
            .await?;
    } else {
        selected()
            .update_values(
                Values::new()
                    .set("completed", false)
                    .set("position_seconds", 0)
                    .set("updated_at", now),
            )
            .await?;
    }
    Ok(Redirect::back())
}

pub async fn mark_watched(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    mark(&user, &input, true).await
}

pub async fn mark_unwatched(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    mark(&user, &input, false).await
}

#[cfg(test)]
mod tests {
    use super::{format_seconds, is_timestamp, parse_timestamp};

    #[test]
    fn timestamps_read_and_write_as_the_panel_did() {
        assert_eq!(parse_timestamp("42:09"), 2529);
        assert_eq!(parse_timestamp("1:26:03"), 5163);
        assert_eq!(parse_timestamp("90"), 5400);
        assert_eq!(format_seconds(5163), "1:26:03");
        assert_eq!(format_seconds(0), "0:00");
        assert!(is_timestamp("1:05:09"));
        assert!(!is_timestamp("1:65"));
        assert!(!is_timestamp("1:2:3:4"));
    }
}

/// `progressAttributes()`: the position and duration in seconds, the position clamped to a known
/// duration, or the fields' errors.
fn progress_attributes(position: &str, duration: Option<&str>) -> laravel::Result<(i64, Option<i64>)> {
    let invalid = |field: &str| lang::get!("The :attribute field format is invalid.", attribute = lang::get!(field));
    if !is_timestamp(position.trim()) {
        laravel::validation::invalid!(position => invalid("Position"));
    }
    let duration = duration.map(str::trim).filter(|duration| !duration.is_empty());
    if duration.is_some_and(|duration| !is_timestamp(duration)) {
        laravel::validation::invalid!(duration => invalid("Duration"));
    }
    let duration = duration.map(parse_timestamp).filter(|duration| *duration > 0);
    let mut position = parse_timestamp(position);
    if let Some(duration) = duration {
        position = position.min(duration);
    }
    Ok((position, duration))
}

#[laravel::input]
#[validate(anyone)]
pub struct AddProgressForm {
    #[validate(required, one_of(["movie", "tv"]), label = "Type")]
    media_type: String,
    tmdb_id: Option<i64>,
    season_number: Option<i64>,
    episode_number: Option<i64>,
    #[validate(required, label = "Position")]
    position: String,
    duration: Option<String>,
    #[serde(default)]
    completed: bool,
}

/// Add Progress: the picked movie or episode's progress (`ManualWatchProgressService::record()`).
pub async fn add_progress(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<AddProgressForm>,
) -> laravel::Result<Redirect> {
    let viewer = find(&user, id).await?;
    let Some(tmdb_id) = input.tmdb_id.filter(|id| *id > 0) else {
        laravel::validation::invalid!(tmdb_id => lang::get!("Select a title from the search results"));
    };
    let media_type = manual_progress::MediaType::parse(&input.media_type);
    let series = media_type == manual_progress::MediaType::Tv;
    if series && input.season_number.is_none_or(|season| season < 0) {
        laravel::validation::invalid!(season_number => lang::get!("The :attribute field is required.", attribute = lang::get!("Season")));
    }
    if series && input.episode_number.is_none() {
        laravel::validation::invalid!(episode_number => lang::get!("The :attribute field is required.", attribute = lang::get!("Episode")));
    }
    let (position, duration) = progress_attributes(&input.position, input.duration.as_deref())?;
    let Some(tmdb) = tmdb_client().await? else {
        toast("danger", "Add a TMDB API key in Settings to search titles.", None)?;
        return Ok(Redirect::back());
    };
    let pick = manual_progress::Pick {
        media_type,
        tmdb_id,
        season: input.season_number.filter(|_| series),
        episode: input.episode_number.filter(|_| series),
    };
    match manual_progress::record(&tmdb, &viewer, user.id, pick, position, duration, input.completed).await? {
        Some(recorded) => toast(
            "success",
            "Watch progress added",
            recorded
                .unlinked
                .then(|| lang::get!("Not in this playlist yet - added as unlinked."))
                .as_deref(),
        )?,
        None => toast("danger", "Could not load that title from TMDB", None)?,
    }
    Ok(Redirect::back())
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct PickQuery {
    media_type: Option<String>,
    tmdb_id: Option<i64>,
    season: Option<i64>,
    episode: Option<i64>,
}

/// A series' season's episodes as options (`episodeOptions()`).
pub async fn progress_episodes(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<PickQuery>,
) -> laravel::Result<Json<Vec<resource::Choice>>> {
    find(&user, id).await?;
    let (Some(tmdb), Some(series), Some(season)) = (tmdb_client().await?, query.tmdb_id, query.season) else {
        return Ok(Json(Vec::new()));
    };
    Ok(Json(
        manual_progress::episode_options(&tmdb, series, season)
            .await
            .into_iter()
            .map(|(value, label)| resource::Choice::new(&value, &label))
            .collect(),
    ))
}

#[derive(Serialize)]
pub struct SuggestedDuration {
    duration: Option<String>,
}

/// The pick's runtime as h:mm:ss (`fillSuggestedDuration()`), for the Duration field.
pub async fn progress_duration(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<PickQuery>,
) -> laravel::Result<Json<SuggestedDuration>> {
    find(&user, id).await?;
    let media_type = manual_progress::MediaType::parse(query.media_type.as_deref().unwrap_or_default());
    let series = media_type == manual_progress::MediaType::Tv;
    let (Some(tmdb), Some(tmdb_id)) = (tmdb_client().await?, query.tmdb_id) else {
        return Ok(Json(SuggestedDuration { duration: None }));
    };
    if series && (query.season.is_none() || query.episode.is_none()) {
        return Ok(Json(SuggestedDuration { duration: None }));
    }
    let pick = manual_progress::Pick {
        media_type,
        tmdb_id,
        season: query.season.filter(|_| series),
        episode: query.episode.filter(|_| series),
    };
    let seconds = manual_progress::suggest_duration_seconds(&tmdb, user.id, pick).await?;
    Ok(Json(SuggestedDuration {
        duration: seconds.filter(|seconds| *seconds > 0).map(format_seconds),
    }))
}
