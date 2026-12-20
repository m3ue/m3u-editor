//! Cached Downloads (`CachedContentFileResource`): the VOD and episodes downloaded to the cache
//! disk, with the stats widget (`CachedContentStatsOverview`), their progress, details and
//! errors, and Retry, Cancel, Keep and the deletes, alone or on a selection.

use laravel::auth::Authenticated;
use laravel::db::{self, col};
use laravel::model::update;
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel_rust_wayfinder::Page;
use serde_json::json;

use crate::http::handlers::ui::resource::list::{Selected, since};
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Field, Icon, Row, Stat, Table, TableFilter, Tone, toast,
};
use crate::models::{CachedContentFile, Playlist, User};
use crate::support::numbers::{file_size, number_format};
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, lang, php_cache, php_date_format, storage};

/// The page's routes.
pub(super) fn routes(route: &mut Router) {
    route.get("/cached-downloads", index);
    route.post("/cached-downloads/keep", keep_selected);
    route.post("/cached-downloads/retry", retry_selected);
    route.post("/cached-downloads/cancel", cancel_selected);
    route.delete("/cached-downloads", destroy_selected);
    route.post("/cached-downloads/{record}/keep", keep);
    route.post("/cached-downloads/{record}/retry", retry);
    route.post("/cached-downloads/{record}/cancel", cancel);
    route.delete("/cached-downloads/{record}", destroy);
}

/// The downloads.
#[derive(Page)]
#[page("cached-downloads/Index")]
pub struct Index {
    stats: Vec<Stat>,
    table: Table,
}

const STATUSES: [(&str, &str); 4] = [
    ("pending", "Pending"),
    ("downloading", "Downloading"),
    ("completed", "Completed"),
    ("failed", "Failed"),
];

/// `CachedContentFileStatus::getLabel()`.
fn status_label(status: &str) -> String {
    STATUSES
        .iter()
        .find(|(value, _)| *value == status)
        .map_or_else(|| status.to_owned(), |(_, label)| lang::get(label))
}

fn in_flight(file: &CachedContentFile) -> bool {
    matches!(file.status.as_str(), "pending" | "downloading")
}

/// `canAccess()`: caching is on in Settings.
pub(in crate::http::handlers::ui) async fn access() -> laravel::Result<GeneralSettings> {
    let settings = GeneralSettings::load().await?;
    laravel::abort_if(!crate::proxy::cached::is_enabled(&settings), 403)?;
    Ok(settings)
}

/// `getEloquentQuery()`: every file for an admin, else the user's own (`ownedBy()`).
fn visible(user: &User) -> db::Builder<CachedContentFile> {
    let query = CachedContentFile::query();
    if user.is_admin {
        query
    } else {
        query.filter(CachedContentFile::user_id.eq(user.id))
    }
}

async fn find(user: &User, id: i64) -> laravel::Result<CachedContentFile> {
    visible(user).find(id).await?.or_abort(404)
}

/// `getContentLabel()`: the title, else what the row is (`episode: tmdb 1 S1E2`).
fn content_label(file: &CachedContentFile) -> String {
    if let Some(title) = file.title.as_deref().filter(|title| !title.is_empty()) {
        return title.to_owned();
    }
    let tmdb = file
        .tmdb_id
        .as_deref()
        .filter(|id| !id.is_empty() && *id != "0")
        .unwrap_or("?");
    let season = file
        .season_number
        .map(|season| format!(" S{season}"))
        .unwrap_or_default();
    let episode = file
        .episode_number
        .map(|episode| format!("E{episode}"))
        .unwrap_or_default();
    format!("{}: tmdb {tmdb}{season}{episode}", file.content_type)
}

/// `ArrQueueMonitor::formatBytes()`.
fn format_bytes(bytes: i64) -> String {
    if bytes <= 0 {
        return "-".to_owned();
    }
    let bytes = bytes as f64;
    if bytes >= 1_073_741_824.0 {
        format!("{} GB", number_format(bytes / 1_073_741_824.0, 2))
    } else if bytes >= 1_048_576.0 {
        format!("{} MB", number_format(bytes / 1_048_576.0, 2))
    } else {
        format!("{} KB", number_format(bytes / 1_024.0, 2))
    }
}

