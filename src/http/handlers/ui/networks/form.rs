//! A network's create and edit pages (`CreateNetwork`, whose wizard steps are tabs here, and
//! `EditNetwork`): the Media Server, Details, Schedule, EPG and Stream Output and Broadcast
//! tabs, and the edit page's broadcast and schedule actions.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel::time::civil::DateTime;
use laravel::validation::{InvalidInput, Sometimes};
use laravel_rust_wayfinder::Page;
use serde_json::{Value, json};

use super::{
    NetworkRow, PATH, TABLE, access, after_update, find, formatted, generate_action, programme_count, start_action,
    stop_action, wall_clock,
};
use crate::http::handlers::ui::resource::list::fresh_timestamp;
use crate::http::handlers::ui::resource::{
    Action, Choice, CreateOption, CreatedOption, Field, Form, FormSection, FormTab, Icon, Method, Table, TableQuery,
    toast,
};
use crate::models::User;
use crate::network::channels;
use crate::support::{iso639, lang};

/// The create and edit page.
#[derive(Page)]
#[page("networks/Edit")]
pub struct Edit {
    title: String,
    actions: Vec<Action>,
    form: Form,
    /// The network's content (`NetworkContentRelationManager`), once it's saved.
    table: Option<Table>,
}

/// An unsaved network with the form's defaults.
pub(super) fn blank(user_id: i64) -> NetworkRow {
    NetworkRow {
        id: 0,
        user_id,
        uuid: None,
        name: String::new(),
        description: None,
        logo: None,
        channel_number: None,
        enabled: true,
        schedule_type: "sequential".to_owned(),
        loop_content: true,
        media_server_integration_id: None,
        network_playlist_id: None,
        group_name: None,
        manual_schedule_recurrence: None,
        schedule_gap_seconds: 0,
        schedule_window_days: 7,
        auto_regenerate_schedule: true,
        schedule_generated_at: None,
        broadcast_enabled: false,
        broadcast_on_demand: false,
        broadcast_schedule_enabled: false,
        broadcast_scheduled_start: None,
        broadcast_requested: false,
        broadcast_started_at: None,
        broadcast_pid: None,
        output_format: "hls".to_owned(),
        segment_duration: 6,
        transcode_mode: "local".to_owned(),
        video_bitrate: None,
        audio_bitrate: 192,
        video_resolution: None,
        video_codec: None,
        audio_codec: None,
        transcode_preset: None,
        hwaccel: None,
        preferred_audio_track: None,
        preferred_subtitle_track: None,
    }
}

fn pairs(options: &[(&str, &str)]) -> Vec<(String, String)> {
    options
        .iter()
        .map(|(value, label)| ((*value).to_owned(), (*label).to_owned()))
        .collect()
}

const SCHEDULE_TYPES: &[(&str, &str)] = &[
    ("sequential", "Sequential (play in order)"),
    ("shuffle", "Shuffle (randomized)"),
    ("manual", "Manual (schedule builder)"),
];

const RECURRENCES: &[(&str, &str)] = &[
    ("per_day", "Per Day (each day independent)"),
    ("weekly", "Weekly Template (Mon-Sun repeating)"),
    ("one_shot", "One Shot (fill window once)"),
];

const RESOLUTIONS: &[(&str, &str)] = &[
    ("3840x2160", "4K"),
    ("1920x1080", "1080p"),
    ("1280x720", "720p"),
    ("854x480", "480p"),
];

#[derive(db::FromRow)]
struct Named {
    id: i64,
    name: String,
}

/// The user's media servers (PHP offered every user's; the network may only use its owner's).
async fn media_servers(user: &User) -> laravel::Result<Vec<(String, String)>> {
    Ok(db::table("media_server_integrations")
        .filter(col("user_id").eq(user.id))
        .order_by(col("name").asc())
        .select(["id", "name"])
        .get::<Named>()
        .await?
        .into_iter()
        .map(|server| (server.id.to_string(), server.name))
        .collect())
}

/// The user's network output playlists.
async fn output_playlists(user: &User) -> laravel::Result<Vec<(String, String)>> {
    Ok(db::table("playlists")
        .filter(col("user_id").eq(user.id) & col("is_network_playlist").eq(true))
        .order_by(col("name").asc())
        .select(["id", "name"])
        .get::<Named>()
        .await?
        .into_iter()
        .map(|playlist| (playlist.id.to_string(), playlist.name))
        .collect())
}

