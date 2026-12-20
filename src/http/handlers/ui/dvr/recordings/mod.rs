//! DVR Recordings (`DvrRecordingResource`): the recordings (every user's for an admin), live
//! while one records, with Retry Post-Processing, Cancel, Reprocess Comskip, Download, the
//! deletes and Generate NFO files. The recording's page is in `view`.

pub(super) mod view;

use std::collections::HashMap;

use laravel::auth::Authenticated;
use laravel::db::{self, col};
use laravel::model::model;
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel_rust_wayfinder::Page;
use serde_json::json;

use crate::http::handlers::ui::resource::list::{AfterDelete, Selected};
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Icon, Row, Stat, Table, TableFilter, Tone, Variant, toast,
};
use crate::models::User;
use crate::support::numbers::number_format;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, carbon, lang, php_date_format};

/// The recordings' pages.
pub(super) fn routes(route: &mut Router) {
    route.get("/dvr-recordings", index);
    route.post("/dvr-recordings/nfo", nfo_selected);
    route.delete("/dvr-recordings", destroy_selected);
    route.get("/dvr-recordings/{record}", view::show);
    route.get("/dvr-recordings/{record}/download", download);
    route.post("/dvr-recordings/{record}/retry", retry);
    route.post("/dvr-recordings/{record}/cancel", cancel);
    route.post("/dvr-recordings/{record}/comskip", comskip);
    route.delete("/dvr-recordings/{record}", destroy);
}

/// `DvrRecordingStatus`: each status with its label and color.
pub(in crate::http::handlers::ui) const STATUSES: [(&str, &str, Tone); 7] = [
    ("scheduled", "Scheduled", Tone::Info),
    ("recording", "Recording", Tone::Warning),
    ("post_processing", "Post Processing", Tone::Warning),
    ("completed", "Completed", Tone::Success),
    ("purged", "Purged", Tone::Gray),
    ("failed", "Failed", Tone::Danger),
    ("cancelled", "Cancelled", Tone::Gray),
];

/// `DvrRecordingStatus::getLabel()`.
pub(in crate::http::handlers::ui) fn status_label(status: &str) -> String {
    STATUSES
        .iter()
        .find(|(value, ..)| *value == status)
        .map_or_else(|| status.to_owned(), |(_, label, _)| lang::get(label))
}

/// The status labels' colors, for a badge column.
pub(in crate::http::handlers::ui) fn status_colors() -> Vec<(String, Tone)> {
    STATUSES
        .iter()
        .map(|(_, label, tone)| (lang::get(label), *tone))
        .collect()
}

/// A recording, with the columns the pages read.
#[model(table = "dvr_recordings")]
pub(in crate::http::handlers::ui) struct Recording {
    pub id: i64,
    pub user_id: i64,
    pub dvr_setting_id: i64,
    pub channel_id: Option<i64>,
    pub playlist_auth_id: Option<i64>,
    pub status: String,
    pub title: String,
    pub subtitle: Option<String>,
    pub description: Option<String>,
    pub season: Option<i16>,
    pub episode: Option<i16>,
    pub scheduled_start: Timestamp,
    pub scheduled_end: Timestamp,
    pub actual_start: Option<Timestamp>,
    pub actual_end: Option<Timestamp>,
    pub duration_seconds: Option<i32>,
    pub file_path: Option<String>,
    pub file_size_bytes: Option<i64>,
    pub error_message: Option<String>,
    pub epg_programme_data: Option<serde_json::Value>,
    pub post_processing_step: Option<String>,
    pub created_at: Option<Timestamp>,
}

impl Recording {
    /// `hasFilePath()`: a completed recording with a file.
    pub(in crate::http::handlers::ui) fn has_file(&self) -> bool {
        self.status == "completed"
            && self
                .file_path
                .as_deref()
                .is_some_and(|path| !path.is_empty() && path != "0")
    }

