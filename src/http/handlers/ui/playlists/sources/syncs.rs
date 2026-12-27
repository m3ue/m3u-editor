//! A source's sync history: its Sync Runs (`SyncRunResource`, the pipeline's runs with their
//! phase timeline) and its Sync Logs (`PlaylistSyncStatusResource`, each sync's added and
//! removed channels, groups, categories and series, with `LogsRelationManager`'s tabs).

use laravel::auth::Authenticated;
use laravel::db::col;
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel_rust_wayfinder::Page;
use serde::Serialize;
use serde_json::Value;

use super::find;
use crate::http::handlers::ui::resource::list::{AfterDelete, Selected};
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Crumb, Detail, Field, Icon, Row, Stat, SummaryFact, Table, TableFilter, TableQuery,
    TableTab, Tone, Variant, toast,
};
use crate::models::{Playlist, PlaylistSyncStatus, PlaylistSyncStatusLog, SyncRun, SyncRunPhase, User};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, php_date_format};
use laravel::lang;

pub(in crate::http::handlers::ui::playlists) fn routes(route: &mut Router) {
    route.get("/playlists/{record}/sync-runs", runs);
    route.delete("/playlists/{record}/sync-runs", destroy_runs);
    route.get("/playlists/{record}/sync-runs/{run}", run);
    route.delete("/playlists/{record}/sync-runs/{run}", destroy_run);
    route.get("/playlists/{record}/playlist-sync-statuses", statuses);
    route.delete("/playlists/{record}/playlist-sync-statuses", destroy_statuses);
    route.get("/playlists/{record}/playlist-sync-statuses/{status}", status);
    route.delete("/playlists/{record}/playlist-sync-statuses/{status}", destroy_status);
}

/// A list of a source's runs or logs, or its failovers to review.
#[derive(Page)]
#[page("playlists/SyncList")]
pub struct SyncList {
    pub(super) title: String,
    pub(super) breadcrumbs: Vec<Crumb>,
    pub(super) actions: Vec<Action>,
    pub(super) table: Table,
}

/// A run's page: its summary cards and phase timeline.
#[derive(Page)]
#[page("playlists/SyncRun")]
pub struct RunPage {
    title: String,
    breadcrumbs: Vec<Crumb>,
    actions: Vec<Action>,
    stats: Vec<Stat>,
    timeline: Vec<TimelinePhase>,
    /// Still running, so the page reloads itself.
    running: bool,
}

/// A sync log's page: its summary and the items it added and removed.
#[derive(Page)]
#[page("playlists/SyncStatus")]
pub struct StatusPage {
    title: String,
    breadcrumbs: Vec<Crumb>,
    actions: Vec<Action>,
    details: Vec<Detail>,
    table: Table,
}

/// A phase of a run's timeline (`getPhaseTimelineAttribute()`).
#[laravel_rust_wayfinder::typescript]
#[derive(Clone, Debug, Serialize)]
pub struct TimelinePhase {
    phase: String,
    label: String,
    /// `completed`, `running`, `failed`, `skipped` or `pending`.
    status: String,
    duration: Option<String>,
    /// How long it took, for its share of the run's time.
    seconds: Option<u64>,
}

/// The editor's date format and timezone.
async fn dates() -> laravel::Result<(String, TimeZone)> {
    let settings = GeneralSettings::load().await?;
    Ok((
        settings.string("date_format").unwrap_or_else(|| "Y-m-d H:i:s".into()),
        settings.timezone(),
    ))
}

/// `DateFormatService::format()`, or a dash (the columns hold the editor's wall clock, which
/// reads back as UTC).
fn date(at: Option<Timestamp>, format: &str) -> String {
    at.map_or_else(
        || "-".to_owned(),
        |at| php_date_format::format(&at.to_zoned_datetime(TimeZone::UTC), format),
    )
}

/// `formatDuration()`: "2m 13s", or "4.7s" under a minute.
fn duration(seconds: Option<f64>) -> String {
    match seconds {
        None => "-".to_owned(),
        Some(seconds) if seconds >= 60.0 => {
            let total = seconds as i64;
            format!("{}m {}s", total / 60, total % 60)
        }
        Some(seconds) => format!("{}s", (seconds * 10.0).round() / 10.0),
    }
}