/// Name, number, description, logo and group (the Network Details tab, and the create page's
/// Network Info step).
fn detail_fields(creating: bool) -> Vec<Field> {
    vec![
        Field::text("name", "Network Name")
            .required()
            .placeholder("e.g., Movie Classics, 80s TV, Kids Zone"),
        Field::number("channel_number", "Channel Number", Some(1), None)
            .placeholder("e.g., 100")
            .help(if creating {
                "Optional channel number for EPG ordering"
            } else {
                "Optional channel number for EPG"
            }),
        Field::textarea("description", "Description")
            .column_span_full()
            .placeholder("A channel dedicated to classic movies from the golden age of cinema"),
        Field::text("logo", "Logo URL")
            .column_span_full()
            .placeholder("https://example.com/logo.png"),
        Field::text("group_name", "Group Name")
            .column_span_full()
            .placeholder("Networks")
            .help("Group name used in the M3U playlist. Defaults to \"Networks\" if left empty."),
    ]
}

/// Schedule type, its manual options, looping, the output playlist and Enabled.
fn schedule_fields(creating: bool, playlists: Vec<(String, String)>) -> Vec<Field> {
    vec![
        Field::select("schedule_type", "Schedule Type", pairs(SCHEDULE_TYPES))
            .required()
            .default("sequential")
            .help("How content is ordered in the schedule. Manual lets you place items on a visual timeline."),
        Field::select("manual_schedule_recurrence", "Recurrence Mode", pairs(RECURRENCES))
            .default("per_day")
            .visible_when_equals("schedule_type", "manual")
            .help(if creating {
                "How the manual schedule repeats"
            } else {
                "How the manual schedule repeats across the schedule window"
            }),
        Field::number("schedule_gap_seconds", "Gap Between Programmes", Some(0), Some(3600))
            .suffix("seconds")
            .visible_when_equals("schedule_type", "manual")
            .help("Space between consecutive programmes during cascade bump (0 = no gap)"),
        Field::toggle("loop_content", "Loop Content").help("Restart from beginning when all content has played"),
        Field::select("network_playlist_id", "Output Playlist", playlists)
            .create_option(CreateOption::new(
                "Create output playlist",
                "/networks/output-playlists",
                vec![Field::text("name", "Playlist Name").placeholder("e.g., My Networks").required()],
            ))
            .column_span_full()
            .help("Select a network output playlist. Only playlists created for Networks are eligible. New playlists created here are marked for network output."),
        Field::toggle("enabled", "Enabled").column_span_full().help(if creating {
            "Enable this network for schedule generation"
        } else {
            "Disable to stop generating schedule without deleting"
        }),
    ]
}

/// Output format, segments, schedule window and auto-regeneration.
fn broadcast_timing_fields(creating: bool) -> Vec<Field> {
    let help = |create: &str, edit: &str| if creating { create.to_owned() } else { edit.to_owned() };
    vec![
        Field::select(
            "output_format",
            "Output Format",
            pairs(&[("hls", "HLS (recommended)"), ("mpegts", "MPEG-TS")]),
        )
        .required()
        .default("hls")
        .visible_when("broadcast_enabled")
        .help(&help("", "HLS provides better compatibility")),
        Field::number("segment_duration", "Segment Duration", Some(2), Some(30))
            .suffix("seconds")
            .visible_when("broadcast_enabled")
            .help(&help("", "HLS segment length (6s recommended)")),
        Field::number("schedule_window_days", "Schedule Window", Some(1), Some(30))
            .suffix("days")
            .visible_when("broadcast_enabled")
            .help(&help(
                "Days of schedule to generate",
                "How many days of programme schedule to generate in advance.",
            )),
        Field::toggle("auto_regenerate_schedule", "Auto-regenerate Schedule")
            .visible_when("broadcast_enabled")
            .help(&help(
                "Automatically regenerate when schedule is about to expire.",
                "Automatically regenerate when schedule is about to expire (within 24 hours).",
            )),
    ]
}

/// The create page's tabs (`getFormSteps()`): Media Server, Network Info, Schedule and
/// Broadcast.
fn create_tabs(servers: Vec<(String, String)>, playlists: Vec<(String, String)>) -> Vec<FormTab> {
    let mut broadcast = vec![
        Field::toggle("broadcast_enabled", "Enable Broadcasting")
            .column_span_full()
            .help("When enabled, this network will continuously broadcast content according to the schedule."),
        Field::toggle("broadcast_on_demand", "Start On Viewer Connection")
            .column_span_full()
            .visible_when("broadcast_enabled")
            .help("When enabled, broadcast waits for a viewer connection before starting automatically. Manual Start still forces immediate startup."),
    ];
    broadcast.extend(broadcast_timing_fields(true));
    vec![
        FormTab::new(
            "media_server",
            "Media Server",
            vec![
                FormSection::new(
                    None,
                    vec![
                        Field::select("media_server_integration_id", "Media Server", servers)
                            .required()
                            .placeholder("Select a media server...")
                            .help("This network will use VOD content (movies/series) from this media server."),
                    ],
                )
                .description("Networks pull their content from a media server integration. Select which media server to use."),
            ],
        )
        .icon(Icon::Server),
        FormTab::new(
            "details",
            "Network Info",
            vec![
                FormSection::new(None, detail_fields(true))
                    .columns(2)
                    .description("Give your network a name and optional branding."),
            ],
        )
        .icon(Icon::Tv),
        FormTab::new(
            "schedule",
            "Schedule",
            vec![
                FormSection::new(None, schedule_fields(true, playlists))
                    .columns(2)
                    .description("Configure how content is scheduled and where the network is published."),
            ],
        )
        .icon(Icon::CalendarDays),
        FormTab::new(
            "broadcast",
            "Broadcast",
            vec![
                FormSection::new(None, broadcast)
                    .columns(2)
                    .description("Enable live broadcasting to stream content like a real TV channel. This is optional - you can enable it later."),
            ],
        )
        .icon(Icon::Signal),
    ]
}