/// `getProgressLabel()`: what's downloaded of what's expected, else the size or status.
fn progress_label(file: &CachedContentFile) -> Option<String> {
    match file.status.as_str() {
        "pending" => Some(if file.source == "arr" {
            lang::get("Waiting on Radarr/Sonarr")
        } else {
            status_label("pending")
        }),
        "downloading" => {
            let downloaded = file.bytes_downloaded.unwrap_or(0);
            if downloaded <= 0 {
                return None;
            }
            match file.bytes_expected.filter(|expected| *expected > 0) {
                Some(expected) => Some(format!("{} / {}", format_bytes(downloaded), format_bytes(expected))),
                None => Some(format_bytes(downloaded)),
            }
        }
        status => {
            let size = if status == "completed" {
                file.file_size_bytes.or(file.bytes_downloaded)
            } else {
                file.bytes_downloaded
            };
            Some(match size.filter(|size| *size > 0) {
                Some(size) => format_bytes(size),
                None => status_label(status),
            })
        }
    }
}

/// `getProgressPercent()`.
fn progress_percent(file: &CachedContentFile) -> i64 {
    if file.status == "completed" {
        return 100;
    }
    let downloaded = file.bytes_downloaded.unwrap_or(0);
    let expected = file.bytes_expected.unwrap_or(0);
    if downloaded <= 0 || expected <= 0 {
        return 0;
    }
    ((downloaded as f64 / expected as f64) * 100.0).floor().min(100.0) as i64
}

/// Whether a download hasn't moved for 30 seconds (its columns hold the editor's wall clock).
fn stalled(file: &CachedContentFile, now: Timestamp, timezone: &TimeZone) -> bool {
    file.last_progress_at
        .is_some_and(|at| app_time::from_wall_clock(at, timezone).as_second() < now.as_second() - 30)
}

/// `formatEtaSeconds()`.
fn format_eta(seconds: i64) -> String {
    let pair = |big: i64, big_unit: &str, small: i64, small_unit: &str| {
        if small > 0 {
            format!("{big}{big_unit} {small}{small_unit}")
        } else {
            format!("{big}{big_unit}")
        }
    };
    if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 3_600 {
        pair(seconds / 60, "m", seconds % 60, "s")
    } else if seconds < 86_400 {
        pair(seconds / 3_600, "h", seconds % 3_600 / 60, "m")
    } else {
        pair(seconds / 86_400, "d", seconds % 86_400 / 3_600, "h")
    }
}

/// `getEtaLabel()`: while it downloads and moves, how long the rest takes at its rate.
fn eta_label(file: &CachedContentFile, now: Timestamp, timezone: &TimeZone) -> Option<String> {
    if file.status != "downloading" {
        return None;
    }
    let rate = file.bytes_per_second.unwrap_or(0);
    let downloaded = file.bytes_downloaded.unwrap_or(0);
    let expected = file.bytes_expected?;
    if rate <= 0 || expected <= downloaded || stalled(file, now, timezone) {
        return None;
    }
    let seconds = (expected - downloaded + rate - 1) / rate;
    (seconds > 0).then(|| format_eta(seconds))
}

/// `resolveMimeType()`.
fn mime_type(path: &str) -> &'static str {
    let extension = std::path::Path::new(path)
        .extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_lowercase();
    match extension.as_str() {
        "mp4" | "m4v" => "video/mp4",
        "mkv" => "video/x-matroska",
        "avi" => "video/x-msvideo",
        "webm" => "video/webm",
        _ => "video/mp2t",
    }
}

/// `resolveStorageDisk()`.
fn disk(file: &CachedContentFile) -> &str {
    file.disk.as_deref().filter(|disk| !disk.is_empty()).unwrap_or("cache")
}

/// `->dateTime()`: the wall clock as Filament shows it.
fn date_time(at: Option<Timestamp>, placeholder: &str) -> String {
    at.map_or_else(
        || lang::get(placeholder),
        |at| php_date_format::format(&at.to_zoned_datetime(TimeZone::UTC), "M j, Y H:i:s"),
    )
}