    /// The row and header actions it offers.
    pub(super) fn offered(&self) -> Vec<&'static str> {
        let mut actions = vec!["view"];
        if self.status == "failed" {
            actions.push("retry");
        }
        if matches!(self.status.as_str(), "scheduled" | "recording") {
            actions.push("cancel");
        }
        if self.has_file() {
            actions.extend(["comskip", "download"]);
        }
        actions.push("delete");
        actions
    }
}

/// `canAccess()`: the DVR is on and the user may use it.
pub(in crate::http::handlers::ui) fn access(user: &User) -> laravel::Result<()> {
    laravel::abort_if(
        !(crate::xtream::features::dvr_enabled()
            && crate::xtream::features::proxy_integration_enabled()
            && user.has_permission("use_dvr")),
        403,
    )
}

/// `getEloquentQuery()`: every recording for an admin, else the user's own.
pub(super) fn visible(user: &User) -> db::Builder<Recording> {
    let query = Recording::query();
    if user.is_admin {
        query
    } else {
        query.filter(Recording::user_id.eq(user.id))
    }
}

pub(super) async fn find(user: &User, id: i64) -> laravel::Result<Recording> {
    access(user)?;
    visible(user).find(id).await?.or_abort(404)
}

/// `gmdate('H:i:s', $state)`, else a dash.
pub(in crate::http::handlers::ui) fn duration(seconds: Option<i32>) -> String {
    match seconds.filter(|seconds| *seconds > 0) {
        Some(seconds) => format!(
            "{:02}:{:02}:{:02}",
            seconds / 3600 % 24,
            seconds / 60 % 60,
            seconds % 60
        ),
        None => "-".to_owned(),
    }
}

/// `formatFileSize()`: GB from a gigabyte, else MB, or a dash.
fn file_size(bytes: Option<i64>) -> String {
    match bytes.filter(|bytes| *bytes > 0) {
        Some(bytes) if bytes >= 1024 * 1024 * 1024 => {
            format!("{} GB", number_format(bytes as f64 / 1024.0 / 1024.0 / 1024.0, 1))
        }
        Some(bytes) => format!("{} MB", number_format(bytes as f64 / 1024.0 / 1024.0, 1)),
        None => "-".to_owned(),
    }
}

/// `->since()` for an instant: how long ago, or how long until.
fn relative(at: Timestamp, now: Timestamp) -> String {
    if at <= now {
        format!("{} ago", carbon::diff_for_humans(at, now))
    } else {
        format!("{} from now", carbon::diff_for_humans(now, at))
    }
}

/// `dvrSetting->owner()->name`: each setting's playlist, else custom playlist, else merged
/// playlist, by name.
pub(crate) async fn owner_names(setting_ids: Vec<i64>) -> laravel::Result<HashMap<i64, String>> {
    #[derive(db::FromRow)]
    struct Owners {
        id: i64,
        playlist: Option<String>,
        custom: Option<String>,
        merged: Option<String>,
    }
    let owners: Vec<Owners> = db::table("dvr_settings as s")
        .left_join("playlists as p", col("p.id").eq(col("s.playlist_id")))
        .left_join("custom_playlists as c", col("c.id").eq(col("s.custom_playlist_id")))
        .left_join("merged_playlists as m", col("m.id").eq(col("s.merged_playlist_id")))
        .select([
            col("s.id").into(),
            col("p.name").alias("playlist"),
            col("c.name").alias("custom"),
            col("m.name").alias("merged"),
        ] as [db::Selection; 4])
        .filter(col("s.id").is_in(setting_ids))
        .get()
        .await?;
    Ok(owners
        .into_iter()
        .filter_map(|owner| Some((owner.id, owner.playlist.or(owner.custom).or(owner.merged)?)))
        .collect())
}

/// Each id's name in a table.
pub(in crate::http::handlers::ui) async fn names(
    table: &str,
    column: &str,
    ids: Vec<i64>,
) -> laravel::Result<HashMap<i64, String>> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<(i64, Option<String>)> = db::table(table)
        .select(["id", column])
        .filter(col("id").is_in(ids))
        .get()
        .await?;
    Ok(rows.into_iter().filter_map(|(id, name)| Some((id, name?))).collect())
}