/// A read-only URL with a copy button (the `copy-to-clipboard` hint).
fn url_field(name: &str, label: &str) -> Field {
    Field::text(name, label).column_span_full().disabled(true).copyable()
}

/// The edit page's tabs (`getFormSections()`).
async fn edit_tabs(
    network: &NetworkRow,
    servers: Vec<(String, String)>,
    playlists: Vec<(String, String)>,
) -> laravel::Result<Vec<FormTab>> {
    let has_content = db::table("network_content")
        .filter(col("network_id").eq(network.id))
        .exists()
        .await?;
    let languages = iso639::options();
    let status = vec![
        Field::text("broadcast_status", "Status").disabled(true),
        Field::text("broadcast_started_at_display", "Started At").disabled(true),
        url_field("hls_url", "HLS Playlist URL"),
    ];
    let transcoding = vec![
        Field::buttons(
            "transcode_mode",
            "Transcode Mode",
            vec![
                Choice::new("direct", "Direct (Passthrough)").icon(Icon::Check),
                Choice::new("server", "Media Server (Jellyfin/Emby/Plex)").icon(Icon::Server),
                Choice::new("local", "Local (FFmpeg via Proxy)").icon(Icon::ArrowLeftRight),
            ],
        )
        .required()
        .default("local")
        .column_span_full()
        .help("Choose if and where transcoding should occur. Restart the broadcast after changing this setting."),
        Field::number("video_bitrate", "Video Bitrate", None, None)
            .suffix("kbps")
            .placeholder("Source")
            .visible_when_equals("transcode_mode", json!(["server", "local"])),
        Field::number("audio_bitrate", "Audio Bitrate", None, None)
            .suffix("kbps")
            .visible_when_equals("transcode_mode", json!(["server", "local"])),
        Field::select("video_resolution", "Resolution", pairs(RESOLUTIONS))
            .placeholder("Source")
            .visible_when_equals("transcode_mode", json!(["server", "local"])),
        Field::text("video_codec", "Video Codec")
            .placeholder("libx264")
            .help("e.g. libx264, h264_nvenc")
            .visible_when_equals("transcode_mode", "local"),
        Field::text("audio_codec", "Audio Codec")
            .placeholder("aac")
            .help("e.g. aac")
            .visible_when_equals("transcode_mode", "local"),
        Field::text("transcode_preset", "Encoder Preset")
            .placeholder("veryfast")
            .help("e.g. veryfast, fast, medium")
            .visible_when_equals("transcode_mode", "local"),
        Field::select("preferred_audio_track", "Preferred Audio Language", languages.clone())
            .placeholder("None (default track)")
            .help("The preferred audio language for this broadcast. Applies to every item in the schedule."),
        Field::select("preferred_subtitle_track", "Preferred Subtitle Language", languages)
            .placeholder("None (subtitles disabled)")
            .help("Enables subtitles in this language for the broadcast. Leaving this empty disables subtitles."),
        Field::select(
            "hwaccel",
            "Hardware Acceleration",
            pairs(&[("none", "None"), ("cuda", "CUDA (NVIDIA)"), ("vaapi", "VA-API")]),
        )
        .placeholder("Auto/Default")
        .column_span_full()
        .help("Hint for proxy to enable hardware acceleration if available")
        .visible_when_equals("transcode_mode", "local"),
    ];
    let mut broadcast = vec![
        Field::toggle("broadcast_enabled", "Enable Broadcasting")
            .help("When enabled, this network will continuously broadcast content according to the schedule."),
        Field::toggle("broadcast_on_demand", "Start On Viewer Connection")
            .visible_when("broadcast_enabled")
            .help("When enabled, worker waits for viewer activity before auto-starting. Manual Start still starts immediately."),
        Field::toggle("broadcast_schedule_enabled", "Schedule Start Time")
            .visible_when("broadcast_enabled")
            .help("Wait until a specific date/time before starting the broadcast."),
        Field::datetime("broadcast_scheduled_start", "Scheduled Start Time")
            .column_span_full()
            .visible_when("broadcast_enabled")
            .visible_when("broadcast_schedule_enabled")
            .help("Broadcast will wait until this time to start. Leave empty to start immediately."),
    ];
    broadcast.extend(broadcast_timing_fields(false));
    Ok(vec![
        FormTab::new(
            "media_server",
            "Media Server",
            vec![FormSection::new(
                Some("Media Server"),
                vec![
                    Field::select("media_server_integration_id", "Media Server", servers)
                        .required()
                        .disabled(has_content)
                        .help(if has_content {
                            "Cannot change once content has been added to this network."
                        } else {
                            "Networks pull VOD content from the linked media server."
                        }),
                ],
            )],
        )
        .icon(Icon::Server),
        FormTab::new(
            "details",
            "Network Details",
            vec![FormSection::new(Some("Network Details"), detail_fields(false)).columns(2)],
        )
        .icon(Icon::Tv),
        FormTab::new(
            "schedule",
            "Schedule Settings",
            vec![FormSection::new(Some("Schedule Settings"), schedule_fields(false, playlists)).columns(2)],
        )
        .icon(Icon::CalendarDays),
        FormTab::new(
            "epg",
            "EPG Output",
            vec![FormSection::new(
                Some("EPG Output"),
                vec![
                    url_field("epg_url", "EPG URL"),
                    Field::text("schedule_info", "Schedule Info")
                        .column_span_full()
                        .disabled(true),
                ],
            )],
        )
        .icon(Icon::FileText),
        FormTab::new(
            "stream",
            "Stream Output",
            vec![FormSection::new(
                Some("Stream Output"),
                vec![
                    url_field("stream_url", "Stream URL"),
                    url_field("m3u_url", "M3U Playlist URL"),
                ],
            )],
        )
        .icon(Icon::Play),
        FormTab::new(
            "broadcast",
            "Broadcast Settings",
            vec![
                FormSection::new(Some("Broadcast Settings"), broadcast).columns(2),
                FormSection::new(Some("Transcoding"), transcoding)
                    .columns(3)
                    .description("Control how media is transcoded")
                    .visible_when("broadcast_enabled"),
                FormSection::new(Some("Broadcast Status"), status).visible_when("broadcast_enabled"),
            ],
        )
        .icon(Icon::Signal),
    ])
}