fn type_label(kind: &str) -> String {
    match kind {
        "movie" => lang::get("VOD"),
        "episode" => lang::get("Episode"),
        other => {
            let mut chars = other.chars();
            chars
                .next()
                .map(|first| first.to_uppercase().collect::<String>() + chars.as_str())
                .unwrap_or_default()
        }
    }
}

/// The row's "View error" dialog.
fn error_action(file: &CachedContentFile) -> Action {
    Action::post("view_error", "View error", "")
        .icon(Icon::TriangleAlert)
        .view_only()
        .confirm("Download failure", None, "Close")
        .field(Field::display(
            "last_failed_at",
            "Last failed",
            date_time(file.last_failed_at, "never"),
        ))
        .field(Field::display(
            "failure_count",
            "Total failures",
            file.failure_count.to_string(),
        ))
        .field(Field::display(
            "last_error_message",
            "Error message",
            file.last_error_message
                .clone()
                .unwrap_or_else(|| lang::get("No error message recorded.")),
        ))
}

/// The row's "View Details" (`infolist()`): its content, file and activity.
async fn details_action(
    user: &User,
    file: &CachedContentFile,
    playlist: Option<&str>,
    groups: &[String],
    now: Timestamp,
    timezone: &TimeZone,
) -> Action {
    let shown = |value: Option<String>| {
        value
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "-".to_owned())
    };
    let mut action = Action::post("view", "View Details", "")
        .icon(Icon::Eye)
        .icon_only()
        .view_only()
        .confirm(&content_label(file), None, "Close")
        .field(Field::display("title", "Title", content_label(file)))
        .field(Field::display("content_type", "Type", type_label(&file.content_type)))
        .field(Field::display("status", "Status", status_label(&file.status)))
        .field(Field::display(
            "managed_by",
            "Source",
            lang::get(if file.managed_by.is_none() { "Manual" } else { "Auto" }),
        ))
        .field(Field::display(
            "playlist",
            "Playlist",
            shown(playlist.map(str::to_owned)),
        ));
    if let Some(season) = file.season_number {
        action = action.field(Field::display("season_number", "Season", season.to_string()));
    }
    if let Some(episode) = file.episode_number {
        action = action.field(Field::display("episode_number", "Episode", episode.to_string()));
    }
    action = action
        .field(Field::display("tmdb_id", "TMDB ID", shown(file.tmdb_id.clone())))
        .field(Field::display("tvdb_id", "TVDB ID", shown(file.tvdb_id.clone())));
    if let Some(quality) = file.quality.clone().filter(|quality| !quality.trim().is_empty()) {
        action = action.field(Field::display("quality", "Quality", quality));
    }
    if file.managed_by.as_deref() == Some(crate::media::cached_content_dispatch::MANAGED_BY_GROUP) {
        action = action.field(Field::display(
            "dynamic_groups",
            "Dynamic Groups",
            shown(Some(groups.join(", "))),
        ));
    }
    action = action.field(Field::display(
        "last_played_at",
        "Last played",
        date_time(file.last_played_at, "Never"),
    ));

    // File
    let path = file.file_path.clone().filter(|path| !path.is_empty());
    let format = path.as_deref().and_then(|path| {
        let extension = std::path::Path::new(path).extension()?.to_str()?;
        Some(format!("{} ({})", extension.to_uppercase(), mime_type(path)))
    });
    action = action
        .field(Field::display("format", "Format", shown(format)))
        .field(Field::display("size", "Size", shown(progress_label(file))));
    if file.status == "completed" && path.is_some() {
        let present = crate::proxy::cached::on_disk(file.disk.as_deref(), path.as_deref());
        action = action.field(Field::display(
            "file_present",
            "File on disk",
            lang::get(if present { "Yes" } else { "No" }),
        ));
    }
    action = action
        .field(Field::display("disk", "Disk", disk(file).to_owned()))
        .field(Field::display(
            "file_path",
            "File path",
            path.clone().unwrap_or_else(|| lang::get("Not written yet")),
        ));
    if user.is_admin
        && let Some(path) = &path
        && let Some(root) = storage::disk_root(disk(file))
    {
        action = action.field(Field::display(
            "absolute_path",
            "Full path",
            root.join(path).to_string_lossy().into_owned(),
        ));
    }
    action = action.field(Field::display("uuid", "UUID", file.uuid.to_string()));

    // Activity
    action = action
        .field(Field::display("created_at", "Queued", date_time(file.created_at, "-")))
        .field(Field::display(
            "updated_at",
            "Last Activity",
            file.updated_at
                .map_or_else(|| "-".to_owned(), |at| since(at, now, timezone)),
        ));
    if file.status == "downloading" {
        let rate = file.bytes_per_second.unwrap_or(0);
        action = action
            .field(Field::display(
                "bytes_per_second",
                "Speed",
                if rate > 0 {
                    format!("{}/s", format_bytes(rate))
                } else {
                    "-".to_owned()
                },
            ))
            .field(Field::display("eta", "ETA", shown(eta_label(file, now, timezone))));
    }
    action = action
        .field(Field::display(
            "last_verified_at",
            "Last verified",
            date_time(file.last_verified_at, "never"),
        ))
        .field(Field::display(
            "last_failed_at",
            "Last failed",
            date_time(file.last_failed_at, "never"),
        ))
        .field(Field::display(
            "failure_count",
            "Total failures",
            file.failure_count.to_string(),
        ));
    if let Some(error) = file.last_error_message.clone().filter(|error| !error.trim().is_empty()) {
        action = action.field(Field::display("last_error_message", "Error message", error));
    }
    action
}

