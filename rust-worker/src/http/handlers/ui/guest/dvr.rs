//! The playlist viewer's DVR (`GuestDvrRecordingResource`, `GuestDvrRuleResource` and
//! `HasGuestDvr`): the session's own recordings, with the scheduled series above them, Cancel
//! and Reprocess Comskip, and its own recording rules, created and edited on a page each
//! rather than the panel's slide-overs. A Playlist Auth owns what it made; the owner's login
//! owns what has no Playlist Auth. Watch waits for the in-app player, as the main UI's does.

use std::collections::BTreeMap;

use laravel::db::{self, Condition, Values, col};
use laravel::prelude::*;
use laravel::session::Session;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel::validation::InvalidInput;
use laravel_rust_wayfinder::{Page, typescript};
use serde::Serialize;
use serde_json::{Value, json};

use super::{Guest, GuestShell};
use crate::dvr::browse::Browse;
use crate::http::handlers::ui::dvr::browse::{
    self, BrowseQuery, BrowseState, PosterLookup, RecordOnce, RecordSeries, RecordTitle,
};
use crate::http::handlers::ui::dvr::recordings::{Recording, STATUSES, duration, names, status_colors, status_label};
use crate::http::handlers::ui::dvr::rules::form::{
    AiringsQuery, MAX_PADDING, ORIGINAL_SOURCE, airings_preview, channel_choices, clock_settings, message,
    owner_channels, padding_fields, padding_parts, padding_seconds, parse_local, save_enabled,
};
use crate::http::handlers::ui::dvr::rules::{MODE_TONES, TYPES, label, mode_label, wall_now};
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Detail, Field, Form, FormSection, FormTab, Icon, Method, PreviewPanel, Row, Table,
    TableFilter, Tone, Variant, toast,
};
use crate::models::{DVR_SERIES_MODES, DvrRecordingRule, DvrSetting};
use crate::playlist::output::Playlist;
use crate::support::numbers::number_format;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, lang, php_date_format};
use crate::xtream::features;
use crate::xtream::login::{AuthMethod, Login};

pub(super) fn routes(route: &mut Router) {
    route.get("/playlist/v/{uuid}/dvr", recordings);
    route.get("/playlist/v/{uuid}/dvr/{record}", recording);
    route.post("/playlist/v/{uuid}/dvr/{record}/cancel", cancel);
    route.post("/playlist/v/{uuid}/dvr/{record}/comskip", comskip);
    route.get("/playlist/v/{uuid}/dvr-rules", rules);
    route.post("/playlist/v/{uuid}/dvr-rules", store);
    route.get("/playlist/v/{uuid}/dvr-rules/create", create);
    route.get("/playlist/v/{uuid}/dvr-rules/channels", new_rule_channels);
    route.get("/playlist/v/{uuid}/dvr-rules/{record}/edit", edit);
    route.get("/playlist/v/{uuid}/dvr-rules/{record}/channels", rule_channels);
    route.get("/playlist/v/{uuid}/dvr-rules/{record}/airings", airings);
    route.put("/playlist/v/{uuid}/dvr-rules/{record}", update);
    route.put("/playlist/v/{uuid}/dvr-rules/{record}/enabled", enabled);
    route.delete("/playlist/v/{uuid}/dvr-rules/{record}", destroy);
    route.get("/playlist/v/{uuid}/browse-shows", browse_shows);
    route.post("/playlist/v/{uuid}/browse-shows/posters", browse_posters);
    route.get("/playlist/v/{uuid}/browse-shows/show", browse_show);
    route.get("/playlist/v/{uuid}/browse-shows/channels", browse_channels);
    route.post("/playlist/v/{uuid}/browse-shows/record-once", browse_record_once);
    route.post("/playlist/v/{uuid}/browse-shows/record-next", browse_record_next);
    route.post("/playlist/v/{uuid}/browse-shows/record-series", browse_record_series);
}

/// `getDvrSetting()`: the playlist's (an alias's target's) own DVR setting.
async fn setting(playlist: &Playlist) -> laravel::Result<Option<DvrSetting>> {
    let Some(effective) = features::effective_playlist(playlist).await? else {
        return Ok(None);
    };
    let Some(own) = features::dvr_setting(&effective).await? else {
        return Ok(None);
    };
    DvrSetting::query().find(own.id).await
}

/// `guestCanAccessDvr()` (`DvrCapabilityGate::granted()` over the playlist's own setting): the
/// setting, when the DVR is on, the setting is enabled, and the login is the owner's or a
/// Playlist Auth allowed the DVR.
pub(super) async fn granted_setting(playlist: &Playlist, login: &Login) -> laravel::Result<Option<DvrSetting>> {
    let allowed = match login.method {
        AuthMethod::OwnerAuth => true,
        AuthMethod::PlaylistAuth => login
            .playlist_auth
            .as_ref()
            .is_some_and(|auth| auth.dvr_enabled.unwrap_or(false)),
        AuthMethod::AliasAuth => false,
    };
    if !(allowed && features::dvr_enabled() && features::proxy_integration_enabled()) {
        return Ok(None);
    }
    Ok(setting(playlist).await?.filter(|setting| setting.enabled))
}

/// `restrictToSessionOwner()`: a Playlist Auth's own records, or the owner's (those without
/// one), else none.
fn session_owns(login: &Login) -> Condition {
    match (login.method, &login.playlist_auth) {
        (AuthMethod::PlaylistAuth, Some(auth)) => col("playlist_auth_id").eq(auth.id),
        (AuthMethod::OwnerAuth, _) => col("playlist_auth_id").is_null(),
        _ => col("id").is_null(),
    }
}

/// The session's recordings of the setting.
fn owned_recordings(setting: &DvrSetting, login: &Login) -> db::Builder<Recording> {
    Recording::query()
        .filter(Recording::dvr_setting_id.eq(setting.id))
        .filter(session_owns(login))
}