/// The form's starting values, with the edit page's read-only URLs and status.
async fn values(network: &NetworkRow, root: &str) -> laravel::Result<BTreeMap<String, Value>> {
    let id = |id: Option<i64>| id.map_or_else(String::new, |id| id.to_string());
    let mut values: BTreeMap<String, Value> = [
        (
            "media_server_integration_id",
            json!(id(network.media_server_integration_id)),
        ),
        ("name", json!(network.name)),
        ("channel_number", json!(network.channel_number)),
        ("description", json!(network.description)),
        ("logo", json!(network.logo)),
        ("group_name", json!(network.group_name)),
        ("schedule_type", json!(network.schedule_type)),
        (
            "manual_schedule_recurrence",
            json!(
                network
                    .manual_schedule_recurrence
                    .clone()
                    .unwrap_or_else(|| "per_day".to_owned())
            ),
        ),
        ("schedule_gap_seconds", json!(network.schedule_gap_seconds)),
        ("loop_content", json!(network.loop_content)),
        ("network_playlist_id", json!(id(network.network_playlist_id))),
        ("enabled", json!(network.enabled)),
        ("broadcast_enabled", json!(network.broadcast_enabled)),
        ("broadcast_on_demand", json!(network.broadcast_on_demand)),
        ("broadcast_schedule_enabled", json!(network.broadcast_schedule_enabled)),
        (
            "broadcast_scheduled_start",
            json!(
                network
                    .broadcast_scheduled_start
                    .map(|at| at.strftime("%Y-%m-%dT%H:%M").to_string())
            ),
        ),
        ("output_format", json!(network.output_format)),
        ("segment_duration", json!(network.segment_duration)),
        ("schedule_window_days", json!(network.schedule_window_days)),
        ("auto_regenerate_schedule", json!(network.auto_regenerate_schedule)),
        ("transcode_mode", json!(network.transcode_mode)),
        ("video_bitrate", json!(network.video_bitrate)),
        ("audio_bitrate", json!(network.audio_bitrate)),
        ("video_resolution", json!(network.video_resolution)),
        ("video_codec", json!(network.video_codec)),
        ("audio_codec", json!(network.audio_codec)),
        ("transcode_preset", json!(network.transcode_preset)),
        ("hwaccel", json!(network.hwaccel)),
        ("preferred_audio_track", json!(network.preferred_audio_track)),
        ("preferred_subtitle_track", json!(network.preferred_subtitle_track)),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_owned(), value))
    .collect();
    if network.id == 0 {
        return Ok(values);
    }
    let uuid = network.uuid_string();
    let hls = format!("{root}/network/{uuid}/live.m3u8");
    // `getStreamUrlAttribute()`: HLS while broadcasting or asked to, else the TS stream
    let stream = if network.broadcast_enabled && (network.is_broadcasting() || network.broadcast_requested) {
        hls.clone()
    } else {
        format!("{root}/network/{uuid}/stream.ts")
    };
    let count = programme_count(network.id).await?;
    let last: Option<DateTime> = db::table("network_programmes")
        .filter(col("network_id").eq(network.id))
        .order_by(col("end_time").desc())
        .value("end_time")
        .await?;
    let schedule_info = if count > 0 {
        format!(
            "{count} programmes until {}",
            last.map_or_else(|| "unknown".to_owned(), |at| formatted(at, "M j, Y H:i"))
        )
    } else {
        "No programmes - generate schedule first".to_owned()
    };
    let broadcaster = crate::network::broadcast::Broadcaster::load().await?;
    let waiting = crate::network::broadcast::Broadcaster::find(network.id)
        .await?
        .is_some_and(|broadcast| broadcaster.is_waiting_for_connection(&broadcast));
    let status = if network.is_broadcasting() {
        format!("Broadcasting (PID: {})", network.broadcast_pid.unwrap_or_default())
    } else if waiting {
        "Started (waiting for connection)".to_owned()
    } else {
        "Not broadcasting".to_owned()
    };
    values.extend(
        [
            ("epg_url", json!(format!("{root}/network/{uuid}/epg.xml"))),
            ("schedule_info", json!(schedule_info)),
            ("stream_url", json!(stream)),
            ("m3u_url", json!(format!("{root}/network/{uuid}/playlist.m3u"))),
            ("broadcast_status", json!(status)),
            (
                "broadcast_started_at_display",
                json!(
                    network
                        .broadcast_started_at
                        .map_or_else(|| "-".to_owned(), |at| formatted(at, "M j, Y H:i:s"))
                ),
            ),
            ("hls_url", json!(hls)),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value)),
    );
    Ok(values)
}