#[derive(db::FromRow)]
struct Totals {
    completed: i64,
    completed_movies: i64,
    completed_episodes: i64,
    storage_bytes: i64,
    auto_bytes: i64,
    downloading: i64,
    pending: i64,
    failed: i64,
}

/// `CachedContentStatsOverview::getStats()`, over the table's query.
async fn stats(user: &User, status: Option<&str>, kind: Option<&str>) -> laravel::Result<Vec<Stat>> {
    // The widget's `selectRaw()` sums: the builder has no conditional aggregates
    let mut query = db::table("cached_content_files").select([
        db::raw!("COUNT(CASE WHEN status = 'completed' THEN 1 END)").alias("completed"),
        db::raw!("COUNT(CASE WHEN status = 'completed' AND content_type = 'movie' THEN 1 END)")
            .alias("completed_movies"),
        db::raw!("COUNT(CASE WHEN status = 'completed' AND content_type = 'episode' THEN 1 END)")
            .alias("completed_episodes"),
        db::raw!("COALESCE(SUM(CASE WHEN status = 'completed' THEN file_size_bytes END), 0)::bigint")
            .alias("storage_bytes"),
        db::raw!(
            "COALESCE(SUM(CASE WHEN status = 'completed' AND managed_by IS NOT NULL THEN file_size_bytes END), 0)::bigint"
        )
        .alias("auto_bytes"),
        db::raw!("COUNT(CASE WHEN status = 'downloading' THEN 1 END)").alias("downloading"),
        db::raw!("COUNT(CASE WHEN status = 'pending' AND source <> 'arr' THEN 1 END)").alias("pending"),
        db::raw!("COUNT(CASE WHEN status = 'failed' THEN 1 END)").alias("failed"),
    ]);
    if !user.is_admin {
        query = query.filter(col("user_id").eq(user.id));
    }
    if let Some(status) = status {
        query = query.filter(col("status").eq(status.to_owned()));
    }
    if let Some(kind) = kind {
        query = query.filter(col("content_type").eq(kind.to_owned()));
    }
    let totals: Totals = query.first::<Totals>().await?.or_abort(500)?;
    let count = |value: i64| number_format(value as f64, 0);
    let in_progress = totals.downloading + totals.pending;
    Ok(vec![
        Stat {
            label: lang::get("Cached"),
            value: count(totals.completed),
            description: lang::trans(
                ":movies movies · :episodes episodes",
                &[
                    ("movies", &count(totals.completed_movies)),
                    ("episodes", &count(totals.completed_episodes)),
                ],
            ),
            icon: Icon::Film,
        },
        Stat {
            label: lang::get("Storage Used"),
            value: file_size(totals.storage_bytes, 1),
            description: lang::trans(
                "Auto :auto · Manual :manual",
                &[
                    ("auto", &file_size(totals.auto_bytes, 1)),
                    ("manual", &file_size(totals.storage_bytes - totals.auto_bytes, 1)),
                ],
            ),
            icon: Icon::HardDrive,
        },
        Stat {
            label: lang::get("In Progress"),
            value: count(in_progress),
            description: lang::trans(
                ":downloading downloading · :pending pending",
                &[
                    ("downloading", &count(totals.downloading)),
                    ("pending", &count(totals.pending)),
                ],
            ),
            icon: Icon::Download,
        },
        Stat {
            label: lang::get("Failed"),
            value: count(totals.failed),
            description: lang::get(if totals.failed > 0 {
                "Filter by Failed status to review them"
            } else {
                "Nothing has failed"
            }),
            icon: Icon::TriangleAlert,
        },
    ])
}

