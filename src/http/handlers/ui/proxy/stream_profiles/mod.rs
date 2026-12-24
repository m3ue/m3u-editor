//! Stream Profiles (`StreamProfileResource`): the user's transcoding, Streamlink, yt-dlp and
//! adaptive profiles, with Generate Default Profiles, Copy to User and the deletes (refused
//! while an adaptive profile uses the profile). The create and edit form is in `form`.

mod form;

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel_rust_wayfinder::Page;
use serde_json::{Value, json};

use crate::http::handlers::ui::resource::list::Selected;
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Field, Icon, Row, Table, TableTab, Tone, Variant, persistent_toast, toast,
};
use crate::models::User;
use crate::proxy::stream_profile::StreamProfile;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, json as php};
use laravel::lang;

/// The profiles' pages.
pub(super) fn routes(route: &mut Router) {
    route.get("/stream-profiles", index);
    route.post("/stream-profiles", form::store);
    route.delete("/stream-profiles", destroy_selected);
    route.post("/stream-profiles/defaults", generate_defaults);
    route.post("/stream-profiles/verify-cookies", form::verify_cookies);
    route.get("/stream-profiles/create", form::create);
    route.get("/stream-profiles/{record}/edit", form::edit);
    route.put("/stream-profiles/{record}", form::update);
    route.delete("/stream-profiles/{record}", destroy);
    route.post("/stream-profiles/{record}/copy", copy_to_users);
}

/// The columns the search box reads.
const SEARCHABLE: &[&str] = &["name", "description", "format"];

/// The profiles.
#[derive(Page)]
#[page("stream-profiles/Index")]
pub struct Index {
    table: Table,
}

/// `canAccess()`: users who may use the proxy.
pub(in crate::http::handlers::ui) fn access(user: &User) -> laravel::Result<()> {
    laravel::abort_if(!user.can_use_proxy(), 403)
}

/// The user's profiles (`getTableQuery()`).
fn owned(user: &User) -> db::Builder<StreamProfile> {
    StreamProfile::query().filter(StreamProfile::user_id.eq(user.id))
}

/// A profile of the user's.
async fn find(user: &User, id: i64) -> laravel::Result<StreamProfile> {
    owned(user).find(id).await?.or_abort(404)
}

/// The table's query, with its tab.
#[laravel::query]
#[derive(Clone, Debug, Default)]
pub struct ProfileQuery {
    search: Option<String>,
    sort: Option<String>,
    direction: Option<resource::Direction>,
    #[default = 1]
    #[validate(min_value(1))]
    page: usize,
    #[serde(rename = "activeTab")]
    active_tab: Option<String>,
}

/// The backend's badge label (`formatStateUsing()`).
fn backend_label(backend: &str) -> &'static str {
    match backend {
        "streamlink" => "Streamlink",
        "ytdlp" => "yt-dlp",
        "adaptive" => "Adaptive",
        _ => "FFmpeg",
    }
}

pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<ProfileQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    access(&user)?;
    let adaptive = owned(&user)
        .filter(StreamProfile::backend.eq("adaptive"))
        .count()
        .await? as i64;
    let total = owned(&user).count().await? as i64;
    let tabs = vec![
        TableTab::new("all", "All", None, Some(total)),
        TableTab::new("transcoding", "Transcoding", None, Some(total - adaptive)),
        TableTab::new("adaptive", "Adaptive", None, Some(adaptive)),
    ];
    let active_tab = query
        .active_tab
        .clone()
        .filter(|tab| ["all", "transcoding", "adaptive"].contains(&tab.as_str()))
        .unwrap_or_else(|| "all".to_owned());
    let mut builder = owned(&user);
    match active_tab.as_str() {
        "transcoding" => builder = builder.filter(StreamProfile::backend.ne("adaptive")),
        "adaptive" => builder = builder.filter(StreamProfile::backend.eq("adaptive")),
        _ => {}
    }
    let table_query = resource::TableQuery {
        search: query.search.clone(),
        sort: query.sort.clone(),
        direction: query.direction,
        page: query.page,
    };
    let (profiles, sort, pagination) = resource::paginate(
        builder,
        &table_query,
        SEARCHABLE,
        &["name", "description", "backend", "format"],
        "id",
    )
    .await?;
    let mut row_actions = vec!["delete", "edit"];
    if user.is_admin {
        row_actions.push("copy");
    }
    let rows = profiles
        .into_iter()
        .map(|profile| {
            let backend = profile.backend.clone().unwrap_or_else(|| "ffmpeg".to_owned());
            Row::new(profile.id.to_string())
                .cell("name", json!(profile.name))
                .cell("description", json!(profile.description))
                .cell("backend", backend_label(&backend))
                .cell("format", json!(profile.format))
                .actions(&row_actions)
        })
        .collect();

    let users: Vec<Choice> = User::query()
        .filter(User::id.ne(user.id))
        .order_by(col("name").asc())
        .get()
        .await?
        .into_iter()
        .map(|other| Choice::new(&other.id.to_string(), &other.name))
        .collect();
    let mut row_menu = vec![
        Action::delete("delete", "Delete", "/stream-profiles/{key}")
            .icon_only()
            .confirm(
                "Delete Stream Profile",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        Action::visit("edit", "Edit", "/stream-profiles/{key}/edit")
            .icon(Icon::Pencil)
            .icon_only(),
    ];
    if user.is_admin {
        row_menu.push(
            Action::post("copy", "Copy to User", "/stream-profiles/{key}/copy")
                .icon(Icon::UserPlus)
                .icon_only()
                .confirm(
                    "Copy to Users",
                    Some("Select one or more users to copy this record to."),
                    "Copy",
                )
                .field(Field::multi_select("user_ids", "Users", users))
                .rules_from::<CopyTargets>(),
        );
    }

    let table = Table {
        tabs,
        active_tab: Some(active_tab),
        columns: vec![
            Column::text("name", "Name").sortable(),
            Column::text("description", "Description").sortable(),
            Column::badge("backend", "Backend").sortable().colors(&[
                ("Streamlink", Tone::Info),
                ("yt-dlp", Tone::Warning),
                ("Adaptive", Tone::Success),
                ("FFmpeg", Tone::Gray),
            ]),
            Column::badge("format", "Format").sortable(),
        ],
        rows,
        search: table_query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: vec![
            Action::post(
                "generate_defaults",
                "Generate Default Profiles",
                "/stream-profiles/defaults",
            )
            .icon(Icon::CircleCheck)
            .confirm(
                "Generate Default Profiles",
                Some("Are you sure you would like to do this?"),
                "Confirm",
            ),
            Action::visit("create", "New Profile", "/stream-profiles/create")
                .icon(Icon::Plus)
                .variant(Variant::Default),
        ],
        row_actions: row_menu,
        bulk_actions: vec![Action::delete("delete", "Delete selected", "/stream-profiles").confirm(
            "Delete selected",
            Some("Are you sure you would like to do this?"),
            "Delete",
        )],
        record_action: Some("edit".to_owned()),
        poll: None,
        select_all: None,
        filters: Vec::new(),
        empty: "No stream profiles".to_owned(),
    };
    Ok(Index { table }.render())
}

/// `getReferencingAdaptiveProfiles()`: the user's other adaptive profiles that fall back to,
/// or have a rule using, `profile`.
async fn referencing(profile: &StreamProfile) -> laravel::Result<Vec<StreamProfile>> {
    let adaptive = StreamProfile::query()
        .filter(
            StreamProfile::user_id.eq(profile.user_id)
                & StreamProfile::backend.eq("adaptive")
                & StreamProfile::id.ne(profile.id),
        )
        .get()
        .await?;
    Ok(adaptive
        .into_iter()
        .filter(|other| {
            other.else_stream_profile_id == Some(profile.id)
                || rules_of(other.rules.as_ref()).iter().any(|rule| {
                    rule.get("stream_profile_id")
                        .is_some_and(|target| php::int(target) == profile.id)
                })
        })
        .collect())
}

