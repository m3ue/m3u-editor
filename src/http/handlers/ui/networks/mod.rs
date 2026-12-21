//! Networks (`NetworkResource`): the list, with each network's schedule, content count, media
//! server, transcoding and broadcast status, its Enabled switch, Generate Schedule, Start and
//! Stop Broadcast, the logo actions and deletes; the create and edit form in `form`, and the
//! content table below it in `content`.

pub(crate) mod content;
mod form;
mod schedule_builder;

use std::collections::HashMap;

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel::str::Uuid;
use laravel::time::Timestamp;
use laravel::time::civil::DateTime;
use laravel::time::tz::TimeZone;
use laravel::validation::Sometimes;
use laravel_rust_wayfinder::Page;

use crate::http::handlers::ui::resource::list::{AfterDelete, Selected, fresh_timestamp, since};
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Field, Icon, Row, Table, TableFilter, TableQuery, Tone, Variant, toast,
};
use crate::jobs::{ControlNetworkBroadcast, GenerateNetworkSchedule};
use crate::models::{BroadcastNetwork, Network, User};
use crate::network::broadcast::Broadcaster;
use crate::network::channels;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, carbon, lang, php_date_format};

const PATH: &str = "/networks";
const TABLE: &str = "networks";

/// The page's routes.
pub(super) fn routes(route: &mut Router) {
    route.get("/networks", index);
    route.delete("/networks", destroy_selected);
    route.post("/networks/generate", generate_selected);
    route.post("/networks/start", start_selected);
    route.post("/networks/stop", stop_selected);
    route.post("/networks/logo", logo_selected);
    route.post("/networks/refresh-logos", refresh_logos_selected);
    route.get("/networks/create", form::create);
    route.post("/networks", form::store).precognitive();
    route.post("/networks/output-playlists", form::create_output_playlist);
    route.get("/networks/{record}/edit", form::edit);
    route.put("/networks/{record}", form::update);
    route.delete("/networks/{record}", destroy);
    route.put("/networks/{record}/flags", flags);
    route.post("/networks/{record}/generate", generate);
    route.post("/networks/{record}/start", start);
    route.post("/networks/{record}/stop", stop);
    content::routes(route);
    schedule_builder::routes(route);
}

/// `canAccess()`: the proxy integration is on and the user may use integrations.
pub(super) fn access(user: &User) -> laravel::Result<()> {
    laravel::abort_if(
        !(crate::xtream::features::proxy_integration_enabled() && user.has_permission("use_integrations")),
        403,
    )
}

/// A `networks` row: the columns the pages read and save.
#[derive(db::FromRow, Clone, Debug, PartialEq)]
pub(super) struct NetworkRow {
    pub id: i64,
    pub user_id: i64,
    pub uuid: Option<Uuid>,
    pub name: String,
    pub description: Option<String>,
    pub logo: Option<String>,
    pub channel_number: Option<i32>,
    pub enabled: bool,
    pub schedule_type: String,
    pub loop_content: bool,
    pub media_server_integration_id: Option<i64>,
    pub network_playlist_id: Option<i64>,
    pub group_name: Option<String>,
    pub manual_schedule_recurrence: Option<String>,
    pub schedule_gap_seconds: i32,
    pub schedule_window_days: i16,
    pub auto_regenerate_schedule: bool,
    pub schedule_generated_at: Option<Timestamp>,
    pub broadcast_enabled: bool,
    pub broadcast_on_demand: bool,
    pub broadcast_schedule_enabled: bool,
    pub broadcast_scheduled_start: Option<DateTime>,
    pub broadcast_requested: bool,
    pub broadcast_started_at: Option<DateTime>,
    pub broadcast_pid: Option<i32>,
    pub output_format: String,
    pub segment_duration: i16,
    pub transcode_mode: String,
    pub video_bitrate: Option<i32>,
    pub audio_bitrate: i16,
    pub video_resolution: Option<String>,
    pub video_codec: Option<String>,
    pub audio_codec: Option<String>,
    pub transcode_preset: Option<String>,
    pub hwaccel: Option<String>,
    pub preferred_audio_track: Option<String>,
    pub preferred_subtitle_track: Option<String>,
}