/// The table's query, with its filters.
#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct DownloadQuery {
    search: Option<String>,
    sort: Option<String>,
    direction: Option<resource::Direction>,
    #[default = 1]
    #[validate(min_value(1))]
    page: usize,
    status: Option<String>,
    content_type: Option<String>,
}

pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<DownloadQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    let settings = access().await?;
    let timezone = settings.timezone();
    let filters = vec![
        TableFilter::new(
            "status",
            "Status",
            STATUSES
                .iter()
                .map(|(value, label)| Choice::new(value, &lang::get(label)))
                .collect(),
            query.status.clone(),
        ),
        TableFilter::new(
            "content_type",
            "Type",
            vec![
                Choice::new("movie", &lang::get("VOD")),
                Choice::new("episode", &lang::get("Episode")),
            ],
            query.content_type.clone(),
        ),
    ];
    let mut builder = visible(&user);
    if let Some(status) = filters[0].value.clone() {
        builder = builder.filter(CachedContentFile::status.eq(status));
    }
    if let Some(kind) = filters[1].value.clone() {
        builder = builder.filter(CachedContentFile::content_type.eq(kind));
    }
    let stats = stats(&user, filters[0].value.as_deref(), filters[1].value.as_deref()).await?;

    // Every 5 seconds while a download of the editor's own is on its way, else every minute
    let active = visible(&user)
        .filter(CachedContentFile::status.is_in(vec!["pending", "downloading"]))
        .filter(CachedContentFile::source.ne("arr"))
        .count()
        .await?
        > 0;
    let table_query = resource::TableQuery {
        search: query.search.clone(),
        sort: query.sort.clone().or_else(|| Some("updated_at".to_owned())),
        direction: query.direction.or(Some(resource::Direction::Desc)),
        page: query.page,
    };
    let (files, sort, pagination) = resource::paginate(
        builder,
        &table_query,
        &["title", "tmdb_id", "tvdb_id"],
        &["updated_at"],
        "id",
    )
    .await?;

    let playlists: std::collections::HashMap<i64, String> = Playlist::query()
        .filter(Playlist::id.is_in(files.iter().filter_map(|file| file.playlist_id).collect::<Vec<_>>()))
        .get()
        .await?
        .into_iter()
        .map(|playlist| (playlist.id, playlist.name))
        .collect();
    let group_names: Vec<(i64, String)> = db::table("cached_content_file_dynamic_groups")
        .join(
            "dynamic_groups",
            col("dynamic_groups.id").eq(col("cached_content_file_dynamic_groups.dynamic_group_id")),
        )
        .select([
            "cached_content_file_dynamic_groups.cached_content_file_id",
            "dynamic_groups.name",
        ])
        .filter(
            col("cached_content_file_dynamic_groups.cached_content_file_id")
                .is_in(files.iter().map(|file| file.id).collect::<Vec<_>>()),
        )
        .get()
        .await?;
    let now = Timestamp::now();
    let mut rows = Vec::with_capacity(files.len());
    for file in files {
        let playlist = file.playlist_id.and_then(|id| playlists.get(&id)).cloned();
        let groups: Vec<String> = group_names
            .iter()
            .filter(|(id, _)| *id == file.id)
            .map(|(_, name)| name.clone())
            .collect();
        let mut actions = Vec::new();
        if file.status == "failed" {
            actions.extend(["view_error", "retry"]);
        }
        if in_flight(&file) {
            actions.push("cancel");
        }
        if file.managed_by.is_some() {
            actions.push("keep");
        }
        actions.extend(["delete_cache", "view"]);
        let source_tooltip = match file.managed_by.as_deref() {
            Some(crate::media::cached_content_dispatch::MANAGED_BY_GROUP) => Some(lang::get(
                "Cached by a dynamic group. Removed after it leaves the group unless you keep it.",
            )),
            Some(crate::media::cached_content_dispatch::MANAGED_BY_PREFETCH) => Some(lang::get(
                "Prefetched ahead of playback. Removed after the playlist's prefetch keep days without playback unless you keep it.",
            )),
            _ => None,
        };
        let mut title = content_label(&file);
        if title.chars().count() > 60 {
            title = format!("{}...", title.chars().take(60).collect::<String>());
        }
        let details = details_action(&user, &file, playlist.as_deref(), &groups, now, &timezone).await;
        let mut row = Row::new(file.id.to_string())
            .action(details)
            .action(error_action(&file))
            .cell("title", title)
            .cell("content_type", type_label(&file.content_type))
            .cell(
                "managed_by",
                lang::get(if file.managed_by.is_none() { "Manual" } else { "Auto" }),
            )
            .cell("status", status_label(&file.status))
            .cell("progress", progress_percent(&file))
            .cell("size", json!(progress_label(&file)))
            .cell("eta", json!(eta_label(&file, now, &timezone)))
            .cell("failure_count", file.failure_count)
            .cell("playlist", json!(playlist))
            .cell("updated_at", json!(file.updated_at.map(|at| since(at, now, &timezone))))
            .actions(&actions);
        if let Some(tooltip) = source_tooltip {
            row = row.tooltip("managed_by", tooltip);
        }
        if file.status == "failed"
            && let Some(error) = file.last_error_message.clone().filter(|error| !error.is_empty())
        {
            row = row.tooltip("status", error);
        }
        rows.push(row);
    }

    let status_colors: Vec<(String, Tone)> = [
        ("pending", Tone::Info),
        ("downloading", Tone::Warning),
        ("completed", Tone::Success),
        ("failed", Tone::Danger),
    ]
    .into_iter()
    .map(|(status, tone)| (status_label(status), tone))
    .collect();
    let status_colors: Vec<(&str, Tone)> = status_colors
        .iter()
        .map(|(label, tone)| (label.as_str(), *tone))
        .collect();
    let (vod, episode, manual, auto) = (
        lang::get("VOD"),
        lang::get("Episode"),
        lang::get("Manual"),
        lang::get("Auto"),
    );
    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::text("title", "Title"),
            Column::badge("content_type", "Type").colors(&[
                (vod.as_str(), Tone::Info),
                (episode.as_str(), Tone::Primary),
                ("*", Tone::Gray),
            ]),
            Column::badge("managed_by", "Source").colors(&[(manual.as_str(), Tone::Gray), (auto.as_str(), Tone::Warning)]),
            Column::badge("status", "Status").colors(&status_colors),
            Column::progress("progress", "Progress"),
            Column::text("size", "Size"),
            Column::text("eta", "ETA"),
            Column::text("failure_count", "Failures").toggleable().hidden(),
            Column::text("playlist", "Playlist").toggleable(),
            Column::text("updated_at", "Last Activity").sortable(),
        ],
        rows,
        search: table_query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: Vec::new(),
        row_actions: vec![
            Action::group(
                "menu",
                "Actions",
                vec![
                    Action::post("view_error", "View error", "").icon(Icon::TriangleAlert),
                    Action::post("retry", "Retry download", "/cached-downloads/{key}/retry")
                        .icon(Icon::RefreshCw)
                        .confirm("Retry this download?", Some("Queue this download again."), "Retry"),
                    Action::post("cancel", "Cancel download", "/cached-downloads/{key}/cancel")
                        .icon(Icon::CircleX)
                        .confirm(
                            "Cancel this download?",
                            Some("Stops the transfer within a few seconds and removes the entry and any partial file."),
                            "Cancel download",
                        ),
                    Action::post("keep", "Keep", "/cached-downloads/{key}/keep").icon(Icon::LockOpen),
                    Action::delete("delete_cache", "Delete cache", "/cached-downloads/{key}").confirm(
                        "Delete this cached file?",
                        Some("Removes the cached file. Playback will use the provider again."),
                        "Delete",
                    ),
                ],
            )
            .icon(Icon::Ellipsis)
            .icon_only(),
            Action::post("view", "View Details", "").icon(Icon::Eye).icon_only(),
        ],
        bulk_actions: vec![
            Action::post("keep", "Keep selected", "/cached-downloads/keep").icon(Icon::LockOpen),
            Action::post("retry", "Retry selected", "/cached-downloads/retry")
                .icon(Icon::RefreshCw)
                .confirm(
                    "Retry selected downloads?",
                    Some("Queue every failed download in the selection again. Other rows are skipped."),
                    "Retry selected",
                ),
            Action::post("cancel", "Cancel selected", "/cached-downloads/cancel")
                .icon(Icon::CircleX)
                .confirm(
                    "Cancel selected downloads?",
                    Some("Stops every pending or downloading transfer in the selection and removes those entries. Other rows are skipped."),
                    "Cancel selected",
                ),
            Action::delete("delete", "Delete selected", "/cached-downloads").confirm(
                "Delete selected cached files?",
                Some("Removes every selected entry and its file. Downloads still in progress are stopped."),
                "Delete selected",
            ),
        ],
        record_action: Some("view".to_owned()),
        poll: Some(if active { 5 } else { 60 }),
        select_all: None,
        filters,
        empty: lang::get("No cache activity yet"),
    };
    Ok(Index { stats, table }.render())
}