async fn form(network: &NetworkRow, user: &User, root: &str) -> laravel::Result<Form> {
    let servers = media_servers(user).await?;
    let playlists = output_playlists(user).await?;
    let values = values(network, root).await?;
    Ok(if network.id == 0 {
        Form {
            url: PATH.to_owned(),
            method: Method::Post,
            tabs: create_tabs(servers, playlists),
            values,
            submit_label: lang::trans("Create", &[]),
        }
    } else {
        Form {
            url: format!("{PATH}/{}", network.id),
            method: Method::Put,
            tabs: edit_tabs(network, servers, playlists).await?,
            values,
            submit_label: lang::trans("Save changes", &[]),
        }
    })
}

pub async fn create(
    Authenticated(user): Authenticated<User>,
    request: Request,
) -> laravel::Result<laravel::inertia::Page> {
    access(&user)?;
    let root = crate::http::base_url::root_url(&request);
    Ok(Edit {
        title: lang::trans("New network", &[]),
        actions: Vec::new(),
        form: form(&blank(user.id), &user, &root).await?,
        table: None,
    }
    .render())
}

/// The edit page's header actions: Start or Stop Broadcast, Delete, then Generate Schedule and
/// View Playlist.
async fn header_actions(network: &NetworkRow) -> laravel::Result<Vec<Action>> {
    let id = network.id;
    let now = wall_clock().await?;
    let mut actions = Vec::new();
    if network.broadcast_enabled && !network.is_broadcasting() {
        let mut start = start_action(&format!("{PATH}/{id}/start"), network, now);
        if network.network_playlist_id.is_none() || programme_count(id).await? == 0 {
            start.disabled = true;
        }
        actions.push(start);
    }
    if network.is_broadcasting() {
        actions.push(stop_action(&format!("{PATH}/{id}/stop")));
    }
    actions.push(
        Action::delete("delete", "Delete", format!("{PATH}/{id}?to=index"))
            .icon(Icon::Trash2)
            .confirm("Delete", Some("Are you sure you would like to do this?"), "Delete"),
    );
    let mut menu = Vec::new();
    if network.schedule_type != "manual" {
        let mut generate = generate_action(
            &format!("{PATH}/{id}/generate"),
            network.schedule_window_days,
            &network.schedule_type,
        );
        if network.network_playlist_id.is_none() {
            generate.disabled = true;
        }
        menu.push(generate);
    }
    menu.push(
        Action::visit(
            "schedule_builder",
            "Schedule Builder",
            format!("{PATH}/{id}/schedule-builder"),
        )
        .icon(Icon::CalendarDays),
    );
    if let Some(playlist) = network.network_playlist_id {
        menu.push(Action::visit("playlist", "View Playlist", format!("/playlists/{playlist}/edit")).icon(Icon::Eye));
    }
    if !menu.is_empty() {
        actions.push(Action::group("more", "Actions", menu).icon(Icon::Ellipsis));
    }
    Ok(actions)
}