/// The DVR badge: the session's scheduled and recording recordings, when there are any.
pub(super) async fn active_count(playlist: &Playlist, login: &Login) -> laravel::Result<Option<String>> {
    let Some(setting) = granted_setting(playlist, login).await? else {
        return Ok(None);
    };
    let count = owned_recordings(&setting, login)
        .filter(Recording::status.is_in(vec!["scheduled", "recording"]))
        .count()
        .await?;
    Ok((count > 0).then(|| count.to_string()))
}

/// The page's guest, signed in and allowed the DVR, with the setting; else where to go.
async fn dvr_guest(session: &Session, uuid: &str) -> laravel::Result<Result<(Guest, Login, DvrSetting), Response>> {
    let guest = Guest::load(session, uuid).await?;
    let Some(login) = guest.login.clone() else {
        return Ok(Err(Redirect::to(guest.path("live")).into_response()));
    };
    let Some(setting) = granted_setting(&guest.playlist, &login).await? else {
        return Err(laravel::abort_with(403, "Forbidden"));
    };
    Ok(Ok((guest, login, setting)))
}

macro_rules! dvr_guest {
    ($session:expr, $uuid:expr) => {
        match dvr_guest(&$session, &$uuid).await? {
            Ok(found) => found,
            Err(response) => return Ok(response),
        }
    };
}

/// A rule of the scheduled series widget (`GuestScheduledSeriesWidget`).
#[typescript]
#[derive(Serialize)]
pub struct GuestSeriesRule {
    title: String,
    /// The channel's title, "From original source" or "Any channel".
    channel: String,
    priority: i64,
}

/// DVR (`ListGuestDvrRecordings`): the session's recordings, below its scheduled series.
#[derive(Page)]
#[page("guest/Dvr")]
pub struct Dvr {
    shell: GuestShell,
    table: Table,
    series_rules: Vec<GuestSeriesRule>,
}

/// A recording's page (`ViewGuestDvrRecording`).
#[derive(Page)]
#[page("guest/Details")]
pub struct Details {
    shell: GuestShell,
    title: String,
    back: super::content::GuestBack,
    actions: Vec<Action>,
    details: Vec<Detail>,
}

/// The recordings' query, with the status filter.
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
}

const RECORDING_SORTABLE: &[&str] = &[
    "title",
    "status",
    "scheduled_start",
    "scheduled_end",
    "duration_seconds",
    "file_size_bytes",
];

/// `number_format($bytes / 1024 / 1024, 1).' MB'`, else a dash.
fn megabytes(bytes: Option<i64>) -> String {
    match bytes.filter(|bytes| *bytes > 0) {
        Some(bytes) => format!("{} MB", number_format(bytes as f64 / 1024.0 / 1024.0, 1)),
        None => "-".to_owned(),
    }
}

/// Filament's `dateTime()`: `M j, Y H:i:s` in the app timezone.
fn date_time(at: Timestamp, timezone: &TimeZone) -> String {
    php_date_format::format(&at.to_zoned_datetime(timezone.clone()), "M j, Y H:i:s")
}

/// The actions a recording offers the session (`guestCanCancel()`; Reprocess Comskip with a
/// file).
fn recording_actions(recording: &Recording) -> Vec<&'static str> {
    let mut actions = vec!["view"];
    if matches!(recording.status.as_str(), "scheduled" | "recording") {
        actions.push("cancel");
    }
    if recording.has_file() {
        actions.push("comskip");
    }
    actions
}

/// The recording actions, for the rows (`key` as `{key}`) or one recording's page.
fn recording_action_list(guest: &Guest, key: &str) -> Vec<Action> {
    let base = guest.path("dvr");
    vec![
        Action::visit("view", "View", format!("{base}/{key}"))
            .icon(Icon::Eye)
            .icon_only(),
        Action::post("cancel", "Cancel", format!("{base}/{key}/cancel"))
            .icon(Icon::CircleX)
            .variant(Variant::Destructive)
            .icon_only()
            .confirm(
                "Cancel",
                Some("This will stop the recording. Are you sure?"),
                "Confirm",
            ),
        Action::post("comskip", "Reprocess Comskip", format!("{base}/{key}/comskip"))
            .icon(Icon::Scissors)
            .confirm(
                "Reprocess Comskip",
                Some("Re-run commercial detection (comskip) on the existing recording file. Any existing .edl file will be overwritten."),
                "Confirm",
            ),
    ]
}