/// A profile's rules as a list (a JSON object's values, as PHP iterates one).
fn rules_of(rules: Option<&Value>) -> Vec<&Value> {
    match rules {
        Some(Value::Array(rules)) => rules.iter().collect(),
        Some(Value::Object(rules)) => rules.values().collect(),
        _ => Vec::new(),
    }
}

/// The names of profiles, joined (`->pluck('name')->join(', ')`).
fn names(profiles: &[StreamProfile]) -> String {
    profiles
        .iter()
        .map(|profile| profile.name.clone().unwrap_or_default())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Delete a profile, unless an adaptive profile uses it.
pub async fn destroy(Authenticated(user): Authenticated<User>, Params(id): Params<i64>) -> laravel::Result<Redirect> {
    access(&user)?;
    let profile = find(&user, id).await?;
    let using = referencing(&profile).await?;
    if !using.is_empty() {
        persistent_toast(
            "error",
            "Profile in use",
            Some(&format!(
                "{}{}. {}",
                lang::get!("This profile is referenced by the following adaptive profiles: "),
                names(&using),
                lang::get!("Remove the references before deleting.")
            )),
        )?;
        return Ok(Redirect::back());
    }
    profile.delete().await?;
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

/// Delete the selected profiles, unless any is used by an adaptive profile (then none are).
pub async fn destroy_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    let ids: Vec<i64> = input.keys.iter().filter_map(|key| key.parse().ok()).collect();
    let profiles = owned(&user).filter(StreamProfile::id.is_in(ids)).get().await?;
    let mut blocked = Vec::new();
    for profile in &profiles {
        if !referencing(profile).await?.is_empty() {
            blocked.push(profile.clone());
        }
    }
    if !blocked.is_empty() {
        persistent_toast(
            "error",
            "Some profiles could not be deleted",
            Some(&format!(
                "{}{}. {}",
                lang::get!("The following profiles are referenced by adaptive profiles and cannot be deleted: "),
                names(&blocked),
                lang::get!("Remove the references before deleting.")
            )),
        )?;
        return Ok(Redirect::back());
    }
    for profile in profiles {
        profile.delete().await?;
    }
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}

/// The editor's wall clock, as a `timestamp(0)` column holds it.
async fn now() -> laravel::Result<laravel::time::civil::DateTime> {
    let timezone = GeneralSettings::load().await?.timezone();
    Ok(app_time::column(app_time::instant(), &timezone))
}

/// The profiles "Generate Default Profiles" adds: name, description, backend, format, args.
const DEFAULT_PROFILES: [(&str, &str, &str, &str, &str); 6] = [
    (
        "Default Live Profile",
        "Optimized for live streaming content with CBR encoding.",
        "ffmpeg",
        "ts",
        "-fflags +genpts -i {input_url} -c:v libx264 -preset faster -b:v {bitrate|2000k} -maxrate {maxrate|2500k} -bufsize {bufsize|2500k} -c:a aac -b:a {audio_bitrate|128k} -f mpegts {output_args|pipe:1}",
    ),
    (
        "Default HLS Profile",
        "Optimized for live streaming with low latency, better buffering, and CBR encoding.",
        "ffmpeg",
        "m3u8",
        "-fflags +genpts -i {input_url} -c:v libx264 -preset faster -b:v {bitrate|2000k} -maxrate {maxrate|2500k} -bufsize {bufsize|2500k} -c:a aac -b:a {audio_bitrate|128k} -hls_time 2 -hls_list_size 30 -hls_flags program_date_time -f hls {output_args|index.m3u8}",
    ),
    (
        "Default HLS fMP4 Profile",
        "HLS with fragmented MP4 (CMAF) segments - required for Apple AVKit on tvOS to play HEVC/H.265 streams.",
        "ffmpeg",
        "m3u8",
        "-fflags +genpts -i {input_url} -c:v libx264 -preset faster -b:v {bitrate|2000k} -maxrate {maxrate|2500k} -bufsize {bufsize|2500k} -c:a aac -b:a {audio_bitrate|128k} -hls_time 2 -hls_list_size 30 -hls_flags program_date_time -hls_segment_type fmp4 -f hls {output_args|index.m3u8}",
    ),
    (
        "HDHomeRun / OTA Live",
        "For ATSC OTA broadcasts (HDHomeRun). Deinterlaces MPEG-2, encodes to H.264 High Profile Level 4.1 with superfast preset, and converts audio to AAC stereo.",
        "ffmpeg",
        "ts",
        "-fflags +genpts -i {input_url} -max_muxing_queue_size 1024 -vf yadif=1:-1:0 -c:v libx264 -preset superfast -b:v {bitrate|2000k} -maxrate {maxrate|2500k} -bufsize {bufsize|5000k} -fps_mode vfr -profile:v high -level 41 -c:a aac -b:a {audio_bitrate|128k} -ac 2 -f mpegts {output_args|pipe:1}",
    ),
    (
        "Default Streamlink Profile",
        "For platforms like Twitch and YouTube - extracts the stream directly without re-encoding.",
        "streamlink",
        "ts",
        "best --hls-live-edge 3",
    ),
    (
        "Default yt-dlp Profile",
        "For platforms supported by yt-dlp - extracts the best available quality without re-encoding.",
        "ytdlp",
        "ts",
        "bestvideo+bestaudio/best --no-playlist",
    ),
];

/// "Generate Default Profiles".
pub async fn generate_defaults(Authenticated(user): Authenticated<User>) -> laravel::Result<Redirect> {
    access(&user)?;
    let now = now().await?;
    for (name, description, backend, format, args) in DEFAULT_PROFILES {
        db::table("stream_profiles")
            .insert(
                Values::new()
                    .set("user_id", user.id)
                    .set("name", name)
                    .set("description", description)
                    .set("backend", backend)
                    .set("format", format)
                    .set("args", args)
                    .set("created_at", now)
                    .set("updated_at", now),
            )
            .await?;
    }
    toast("success", "Default stream profiles have been generated!", None)?;
    Ok(Redirect::back())
}

#[laravel::input]
#[validate(anyone)]
pub struct CopyTargets {
    #[validate(required, label = "Users")]
    user_ids: Vec<String>,
}

/// `CopyToUserAction`: a copy of the profile for each picked user (admins only).
pub async fn copy_to_users(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<CopyTargets>,
) -> laravel::Result<Redirect> {
    access(&user)?;
    laravel::abort_if(!user.is_admin, 403)?;
    let profile = find(&user, id).await?;
    let now = now().await?;
    let mut copied = 0;
    for target in input.user_ids.iter().filter_map(|id| id.parse::<i64>().ok()) {
        if User::query().find(target).await?.is_none() {
            continue;
        }
        db::table("stream_profiles")
            .insert(
                Values::new()
                    .set("user_id", target)
                    .set("name", profile.name.clone())
                    .set("description", profile.description.clone())
                    .set("args", profile.args.clone())
                    .set("format", profile.format.clone().unwrap_or_else(|| "ts".to_owned()))
                    .set(
                        "backend",
                        profile.backend.clone().unwrap_or_else(|| "ffmpeg".to_owned()),
                    )
                    .set("cookies_path", profile.cookies_path.clone())
                    .set("rules", profile.rules.clone())
                    .set("else_stream_profile_id", profile.else_stream_profile_id)
                    .set("max_connections", profile.max_connections)
                    .set("created_at", now)
                    .set("updated_at", now),
            )
            .await?;
        copied += 1;
    }
    let body = if copied == 1 {
        lang::get!("Copied to 1 user.")
    } else {
        lang::get!("Copied to :count users.", count = copied.to_string())
    };
    toast("success", "Copied successfully", Some(&body))?;
    Ok(Redirect::back())
}