pub async fn edit(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Query(query): Query<TableQuery>,
    request: Request,
) -> laravel::Result<laravel::inertia::Page> {
    access(&user)?;
    let network = find(&user, id).await?;
    let root = crate::http::base_url::root_url(&request);
    Ok(Edit {
        title: network.name.clone(),
        actions: header_actions(&network).await?,
        form: form(&network, &user, &root).await?,
        table: Some(super::content::table(&network, &query).await?),
    }
    .render())
}

/// The form's fields, each sent only while it's drawn.
#[laravel::input]
#[validate(anyone)]
pub struct NetworkForm {
    #[validate(required, label = "Media Server")]
    media_server_integration_id: Sometimes<String>,
    #[validate(required, max_length(255), label = "Network Name")]
    name: Sometimes<String>,
    #[validate(min_value(1), label = "Channel Number")]
    channel_number: Sometimes<Option<i64>>,
    #[validate(max_length(1000), label = "Description")]
    description: Sometimes<Option<String>>,
    #[validate(max_length(500), url, label = "Logo URL")]
    logo: Sometimes<Option<String>>,
    #[validate(max_length(255), label = "Group Name")]
    group_name: Sometimes<Option<String>>,
    #[validate(required, one_of(["sequential", "shuffle", "manual"]), label = "Schedule Type")]
    schedule_type: Sometimes<String>,
    #[validate(one_of(["per_day", "weekly", "one_shot"]), label = "Recurrence Mode")]
    manual_schedule_recurrence: Sometimes<Option<String>>,
    #[validate(min_value(0), max_value(3600), label = "Gap Between Programmes")]
    schedule_gap_seconds: Sometimes<Option<i64>>,
    loop_content: Sometimes<bool>,
    network_playlist_id: Sometimes<Option<String>>,
    enabled: Sometimes<bool>,
    broadcast_enabled: Sometimes<bool>,
    broadcast_on_demand: Sometimes<bool>,
    broadcast_schedule_enabled: Sometimes<bool>,
    broadcast_scheduled_start: Sometimes<Option<String>>,
    #[validate(one_of(["hls", "mpegts"]), label = "Output Format")]
    output_format: Sometimes<Option<String>>,
    #[validate(min_value(2), max_value(30), label = "Segment Duration")]
    segment_duration: Sometimes<Option<i64>>,
    #[validate(min_value(1), max_value(30), label = "Schedule Window")]
    schedule_window_days: Sometimes<Option<i64>>,
    auto_regenerate_schedule: Sometimes<bool>,
    #[validate(one_of(["direct", "server", "local"]), label = "Transcode Mode")]
    transcode_mode: Sometimes<Option<String>>,
    #[validate(min_value(0), label = "Video Bitrate")]
    video_bitrate: Sometimes<Option<i64>>,
    #[validate(min_value(0), max_value(32767), label = "Audio Bitrate")]
    audio_bitrate: Sometimes<Option<i64>>,
    #[validate(one_of(["3840x2160", "1920x1080", "1280x720", "854x480"]), label = "Resolution")]
    video_resolution: Sometimes<Option<String>>,
    #[validate(max_length(255), label = "Video Codec")]
    video_codec: Sometimes<Option<String>>,
    #[validate(max_length(255), label = "Audio Codec")]
    audio_codec: Sometimes<Option<String>>,
    #[validate(max_length(255), label = "Encoder Preset")]
    transcode_preset: Sometimes<Option<String>>,
    #[validate(one_of(["none", "cuda", "vaapi"]), label = "Hardware Acceleration")]
    hwaccel: Sometimes<Option<String>>,
    #[validate(max_length(255), label = "Preferred Audio Language")]
    preferred_audio_track: Sometimes<Option<String>>,
    #[validate(max_length(255), label = "Preferred Subtitle Language")]
    preferred_subtitle_track: Sometimes<Option<String>>,
}

/// A field's message, by `key`, for `label`.
fn message(key: &str, label: &str, extra: &[(&str, &(dyn ToString + Sync))]) -> String {
    let attribute = lang::trans(label, &[]);
    let mut replacements: Vec<(&str, &(dyn ToString + Sync))> = vec![("attribute", &attribute)];
    replacements.extend_from_slice(extra);
    lang::trans(key, &replacements)
}