/// `getDurationAttribute()`: started to finished (or now), in seconds.
fn run_seconds(run: &SyncRun, timezone: &TimeZone) -> Option<f64> {
    let started = run.started_at?;
    let finished = run.finished_at.unwrap_or_else(|| app_time::now(timezone));
    Some(finished.duration_since(started).as_secs_f64())
}

/// `statusBadgeColor()`.
fn run_tones() -> [(&'static str, Tone); 5] {
    [
        ("completed", Tone::Success),
        ("running", Tone::Warning),
        ("failed", Tone::Danger),
        ("cancelled", Tone::Gray),
        ("*", Tone::Info),
    ]
}

/// `phaseLabel()`.
fn phase_label(phase: Option<&str>) -> String {
    match phase {
        None => "-".to_owned(),
        Some(value) => {
            SyncRunPhase::from_value(value).map_or_else(|| value.to_owned(), |phase| lang::get!(phase.label()))
        }
    }
}

/// An ISO 8601 mark as the editor's wall clock (its offset is the editor's timezone, as the
/// columns' readings are).
fn wall_clock(at: &str) -> Option<Timestamp> {
    format!("{}Z", at.get(..19)?).parse().ok()
}

/// `getPhaseTimelineAttribute()`: each planned phase with its status (the current one running
/// while the run is) and how long it took since the one before it finished.
fn timeline(run: &SyncRun) -> Vec<TimelinePhase> {
    let running = run.is_running();
    let mut previous = run.started_at;
    run.ordered_phases()
        .into_iter()
        .map(|phase| {
            let marked = run.phase_marked_at(phase).and_then(wall_clock);
            let seconds = match (marked, previous) {
                (Some(marked), Some(previous)) => Some(marked.duration_since(previous).as_secs().max(0).unsigned_abs()),
                _ => None,
            };
            let duration = seconds.map(|seconds| {
                if seconds >= 60 {
                    format!("{}m {}s", seconds / 60, seconds % 60)
                } else {
                    format!("{seconds}s")
                }
            });
            if marked.is_some() {
                previous = marked;
            }
            let status = if running && run.current_phase.as_deref() == Some(phase.value().as_str()) {
                "running".to_owned()
            } else {
                run.status_for_phase(phase).to_owned()
            };
            TimelinePhase {
                phase: phase.value(),
                label: lang::get!(phase.label()),
                status,
                duration,
                seconds,
            }
        })
        .collect()
}

/// What started a run, in words.
fn trigger_label(trigger: &str) -> String {
    match trigger {
        "manual_refresh" | "filament_refresh" => lang::get!("Manual"),
        "scheduled_refresh" => lang::get!("Scheduled"),
        "playlist_created" => lang::get!("Source Created"),
        "api_refresh" => lang::get!("API"),
        "auto_retry" => lang::get!("Automatic Retry"),
        other => crate::support::strings::headline(other),
    }
}

/// The run's summary cards: its status, duration, phases and trigger.
fn run_stats(run: &SyncRun, phases: &[TimelinePhase], format: &str, timezone: &TimeZone) -> Vec<Stat> {
    let status_icon = match run.status.as_str() {
        "completed" => Icon::CircleCheck,
        "failed" => Icon::CircleX,
        "running" => Icon::RefreshCw,
        "cancelled" => Icon::CircleMinus,
        _ => Icon::Clock,
    };
    let status_note = run
        .progress_message
        .clone()
        .filter(|message| !message.is_empty() && matches!(run.status.as_str(), "running" | "failed"))
        .unwrap_or_else(|| {
            lang::get!(
                "Current phase: :phase",
                phase = phase_label(run.current_phase.as_deref())
            )
        });
    let done = phases.iter().filter(|phase| phase.status == "completed").count();
    let skipped = phases.iter().filter(|phase| phase.status == "skipped").count();
    let finished = match run.finished_at {
        Some(_) => lang::get!("Finished :date", date = date(run.finished_at, format)),
        None => String::new(),
    };
    vec![
        Stat {
            label: lang::get!("Status"),
            value: lang::get!(&crate::support::strings::headline(&run.status)),
            description: status_note,
            icon: status_icon,
        },
        Stat {
            label: lang::get!("Duration"),
            value: duration(run_seconds(run, timezone)),
            description: finished,
            icon: Icon::Clock,
        },
        Stat {
            label: lang::get!("Phases"),
            value: format!("{done} / {}", phases.len()),
            description: if skipped > 0 {
                lang::get!(":count skipped", count = skipped)
            } else {
                lang::get!("Completed")
            },
            icon: Icon::Layers,
        },
        Stat {
            label: lang::get!("Trigger"),
            value: trigger_label(&run.trigger),
            description: lang::get!("Started :date", date = date(run.started_at, format)),
            icon: Icon::Zap,
        },
    ]
}

/// The source the sync pages belong to, in their breadcrumbs.
pub(super) fn source_crumb(playlist: &Playlist) -> Crumb {
    Crumb::new(playlist.name.clone(), format!("/playlists/{}", playlist.id))
}

pub(super) fn back_to_playlist(playlist: &Playlist) -> Action {
    Action::visit("back", "Back to Source", format!("/playlists/{}", playlist.id))
        .icon(Icon::ArrowLeft)
        .variant(Variant::Outline)
}

/// A list's query, newest first unless another order is asked for.
fn newest_first(query: TableQuery) -> TableQuery {
    TableQuery {
        sort: query.sort.clone().or_else(|| Some("created_at".to_owned())),
        direction: query.direction.or(Some(resource::Direction::Desc)),
        ..query
    }
}

fn keys(input: &Selected) -> Vec<i64> {
    input.keys.iter().filter_map(|key| key.parse().ok()).collect()
}

/// The source's runs, newest first, reloaded every few seconds.
pub async fn runs(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<TableQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    let playlist = find(&user, id).await?;
    let (format, timezone) = dates().await?;
    let (runs, sort, pagination) = resource::paginate(
        SyncRun::query().filter(SyncRun::playlist_id.eq(playlist.id)),
        &newest_first(query),
        &[],
        &["created_at", "trigger", "status"],
        "id",
    )
    .await?;
    let rows = runs
        .iter()
        .map(|run| {
            Row::new(run.id.to_string())
                .cell("created_at", date(run.created_at, &format))
                .cell("trigger", trigger_label(&run.trigger))
                .cell("status", run.status.clone())
                .cell("current_phase", phase_label(run.current_phase.as_deref()))
                .cell("duration", duration(run_seconds(run, &timezone)))
                .cell("finished_at", date(run.finished_at, &format))
                .actions(&["delete", "view"])
        })
        .collect();
    let base = format!("/playlists/{}/sync-runs", playlist.id);
    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::text("created_at", "Started").sortable().toggleable(),
            Column::badge("trigger", "Trigger")
                .colors(&[("*", Tone::Gray)])
                .sortable()
                .toggleable(),
            Column::badge("status", "Status")
                .colors(&run_tones())
                .sortable()
                .toggleable(),
            Column::text("current_phase", "Phase").toggleable(),
            Column::text("duration", "Duration").toggleable(),
            Column::text("finished_at", "Finished").toggleable(),
        ],
        rows,
        search: None,
        searchable: false,
        sort,
        pagination,
        header_actions: Vec::new(),
        row_actions: vec![
            Action::delete("delete", "Delete", format!("{base}/{{key}}"))
                .icon_only()
                .confirm("Delete", Some("Are you sure you would like to do this?"), "Delete"),
            Action::visit("view", "View", format!("{base}/{{key}}"))
                .icon(Icon::Eye)
                .icon_only(),
        ],
        bulk_actions: vec![Action::delete("delete", "Delete selected", base.clone()).confirm(
            "Delete selected",
            Some("Are you sure you would like to do this?"),
            "Delete",
        )],
        record_action: None,
        poll: Some(5),
        select_all: None,
        filters: Vec::new(),
        empty: lang::get!("No sync runs"),
    };
    Ok(SyncList {
        title: lang::get!("Sync Runs"),
        breadcrumbs: vec![source_crumb(&playlist)],
        actions: vec![back_to_playlist(&playlist)],
        table,
    }
    .render())
}