impl NetworkRow {
    /// `isBroadcasting()`: started, with a process.
    pub fn is_broadcasting(&self) -> bool {
        self.broadcast_started_at.is_some() && self.broadcast_pid.is_some()
    }

    pub fn uuid_string(&self) -> String {
        self.uuid.map(|uuid| uuid.to_string()).unwrap_or_default()
    }

    /// The scheduled start, while it's still ahead (`isWaitingForScheduledStart()`, less the
    /// `broadcast_enabled` check the callers make themselves).
    fn scheduled_start_ahead(&self, now: DateTime) -> Option<DateTime> {
        self.broadcast_scheduled_start
            .filter(|start| self.broadcast_schedule_enabled && now < *start)
    }
}

/// The user's networks.
pub(super) fn owned() -> db::Builder {
    db::table(TABLE).select([
        "id",
        "user_id",
        "uuid",
        "name",
        "description",
        "logo",
        "channel_number",
        "enabled",
        "schedule_type",
        "loop_content",
        "media_server_integration_id",
        "network_playlist_id",
        "group_name",
        "manual_schedule_recurrence",
        "schedule_gap_seconds",
        "schedule_window_days",
        "auto_regenerate_schedule",
        "schedule_generated_at",
        "broadcast_enabled",
        "broadcast_on_demand",
        "broadcast_schedule_enabled",
        "broadcast_scheduled_start",
        "broadcast_requested",
        "broadcast_started_at",
        "broadcast_pid",
        "output_format",
        "segment_duration",
        "transcode_mode",
        "video_bitrate",
        "audio_bitrate",
        "video_resolution",
        "video_codec",
        "audio_codec",
        "transcode_preset",
        "hwaccel",
        "preferred_audio_track",
        "preferred_subtitle_track",
    ])
}

/// The user's network, else a 404.
pub(super) async fn find(user: &User, id: i64) -> laravel::Result<NetworkRow> {
    owned()
        .filter(col("id").eq(id) & col("user_id").eq(user.id))
        .first::<NetworkRow>()
        .await?
        .or_abort(404)
}

async fn find_many(user: &User, keys: &[String]) -> laravel::Result<Vec<NetworkRow>> {
    let ids: Vec<i64> = keys.iter().filter_map(|key| key.parse().ok()).collect();
    owned()
        .filter(col("id").is_in(ids) & col("user_id").eq(user.id))
        .order_by(col("id").asc())
        .get::<NetworkRow>()
        .await
}

/// The editor's wall clock, as the `timestamp(0)` columns hold it.
pub(super) async fn wall_clock() -> laravel::Result<DateTime> {
    let timezone = GeneralSettings::load().await?.timezone();
    Ok(app_time::column(app_time::instant(), &timezone))
}

/// A wall-clock column as Carbon prints it (`format($format)`).
pub(super) fn formatted(at: DateTime, format: &str) -> String {
    at.to_zoned_datetime(TimeZone::UTC)
        .map(|at| php_date_format::format(&at, format))
        .unwrap_or_default()
}

/// `diffForHumans()` of a wall-clock time from now: "2 hours from now", "5 minutes ago".
pub(super) fn diff_for_humans(at: DateTime, now: DateTime) -> String {
    let instant = |at: DateTime| at.to_zoned_datetime(TimeZone::UTC).map(|at| at.timestamp()).ok();
    let (Some(at), Some(now)) = (instant(at), instant(now)) else {
        return String::new();
    };
    let span = carbon::diff_for_humans(now, at);
    if at > now {
        format!("{span} from now")
    } else {
        format!("{span} ago")
    }
}

/// The network's programme count.
pub(super) async fn programme_count(id: i64) -> laravel::Result<u64> {
    db::table("network_programmes")
        .filter(col("network_id").eq(id))
        .count()
        .await
}

/// The broadcast column's state (`broadcast_status`).
fn broadcast_status(
    network: &NetworkRow,
    broadcast: Option<&BroadcastNetwork>,
    broadcaster: &Broadcaster,
    now: DateTime,
) -> &'static str {
    if !network.broadcast_enabled {
        return "Disabled";
    }
    if network.scheduled_start_ahead(now).is_some() {
        return "Scheduled";
    }
    if network.is_broadcasting() {
        return "Live";
    }
    if broadcast.is_some_and(|broadcast| broadcaster.is_waiting_for_connection(broadcast)) {
        return "Waiting";
    }
    if network.broadcast_on_demand && network.broadcast_requested {
        return "Waiting";
    }
    if !network.broadcast_requested {
        return "Stopped";
    }
    "Starting"
}