/// A blank text as null (Filament dehydrates an empty input to null).
fn filled(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

/// The form's values onto a copy of the network, once every check passes.
async fn prepare(user: &User, network: &NetworkRow, input: NetworkForm) -> laravel::Result<NetworkRow> {
    let mut after = network.clone();
    let mut errors = InvalidInput::new();
    let creating = network.id == 0;

    if let Sometimes::Present(server) = &input.media_server_integration_id {
        let has_content = !creating
            && db::table("network_content")
                .filter(col("network_id").eq(network.id))
                .exists()
                .await?;
        let owned = match server.parse::<i64>() {
            Ok(id) => db::table("media_server_integrations")
                .filter(col("id").eq(id) & col("user_id").eq(user.id))
                .exists()
                .await?
                .then_some(id),
            Err(_) => None,
        };
        // Locked once content is added (`disabled()`): the saved server stays
        if !has_content {
            match owned {
                Some(id) => after.media_server_integration_id = Some(id),
                None => {
                    errors.add(
                        "media_server_integration_id",
                        message("The selected :attribute is invalid.", "Media Server", &[]),
                    );
                }
            }
        }
    }
    if let Sometimes::Present(playlist) = input.network_playlist_id {
        after.network_playlist_id = match filled(playlist) {
            None => None,
            Some(id) => {
                let owned = match id.parse::<i64>() {
                    Ok(id) => db::table("playlists")
                        .filter(col("id").eq(id) & col("user_id").eq(user.id) & col("is_network_playlist").eq(true))
                        .exists()
                        .await?
                        .then_some(id),
                    Err(_) => None,
                };
                if owned.is_none() {
                    errors.add(
                        "network_playlist_id",
                        message("The selected :attribute is invalid.", "Output Playlist", &[]),
                    );
                }
                owned
            }
        };
    }
    if let Sometimes::Present(name) = input.name {
        after.name = name;
    }
    if let Sometimes::Present(number) = input.channel_number {
        after.channel_number = number.and_then(|number| i32::try_from(number).ok());
    }
    if let Sometimes::Present(description) = input.description {
        after.description = filled(description);
    }
    if let Sometimes::Present(logo) = input.logo {
        after.logo = filled(logo);
    }
    if let Sometimes::Present(group) = input.group_name {
        after.group_name = filled(group);
    }
    if let Sometimes::Present(kind) = input.schedule_type {
        after.schedule_type = kind;
    }
    if let Sometimes::Present(recurrence) = input.manual_schedule_recurrence {
        after.manual_schedule_recurrence = filled(recurrence);
    }
    if let Sometimes::Present(gap) = input.schedule_gap_seconds {
        after.schedule_gap_seconds = gap.unwrap_or(0) as i32;
    }
    if let Sometimes::Present(value) = input.loop_content {
        after.loop_content = value;
    }
    if let Sometimes::Present(value) = input.enabled {
        after.enabled = value;
    }
    if let Sometimes::Present(value) = input.broadcast_enabled {
        after.broadcast_enabled = value;
    }
    if let Sometimes::Present(value) = input.broadcast_on_demand {
        after.broadcast_on_demand = value;
    }
    if let Sometimes::Present(value) = input.broadcast_schedule_enabled {
        after.broadcast_schedule_enabled = value;
    }
    if let Sometimes::Present(start) = input.broadcast_scheduled_start {
        after.broadcast_scheduled_start = match filled(start) {
            None => None,
            Some(text) => {
                let parsed = text
                    .get(..16)
                    .and_then(|minute| minute.replace(' ', "T").parse::<DateTime>().ok());
                match parsed {
                    // `minDate(now())`: Filament's `after_or_equal` rule
                    Some(at) if at < wall_clock().await?.with().second(0).build().unwrap_or(at) => {
                        errors.add(
                            "broadcast_scheduled_start",
                            message(
                                "The :attribute field must be a date after or equal to :date.",
                                "Scheduled Start Time",
                                &[("date", &"now")],
                            ),
                        );
                        None
                    }
                    Some(at) => Some(at),
                    None => {
                        errors.add(
                            "broadcast_scheduled_start",
                            message(
                                "The :attribute field must be a valid date.",
                                "Scheduled Start Time",
                                &[],
                            ),
                        );
                        None
                    }
                }
            }
        };
    }
    if let Sometimes::Present(Some(format)) = input.output_format {
        after.output_format = format;
    }
    if let Sometimes::Present(Some(duration)) = input.segment_duration {
        after.segment_duration = duration as i16;
    }
    if let Sometimes::Present(Some(days)) = input.schedule_window_days {
        after.schedule_window_days = days as i16;
    }
    if let Sometimes::Present(value) = input.auto_regenerate_schedule {
        after.auto_regenerate_schedule = value;
    }
    if let Sometimes::Present(Some(mode)) = input.transcode_mode {
        after.transcode_mode = mode;
    }
    if let Sometimes::Present(bitrate) = input.video_bitrate {
        after.video_bitrate = bitrate.and_then(|bitrate| i32::try_from(bitrate).ok());
    }
    if let Sometimes::Present(Some(bitrate)) = input.audio_bitrate {
        after.audio_bitrate = bitrate as i16;
    }
    if let Sometimes::Present(resolution) = input.video_resolution {
        after.video_resolution = filled(resolution);
    }
    if let Sometimes::Present(codec) = input.video_codec {
        after.video_codec = filled(codec);
    }
    if let Sometimes::Present(codec) = input.audio_codec {
        after.audio_codec = filled(codec);
    }
    if let Sometimes::Present(preset) = input.transcode_preset {
        after.transcode_preset = filled(preset);
    }
    if let Sometimes::Present(hwaccel) = input.hwaccel {
        after.hwaccel = filled(hwaccel);
    }
    if let Sometimes::Present(track) = input.preferred_audio_track {
        after.preferred_audio_track = filled(track);
    }
    if let Sometimes::Present(track) = input.preferred_subtitle_track {
        after.preferred_subtitle_track = filled(track);
    }
    if !errors.is_empty() {
        return Err(errors.into());
    }
    Ok(after)
}

/// The columns the form saves.
fn saved(network: &NetworkRow) -> Values {
    Values::new()
        .set("name", network.name.as_str())
        .set("description", network.description.clone())
        .set("logo", network.logo.clone())
        .set("channel_number", network.channel_number)
        .set("enabled", network.enabled)
        .set("schedule_type", network.schedule_type.as_str())
        .set("loop_content", network.loop_content)
        .set("media_server_integration_id", network.media_server_integration_id)
        .set("network_playlist_id", network.network_playlist_id)
        .set("group_name", network.group_name.clone())
        .set("manual_schedule_recurrence", network.manual_schedule_recurrence.clone())
        .set("schedule_gap_seconds", network.schedule_gap_seconds)
        .set("schedule_window_days", network.schedule_window_days)
        .set("auto_regenerate_schedule", network.auto_regenerate_schedule)
        .set("broadcast_enabled", network.broadcast_enabled)
        .set("broadcast_on_demand", network.broadcast_on_demand)
        .set("broadcast_schedule_enabled", network.broadcast_schedule_enabled)
        .set("broadcast_scheduled_start", network.broadcast_scheduled_start)
        .set("output_format", network.output_format.as_str())
        .set("segment_duration", network.segment_duration)
        .set("transcode_mode", network.transcode_mode.as_str())
        .set("video_bitrate", network.video_bitrate)
        .set("audio_bitrate", network.audio_bitrate)
        .set("video_resolution", network.video_resolution.clone())
        .set("video_codec", network.video_codec.clone())
        .set("audio_codec", network.audio_codec.clone())
        .set("transcode_preset", network.transcode_preset.clone())
        .set("hwaccel", network.hwaccel.clone())
        .set("preferred_audio_track", network.preferred_audio_track.clone())
        .set("preferred_subtitle_track", network.preferred_subtitle_track.clone())
}

/// Create it (the `creating` hook's UUID, then the `created` hook's channel projection), then on
/// to its edit page.
pub async fn store(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<NetworkForm>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let network = prepare(&user, &blank(user.id), input).await?;
    let now = fresh_timestamp().await?;
    let id: i64 = db::table(TABLE)
        .insert_get_id(
            saved(&network)
                .set("user_id", user.id)
                .set("uuid", laravel::str::uuid().to_string())
                .set("created_at", now)
                .set("updated_at", now),
            "id",
        )
        .await?;
    channels::sync_network(id, now).await?;
    toast("success", "Created", None)?;
    Ok(Redirect::to(format!("{PATH}/{id}/edit")))
}

/// Save it. Turning the network or its broadcasting off stops a running broadcast
/// (the toggles' `afterStateUpdated()`).
pub async fn update(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<NetworkForm>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let before = find(&user, id).await?;
    let after = prepare(&user, &before, input).await?;
    if after != before {
        let now = fresh_timestamp().await?;
        db::table(TABLE)
            .filter(col("id").eq(id))
            .update(saved(&after).set("updated_at", now))
            .await?;
        after_update(&before, &after, now).await?;
    }
    if before.is_broadcasting()
        && ((before.enabled && !after.enabled) || (before.broadcast_enabled && !after.broadcast_enabled))
    {
        super::control(&before, "stop", false).await?;
        let body = if !after.enabled {
            format!("Network disabled - broadcast has been stopped for {}", before.name)
        } else {
            format!("Broadcasting disabled - stream stopped for {}", before.name)
        };
        toast("warning", "Broadcast Stopped", Some(&body))?;
    } else {
        toast("success", "Saved", None)?;
    }
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct NewOutputPlaylist {
    #[validate(required, max_length(255), label = "Playlist Name")]
    name: String,
}

/// A network output playlist made from the Output Playlist select (`createOptionUsing()`), as
/// the select's new option.
pub async fn create_output_playlist(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<NewOutputPlaylist>,
) -> laravel::Result<Json<CreatedOption>> {
    let now = fresh_timestamp().await?;
    let playlist: i64 = db::table("playlists")
        .insert_get_id(
            Values::new()
                .set("name", input.name.as_str())
                .set("uuid", laravel::str::uuid().to_string())
                .set("user_id", user.id)
                .set("is_network_playlist", true)
                .set("id_channel_by", "stream_id")
                .set("created_at", now)
                .set("updated_at", now),
            "id",
        )
        .await?;
    Ok(Json(CreatedOption {
        option: Choice::new(&playlist.to_string(), &input.name),
        title: lang::get("Output playlist created"),
        description: None,
    }))
}