/// The recordings.
#[derive(Page)]
#[page("dvr-recordings/Index")]
pub struct Index {
    stats: Vec<Stat>,
    table: Table,
}

#[derive(db::FromRow)]
struct Totals {
    scheduled: i64,
    recording: i64,
    post_processing: i64,
    completed: i64,
    storage_bytes: i64,
    failed: i64,
}

/// The stat cards above the table, over every recording the user can see.
async fn stats(user: &User, timezone: &TimeZone, date_format: &str) -> laravel::Result<Vec<Stat>> {
    // Conditional aggregates, which the builder can't express, in one pass over the table
    let mut query = db::table("dvr_recordings").select([
        db::raw!("COUNT(CASE WHEN status = 'scheduled' THEN 1 END)").alias("scheduled"),
        db::raw!("COUNT(CASE WHEN status = 'recording' THEN 1 END)").alias("recording"),
        db::raw!("COUNT(CASE WHEN status = 'post_processing' THEN 1 END)").alias("post_processing"),
        db::raw!("COUNT(CASE WHEN status = 'completed' THEN 1 END)").alias("completed"),
        db::raw!("COALESCE(SUM(CASE WHEN status = 'completed' THEN file_size_bytes END), 0)::bigint")
            .alias("storage_bytes"),
        db::raw!("COUNT(CASE WHEN status = 'failed' THEN 1 END)").alias("failed"),
    ]);
    if !user.is_admin {
        query = query.filter(col("user_id").eq(user.id));
    }
    let totals: Totals = query.first::<Totals>().await?.or_abort(500)?;
    let next = visible(user)
        .filter(Recording::status.eq("scheduled"))
        .order_by(Recording::scheduled_start.asc())
        .first()
        .await?;
    let count = |value: i64| number_format(value as f64, 0);
    Ok(vec![
        Stat {
            label: lang::get("Upcoming"),
            value: count(totals.scheduled),
            description: match next {
                Some(next) => lang::trans(
                    "Next: :title at :date",
                    &[
                        ("title", &next.title),
                        (
                            "date",
                            &php_date_format::format(
                                &next.scheduled_start.to_zoned_datetime(timezone.clone()),
                                date_format,
                            ),
                        ),
                    ],
                ),
                None => lang::get("Nothing scheduled"),
            },
            icon: Icon::CalendarClock,
        },
        Stat {
            label: lang::get("Recording Now"),
            value: count(totals.recording),
            description: if totals.post_processing > 0 {
                lang::trans(":count post processing", &[("count", &count(totals.post_processing))])
            } else {
                lang::get("Nothing post processing")
            },
            icon: Icon::Video,
        },
        Stat {
            label: lang::get("Library"),
            value: count(totals.completed),
            description: lang::trans(
                "Using :size",
                &[("size", &crate::support::numbers::file_size(totals.storage_bytes, 1))],
            ),
            icon: Icon::HardDrive,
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
pub struct RecordingQuery {
    search: Option<String>,
    sort: Option<String>,
    direction: Option<resource::Direction>,
    #[default = 1]
    #[validate(min_value(1))]
    page: usize,
    status: Option<String>,
    user_id: Option<String>,
    playlist_auth_id: Option<String>,
    has_error: Option<String>,
    has_file: Option<String>,
}

/// The columns the table sorts by.
const SORTABLE: &[&str] = &[
    "title",
    "status",
    "scheduled_start",
    "scheduled_end",
    "duration_seconds",
    "file_size_bytes",
    "created_at",
];

pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<RecordingQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    access(&user)?;
    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    let date_format = settings.string("date_format").unwrap_or_else(|| "Y-m-d H:i:s".into());

    // The filters offer the users and guests the user can see (PHP's offered every one)
    let owners: Vec<Choice> = if user.is_admin {
        User::query()
            .order_by(User::name.asc())
            .get()
            .await?
            .into_iter()
            .map(|owner| Choice::new(&owner.id.to_string(), &owner.name))
            .collect()
    } else {
        vec![Choice::new(&user.id.to_string(), &user.name)]
    };
    let mut guests = db::table("playlist_auths")
        .select(["id", "name"])
        .order_by(col("name").asc());
    if !user.is_admin {
        guests = guests.filter(col("user_id").eq(user.id));
    }
    let guests: Vec<(i64, String)> = guests.get().await?;
    let yes_no = || vec![Choice::new("1", &lang::get("Yes")), Choice::new("0", &lang::get("No"))];
    let filters = vec![
        TableFilter::new(
            "status",
            "Status",
            STATUSES
                .iter()
                .map(|(value, label, _)| Choice::new(value, &lang::get(label)))
                .collect(),
            query.status.clone(),
        ),
        TableFilter::new("user_id", "Owner", owners, query.user_id.clone()),
        TableFilter::new(
            "playlist_auth_id",
            "Guest",
            guests
                .into_iter()
                .map(|(id, name)| Choice::new(&id.to_string(), &name))
                .collect(),
            query.playlist_auth_id.clone(),
        ),
        TableFilter::new("has_error", "Has Error", yes_no(), query.has_error.clone()),
        TableFilter::new("has_file", "Has File", yes_no(), query.has_file.clone()),
    ];

    let mut builder = visible(&user);
    if let Some(status) = filters[0].value.clone() {
        builder = builder.filter(Recording::status.eq(status));
    }
    if let Some(owner) = filters[1].value.as_deref().and_then(|id| id.parse::<i64>().ok()) {
        builder = builder.filter(Recording::user_id.eq(owner));
    }
    if let Some(guest) = filters[2].value.as_deref().and_then(|id| id.parse::<i64>().ok()) {
        builder = builder.filter(Recording::playlist_auth_id.eq(guest));
    }
    for (filter, column) in [(&filters[3], "error_message"), (&filters[4], "file_path")] {
        match filter.value.as_deref() {
            Some("1") => builder = builder.filter(col(column).is_not_null()),
            Some("0") => builder = builder.filter(col(column).is_null()),
            _ => {}
        }
    }
    // The search reads the title, the channel's title and the owner's name
    if let Some(search) = query
        .search
        .as_deref()
        .map(str::trim)
        .filter(|search| !search.is_empty())
    {
        let channels = db::table("channels")
            .select(["id"])
            .filter(col("title").contains(search));
        let users = db::table("users").select(["id"]).filter(col("name").contains(search));
        builder = builder.filter(db::any([
            col("title").contains(search),
            col("channel_id").is_in(channels),
            col("user_id").is_in(users),
        ]));
    }
    // Recording and post-processing first, then scheduled, each the latest first
    builder = builder
        .order_by(db::raw!(
            "CASE WHEN status IN ('recording', 'post_processing') THEN 1 WHEN status = 'scheduled' THEN 2 ELSE 3 END"
        ))
        .order_by(Recording::scheduled_start.desc());

    // Every 3 seconds while one records or post-processes, else every 15
    let active = Recording::query()
        .filter(Recording::status.is_in(vec!["recording", "post_processing"]))
        .exists()
        .await?;
    let table_query = resource::TableQuery {
        search: query.search.clone(),
        sort: query.sort.clone(),
        direction: query.direction,
        page: query.page,
    };
    let (recordings, sort, pagination) = resource::paginate(builder, &table_query, &[], SORTABLE, "id").await?;

    let channels = names(
        "channels",
        "title",
        recordings.iter().filter_map(|recording| recording.channel_id).collect(),
    )
    .await?;
    let users = names(
        "users",
        "name",
        recordings.iter().map(|recording| recording.user_id).collect(),
    )
    .await?;
    let auths = names(
        "playlist_auths",
        "name",
        recordings
            .iter()
            .filter_map(|recording| recording.playlist_auth_id)
            .collect(),
    )
    .await?;
    let playlists = owner_names(recordings.iter().map(|recording| recording.dvr_setting_id).collect()).await?;
    let now = Timestamp::now();
    let tooltip = |at: Timestamp| php_date_format::format(&at.to_zoned_datetime(timezone.clone()), &date_format);

    let rows = recordings
        .into_iter()
        .map(|recording| {
            // The column holds the editor's wall clock, which reads back as UTC
            let created = recording
                .created_at
                .map(|at| php_date_format::format(&at.to_zoned_datetime(TimeZone::UTC), &date_format));
            let row = Row::new(recording.id.to_string())
                .cell("title", recording.title.clone())
                .description("title", recording.subtitle.clone().unwrap_or_default())
                .cell("status", status_label(&recording.status))
                .cell("channel", json!(recording.channel_id.and_then(|id| channels.get(&id))))
                .cell("playlist", json!(playlists.get(&recording.dvr_setting_id)))
                .cell("owner", json!(users.get(&recording.user_id)))
                .cell(
                    "guest",
                    recording
                        .playlist_auth_id
                        .and_then(|id| auths.get(&id).cloned())
                        .unwrap_or_else(|| "-".to_owned()),
                )
                .cell("scheduled_start", relative(recording.scheduled_start, now))
                .tooltip("scheduled_start", tooltip(recording.scheduled_start))
                .cell("scheduled_end", relative(recording.scheduled_end, now))
                .tooltip("scheduled_end", tooltip(recording.scheduled_end))
                .cell("duration_seconds", duration(recording.duration_seconds))
                .cell("file_size_bytes", file_size(recording.file_size_bytes))
                .cell("created_at", json!(created));
            let row = match recording.error_message.clone().filter(|error| !error.is_empty()) {
                Some(error) if recording.status == "failed" => row.tooltip("status", error),
                _ => row,
            };
            // A recording plays while it records and once it's done (`play`'s `visible()`)
            if matches!(recording.status.as_str(), "recording" | "completed") {
                row.actions(&["play", "delete", "view"])
            } else {
                row.actions(&["delete", "view"])
            }
        })
        .collect();

    let status_colors = status_colors();
    let status_colors: Vec<(&str, Tone)> = status_colors
        .iter()
        .map(|(label, tone)| (label.as_str(), *tone))
        .collect();
    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::text("title", "Title").sortable(),
            Column::badge("status", "Status").colors(&status_colors).sortable(),
            Column::text("channel", "Channel"),
            Column::text("playlist", "Playlist").toggleable(),
            Column::text("owner", "Owner").toggleable(),
            Column::text("guest", "Guest").toggleable(),
            Column::text("scheduled_start", "Scheduled start").sortable(),
            Column::text("scheduled_end", "Scheduled end").sortable().hidden(),
            Column::text("duration_seconds", "Duration").sortable().toggleable(),
            Column::text("file_size_bytes", "Size").sortable().toggleable(),
            Column::text("created_at", "Created at").sortable().hidden(),
        ],
        rows,
        search: table_query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: Vec::new(),
        // The rest of a recording's actions are on its page
        row_actions: vec![
            Action::play("play", "Watch", "/player/items/dvr-recording/{key}"),
            Action::delete("delete", "Delete", "/dvr-recordings/{key}")
                .icon_only()
                .confirm(
                    "Delete DVR Recording",
                    Some("Are you sure you want to delete this recording? The file on disk and any linked VOD entry will also be removed."),
                    "Delete",
                ),
            Action::visit("view", "View", "/dvr-recordings/{key}")
                .icon(Icon::Eye)
                .icon_only(),
        ],
        bulk_actions: vec![Action::group(
            "bulk",
            "Bulk actions",
            vec![
                Action::post("nfo", "Generate NFO files", "/dvr-recordings/nfo")
                    .icon(Icon::FileText)
                    .confirm(
                        "Generate NFO files",
                        Some("Queue NFO sidecar generation for the selected recordings. Existing NFO files with identical content are skipped."),
                        "Confirm",
                    ),
                Action::delete("delete", "Delete selected", "/dvr-recordings").confirm(
                    "Delete selected",
                    Some("Are you sure you would like to do this?"),
                    "Delete",
                ),
            ],
        )],
        record_action: Some("view".to_owned()),
        poll: Some(if active { 3 } else { 15 }),
        select_all: None,
        filters,
        empty: "No DVR recordings".to_owned(),
    };
    let stats = stats(&user, &timezone, &date_format).await?;
    Ok(Index { stats, table }.render())
}

/// A recording's actions on its page: those `offered`.
pub(super) fn actions(offered: &[&str]) -> Vec<Action> {
    let mut actions = Vec::new();
    let offers = |name: &str| offered.contains(&name);
    if offers("view") {
        actions.push(Action::visit("view", "View", "/dvr-recordings/{key}").icon(Icon::Eye));
    }
    if offers("retry") {
        actions.push(
            Action::post("retry", "Retry Post-Processing", "/dvr-recordings/{key}/retry")
                .icon(Icon::RefreshCw)
                .confirm(
                    "Retry Post-Processing",
                    Some("Are you sure you would like to do this?"),
                    "Confirm",
                ),
        );
    }
    if offers("cancel") {
        actions.push(
            Action::post("cancel", "Cancel", "/dvr-recordings/{key}/cancel")
                .icon(Icon::CircleX)
                .variant(Variant::Destructive)
                .confirm("Cancel", Some("Are you sure you would like to do this?"), "Confirm"),
        );
    }
    if offers("comskip") {
        actions.push(
            Action::post("comskip", "Reprocess Comskip", "/dvr-recordings/{key}/comskip")
                .icon(Icon::Scissors)
                .confirm(
                    "Reprocess Comskip",
                    Some("Re-run commercial detection (comskip) on the existing recording file. Any existing .edl file will be overwritten."),
                    "Confirm",
                ),
        );
    }
    if offers("download") {
        actions.push(Action::link("download", "Download", "/dvr-recordings/{key}/download").icon(Icon::Download));
    }
    actions.push(
        Action::delete("delete", "Delete", "/dvr-recordings/{key}").confirm(
            "Delete DVR Recording",
            Some("Are you sure you want to delete this recording? The file on disk and any linked VOD entry will also be removed."),
            "Delete",
        ),
    );
    actions
}

/// The recordings the keys name that the user can see.
async fn selected(user: &User, keys: &[String]) -> laravel::Result<Vec<Recording>> {
    access(user)?;
    let ids: Vec<i64> = keys.iter().filter_map(|key| key.parse().ok()).collect();
    visible(user).filter(Recording::id.is_in(ids)).get().await
}

/// `RetryDvrRecordings`: back into post-processing with the error cleared, the status change
/// broadcast, then the post-processing queued.
pub async fn retry(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let recording = find(&user, id).await?;
    let timezone = GeneralSettings::load().await?.timezone();
    let status_changed = recording.status != "post_processing";
    let mut changes = db::Values::new();
    if status_changed {
        changes = changes.set("status", "post_processing");
    }
    if recording.error_message.is_some() {
        changes = changes.set("error_message", None::<String>);
    }
    if status_changed || recording.error_message.is_some() {
        Recording::query()
            .filter(Recording::id.eq(recording.id))
            .update_values(changes.set("updated_at", app_time::to_second(app_time::now(&timezone))))
            .await?;
    }
    if status_changed {
        crate::dvr::events::broadcast_status(recording.id, None, &timezone).await;
    }
    crate::jobs::PostProcessDvrRecording::queue(recording.id, 0).await?;
    toast("success", "Post-processing queued", None)?;
    Ok(Redirect::back())
}

/// `CancelDvrRecordings`: `StopDvrRecording` queued for a recording underway, so what it
/// captured is post-processed. One that hasn't started is cancelled outright, as the Xtream
/// API cancels it, rather than post-processed into a failure with no footage (#1913).
pub async fn cancel(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let recording = find(&user, id).await?;
    if recording.status == "scheduled"
        && let Some(target) = crate::dvr::actions::Target::find(recording.id).await?
    {
        let settings = GeneralSettings::load().await?;
        let clock = crate::dvr::actions::Clock {
            now: app_time::instant(),
            timezone: settings.timezone(),
            settings: &settings,
        };
        crate::dvr::actions::cancel(&clock, &target).await?;
        toast("success", "Recording cancelled", None)?;
        return Ok(Redirect::back());
    }
    crate::jobs::StopDvrRecording::queue(recording.id).await?;
    toast("success", "Recording cancellation queued", None)?;
    Ok(Redirect::back())
}

/// `ReprocessDvrComskip`.
pub async fn comskip(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    let recording = find(&user, id).await?;
    crate::jobs::ProcessComskipOnRecording::queue(recording.id).await?;
    toast("success", "Comskip reprocessing queued", None)?;
    Ok(Redirect::back())
}

/// `DvrRecordingDownloadController`: the user's own completed recording's file, as an
/// attachment (an admin downloads only their own, as in PHP).
pub async fn download(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    request: Request,
) -> laravel::Result<Response> {
    let recording = find(&user, id).await?;
    laravel::abort_if(recording.user_id != user.id, 403)?;
    laravel::abort_if(!recording.has_file(), 404)?;
    let file = recording.file_path.clone().unwrap_or_default();
    let disk = crate::dvr::files::resolve_disk(
        db::table("dvr_settings")
            .filter(col("id").eq(recording.dvr_setting_id))
            .value::<String>("storage_disk")
            .await?
            .as_deref(),
    );
    let full = crate::support::storage::disk_root(&disk)
        .map(|root| root.join(&file))
        .or_abort(404)?;
    let size = std::fs::metadata(&full).map(|meta| meta.len()).unwrap_or(0);
    laravel::abort_if(!full.is_file(), 404)?;
    let mime = match crate::support::php_url::extension(&file).to_lowercase().as_str() {
        "mp4" => "video/mp4",
        "mkv" => "video/x-matroska",
        _ => "video/mp2t",
    };
    let filename = crate::support::php_url::basename(&file);
    let disposition = format!("attachment; filename=\"{}\"", filename.replace('"', ""));
    Ok(crate::http::handlers::media_proxy::serve_local_file(
        &full.to_string_lossy(),
        size,
        mime,
        filename,
        request.header("range"),
        &[("content-disposition", &disposition)],
    ))
}

/// The recordings deleted, through the DVR's delete (its proxy resources, rule, file and
/// library items).
async fn delete(recordings: Vec<Recording>) -> laravel::Result<()> {
    let settings = GeneralSettings::load().await?;
    let clock = crate::dvr::actions::Clock {
        now: app_time::instant(),
        timezone: settings.timezone(),
        settings: &settings,
    };
    for recording in recordings {
        if let Some(target) = crate::dvr::actions::Target::find(recording.id).await? {
            crate::dvr::actions::delete(&clock, &target).await?;
        }
    }
    Ok(())
}

pub async fn destroy(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Query(after): Query<AfterDelete>,
) -> laravel::Result<Redirect> {
    let recording = find(&user, id).await?;
    delete(vec![recording]).await?;
    toast("success", "Deleted", None)?;
    Ok(match after.to.as_deref() {
        Some("index") => Redirect::to("/dvr-recordings"),
        _ => Redirect::back(),
    })
}

pub async fn destroy_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    delete(selected(&user, &input.keys).await?).await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

/// `GenerateDvrNfos`: a recording without a file is skipped.
pub async fn nfo_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    let (queued, skipped): (Vec<_>, Vec<_>) = selected(&user, &input.keys).await?.into_iter().partition(|recording| {
        recording
            .file_path
            .as_deref()
            .is_some_and(|path| !crate::support::strings::falsy(path))
    });
    for recording in &queued {
        crate::jobs::GenerateDvrNfo {
            recording_id: recording.id,
        }
        .dispatch()
        .await?;
    }
    toast(
        "success",
        "NFO generation queued",
        Some(&lang::trans(
            ":dispatched dispatched, :skipped skipped (no file_path).",
            &[
                ("dispatched", &queued.len().to_string()),
                ("skipped", &skipped.len().to_string()),
            ],
        )),
    )?;
    Ok(Redirect::back())
}