/// `deleteCachedFile()`: an Arr's search for it stopped, an in-flight download told to stop,
/// then its file and row deleted.
async fn delete_file(file: CachedContentFile) -> laravel::Result<()> {
    if file.source == "arr" {
        crate::media::arr_failback::unmonitor(&file).await;
    }
    if in_flight(&file) {
        // Pending too: a worker may claim it between this read and the delete
        php_cache::put(
            &crate::media::cached_content_attempt::cancellation_key(file.id),
            &json!(true),
            48 * 3_600,
        )
        .await;
    }
    if let Some(path) = file.file_path.as_deref().filter(|path| !path.is_empty()) {
        let _ = laravel::storage::disk(disk(&file))?.delete(path).await;
    }
    file.delete().await?;
    Ok(())
}

/// `keep()`: an auto-cached file made manual, so retention never removes it.
async fn keep_file(file: &CachedContentFile) -> laravel::Result<bool> {
    if file.managed_by.is_none() {
        return Ok(false);
    }
    update!(CachedContentFile::query().filter(CachedContentFile::id.eq(file.id)) {
        managed_by: None,
        updated_at: Some(crate::http::handlers::ui::resource::list::fresh_timestamp().await?),
    })
    .await?;
    Ok(true)
}

/// `retryCachedFile()`: a failed download queued again.
async fn retry_file(file: &CachedContentFile, timezone: &TimeZone) -> laravel::Result<bool> {
    if file.status != "failed" {
        return Ok(false);
    }
    crate::media::cached_content_dispatch::retry(file, timezone).await
}