async fn recordings(
    Params(uuid): Params<String>,
    session: Session,
    Query(query): Query<RecordingQuery>,
) -> laravel::Result<Response> {
    let (guest, login, setting) = dvr_guest!(session, uuid);
    let timezone = GeneralSettings::load().await?.timezone();
    let filters = vec![TableFilter::new(
        "status",
        "Status",
        STATUSES
            .iter()
            .map(|(value, label, _)| Choice::new(value, &lang::get(label)))
            .collect(),
        query.status.clone(),
    )];
    let mut builder = owned_recordings(&setting, &login);
    if let Some(status) = filters[0].value.clone() {
        builder = builder.filter(Recording::status.eq(status));
    }
    let table_query = resource::TableQuery {
        search: query.search.clone(),
        sort: query.sort.clone().or_else(|| Some("scheduled_start".to_owned())),
        direction: query.direction.or(Some(resource::Direction::Desc)),
        page: query.page,
    };
    let (recordings, sort, pagination) =
        resource::paginate(builder, &table_query, &["title"], RECORDING_SORTABLE, "id").await?;
    let channels = names(
        "channels",
        "title",
        recordings.iter().filter_map(|recording| recording.channel_id).collect(),
    )
    .await?;
    let rows = recordings
        .iter()
        .map(|recording| {
            Row::new(recording.id.to_string())
                .cell("title", recording.title.clone())
                .description("title", recording.subtitle.clone().unwrap_or_default())
                .cell("status", status_label(&recording.status))
                .cell("channel", json!(recording.channel_id.and_then(|id| channels.get(&id))))
                .cell("scheduled_start", date_time(recording.scheduled_start, &timezone))
                .cell("scheduled_end", date_time(recording.scheduled_end, &timezone))
                .cell("duration_seconds", duration(recording.duration_seconds))
                .cell("file_size_bytes", megabytes(recording.file_size_bytes))
                .actions(&recording_actions(recording))
        })
        .collect();
    let colors = status_colors();
    let colors: Vec<(&str, Tone)> = colors.iter().map(|(label, tone)| (label.as_str(), *tone)).collect();
    let table = Table {
        columns: vec![
            Column::text("title", "Title").sortable(),
            Column::badge("status", "Status").colors(&colors).sortable(),
            Column::text("channel", "Channel"),
            Column::text("scheduled_start", "Starts").sortable(),
            Column::text("scheduled_end", "Ends").sortable().hidden(),
            Column::text("duration_seconds", "Duration").sortable().toggleable(),
            Column::text("file_size_bytes", "Size").sortable().toggleable(),
        ],
        rows,
        search: table_query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: Vec::new(),
        row_actions: recording_action_list(&guest, "{key}"),
        bulk_actions: Vec::new(),
        empty: "No DVR recordings".to_owned(),
        record_action: None,
        poll: None,
        filters,
        tabs: Vec::new(),
        active_tab: None,
    };

    // The scheduled series: the session's enabled series rules of the setting
    let rules: Vec<DvrRecordingRule> = DvrRecordingRule::query()
        .filter(
            DvrRecordingRule::dvr_setting_id.eq(setting.id)
                & DvrRecordingRule::r#type.eq("series")
                & DvrRecordingRule::enabled.eq(true),
        )
        .filter(session_owns(&login))
        .order_by(DvrRecordingRule::priority.desc())
        .order_by(DvrRecordingRule::series_title.asc())
        .get()
        .await?;
    let titles = channel_titles(rules.iter().filter_map(|rule| rule.channel_id).collect()).await?;
    let series_rules = rules
        .iter()
        .map(|rule| GuestSeriesRule {
            title: rule.series_title.clone().unwrap_or_default(),
            channel: match (rule.channel_id, rule.source_channel_id) {
                (Some(id), _) => titles.get(&id).cloned().unwrap_or_default(),
                (None, Some(_)) => lang::get("From original source"),
                (None, None) => lang::get("Any channel"),
            },
            priority: i64::from(rule.priority),
        })
        .collect();
    Ok(Dvr {
        shell: guest.shell().await?,
        table,
        series_rules,
    }
    .render()
    .into_response())
}

/// `display_title`: each channel's custom title, else its title.
async fn channel_titles(ids: Vec<i64>) -> laravel::Result<std::collections::HashMap<i64, String>> {
    if ids.is_empty() {
        return Ok(Default::default());
    }
    let rows: Vec<(i64, Option<String>, Option<String>)> = db::table("channels")
        .select(["id", "title_custom", "title"])
        .filter(col("id").is_in(ids))
        .get()
        .await?;
    Ok(rows
        .into_iter()
        .map(|(id, custom, title)| {
            (
                id,
                custom.filter(|custom| !custom.is_empty()).or(title).unwrap_or_default(),
            )
        })
        .collect())
}

async fn find_recording(setting: &DvrSetting, login: &Login, id: i64) -> laravel::Result<Recording> {
    owned_recordings(setting, login).find(id).await?.or_abort(404)
}

async fn recording(Params((uuid, id)): Params<(String, i64)>, session: Session) -> laravel::Result<Response> {
    let (guest, login, setting) = dvr_guest!(session, uuid);
    let recording = find_recording(&setting, &login, id).await?;
    let timezone = GeneralSettings::load().await?.timezone();
    let channel = names("channels", "title", recording.channel_id.into_iter().collect()).await?;
    let tone = STATUSES
        .iter()
        .find(|(value, ..)| *value == recording.status)
        .map_or(Tone::Gray, |(.., tone)| *tone);
    let mut details = vec![Detail::text("Title", recording.title.clone())];
    if let Some(subtitle) = recording.subtitle.clone().filter(|subtitle| !subtitle.is_empty()) {
        details.push(Detail::text("Subtitle", subtitle));
    }
    details.push(Detail::badge("Status", status_label(&recording.status), tone));
    if let Some(step) = recording.post_processing_step.clone().filter(|step| !step.is_empty()) {
        details.push(Detail::text("Current Step", step));
    }
    details.push(Detail::text(
        "Channel",
        recording
            .channel_id
            .and_then(|id| channel.get(&id).cloned())
            .unwrap_or_else(|| "-".to_owned()),
    ));
    details.push(Detail::text(
        "Scheduled start",
        date_time(recording.scheduled_start, &timezone),
    ));
    details.push(Detail::text(
        "Scheduled end",
        date_time(recording.scheduled_end, &timezone),
    ));
    if let Some(at) = recording.actual_start {
        details.push(Detail::text("Actual start", date_time(at, &timezone)));
    }
    if let Some(at) = recording.actual_end {
        details.push(Detail::text("Actual end", date_time(at, &timezone)));
    }
    details.push(Detail::text("Duration", duration(recording.duration_seconds)));
    details.push(Detail::text("File Size", megabytes(recording.file_size_bytes)));
    if let Some(description) = recording.description.clone().filter(|text| !text.is_empty()) {
        details.push(Detail::text("Description", description));
    }
    if let Some(error) = recording.error_message.clone().filter(|error| !error.is_empty()) {
        details.push(Detail::badge("Error", error, Tone::Danger));
    }
    let offered = recording_actions(&recording);
    let base = guest.path("dvr");
    let actions = recording_action_list(&guest, &recording.id.to_string())
        .into_iter()
        .filter(|action| action.name != "view" && offered.contains(&action.name.as_str()))
        .collect();
    Ok(Details {
        shell: guest.shell().await?,
        title: recording.title.clone(),
        back: super::content::GuestBack {
            label: lang::get("Back to DVR"),
            href: base,
        },
        actions,
        details,
    }
    .render()
    .into_response())
}