/// `TranscodeMode::getLabel()`.
fn transcode_label(mode: &str) -> &'static str {
    match mode {
        "direct" => "Direct",
        "server" => "Media Server",
        "local" => "Local",
        _ => "Not Set",
    }
}

/// The schedule options (the Schedule Type select and filter).
pub(super) fn schedule_type_label(kind: &str) -> String {
    // `ucfirst($state)`
    let mut chars = kind.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

/// The Generate Schedule dialog's choice (`generateScheduleModalSchema()`).
pub(super) fn generate_action(url: &str, window_days: i16, schedule_type: &str) -> Action {
    let shuffle_note = if schedule_type == "shuffle" {
        " The shuffle order will be randomised afresh."
    } else {
        " The content sequence restarts from the beginning."
    };
    Action::post("generate", "Generate Schedule", url)
        .icon(Icon::CalendarDays)
        .confirm("Generate Schedule", None, "Generate")
        .field(
            Field::buttons(
                "mode",
                "How should the schedule be generated?",
                vec![
                    Choice::new("continue", "Continue from current position").description(&format!(
                        "Keeps the currently-airing programme. Regenerates the next {window_days} days from where the schedule left off. The content order stays the same - good for topping up an expiring schedule without disrupting viewers."
                    )),
                    Choice::new("reset", "Fresh start").description(&format!(
                        "Deletes all existing programmes and builds a completely new {window_days}-day schedule from scratch.{shuffle_note} Use this after reordering content, setting pins, or when you want a fresh lineup."
                    )),
                ],
            )
            .default("continue"),
        )
        .rules_from::<GenerateForm>()
}

/// The Start Broadcast confirmation, noting a scheduled start.
pub(super) fn start_action(url: &str, network: &NetworkRow, now: DateTime) -> Action {
    let base =
        "Start continuous HLS broadcasting for this network. The stream will be available at the network's HLS URL.";
    let description = match network.scheduled_start_ahead(now) {
        Some(start) => format!(
            "{base}\n\nNote: Broadcast is scheduled to start at {} ({})",
            formatted(start, "M j, Y H:i:s"),
            diff_for_humans(start, now)
        ),
        None => base.to_owned(),
    };
    Action::post("start", "Start Broadcast", url).icon(Icon::Play).confirm(
        "Start Broadcasting",
        Some(&description),
        "Confirm",
    )
}

pub(super) fn stop_action(url: &str) -> Action {
    Action::post("stop", "Stop Broadcast", url)
        .icon(Icon::CircleStop)
        .variant(Variant::Destructive)
        .confirm(
            "Stop Broadcasting",
            Some("Stop the current broadcast. Viewers will be disconnected."),
            "Confirm",
        )
}

/// The table's query, with its filters.
#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct NetworkQuery {
    search: Option<String>,
    sort: Option<String>,
    direction: Option<resource::Direction>,
    #[default = 1]
    #[validate(min_value(1))]
    page: usize,
    schedule_type: Option<String>,
    enabled: Option<String>,
}

/// The page.
#[derive(Page)]
#[page("networks/Index")]
pub struct Index {
    table: Table,
}

#[derive(db::FromRow)]
struct ContentCount {
    network_id: i64,
    total: i64,
}

pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<NetworkQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    access(&user)?;
    let filters = vec![
        TableFilter::new(
            "schedule_type",
            "Schedule type",
            vec![
                Choice::new("sequential", "Sequential"),
                Choice::new("shuffle", "Shuffle"),
                Choice::new("manual", "Manual"),
            ],
            query.schedule_type.clone(),
        ),
        TableFilter::new(
            "enabled",
            "Enabled",
            vec![Choice::new("1", "Yes"), Choice::new("0", "No")],
            query.enabled.clone(),
        ),
    ];
    let mut builder = Network::query().filter(Network::user_id.eq(user.id));
    if let Some(kind) = filters[0].value.clone() {
        builder = builder.filter(col("schedule_type").eq(kind));
    }
    if let Some(enabled) = filters[1].value.as_deref() {
        builder = builder.filter(col("enabled").eq(enabled == "1"));
    }
    let table_query = TableQuery {
        search: query.search.clone(),
        sort: query.sort.clone(),
        direction: query.direction,
        page: query.page,
    };
    let (networks, sort, pagination) = resource::paginate(
        builder,
        &table_query,
        &["name"],
        &["name", "channel_number", "schedule_generated_at"],
        "id",
    )
    .await?;
    let ids: Vec<i64> = networks.iter().map(|network| network.id).collect();
    let rows_by_id: HashMap<i64, NetworkRow> = owned()
        .filter(col("id").is_in(ids.clone()))
        .get::<NetworkRow>()
        .await?
        .into_iter()
        .map(|network| (network.id, network))
        .collect();
    let broadcasts: HashMap<i64, BroadcastNetwork> = BroadcastNetwork::query()
        .filter(BroadcastNetwork::id.is_in(ids.clone()))
        .get()
        .await?
        .into_iter()
        .map(|network| (network.id, network))
        .collect();
    let contents: HashMap<i64, i64> = db::table("network_content")
        .filter(col("network_id").is_in(ids.clone()))
        .group_by(["network_id"])
        .select(["network_id"])
        .add_select([col("id").count().alias("total")])
        .get::<ContentCount>()
        .await?
        .into_iter()
        .map(|row| (row.network_id, row.total))
        .collect();
    let server_ids: Vec<i64> = rows_by_id
        .values()
        .filter_map(|network| network.media_server_integration_id)
        .collect();
    #[derive(db::FromRow)]
    struct Named {
        id: i64,
        name: String,
    }
    let servers: HashMap<i64, String> = db::table("media_server_integrations")
        .filter(col("id").is_in(server_ids))
        .select(["id", "name"])
        .get::<Named>()
        .await?
        .into_iter()
        .map(|server| (server.id, server.name))
        .collect();
    let mut programmes: HashMap<i64, u64> = HashMap::new();
    for id in &ids {
        programmes.insert(*id, programme_count(*id).await?);
    }
    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    let now = app_time::column(app_time::instant(), &timezone);
    let now_instant = app_time::to_second(app_time::now(&timezone));
    let broadcaster = Broadcaster::load().await?;

    let mut rows = Vec::with_capacity(networks.len());
    for id in ids {
        let Some(network) = rows_by_id.get(&id) else {
            continue;
        };
        let status = broadcast_status(network, broadcasts.get(&id), &broadcaster, now);
        let mut offered = vec!["menu", "generate", "delete", "edit"];
        if network.network_playlist_id.is_some() {
            offered.push("playlist");
        }
        if network.broadcast_enabled && !network.is_broadcasting() {
            offered.push("start");
        }
        if network.is_broadcasting() {
            offered.push("stop");
        }
        let mut row = Row::new(id.to_string())
            .actions(&offered)
            .cell(
                "logo",
                network
                    .logo
                    .clone()
                    .filter(|logo| !logo.is_empty())
                    .unwrap_or_else(|| "/placeholder.png".to_owned()),
            )
            .cell("name", network.name.clone())
            .cell("enabled", network.enabled)
            .cell(
                "channel_number",
                network
                    .channel_number
                    .map_or_else(|| "-".to_owned(), |number| number.to_string()),
            )
            .cell("schedule_type", schedule_type_label(&network.schedule_type))
            .cell("content", contents.get(&id).copied().unwrap_or(0))
            .cell(
                "schedule_generated_at",
                network
                    .schedule_generated_at
                    .map_or_else(|| lang::get("Never"), |at| since(at, now_instant, &timezone)),
            )
            .cell(
                "media_server",
                network
                    .media_server_integration_id
                    .and_then(|server| servers.get(&server).cloned())
                    .unwrap_or_else(|| lang::get("None")),
            )
            .cell("transcode_mode", transcode_label(&network.transcode_mode))
            .cell("broadcast", status)
            .action(generate_action(
                &format!("{PATH}/{id}/generate"),
                network.schedule_window_days,
                &network.schedule_type,
            ))
            .action(start_action(&format!("{PATH}/{id}/start"), network, now));
        if let Some(start) = network.scheduled_start_ahead(now) {
            row = row.description("broadcast", format!("Starts: {}", diff_for_humans(start, now)));
        }
        if let Some(playlist) = network.network_playlist_id {
            row = row.url("playlist", format!("/playlists/{playlist}/edit"));
        } else {
            row = row.disable("generate");
        }
        if network.network_playlist_id.is_none() || programmes.get(&id).copied().unwrap_or(0) == 0 {
            row = row.disable("start");
        }
        rows.push(row);
    }

    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::image("logo", "Logo").toggleable(),
            Column::text("name", "Name").sortable(),
            Column::toggle("enabled", "Enabled", "/networks/{key}/flags"),
            Column::text("channel_number", "Ch #").sortable(),
            Column::badge("schedule_type", "Schedule").colors(&[
                ("Shuffle", Tone::Warning),
                ("Sequential", Tone::Info),
                ("Manual", Tone::Success),
            ]),
            Column::text("content", "Content"),
            Column::text("schedule_generated_at", "Schedule Generated").sortable(),
            Column::text("media_server", "Media Server"),
            Column::badge("transcode_mode", "Transcode")
                .colors(&[
                    ("Local", Tone::Warning),
                    ("Media Server", Tone::Info),
                    ("Direct", Tone::Success),
                ])
                .toggleable(),
            Column::badge("broadcast", "Broadcast").colors(&[
                ("Live", Tone::Success),
                ("Starting", Tone::Info),
                ("Waiting", Tone::Info),
                ("Scheduled", Tone::Warning),
                ("Stopped", Tone::Warning),
                ("Disabled", Tone::Gray),
            ]),
        ],
        rows,
        search: table_query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: vec![
            Action::visit("create", "New network", "/networks/create")
                .icon(Icon::Plus)
                .variant(Variant::Default),
        ],
        row_actions: vec![
            Action::group(
                "menu",
                "Actions",
                vec![
                    generate_action("/networks/{key}/generate", 7, "sequential"),
                    Action::visit("playlist", "View Playlist", "/networks/{key}/edit").icon(Icon::Eye),
                    Action::delete("delete", "Delete", "/networks/{key}").confirm(
                        "Delete",
                        Some("Are you sure you would like to do this?"),
                        "Delete",
                    ),
                ],
            )
            .icon(Icon::Ellipsis)
            .icon_only(),
            Action::visit("edit", "Edit", "/networks/{key}/edit")
                .icon(Icon::Pencil)
                .icon_only(),
            start_action("/networks/{key}/start", &blank_status(), now).icon_only(),
            stop_action("/networks/{key}/stop").icon_only(),
        ],
        bulk_actions: vec![
            Action::post("generate", "Generate Schedules", "/networks/generate")
                .icon(Icon::CalendarDays)
                .confirm(
                    "Generate Schedules",
                    Some("Are you sure you would like to do this?"),
                    "Confirm",
                ),
            Action::post("start", "Start Broadcast", "/networks/start")
                .icon(Icon::Play)
                .confirm(
                    "Start Broadcasting",
                    Some("Start broadcasting for the selected networks."),
                    "Confirm",
                ),
            Action::post("stop", "Stop Broadcast", "/networks/stop")
                .icon(Icon::CircleStop)
                .confirm(
                    "Stop Broadcasting",
                    Some("Stop broadcasting for the selected networks."),
                    "Confirm",
                ),
            Action::post("logo", "Set logo URL", "/networks/logo")
                .icon(Icon::Link)
                .confirm(
                    "Set logo URL",
                    Some("Apply a single logo URL to all selected networks. Leave empty to remove logos."),
                    "Apply URL",
                )
                .field(Field::text("logo", "Logo URL").help("Leave empty to remove the logo.")),
            Action::post(
                "refresh_logos",
                "Refresh logo cache (selected)",
                "/networks/refresh-logos",
            )
            .icon(Icon::RefreshCw)
            .confirm(
                "Refresh logo cache (selected)",
                Some("Clear cached logos for selected networks so they are fetched again on the next request."),
                "Refresh selected cache",
            ),
            Action::delete("delete", "Delete selected", "/networks").confirm(
                "Delete selected",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        ],
        record_action: None,
        poll: None,
        select_all: None,
        filters,
        empty: lang::trans("No networks", &[]),
    };
    Ok(Index { table }.render())
}