pub async fn keep(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    access().await?;
    keep_file(&find(&user, id).await?).await?;
    toast(
        "success",
        "Kept",
        Some(&lang::get("Automatic cleanup will no longer remove this file.")),
    )?;
    Ok(Redirect::back())
}

pub async fn retry(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let settings = access().await?;
    if retry_file(&find(&user, id).await?, &settings.timezone()).await? {
        toast("success", "Retry queued", None)?;
    } else {
        toast(
            "error",
            "Could not retry",
            Some(&lang::get(
                "The source movie or episode no longer exists, or caching is disabled.",
            )),
        )?;
    }
    Ok(Redirect::back())
}

pub async fn cancel(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    access().await?;
    delete_file(find(&user, id).await?).await?;
    toast("success", "Download cancelled", None)?;
    Ok(Redirect::back())
}

pub async fn destroy(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    access().await?;
    delete_file(find(&user, id).await?).await?;
    toast("success", "Cached file deleted", None)?;
    Ok(Redirect::back())
}

/// The selected files the user may act on (`filterToOwnedRecords()`).
async fn selected(user: &User, input: &Selected) -> laravel::Result<Vec<CachedContentFile>> {
    let ids: Vec<i64> = input.keys.iter().filter_map(|key| key.parse().ok()).collect();
    visible(user).filter(CachedContentFile::id.is_in(ids)).get().await
}