/// Cancel (`guestCanCancel()`): `StopDvrRecording` for a scheduled or recording recording.
async fn cancel(Params((uuid, id)): Params<(String, i64)>, session: Session) -> laravel::Result<Response> {
    let (_, login, setting) = dvr_guest!(session, uuid);
    let recording = find_recording(&setting, &login, id).await?;
    if !matches!(recording.status.as_str(), "scheduled" | "recording") {
        toast("danger", "Unauthorized", None)?;
        return Ok(Redirect::back().into_response());
    }
    crate::jobs::StopDvrRecording::queue(recording.id).await?;
    toast("success", "Recording cancellation queued", None)?;
    Ok(Redirect::back().into_response())
}

/// Reprocess Comskip, for a recording with a file.
async fn comskip(Params((uuid, id)): Params<(String, i64)>, session: Session) -> laravel::Result<Response> {
    let (_, login, setting) = dvr_guest!(session, uuid);
    let recording = find_recording(&setting, &login, id).await?;
    laravel::abort_if(!recording.has_file(), 404)?;
    crate::jobs::ProcessComskipOnRecording::queue(recording.id).await?;
    toast("success", "Comskip reprocessing queued", None)?;
    Ok(Redirect::back().into_response())
}

/// The session's rules of the setting.
fn owned_rules(setting: &DvrSetting, login: &Login) -> db::Builder<DvrRecordingRule> {
    DvrRecordingRule::query()
        .filter(DvrRecordingRule::dvr_setting_id.eq(setting.id))
        .filter(session_owns(login))
}

async fn find_rule(setting: &DvrSetting, login: &Login, id: i64) -> laravel::Result<DvrRecordingRule> {
    owned_rules(setting, login).find(id).await?.or_abort(404)
}

/// The rules' query, with the type filter.
#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct RuleQuery {
    search: Option<String>,
    sort: Option<String>,
    direction: Option<resource::Direction>,
    #[default = 1]
    #[validate(min_value(1))]
    page: usize,
    r#type: Option<String>,
}

const RULE_SORTABLE: &[&str] = &["type", "enabled", "series_title", "created_at"];