/// A network with no scheduled start, for the Start Broadcast action's default confirmation.
fn blank_status() -> NetworkRow {
    NetworkRow {
        broadcast_schedule_enabled: false,
        broadcast_scheduled_start: None,
        ..form::blank(0)
    }
}

/// The network's saved changes, with the model's `updated` hook: the channel projection follows
/// a change to one of its columns.
pub(super) async fn after_update(before: &NetworkRow, after: &NetworkRow, now: Timestamp) -> laravel::Result<()> {
    let projected = before.name != after.name
        || before.logo != after.logo
        || before.channel_number != after.channel_number
        || before.enabled != after.enabled
        || before.group_name != after.group_name
        || before.network_playlist_id != after.network_playlist_id;
    if projected {
        channels::sync_network(after.id, now).await?;
    }
    Ok(())
}

/// Stops a broadcast through the worker (`controlNetworkBroadcast($record, 'stop')`).
pub(super) async fn control(network: &NetworkRow, action: &str, notify: bool) -> laravel::Result<()> {
    ControlNetworkBroadcast {
        network_id: network.id,
        action: action.to_owned(),
        uuid: None,
        notify,
    }
    .dispatch()
    .await?;
    Ok(())
}

#[laravel::input]
#[validate(anyone)]
pub struct Flags {
    enabled: Option<bool>,
}