async fn find_run(playlist: &Playlist, id: i64) -> laravel::Result<SyncRun> {
    SyncRun::query()
        .filter(SyncRun::id.eq(id) & SyncRun::playlist_id.eq(playlist.id))
        .first()
        .await?
        .or_abort(404)
}

/// A run's page (`ViewSyncRun`).
pub async fn run(
    Authenticated(user): Authenticated<User>,
    Params((id, run_id)): Params<(i64, i64)>,
) -> laravel::Result<laravel::inertia::Page> {
    let playlist = find(&user, id).await?;
    let run = find_run(&playlist, run_id).await?;
    let (format, timezone) = dates().await?;
    let base = format!("/playlists/{}/sync-runs", playlist.id);
    let phases = timeline(&run);
    Ok(RunPage {
        title: date(run.created_at, &format),
        breadcrumbs: vec![
            source_crumb(&playlist),
            Crumb::new(lang::get!("Sync Runs"), base.clone()),
        ],
        actions: vec![
            Action::visit("back", "Back to Sync Runs", base.clone())
                .icon(Icon::ArrowLeft)
                .variant(Variant::Outline),
            Action::delete("delete", "Delete", format!("{base}/{}?to=index", run.id)).confirm(
                "Delete",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        ],
        stats: run_stats(&run, &phases, &format, &timezone),
        timeline: phases,
        running: run.is_running(),
    }
    .render())
}

async fn delete_runs(playlist: &Playlist, ids: Vec<i64>) -> laravel::Result<()> {
    SyncRun::query()
        .filter(SyncRun::playlist_id.eq(playlist.id) & SyncRun::id.is_in(ids))
        .delete()
        .await?;
    Ok(())
}

pub async fn destroy_run(
    Authenticated(user): Authenticated<User>,
    Params((id, run_id)): Params<(i64, i64)>,
    Query(after): Query<AfterDelete>,
) -> laravel::Result<Redirect> {
    let playlist = find(&user, id).await?;
    delete_runs(&playlist, vec![run_id]).await?;
    toast("success", "Deleted", None)?;
    Ok(match after.to.as_deref() {
        Some("index") => Redirect::to(format!("/playlists/{}/sync-runs", playlist.id)),
        _ => Redirect::back(),
    })
}

pub async fn destroy_runs(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    let playlist = find(&user, id).await?;
    delete_runs(&playlist, keys(&input)).await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

/// The log tabs (`setupTabs()`): each kind of item, added or removed.
const LOG_TABS: [(&str, &str, &str, &str); 8] = [
    ("added_channels", "Added Channels", "channel", "added"),
    ("removed_channels", "Removed Channels", "channel", "removed"),
    ("added_groups", "Added Groups", "group", "added"),
    ("removed_groups", "Removed Groups", "group", "removed"),
    ("added_categories", "Added Categories", "category", "added"),
    ("removed_categories", "Removed Categories", "category", "removed"),
    ("added_series", "Added Series", "series", "added"),
    ("removed_series", "Removed Series", "series", "removed"),
];

/// A sync's status (`sync_stats.status`, success when there's none).
fn sync_status(stats: Option<&Value>) -> String {
    stats
        .and_then(|stats| stats.get("status"))
        .and_then(Value::as_str)
        .unwrap_or("success")
        .to_owned()
}

fn status_tones() -> [(&'static str, Tone); 3] {
    [
        ("success", Tone::Success),
        ("canceled", Tone::Warning),
        ("*", Tone::Info),
    ]
}

/// The source's sync logs, newest first, with how many of each kind each one added and removed.
pub async fn statuses(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<TableQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    let playlist = find(&user, id).await?;
    let (format, _) = dates().await?;
    let (statuses, sort, pagination) = resource::paginate(
        PlaylistSyncStatus::query().filter(PlaylistSyncStatus::playlist_id.eq(playlist.id)),
        &newest_first(query.clone()),
        &["name"],
        &["created_at", "name"],
        "id",
    )
    .await?;
    let ids: Vec<i64> = statuses.iter().map(|status| status.id).collect();
    // Every log's (sync, type, status) counted in one query
    let counts: Vec<(i64, String, String, i64)> = laravel::db::table("playlist_sync_status_logs")
        .select(["playlist_sync_status_id", "type", "status"])
        .add_select([laravel::db::raw!("count(*)").alias("aggregate")])
        .filter(col("playlist_sync_status_id").is_in(ids))
        .group_by(["playlist_sync_status_id", "type", "status"])
        .get::<(i64, String, String, i64)>()
        .await?;
    let count = |sync: i64, kind: &str, state: &str| {
        counts
            .iter()
            .find(|(id, found_kind, found_state, _)| *id == sync && found_kind == kind && found_state == state)
            .map_or(0, |(.., count)| *count)
    };
    let rows = statuses
        .iter()
        .map(|status| {
            let mut row = Row::new(status.id.to_string())
                .cell("created_at", date(status.created_at, &format))
                .cell("name", status.name.clone())
                .cell("status", sync_status(status.sync_stats.as_ref()))
                .actions(&["delete", "view"]);
            for (name, _, kind, state) in LOG_TABS {
                row = row.cell(&format!("{name}_count"), count(status.id, kind, state));
            }
            row
        })
        .collect();
    let mut columns = vec![
        Column::text("created_at", "Synced").sortable().toggleable(),
        Column::text("name", "Source Name").sortable().toggleable(),
        Column::badge("status", "Status").colors(&status_tones()).toggleable(),
    ];
    columns.extend(
        LOG_TABS
            .iter()
            .map(|(name, label, ..)| Column::text(&format!("{name}_count"), label).toggleable()),
    );
    let base = format!("/playlists/{}/playlist-sync-statuses", playlist.id);
    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns,
        rows,
        search: query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: Vec::new(),
        row_actions: vec![
            Action::delete("delete", "Delete", format!("{base}/{{key}}"))
                .icon_only()
                .confirm("Delete", Some("Delete this sync log?"), "Delete now"),
            Action::visit("view", "View", format!("{base}/{{key}}"))
                .icon(Icon::Eye)
                .icon_only(),
        ],
        bulk_actions: vec![Action::delete("delete", "Delete selected", base.clone()).confirm(
            "Delete selected",
            Some("Are you sure you would like to do this?"),
            "Delete",
        )],
        record_action: None,
        poll: None,
        select_all: None,
        filters: Vec::new(),
        empty: lang::get!("No sync logs"),
    };
    Ok(SyncList {
        title: lang::get!("Sync Logs"),
        breadcrumbs: vec![source_crumb(&playlist)],
        actions: vec![back_to_playlist(&playlist)],
        table,
    }
    .render())
}

#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct LogQuery {
    search: Option<String>,
    sort: Option<String>,
    direction: Option<resource::Direction>,
    #[default = 1]
    #[validate(min_value(1))]
    page: usize,
    #[serde(rename = "activeTab")]
    active_tab: Option<String>,
    content_type: Option<String>,
}

async fn find_status(playlist: &Playlist, id: i64) -> laravel::Result<PlaylistSyncStatus> {
    PlaylistSyncStatus::query()
        .filter(PlaylistSyncStatus::id.eq(id) & PlaylistSyncStatus::playlist_id.eq(playlist.id))
        .first()
        .await?
        .or_abort(404)
}

/// A log's `meta` as "key: value" lines (the `SyncStats` column), a list or object as JSON.
/// A meta value as text, or None when it's empty (null, blank, or a rating of 0).
fn meta_text(meta: &Value, key: &str) -> Option<String> {
    let text = match meta.get(key)? {
        Value::String(text) => text.trim().to_owned(),
        Value::Null | Value::Array(_) | Value::Object(_) => return None,
        other => other.to_string(),
    };
    (!text.is_empty() && !(key.starts_with("rating") && (text == "0" || text == "0.0"))).then_some(text)
}

/// What a logged item's details show of it, in order (the rest of a channel's columns are
/// internal bookkeeping).
const META_FACTS: [(&str, &str); 18] = [
    ("stream_id", "Stream ID"),
    ("source_id", "Source ID"),
    ("series_id", "Series ID"),
    ("channel", "Channel Number"),
    ("group", "Group"),
    ("name", "Name"),
    ("title", "Title"),
    ("epg_channel_id", "EPG Channel ID"),
    ("station_id", "Station ID"),
    ("container_extension", "Container"),
    ("year", "Year"),
    ("rating", "Rating"),
    ("catchup", "Catchup"),
    ("tmdb_id", "TMDB ID"),
    ("imdb_id", "IMDb ID"),
    ("tvdb_id", "TVDB ID"),
    ("source_added_at", "Added by Provider"),
    ("enabled", "Enabled"),
];

/// A logged item's poster or logo, when it had one.
fn meta_image(meta: &Value) -> Option<String> {
    ["logo_internal", "logo", "cover", "cover_big", "stream_icon"]
        .iter()
        .find_map(|key| meta_text(meta, key))
        .filter(|url| url.starts_with("http") || url.starts_with('/'))
}

/// The item's second line: its group and year.
fn meta_line(meta: &Value) -> String {
    [meta_text(meta, "group"), meta_text(meta, "year")]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
}

/// The row's "Details" button; each row draws its own (`details_action`).
fn details_action_base() -> Action {
    Action::post("details", "Details", "")
        .icon(Icon::Eye)
        .icon_only()
        .view_only()
}

/// A logged item's details: its image, the fields worth knowing, and its stream URL to copy.
fn details_action(name: &str, meta: &Value) -> Action {
    let facts: Vec<SummaryFact> = META_FACTS
        .iter()
        .filter(|(key, _)| !(*key == "name" || *key == "title") || meta_text(meta, key).as_deref() != Some(name))
        .filter_map(|(key, label)| meta_text(meta, key).map(|value| SummaryFact::new(label, value)))
        .collect();
    let url = meta_text(meta, "url_custom").or_else(|| meta_text(meta, "url"));
    details_action_base().confirm(name, None, "Close").field(Field::summary(
        "summary",
        meta_image(meta),
        meta_text(meta, "group"),
        Vec::new(),
        meta_text(meta, "plot"),
        facts,
        url.map(|url| SummaryFact::new("Stream URL", url)),
    ))
}

/// A sync log's page (`ViewPlaylistSyncStatus`), with its items by tab (`LogsRelationManager`).
pub async fn status(
    Authenticated(user): Authenticated<User>,
    Params((id, status_id)): Params<(i64, i64)>,
    Query(query): Query<LogQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    let playlist = find(&user, id).await?;
    let status = find_status(&playlist, status_id).await?;
    let (format, _) = dates().await?;
    let stats = status.sync_stats.as_ref();
    let stat = |key: &str| stats.and_then(|stats| stats.get(key)).filter(|value| !value.is_null());
    let state = sync_status(stats);
    let status_tone = status_tones()
        .into_iter()
        .find(|(value, _)| *value == state)
        .map_or(Tone::Info, |(_, tone)| tone);

    let content_types = vec![
        Choice::new("live", &lang::get!("Live")),
        Choice::new("vod", &lang::get!("VOD")),
        Choice::new("series", &lang::get!("Series")),
    ];
    let filter = TableFilter::new(
        "content_type",
        "Content Type",
        content_types,
        query.content_type.clone(),
    );
    let content_type = filter.value.clone();
    let scope = || {
        let mut logs =
            PlaylistSyncStatusLog::query().filter(PlaylistSyncStatusLog::playlist_sync_status_id.eq(status.id));
        if let Some(content_type) = &content_type {
            logs = logs.filter(PlaylistSyncStatusLog::content_type.eq(content_type.clone()));
        }
        logs
    };
    let mut tabs = Vec::new();
    for (name, label, kind, change) in LOG_TABS {
        let count = scope()
            .filter(PlaylistSyncStatusLog::kind.eq(kind) & PlaylistSyncStatusLog::status.eq(change))
            .count()
            .await? as i64;
        tabs.push(TableTab::new(name, label, None, Some(count)));
    }
    let active = query
        .active_tab
        .clone()
        .filter(|tab| LOG_TABS.iter().any(|(name, ..)| name == tab))
        .unwrap_or_else(|| LOG_TABS[0].0.to_owned());
    let (_, _, kind, change) = LOG_TABS
        .iter()
        .find(|(name, ..)| *name == active)
        .copied()
        .unwrap_or(LOG_TABS[0]);
    let table_query = TableQuery {
        search: query.search.clone(),
        sort: query.sort.clone(),
        direction: query.direction,
        page: query.page,
    };
    let (logs, sort, pagination) = resource::paginate(
        scope().filter(PlaylistSyncStatusLog::kind.eq(kind) & PlaylistSyncStatusLog::status.eq(change)),
        &table_query,
        &["name", "type", "status"],
        &["name", "content_type", "type", "status"],
        "id",
    )
    .await?;
    let content_label = |value: &str| match value {
        "live" => lang::get!("Live"),
        "vod" => lang::get!("VOD"),
        "series" => lang::get!("Series"),
        other => other.to_owned(),
    };
    let rows = logs
        .into_iter()
        .map(|log| {
            let line = meta_line(&log.meta);
            let row = Row::new(log.id.to_string())
                .cell("image", meta_image(&log.meta))
                .cell("name", log.name.clone())
                .action(details_action(&log.name, &log.meta))
                .actions(&["details"]);
            let row = if line.is_empty() {
                row
            } else {
                row.description("name", line)
            };
            row.cell("content_type", log.content_type.as_deref().map(content_label))
                .cell("type", log.kind)
                .cell("status", log.status)
                .unselectable()
        })
        .collect();
    let table = Table {
        tabs,
        active_tab: Some(active),
        columns: vec![
            Column::image("image", "Image").toggleable(),
            Column::text("name", "Item Name").sortable().toggleable(),
            Column::badge("content_type", "Content Type")
                .colors(&[
                    (lang::get!("VOD").as_str(), Tone::Info),
                    (lang::get!("Series").as_str(), Tone::Warning),
                    ("*", Tone::Primary),
                ])
                .sortable()
                .toggleable(),
            Column::badge("type", "Type")
                .colors(&[("group", Tone::Gray), ("category", Tone::Warning), ("*", Tone::Primary)])
                .sortable()
                .toggleable(),
            Column::badge("status", "Status")
                .colors(&[
                    ("added", Tone::Success),
                    ("removed", Tone::Danger),
                    ("*", Tone::Primary),
                ])
                .sortable()
                .toggleable(),
        ],
        rows,
        search: table_query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: Vec::new(),
        row_actions: vec![details_action_base()],
        bulk_actions: Vec::new(),
        record_action: Some("details".to_owned()),
        poll: None,
        select_all: None,
        filters: vec![filter],
        empty: lang::get!("No sync logs"),
    };

    let base = format!("/playlists/{}/playlist-sync-statuses", playlist.id);
    let text = |value: Option<&Value>, fallback: &str| {
        value.map_or_else(
            || fallback.to_owned(),
            |value| match value {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            },
        )
    };
    Ok(StatusPage {
        title: date(status.created_at, &format),
        breadcrumbs: vec![
            source_crumb(&playlist),
            Crumb::new(lang::get!("Sync Logs"), base.clone()),
        ],
        actions: vec![
            Action::visit("back", "Back to Sync Statuses", base.clone())
                .icon(Icon::ArrowLeft)
                .variant(Variant::Outline),
            Action::delete("delete", "Delete", format!("{base}/{}?to=index", status.id)).confirm(
                "Delete",
                Some("Delete this sync log?"),
                "Delete now",
            ),
        ],
        details: vec![
            Detail::text("Source name", status.name.clone()),
            Detail::text("Sync time", text(stat("time_rounded"), "-")),
            Detail::text("Synced at", date(status.created_at, &format)),
            Detail::badge("Status", state, status_tone),
            Detail::text("Message", text(stat("message"), "N/A")),
        ],
        table,
    }
    .render())
}

async fn delete_statuses(playlist: &Playlist, ids: Vec<i64>) -> laravel::Result<()> {
    PlaylistSyncStatus::query()
        .filter(PlaylistSyncStatus::playlist_id.eq(playlist.id) & PlaylistSyncStatus::id.is_in(ids))
        .delete()
        .await?;
    Ok(())
}

pub async fn destroy_status(
    Authenticated(user): Authenticated<User>,
    Params((id, status_id)): Params<(i64, i64)>,
    Query(after): Query<AfterDelete>,
) -> laravel::Result<Redirect> {
    let playlist = find(&user, id).await?;
    delete_statuses(&playlist, vec![status_id]).await?;
    toast("success", "Deleted", None)?;
    Ok(match after.to.as_deref() {
        Some("index") => Redirect::to(format!("/playlists/{}/playlist-sync-statuses", playlist.id)),
        _ => Redirect::back(),
    })
}

pub async fn destroy_statuses(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    let playlist = find(&user, id).await?;
    delete_statuses(&playlist, keys(&input)).await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}