async fn rules(
    Params(uuid): Params<String>,
    session: Session,
    Query(query): Query<RuleQuery>,
) -> laravel::Result<Response> {
    let (guest, login, setting) = dvr_guest!(session, uuid);
    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    let filters = vec![TableFilter::new(
        "type",
        "Type",
        TYPES
            .iter()
            .map(|(value, label, _)| Choice::new(value, &lang::get(label)))
            .collect(),
        query.r#type.clone(),
    )];
    let mut builder = owned_rules(&setting, &login);
    if let Some(kind) = filters[0].value.clone() {
        builder = builder.filter(DvrRecordingRule::r#type.eq(kind));
    }
    if let Some(search) = query
        .search
        .as_deref()
        .map(str::trim)
        .filter(|search| !search.is_empty())
    {
        let channels = db::table("channels")
            .select(["id"])
            .filter(col("title").contains(search));
        builder = builder.filter(db::any([
            col("series_title").contains(search),
            col("channel_id").is_in(channels),
        ]));
    }
    let table_query = resource::TableQuery {
        search: query.search.clone(),
        sort: query.sort.clone().or_else(|| Some("created_at".to_owned())),
        direction: query.direction.or(Some(resource::Direction::Desc)),
        page: query.page,
    };
    let (rules, sort, pagination) = resource::paginate(builder, &table_query, &[], RULE_SORTABLE, "id").await?;
    let channels = names(
        "channels",
        "title",
        rules.iter().filter_map(|rule| rule.channel_id).collect(),
    )
    .await?;
    let creators = names(
        "playlist_auths",
        "username",
        rules.iter().filter_map(|rule| rule.playlist_auth_id).collect(),
    )
    .await?;
    let rows = rules
        .iter()
        .map(|rule| {
            let description = match rule.r#type.as_str() {
                "once" => lang::get("One-time recording"),
                // `manual_start->format('d M Y H:i')`, in the app timezone
                "manual" => rule.manual_start.map_or_else(
                    || "-".to_owned(),
                    |at| php_date_format::format(&at.to_zoned_datetime(timezone.clone()), "d M Y H:i"),
                ),
                _ => String::new(),
            };
            Row::new(rule.id.to_string())
                .cell("type", label(&TYPES, &rule.r#type))
                .cell("enabled", rule.enabled)
                .cell(
                    "series_title",
                    rule.series_title.clone().unwrap_or_else(|| "-".to_owned()),
                )
                .description("series_title", description)
                .cell(
                    "channel",
                    rule.channel_id
                        .and_then(|id| channels.get(&id).cloned())
                        .unwrap_or_else(|| "-".to_owned()),
                )
                .cell("series_mode", mode_label(&rule.series_mode))
                .cell(
                    "created_by",
                    rule.playlist_auth_id
                        .and_then(|id| creators.get(&id).cloned())
                        .unwrap_or_else(|| lang::get("Playlist Owner")),
                )
                .cell(
                    "created_at",
                    json!(rule.created_at.map(|at| {
                        // The column holds the editor's wall clock
                        date_time(app_time::from_wall_clock(at, &timezone), &timezone)
                    })),
                )
                .actions(&["delete", "edit"])
        })
        .collect();
    let type_colors: Vec<(String, Tone)> = TYPES.iter().map(|(_, label, tone)| (lang::get(label), *tone)).collect();
    let type_colors: Vec<(&str, Tone)> = type_colors
        .iter()
        .map(|(label, tone)| (label.as_str(), *tone))
        .collect();
    let mode_colors: Vec<(String, Tone)> = MODE_TONES
        .iter()
        .map(|(mode, tone)| (mode_label(mode), *tone))
        .collect();
    let mode_colors: Vec<(&str, Tone)> = mode_colors
        .iter()
        .map(|(label, tone)| (label.as_str(), *tone))
        .collect();
    let base = guest.path("dvr-rules");
    let table = Table {
        columns: vec![
            Column::badge("type", "Type").colors(&type_colors).sortable(),
            Column::toggle("enabled", "Enabled", format!("{base}/{{key}}/enabled"))
                .sortable()
                .toggleable(),
            Column::text("series_title", "Title / Pattern").sortable(),
            Column::text("channel", "Channel"),
            Column::badge("series_mode", "Mode").colors(&mode_colors).toggleable(),
            Column::text("created_by", "Created By").toggleable(),
            Column::text("created_at", "Created at").sortable().hidden(),
        ],
        rows,
        search: table_query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: vec![
            Action::visit("create", "New Rule", format!("{base}/create"))
                .icon(Icon::Plus)
                .variant(Variant::Default),
        ],
        row_actions: vec![
            Action::delete("delete", "Delete", format!("{base}/{{key}}"))
                .icon_only()
                .confirm(
                    "Delete Recording Rule",
                    Some("Are you sure you would like to do this?"),
                    "Delete",
                ),
            Action::visit("edit", "Edit", format!("{base}/{{key}}/edit"))
                .icon(Icon::Pencil)
                .icon_only(),
        ],
        bulk_actions: Vec::new(),
        empty: "No recording rules".to_owned(),
        record_action: Some("edit".to_owned()),
        poll: None,
        filters,
        tabs: Vec::new(),
        active_tab: None,
    };
    Ok(super::content::List {
        shell: guest.shell().await?,
        title: lang::get("Recording Rules"),
        table,
    }
    .render()
    .into_response())
}

/// A rule's create and edit page (the panel's slide-overs).
#[derive(Page)]
#[page("guest/RuleForm")]
pub struct RuleFormPage {
    shell: GuestShell,
    title: String,
    back: super::content::GuestBack,
    actions: Vec<Action>,
    form: Form,
}

/// The guest rule types (`DvrRuleType::Manual` and `Series`).
const GUEST_TYPES: [&str; 2] = ["manual", "series"];

/// `formComponents()`.
async fn rule_form(guest: &Guest, setting: &DvrSetting, rule: Option<&DvrRecordingRule>) -> laravel::Result<Form> {
    let base = guest.path("dvr-rules");
    let series = || json!("series");
    let manual = || json!("manual");
    let [start_direction, start_unit, start_amount] = padding_fields("start_early_seconds", true);
    let [end_direction, end_unit, end_amount] = padding_fields("end_late_seconds", false);
    let mut labels = BTreeMap::new();
    if let Some(rule) = rule {
        if let Some(channel_id) = rule.channel_id {
            labels.extend(
                names("channels", "title", vec![channel_id])
                    .await?
                    .into_iter()
                    .map(|(id, title)| (id.to_string(), title)),
            );
        } else if rule.source_channel_id.is_some() {
            labels.insert(ORIGINAL_SOURCE.to_owned(), lang::get("From Original Source"));
        }
    }
    let default_mode = setting
        .default_series_mode
        .clone()
        .unwrap_or_else(|| "unique_se".to_owned());
    let channels_url = match rule {
        Some(rule) => format!("{base}/{}/channels", rule.id),
        None => format!("{base}/channels"),
    };
    let keep_last = setting.default_series_keep_last.filter(|keep| *keep > 0);
    let fields = vec![
        Field::toggle("enabled", "Enabled").on().column_span_full(),
        Field::select(
            "type",
            "Rule Type",
            GUEST_TYPES.map(|kind| (kind.to_owned(), label(&TYPES, kind))),
        )
        .required(),
        Field::datetime("manual_start", "Start Time").visible_when_equals("type", manual()),
        Field::datetime("manual_end", "End Time").visible_when_equals("type", manual()),
        Field::search_select("channel_id", "Channel", &channels_url, &[], labels)
            .single()
            .help_when_all(
                &[("type", series())],
                "Series rules only match against channels with EPG data mapped. If a rule never records, confirm this channel has an EPG source assigned.",
            ),
        Field::text("series_title", "Series Title")
            .placeholder("e.g. Breaking Bad")
            .visible_when_equals("type", series()),
        Field::select(
            "series_mode",
            "Record Episodes",
            DVR_SERIES_MODES
                .iter()
                .map(|(value, label)| ((*value).to_owned(), (*label).to_owned())),
        )
        .help(&lang::trans(
            "Playlist default: :mode",
            &[("mode", &mode_label(&default_mode))],
        ))
        .visible_when_equals("type", series()),
        Field::select(
            "enable_comskip",
            "Commercial Detection (Comskip)",
            [
                ("1".to_owned(), "Enable".to_owned()),
                ("0".to_owned(), "Disable".to_owned()),
            ],
        )
        .placeholder("Inherit from DVR Setting")
        .info("When not set, the DVR Setting default is used. Comskip detects and marks commercials in recordings. The Emby.ComSkiper plugin for Emby is available at https://github.com/BillOatmanWork/Emby.ComSkipper"),
        Field::number("keep_last", "Keep Last N Recordings", Some(1), None)
            .placeholder(&keep_last.map_or_else(|| lang::get("Leave blank to keep all"), |keep| keep.to_string()))
            .help(&keep_last.map_or_else(
                || lang::get("Playlist default: keep all"),
                |keep| lang::trans("Playlist default: keep last :n", &[("n", &keep)]),
            )),
    ];
    let mut sections = vec![
        FormSection::new(None, fields).columns(2),
        FormSection::new(Some("Start Padding"), vec![start_direction, start_unit, start_amount]).columns(2),
        FormSection::new(Some("End Padding"), vec![end_direction, end_unit, end_amount]).columns(2),
    ];
    // A saved series rule's upcoming airings
    if let Some(rule) = rule {
        sections.push(
            FormSection::new(
                Some("Upcoming Airings"),
                vec![
                    Field::preview(
                        "airings",
                        "Upcoming Airings",
                        format!("{base}/{}/airings", rule.id),
                        &["type", "series_title", "series_mode", "channel_id"],
                        "",
                    )
                    .column_span_full(),
                ],
            )
            .visible_when_equals("type", series()),
        );
    }
    let (url, method, submit) = match rule {
        Some(rule) => (format!("{base}/{}", rule.id), Method::Put, "Save changes"),
        None => (base.clone(), Method::Post, "Create"),
    };
    let timezone = GeneralSettings::load().await?.timezone();
    Ok(Form {
        url,
        method,
        tabs: vec![FormTab::new("rule", "Recording Rule", sections)],
        values: rule_values(rule, &default_mode, &timezone),
        submit_label: submit.to_owned(),
    })
}

fn rule_values(rule: Option<&DvrRecordingRule>, default_mode: &str, timezone: &TimeZone) -> BTreeMap<String, Value> {
    let Some(rule) = rule else {
        return BTreeMap::from([
            ("enabled".to_owned(), json!(true)),
            ("type".to_owned(), json!("manual")),
            ("series_mode".to_owned(), json!(default_mode)),
            ("channel_id".to_owned(), json!([])),
            ("start_early_seconds_unit".to_owned(), json!("sec")),
            ("start_early_seconds_direction".to_owned(), json!("extend")),
            ("end_late_seconds_unit".to_owned(), json!("sec")),
            ("end_late_seconds_direction".to_owned(), json!("extend")),
        ]);
    };
    let local = |at: Option<Timestamp>| {
        at.map(|at| {
            at.to_zoned_datetime(timezone.clone())
                .strftime("%Y-%m-%dT%H:%M")
                .to_string()
        })
    };
    let channel = match (rule.channel_id, rule.source_channel_id) {
        (Some(channel_id), _) => vec![channel_id.to_string()],
        (None, Some(_)) => vec![ORIGINAL_SOURCE.to_owned()],
        (None, None) => Vec::new(),
    };
    let mut values = BTreeMap::from([
        ("enabled".to_owned(), json!(rule.enabled)),
        ("type".to_owned(), json!(rule.r#type)),
        ("manual_start".to_owned(), json!(local(rule.manual_start))),
        ("manual_end".to_owned(), json!(local(rule.manual_end))),
        ("channel_id".to_owned(), json!(channel)),
        ("series_title".to_owned(), json!(rule.series_title)),
        ("series_mode".to_owned(), json!(rule.series_mode)),
        (
            "enable_comskip".to_owned(),
            json!(rule.enable_comskip.map(|on| if on { "1" } else { "0" })),
        ),
        ("keep_last".to_owned(), json!(rule.keep_last)),
    ]);
    for (field, seconds) in [
        ("start_early_seconds", rule.start_early_seconds),
        ("end_late_seconds", rule.end_late_seconds),
    ] {
        let (amount, unit, direction) = padding_parts(seconds);
        values.insert(format!("{field}_amount"), json!(amount));
        values.insert(format!("{field}_unit"), json!(unit));
        values.insert(format!("{field}_direction"), json!(direction));
    }
    values
}

async fn create(Params(uuid): Params<String>, session: Session) -> laravel::Result<Response> {
    let (guest, _, setting) = dvr_guest!(session, uuid);
    let form = rule_form(&guest, &setting, None).await?;
    Ok(RuleFormPage {
        shell: guest.shell().await?,
        title: lang::get("New Rule"),
        back: back_to_rules(&guest),
        actions: Vec::new(),
        form,
    }
    .render()
    .into_response())
}

fn back_to_rules(guest: &Guest) -> super::content::GuestBack {
    super::content::GuestBack {
        label: lang::get("Back to Recording Rules"),
        href: guest.path("dvr-rules"),
    }
}

async fn edit(Params((uuid, id)): Params<(String, i64)>, session: Session) -> laravel::Result<Response> {
    let (guest, login, setting) = dvr_guest!(session, uuid);
    let rule = find_rule(&setting, &login, id).await?;
    let form = rule_form(&guest, &setting, Some(&rule)).await?;
    Ok(RuleFormPage {
        shell: guest.shell().await?,
        title: rule.series_title.clone().unwrap_or_else(|| lang::get("Recording Rule")),
        back: back_to_rules(&guest),
        actions: vec![
            Action::delete("delete", "Delete", format!("{}/{}", guest.path("dvr-rules"), rule.id)).confirm(
                "Delete Recording Rule",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        ],
        form,
    }
    .render()
    .into_response())
}

#[laravel::query]
pub struct ChannelSearch {
    search: Option<String>,
}

/// The Channel select's search over the setting's owner's channels.
async fn new_rule_channels(
    Params(uuid): Params<String>,
    session: Session,
    Query(query): Query<ChannelSearch>,
) -> laravel::Result<Response> {
    let (_, _, setting) = dvr_guest!(session, uuid);
    let choices = channel_choices(&setting, query.search.as_deref().unwrap_or_default(), false).await?;
    Ok(Json(choices).into_response())
}

/// The same, with "From Original Source" for a saved rule.
async fn rule_channels(
    Params((uuid, id)): Params<(String, i64)>,
    session: Session,
    Query(query): Query<ChannelSearch>,
) -> laravel::Result<Response> {
    let (_, login, setting) = dvr_guest!(session, uuid);
    find_rule(&setting, &login, id).await?;
    let choices = channel_choices(&setting, query.search.as_deref().unwrap_or_default(), true).await?;
    Ok(Json(choices).into_response())
}

/// A saved series rule's upcoming airings (`resolveMatchedAirings()`), for the form's values.
async fn airings(
    Params((uuid, id)): Params<(String, i64)>,
    session: Session,
    Query(query): Query<AiringsQuery>,
) -> laravel::Result<Response> {
    let (_, login, setting) = dvr_guest!(session, uuid);
    let rule = find_rule(&setting, &login, id).await?;
    let panel: PreviewPanel = airings_preview(&query, Some(setting), rule.user_id).await?;
    Ok(Json(panel).into_response())
}

/// The form (`formComponents()`).
#[laravel::input]
#[validate(anyone)]
pub struct GuestRuleForm {
    enabled: Option<bool>,
    #[validate(required, label = "Rule Type")]
    r#type: String,
    manual_start: Option<String>,
    manual_end: Option<String>,
    channel_id: Option<Vec<String>>,
    #[validate(max_length(255), label = "Series Title")]
    series_title: Option<String>,
    series_mode: Option<String>,
    enable_comskip: Option<String>,
    start_early_seconds_amount: Option<i64>,
    start_early_seconds_unit: Option<String>,
    start_early_seconds_direction: Option<String>,
    end_late_seconds_amount: Option<i64>,
    end_late_seconds_unit: Option<String>,
    end_late_seconds_direction: Option<String>,
    #[validate(min_value(1), label = "Keep Last N Recordings")]
    keep_last: Option<i64>,
}

/// The columns the form saves, once its checks pass. `source` is the rule's source channel,
/// kept for "From Original Source".
async fn saved(setting: &DvrSetting, input: GuestRuleForm, source: Option<i64>) -> laravel::Result<Values> {
    let timezone = GeneralSettings::load().await?.timezone();
    let mut errors = InvalidInput::new();
    if !GUEST_TYPES.contains(&input.r#type.as_str()) {
        errors.add("type", message("validation.in", "Rule Type"));
    }
    let series_mode = input
        .series_mode
        .clone()
        .filter(|mode| !mode.is_empty())
        .or_else(|| setting.default_series_mode.clone())
        .unwrap_or_else(|| "unique_se".to_owned());
    if !DVR_SERIES_MODES.iter().any(|(value, _)| *value == series_mode) {
        errors.add("series_mode", message("validation.in", "Record Episodes"));
    }
    let is_manual = input.r#type == "manual";
    let is_series = input.r#type == "series";
    let start = parse_local(input.manual_start.as_deref(), &timezone);
    let end = parse_local(input.manual_end.as_deref(), &timezone);
    for (field, label, parsed) in [("manual_start", "Start Time", &start), ("manual_end", "End Time", &end)] {
        match parsed {
            Err(()) => {
                errors.add(field, message("validation.date", label));
            }
            Ok(None) if is_manual => {
                errors.add(field, message("validation.required", label));
            }
            Ok(_) => {}
        }
    }
    let (start, end) = (start.unwrap_or(None), end.unwrap_or(None));
    if let (Some(start), Some(end)) = (start, end)
        && end <= start
    {
        errors.add(
            "manual_end",
            lang::trans(
                "validation.after",
                &[
                    ("attribute", &lang::get("End Time")),
                    ("date", &lang::get("Start Time")),
                ],
            ),
        );
    }
    let series_title = input
        .series_title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(str::to_owned);
    if is_series && series_title.is_none() {
        errors.add("series_title", message("validation.required", "Series Title"));
    }
    let picked = input
        .channel_id
        .as_ref()
        .and_then(|picked| picked.first().cloned())
        .filter(|picked| !picked.is_empty());
    let (channel_id, source_channel_id) = match picked.as_deref() {
        None => (None, None),
        Some(ORIGINAL_SOURCE) => (None, source),
        Some(picked) => {
            let id = picked.parse::<i64>().ok();
            let owned = match id {
                Some(id) => owner_channels(setting.id).await?.is_some_and(|ids| ids.contains(&id)),
                None => false,
            };
            if !owned {
                errors.add("channel_id", message("validation.in", "Channel"));
            }
            (id, None)
        }
    };
    let mut paddings = Vec::new();
    for (field, amount, unit, direction) in [
        (
            "start_early_seconds",
            input.start_early_seconds_amount,
            input.start_early_seconds_unit.as_deref(),
            input.start_early_seconds_direction.as_deref(),
        ),
        (
            "end_late_seconds",
            input.end_late_seconds_amount,
            input.end_late_seconds_unit.as_deref(),
            input.end_late_seconds_direction.as_deref(),
        ),
    ] {
        if amount.is_some_and(|amount| amount < 0) {
            errors.add(
                format!("{field}_amount"),
                lang::trans(
                    "validation.min.numeric",
                    &[("attribute", &lang::get("Amount")), ("min", &"0")],
                ),
            );
        }
        let seconds = padding_seconds(amount, unit, direction);
        if seconds.is_some_and(|seconds| seconds.abs() > MAX_PADDING) {
            errors.add(
                format!("{field}_amount"),
                lang::trans(
                    "The padding may not be greater than :max seconds.",
                    &[("max", &MAX_PADDING.to_string())],
                ),
            );
        }
        paddings.push((field, seconds));
    }
    if !errors.is_empty() {
        return Err(errors.into());
    }
    let mut values = Values::new()
        .set("enabled", input.enabled.unwrap_or(true))
        .set("type", input.r#type.clone())
        .set("manual_start", start.map(app_time::to_second))
        .set("manual_end", end.map(app_time::to_second))
        .set("channel_id", channel_id)
        .set("source_channel_id", source_channel_id)
        .set("series_title", series_title.clone())
        .set("series_mode", series_mode.clone())
        .set("new_only", series_mode == "new_flag")
        .set(
            "enable_comskip",
            match input.enable_comskip.as_deref() {
                Some("1") => Some(true),
                Some("0") => Some(false),
                _ => None,
            },
        )
        .set("keep_last", input.keep_last.map(|keep| keep as i16));
    for (field, seconds) in paddings {
        values = values.set(field, seconds.map(|seconds| seconds as i32));
    }
    // The `saving` hook: a series rule's normalized title and series key
    if is_series && let Some(title) = series_title.as_deref() {
        let normalized = crate::xtream::normalize_series_title(title);
        values = values
            .set("normalized_title", (!normalized.is_empty()).then_some(normalized))
            .set("series_key", crate::dvr::scheduler::series_key(setting.id, title));
    }
    Ok(values)
}

/// Create the rule for the session (scheduled at once when enabled, the `created` hook).
async fn store(
    Params(uuid): Params<String>,
    session: Session,
    Valid(input): Valid<GuestRuleForm>,
) -> laravel::Result<Response> {
    let (guest, login, setting) = dvr_guest!(session, uuid);
    let values = saved(&setting, input, None)
        .await?
        .set("dvr_setting_id", setting.id)
        .set("user_id", setting.user_id)
        .set("playlist_auth_id", login.playlist_auth.as_ref().map(|auth| auth.id));
    let settings = GeneralSettings::load().await?;
    crate::dvr::actions::create_rule(&clock_settings(&settings), values).await?;
    toast("success", "Recording rule created", None)?;
    Ok(Redirect::to(guest.path("dvr-rules")).into_response())
}

/// Save the session's rule; re-enabling it schedules it at once (the `saving` hook).
async fn update(
    Params((uuid, id)): Params<(String, i64)>,
    session: Session,
    Valid(input): Valid<GuestRuleForm>,
) -> laravel::Result<Response> {
    let (_, login, setting) = dvr_guest!(session, uuid);
    let rule = find_rule(&setting, &login, id).await?;
    let settings = GeneralSettings::load().await?;
    let values = saved(&setting, input, rule.source_channel_id).await?;
    DvrRecordingRule::query()
        .filter(DvrRecordingRule::id.eq(rule.id))
        .update_values(values.set("updated_at", wall_now(&settings.timezone())))
        .await?;
    crate::http::handlers::ui::dvr::rules::form::schedule_if_enabled(&settings, &rule).await?;
    toast("success", "Saved", None)?;
    Ok(Redirect::back().into_response())
}

#[laravel::input]
#[validate(anyone)]
pub struct Enabled {
    enabled: bool,
}

/// The Enabled switch.
async fn enabled(
    Params((uuid, id)): Params<(String, i64)>,
    session: Session,
    Valid(input): Valid<Enabled>,
) -> laravel::Result<Response> {
    let (_, login, setting) = dvr_guest!(session, uuid);
    let rule = find_rule(&setting, &login, id).await?;
    save_enabled(&rule, input.enabled).await?;
    Ok(Redirect::back().into_response())
}

async fn destroy(Params((uuid, id)): Params<(String, i64)>, session: Session) -> laravel::Result<Response> {
    let (guest, login, setting) = dvr_guest!(session, uuid);
    let rule = find_rule(&setting, &login, id).await?;
    crate::dvr::actions::delete_rule(rule.id).await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::to(guest.path("dvr-rules")).into_response())
}

/// Browse Shows (`GuestBrowseShows`): the main UI's page over the playlist's own DVR setting,
/// its rules made for the session.
#[derive(Page)]
#[page("guest/BrowseShows")]
pub struct GuestBrowseShows {
    shell: GuestShell,
    browse: BrowseState,
}

/// The guide browser over the setting, making rules for the session's Playlist Auth.
async fn browser(setting: &DvrSetting, login: &Login) -> laravel::Result<Browse> {
    let timezone = GeneralSettings::load().await?.timezone();
    let mut browse = Browse::new(setting.user_id, Some(setting.id), timezone).await?;
    browse.playlist_auth_id = login.playlist_auth.as_ref().map(|auth| auth.id);
    Ok(browse)
}

async fn browse_shows(
    Params(uuid): Params<String>,
    session: Session,
    Query(query): Query<BrowseQuery>,
) -> laravel::Result<Response> {
    let (guest, login, setting) = dvr_guest!(session, uuid);
    let browse = browser(&setting, &login).await?;
    let state = browse::state(&browse, &query, &guest.path("browse-shows"), None).await?;
    Ok(GuestBrowseShows {
        shell: guest.shell().await?,
        browse: state,
    }
    .render()
    .into_response())
}

async fn browse_posters(
    Params(uuid): Params<String>,
    session: Session,
    Valid(input): Valid<PosterLookup>,
) -> laravel::Result<Response> {
    dvr_guest!(session, uuid);
    Ok(Json(browse::poster_urls(input).await).into_response())
}

async fn browse_show(
    Params(uuid): Params<String>,
    session: Session,
    Query(query): Query<BrowseQuery>,
) -> laravel::Result<Response> {
    let (_, login, setting) = dvr_guest!(session, uuid);
    let browse = browser(&setting, &login).await?;
    Ok(Json(browse::show_answer(&browse, &query).await?).into_response())
}

async fn browse_channels(
    Params(uuid): Params<String>,
    session: Session,
    Query(query): Query<BrowseQuery>,
) -> laravel::Result<Response> {
    let (_, login, setting) = dvr_guest!(session, uuid);
    let browse = browser(&setting, &login).await?;
    Ok(Json(browse::channel_choices(&browse, &query).await?).into_response())
}

async fn browse_record_once(
    Params(uuid): Params<String>,
    session: Session,
    Valid(input): Valid<RecordOnce>,
) -> laravel::Result<Response> {
    let (_, login, setting) = dvr_guest!(session, uuid);
    let browse = browser(&setting, &login).await?;
    Ok(browse::record_once_with(&browse, input).await?.into_response())
}

async fn browse_record_next(
    Params(uuid): Params<String>,
    session: Session,
    Query(query): Query<BrowseQuery>,
    Valid(input): Valid<RecordTitle>,
) -> laravel::Result<Response> {
    let (_, login, setting) = dvr_guest!(session, uuid);
    let browse = browser(&setting, &login).await?;
    Ok(browse::record_next_with(&browse, &query, input).await?.into_response())
}

async fn browse_record_series(
    Params(uuid): Params<String>,
    session: Session,
    Query(query): Query<BrowseQuery>,
    Valid(input): Valid<RecordSeries>,
) -> laravel::Result<Response> {
    let (_, login, setting) = dvr_guest!(session, uuid);
    let browse = browser(&setting, &login).await?;
    Ok(browse::record_series_with(&browse, &query, input)
        .await?
        .into_response())
}