/// The Enabled switch (`ToggleColumn`): disabling a broadcasting network stops it.
pub async fn flags(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<Flags>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let before = find(&user, id).await?;
    if let Some(enabled) = input.enabled
        && enabled != before.enabled
    {
        let now = fresh_timestamp().await?;
        db::table(TABLE)
            .filter(col("id").eq(id))
            .update(Values::new().set("enabled", enabled).set("updated_at", now))
            .await?;
        let mut after = before.clone();
        after.enabled = enabled;
        after_update(&before, &after, now).await?;
        if !enabled && before.is_broadcasting() {
            control(&before, "stop", false).await?;
            toast(
                "warning",
                "Broadcast Stopped",
                Some(&format!(
                    "Network disabled - broadcast has been stopped for {}",
                    before.name
                )),
            )?;
        }
    }
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct GenerateForm {
    #[validate(required, one_of(["continue", "reset"]), label = "Mode")]
    mode: Sometimes<Option<String>>,
}

/// Generate Schedule (`GenerateNetworkSchedules`): a fresh start (`reset`) restarts a running
/// broadcast once it's generated.
pub async fn generate(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<GenerateForm>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let network = find(&user, id).await?;
    laravel::abort_if(network.network_playlist_id.is_none(), 422)?;
    let model = Network::query().find(id).await?.or_abort(404)?;
    let reset = input.mode.present().and_then(|mode| mode.as_deref()) == Some("reset");
    GenerateNetworkSchedule::requested(&model, reset).dispatch().await?;
    toast(
        "info",
        "Generating Schedule",
        Some(&lang::trans(
            "The schedule for :name is being generated. You will be notified when it is ready.",
            &[("name", &network.name)],
        )),
    )?;
    Ok(Redirect::back())
}

pub async fn generate_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let networks = find_many(&user, &input.keys).await?;
    let ids: Vec<i64> = networks.iter().map(|network| network.id).collect();
    for model in Network::query().filter(Network::id.is_in(ids)).get().await? {
        GenerateNetworkSchedule::requested(&model, false).dispatch().await?;
    }
    toast(
        "info",
        "Generating Schedules",
        Some(&lang::trans(
            "Schedules for :count networks are being generated. You will be notified as each is ready.",
            &[("count", &networks.len())],
        )),
    )?;
    Ok(Redirect::back())
}

/// Start Broadcast: marked requested, so the worker starts it when its time comes; now, unless
/// a start time is still ahead.
pub async fn start(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    access(&user)?;
    let network = find(&user, id).await?;
    laravel::abort_if(
        !network.broadcast_enabled
            || network.is_broadcasting()
            || network.network_playlist_id.is_none()
            || programme_count(id).await? == 0,
        422,
    )?;
    request_broadcast(&network).await?;
    let now = wall_clock().await?;
    match network.scheduled_start_ahead(now) {
        Some(start) => toast(
            "info",
            "Broadcast Scheduled",
            Some(&format!(
                "Broadcast will start at {} ({})",
                formatted(start, "M j, Y H:i:s"),
                diff_for_humans(start, now)
            )),
        )?,
        None => {
            // The worker starts it and notifies the owner how it went
            control(&network, "start_now", true).await?;
            toast(
                "info",
                "Starting Broadcast",
                Some(&lang::trans(
                    "The broadcast for :name is starting. You will be notified when it is on air or if it fails to start.",
                    &[("name", &network.name)],
                )),
            )?;
        }
    }
    Ok(Redirect::back())
}