/// "1 file" or ":count files", by the PHP's pair of strings.
fn counted(count: usize, one: &str, many: &str) -> String {
    if count == 1 {
        lang::get(one)
    } else {
        lang::trans(many, &[("count", &count.to_string())])
    }
}

pub async fn keep_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    access().await?;
    let mut kept = 0;
    for file in selected(&user, &input).await? {
        if keep_file(&file).await? {
            kept += 1;
        }
    }
    toast(
        "success",
        &counted(kept, "Kept 1 file", "Kept :count files"),
        Some(&lang::get("Automatic cleanup will no longer remove these files.")),
    )?;
    Ok(Redirect::back())
}

pub async fn retry_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    let settings = access().await?;
    let timezone = settings.timezone();
    let (mut retried, mut skipped) = (0, 0);
    for file in selected(&user, &input).await? {
        if retry_file(&file, &timezone).await? {
            retried += 1;
        } else {
            skipped += 1;
        }
    }
    let body = (skipped > 0).then(|| {
        lang::trans(
            ":skipped row(s) skipped (not Failed, or no source resolvable).",
            &[("skipped", &skipped.to_string())],
        )
    });
    toast(
        "success",
        &counted(retried, "Retry queued for 1 row", "Retry queued for :count rows"),
        body.as_deref(),
    )?;
    Ok(Redirect::back())
}

pub async fn cancel_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    access().await?;
    let (mut cancelled, mut skipped) = (0, 0);
    for file in selected(&user, &input).await? {
        if !in_flight(&file) {
            skipped += 1;
            continue;
        }
        delete_file(file).await?;
        cancelled += 1;
    }
    let body = (skipped > 0).then(|| {
        lang::trans(
            ":skipped row(s) skipped (not in-flight).",
            &[("skipped", &skipped.to_string())],
        )
    });
    toast(
        "success",
        &counted(cancelled, "Cancelled 1 download", "Cancelled :count downloads"),
        body.as_deref(),
    )?;
    Ok(Redirect::back())
}

pub async fn destroy_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    access().await?;
    let mut count = 0;
    for file in selected(&user, &input).await? {
        delete_file(file).await?;
        count += 1;
    }
    toast(
        "success",
        &counted(count, "Deleted 1 cached file", "Deleted :count cached files"),
        None,
    )?;
    Ok(Redirect::back())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_etas_as_the_resource_does() {
        assert_eq!(format_eta(45), "45s");
        assert_eq!(format_eta(120), "2m");
        assert_eq!(format_eta(125), "2m 5s");
        assert_eq!(format_eta(3_660), "1h 1m");
        assert_eq!(format_eta(90_000), "1d 1h");
        assert_eq!(format_eta(86_400), "1d");
    }

    #[test]
    fn formats_bytes_as_the_queue_monitor_does() {
        assert_eq!(format_bytes(0), "-");
        assert_eq!(format_bytes(512), "0.50 KB");
        assert_eq!(format_bytes(1_572_864), "1.50 MB");
        assert_eq!(format_bytes(2_147_483_648), "2.00 GB");
    }
}