/// `update(['broadcast_requested' => true])`.
async fn request_broadcast(network: &NetworkRow) -> laravel::Result<()> {
    if !network.broadcast_requested {
        db::table(TABLE)
            .filter(col("id").eq(network.id))
            .update(
                Values::new()
                    .set("broadcast_requested", true)
                    .set("updated_at", fresh_timestamp().await?),
            )
            .await?;
    }
    Ok(())
}

pub async fn start_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let networks = find_many(&user, &input.keys).await?;
    for network in &networks {
        request_broadcast(network).await?;
        control(network, "start_now", false).await?;
    }
    toast(
        "success",
        "Broadcast Started",
        Some(&format!("Broadcast start requested for {} networks.", networks.len())),
    )?;
    Ok(Redirect::back())
}

pub async fn stop(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    access(&user)?;
    let network = find(&user, id).await?;
    control(&network, "stop", false).await?;
    toast(
        "warning",
        "Broadcast Stopped",
        Some(&format!("Broadcasting stopped for {}", network.name)),
    )?;
    Ok(Redirect::back())
}

pub async fn stop_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let networks = find_many(&user, &input.keys).await?;
    for network in &networks {
        control(network, "stop", false).await?;
    }
    toast(
        "warning",
        "Broadcast Stopped",
        Some(&format!("Broadcast stopped for {} networks.", networks.len())),
    )?;
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct LogoForm {
    #[validate(required)]
    keys: Vec<String>,
    #[validate(url, label = "Logo URL")]
    logo: Option<String>,
}

/// Set logo URL: one logo for every selected network (a query update, so the projection isn't
/// touched, as PHP's `whereIn()->update()` skips the model's hooks).
pub async fn logo_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<LogoForm>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let ids: Vec<i64> = find_many(&user, &input.keys)
        .await?
        .iter()
        .map(|network| network.id)
        .collect();
    let logo = input.logo.filter(|logo| !logo.is_empty());
    db::table(TABLE)
        .filter(col("id").is_in(ids))
        .update(
            Values::new()
                .set("logo", logo)
                .set("updated_at", fresh_timestamp().await?),
        )
        .await?;
    toast(
        "success",
        "Logo updated",
        Some(&lang::get("The logo URL has been updated for the selected networks.")),
    )?;
    Ok(Redirect::back())
}

pub async fn refresh_logos_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let networks = find_many(&user, &input.keys).await?;
    let cleared =
        crate::media::logo_cache::clear_by_urls(networks.iter().filter_map(|network| network.logo.as_deref()));
    toast(
        "success",
        "Selected logo cache refreshed",
        Some(&format!("Removed {cleared} cache file(s) for selected networks.")),
    )?;
    Ok(Redirect::back())
}

/// `$record->delete()`: the `deleting` hook (the broadcast stopped by its uuid, as the row is gone
/// by the time the worker runs, and the channel projection removed), then the row, whose
/// content and programmes cascade.
async fn delete(network: &NetworkRow) -> laravel::Result<()> {
    ControlNetworkBroadcast {
        network_id: network.id,
        action: "stop_deleted".to_owned(),
        uuid: Some(network.uuid_string()),
        notify: false,
    }
    .dispatch()
    .await?;
    channels::remove_network(network.id).await?;
    db::table(TABLE).filter(col("id").eq(network.id)).delete().await?;
    Ok(())
}

pub async fn destroy(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Query(after): Query<AfterDelete>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    delete(&find(&user, id).await?).await?;
    toast("success", "Deleted", None)?;
    Ok(match after.to.as_deref() {
        Some("index") => Redirect::to(PATH),
        _ => Redirect::back(),
    })
}

pub async fn destroy_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    for network in find_many(&user, &input.keys).await? {
        delete(&network).await?;
    }
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}
