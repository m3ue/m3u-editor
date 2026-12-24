//! Settings Profiles (`TvClientProfileResource`, admins only, while the enhanced Xtream API
//! output is on): the M3U TV app settings the editor manages, one profile per Playlist Auth or
//! the owner's default for every other login. Each setting is "Not managed", a default the user
//! can change, or enforced (`TvClientSettings`), saved normalized
//! (`crate::xtream::client_config::normalize_settings`), and the profile's signed-in devices
//! are told to refetch it.

use std::collections::{BTreeMap, HashMap};

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel::validation::ValidRequest;
use laravel_rust_wayfinder::Page;
use serde_json::{Map, Value, json};

use crate::http::handlers::ui::resource::list::{Selected, fresh_timestamp};
use crate::http::handlers::ui::resource::{
    self, Action, Choice, Column, Field, Form, FormSection, FormTab, Icon, Method, Row, Table, Tone, Variant, toast,
};
use crate::models::User;
use crate::support::settings::GeneralSettings;
use laravel::lang;

pub(super) fn routes(route: &mut Router) {
    route.get("/devices/profiles", index);
    route.post("/devices/profiles", store);
    route.delete("/devices/profiles", destroy_selected);
    route.get("/devices/profiles/create", create);
    route.get("/devices/profiles/{record}/edit", edit);
    route.put("/devices/profiles/{record}", update);
    route.delete("/devices/profiles/{record}", destroy);
}

/// `TvClientSettings::MIN_APP_VERSION`.
const MIN_APP_VERSION: &str = "1.3.0";

/// What a setting's value is.
enum Kind {
    Bool,
    Options(&'static [(&'static str, &'static str)]),
}

/// A managed setting as the form shows it (`TvClientSettings::definitions()`).
struct Definition {
    key: &'static str,
    group: &'static str,
    label: &'static str,
    helper: Option<&'static str>,
    kind: Kind,
    app_default: &'static str,
    platforms: Option<&'static str>,
}

const fn bool(
    key: &'static str,
    group: &'static str,
    label: &'static str,
    helper: Option<&'static str>,
    app_default: bool,
    platforms: Option<&'static str>,
) -> Definition {
    Definition {
        key,
        group,
        label,
        helper,
        kind: Kind::Bool,
        app_default: if app_default { "1" } else { "0" },
        platforms,
    }
}

const fn options(
    key: &'static str,
    group: &'static str,
    label: &'static str,
    helper: Option<&'static str>,
    options: &'static [(&'static str, &'static str)],
    app_default: &'static str,
    platforms: Option<&'static str>,
) -> Definition {
    Definition {
        key,
        group,
        label,
        helper,
        kind: Kind::Options(options),
        app_default,
        platforms,
    }
}

const MEDIA_SORT: &[(&str, &str)] = &[
    ("defaultOrder", "Default"),
    ("ratingDesc", "Rating"),
    ("releaseDateDesc", "Newest First"),
    ("releaseDateAsc", "Oldest First"),
    ("recentlyAdded", "Recently Added"),
    ("recentlyUpdated", "Recently Updated"),
    ("titleAsc", "Title (A-Z)"),
    ("titleDesc", "Title (Z-A)"),
];

/// `TvClientSettings::definitions()`, in their order.
const DEFINITIONS: &[Definition] = &[
    options(
        "default_start_page",
        "home",
        "Default start page",
        Some("The screen the app opens on."),
        &[
            ("home", "Home"),
            ("search", "Search"),
            ("liveTv", "Live TV"),
            ("sports", "Sports"),
            ("movies", "Movies"),
            ("series", "Series"),
        ],
        "home",
        None,
    ),
    options(
        "home_screen_style",
        "home",
        "Home screen",
        None,
        &[("simplified", "Simplified"), ("rich", "Spotlight")],
        "rich",
        None,
    ),
    bool(
        "mobile_home_spotlight",
        "home",
        "Mobile spotlight",
        Some("Swipe through featured titles at the top of Home."),
        false,
        Some("Phones and tablets only"),
    ),
    options(
        "live_tv_layout",
        "live",
        "Live TV layout",
        None,
        &[("list", "List"), ("grid", "Grid"), ("timeline", "Timeline")],
        "list",
        None,
    ),
    options(
        "channel_column_layout",
        "live",
        "Live TV channels column",
        None,
        &[
            ("logoAndTitle", "Logo + Title"),
            ("logoOnly", "Logo Only"),
            ("titleOnly", "Title Only"),
        ],
        "logoOnly",
        None,
    ),
    options(
        "epg_start_view",
        "live",
        "EPG starts at",
        None,
        &[("currentTime", "Current time"), ("primeTime", "Prime time")],
        "currentTime",
        None,
    ),
    options(
        "epg_preview_playback",
        "live",
        "Guide preview playback",
        None,
        &[
            ("off", "Off"),
            ("pauseToPlay", "Play after pausing"),
            ("clickToPreview", "Press OK to preview"),
        ],
        "off",
        None,
    ),
    // `:count seconds`, filled in by `option_label`
    options(
        "epg_preview_delay_seconds",
        "live",
        "Preview delay",
        None,
        &[("2", ""), ("3", ""), ("5", ""), ("8", ""), ("10", "")],
        "5",
        None,
    ),
    options(
        "guide_sync_indicator",
        "live",
        "Guide sync progress",
        Some("How the app shows the program guide loading in the background."),
        &[("full", "Full notification"), ("compact", "Compact"), ("off", "Off")],
        "compact",
        None,
    ),
    bool(
        "remember_media_sort",
        "sorting",
        "Filter Persistence",
        Some("Remembers each screen's sort and filters between visits. When off, they reset each time."),
        true,
        None,
    ),
    options(
        "vod_sort_option",
        "sorting",
        "Movies sort",
        None,
        MEDIA_SORT,
        "defaultOrder",
        None,
    ),
    options(
        "series_sort_option",
        "sorting",
        "Series sort",
        None,
        MEDIA_SORT,
        "defaultOrder",
        None,
    ),
    options(
        "live_tv_sort_option",
        "sorting",
        "Live TV sort",
        None,
        &[
            ("playlistOrder", "Playlist Order"),
            ("channelNumber", "Channel Number"),
            ("alphabeticalAsc", "Alphabetical (A-Z)"),
            ("alphabeticalDesc", "Alphabetical (Z-A)"),
        ],
        "playlistOrder",
        None,
    ),
    bool(
        "vod_favorites_first",
        "sorting",
        "Movies: Favorites First",
        None,
        true,
        None,
    ),
    bool(
        "series_favorites_first",
        "sorting",
        "Series: Favorites First",
        None,
        true,
        None,
    ),
    bool(
        "live_tv_favorites_first",
        "sorting",
        "Live TV: Favorites First",
        None,
        true,
        None,
    ),
    options(
        "vod_player",
        "playback",
        "Movies and series player",
        None,
        &[("exoPlayerFirst", "Try ExoPlayer first"), ("mpv", "Use mpv")],
        "exoPlayerFirst",
        Some("Android only"),
    ),
    bool(
        "match_refresh_rate",
        "playback",
        "Match display refresh rate",
        Some("App default is on for Apple TV and off elsewhere."),
        false,
        None,
    ),
    bool(
        "hdr_enabled",
        "playback",
        "HDR mode",
        None,
        true,
        Some("Windows and Linux only"),
    ),
    bool("deinterlace", "playback", "Deinterlace video", None, false, None),
    bool(
        "prebuffer_live",
        "playback",
        "Buffer live streams before playing",
        None,
        false,
        None,
    ),
    bool(
        "surround_sound",
        "playback",
        "Surround sound on Mac (HDMI 5.1)",
        Some(
            "Apple TV, iPhone, iPad and Android devices send surround sound on their own. A Mac needs this to output 5.1 over HDMI.",
        ),
        false,
        None,
    ),
    bool(
        "audio_passthrough",
        "playback",
        "Dolby Digital and DTS passthrough on Mac",
        Some("Android devices already pass these through. Applies only with Mac surround sound on."),
        false,
        None,
    ),
    bool(
        "show_playback_diagnostics",
        "playback",
        "Show playback diagnostics",
        None,
        false,
        None,
    ),
    bool(
        "hide_overlay_on_start",
        "playback",
        "Hide player overlay on start",
        None,
        false,
        None,
    ),
    bool(
        "back_minimizes_player",
        "playback",
        "Back minimizes the player",
        None,
        false,
        Some("TV and desktop only"),
    ),
    bool(
        "background_audio",
        "playback",
        "Background audio",
        None,
        true,
        Some("Phones and tablets only"),
    ),
    bool(
        "navigation_sound_enabled",
        "interface",
        "Navigation sound",
        None,
        true,
        None,
    ),
    options(
        "color_palette",
        "interface",
        "Color theme",
        None,
        &[
            ("tv", "M3U TV"),
            ("editor", "M3U Editor"),
            ("proxy", "M3U Proxy"),
            ("oled", "OLED Black"),
            ("dracula", "Dracula"),
            ("cyberpunk", "Cyberpunk"),
        ],
        "tv",
        None,
    ),
    bool(
        "android_home_watch_next",
        "android_home",
        "Continue Watching",
        None,
        true,
        Some("Android TV only"),
    ),
    bool(
        "android_home_on_now",
        "android_home",
        "On Now channel",
        None,
        true,
        Some("Android TV only"),
    ),
    bool(
        "android_home_sports",
        "android_home",
        "Sports channel",
        None,
        true,
        Some("Android TV only"),
    ),
];

/// `TvClientSettings::groups()`.
const GROUPS: &[(&str, &str)] = &[
    ("home", "Start and Home"),
    ("live", "Live TV and Guide"),
    ("sorting", "Sorting"),
    ("playback", "Playback"),
    ("interface", "Interface"),
    ("android_home", "Android TV home screen"),
];

/// An option's label, translated (the preview delay's are `:count seconds`).
fn option_label(definition: &Definition, value: &str, label: &str) -> String {
    if definition.key == "epg_preview_delay_seconds" {
        lang::get!(":count seconds", count = value)
    } else {
        lang::get!(label)
    }
}

/// `describeValue()`.
fn describe(definition: &Definition, value: &str) -> String {
    match &definition.kind {
        Kind::Bool => lang::get!(if value == "1" { "On" } else { "Off" }),
        Kind::Options(options) => options.iter().find(|(option, _)| *option == value).map_or_else(
            || value.to_owned(),
            |(option, label)| option_label(definition, option, label),
        ),
    }
}

/// The two modes (`modeOptions()`), short for the setting rows' switch, each explained in its
/// tooltip.
fn modes() -> Vec<Choice> {
    vec![
        Choice::new("default", &lang::get!("Default")).description(&lang::get!("Default (user can change)")),
        Choice::new("enforced", &lang::get!("Enforced")).description(&lang::get!("Enforced (locked)")),
    ]
}

/// The form's field names for a setting.
fn mode_field(key: &str) -> String {
    format!("{key}_mode")
}

fn value_field(key: &str) -> String {
    format!("{key}_value")
}

/// `settingsSections()`: a card per group, a row per setting (how it's managed and its value,
/// which starts at the app's default), and the value as a hidden field sent while it's managed.
fn settings_sections() -> Vec<FormSection> {
    GROUPS
        .iter()
        .map(|(group, label)| {
            let mut fields = Vec::new();
            for definition in DEFINITIONS.iter().filter(|definition| definition.group == *group) {
                let help = [definition.helper, definition.platforms]
                    .map(|text| text.map(|text| lang::get!(text)))
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" ");
                let (options, default_value) = match &definition.kind {
                    Kind::Bool => (Vec::new(), json!(definition.app_default == "1")),
                    Kind::Options(options) => (
                        options
                            .iter()
                            .map(|(value, label)| Choice::new(value, &option_label(definition, value, label)))
                            .collect(),
                        json!(definition.app_default),
                    ),
                };
                let mut row = Field::setting(
                    &mode_field(definition.key),
                    definition.label,
                    &value_field(definition.key),
                    modes(),
                    "Not managed",
                    options,
                    default_value,
                )
                .note(&lang::get!(
                    "App default: :value",
                    value = describe(definition, definition.app_default)
                ));
                if !help.is_empty() {
                    row = row.help(&help);
                }
                fields.push(row);
                fields.push(
                    Field::hidden(&value_field(definition.key), Value::Null)
                        .visible_when_equals(&mode_field(definition.key), json!(["default", "enforced"])),
                );
            }
            FormSection::new(Some(label), fields).collapsible()
        })
        .collect()
}

/// `canAccess()`: admins, while the enhanced Xtream API output is on.
pub(in crate::http::handlers::ui) async fn access(user: &User) -> laravel::Result<()> {
    laravel::abort_if(!user.is_admin, 403)?;
    let settings = GeneralSettings::load().await?;
    laravel::abort_if(!settings.bool("app_output_enabled", true), 403)
}

/// A profile, as the list and form read it.
#[laravel::model::model(table = "tv_client_profiles")]
struct Profile {
    id: i64,
    user_id: i64,
    name: Option<String>,
    description: Option<String>,
    is_default: Option<bool>,
    settings: Option<Value>,
}

/// `HasUserFiltering`: the user's own profiles.
fn owned(user: &User) -> db::Builder<Profile> {
    Profile::query().filter(Profile::user_id.eq(user.id))
}

async fn find(user: &User, id: i64) -> laravel::Result<Profile> {
    access(user).await?;
    owned(user).find(id).await?.or_abort(404)
}

/// The list.
#[derive(Page)]
#[page("devices/Profiles")]
pub struct Profiles {
    table: Table,
}

pub async fn index(
    Authenticated(user): Authenticated<User>,
    Query(query): Query<resource::TableQuery>,
) -> laravel::Result<laravel::inertia::Page> {
    access(&user).await?;
    let (profiles, sort, pagination) =
        resource::paginate(owned(&user), &query, &["name"], &["name", "is_default"], "id").await?;
    let ids: Vec<i64> = profiles.iter().map(|profile| profile.id).collect();
    let auths: HashMap<i64, i64> = if ids.is_empty() {
        HashMap::new()
    } else {
        // `withCount('playlistAuths')`: one grouped count rather than a query per profile.
        db::table("playlist_auths")
            .select([col("tv_client_profile_id").into(), db::raw!("COUNT(*)").alias("count")] as [db::Selection; 2])
            .filter(col("tv_client_profile_id").is_in(ids))
            .group_by(["tv_client_profile_id"])
            .get::<(i64, i64)>()
            .await?
            .into_iter()
            .collect()
    };
    let rows = profiles
        .into_iter()
        .map(|profile| {
            let managed = crate::xtream::client_config::normalize_settings(profile.settings.as_ref()).len();
            Row::new(profile.id.to_string())
                .cell("name", json!(profile.name))
                .cell("description", json!(profile.description))
                .cell(
                    "is_default",
                    if profile.is_default.unwrap_or(false) {
                        "yes"
                    } else {
                        "no"
                    },
                )
                .cell("managed_settings_count", managed)
                .cell("playlist_auths_count", auths.get(&profile.id).copied().unwrap_or(0))
                .actions(&["delete", "edit"])
        })
        .collect();
    let table = Table {
        tabs: Vec::new(),
        active_tab: None,
        columns: vec![
            Column::text("name", "Name").sortable(),
            Column::text("description", "Description").toggleable(),
            Column::icon(
                "is_default",
                "Default",
                &[
                    ("yes", Icon::CircleCheck, Tone::Success),
                    ("no", Icon::CircleX, Tone::Danger),
                ],
            )
            .sortable(),
            Column::badge("managed_settings_count", "Managed Settings"),
            Column::badge("playlist_auths_count", "Playlist Auths"),
        ],
        rows,
        search: query.search().map(str::to_owned),
        searchable: true,
        sort,
        pagination,
        header_actions: vec![
            Action::visit("create", "New Profile", "/devices/profiles/create")
                .icon(Icon::Plus)
                .variant(Variant::Default),
        ],
        row_actions: vec![
            Action::delete("delete", "Delete", "/devices/profiles/{key}")
                .icon_only()
                .confirm("Delete", Some("Are you sure you would like to do this?"), "Delete"),
            Action::visit("edit", "Edit", "/devices/profiles/{key}/edit")
                .icon(Icon::Pencil)
                .icon_only(),
        ],
        bulk_actions: vec![
            Action::delete("delete", "Delete selected", "/devices/profiles").confirm(
                "Delete selected",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        ],
        record_action: Some("edit".to_owned()),
        poll: None,
        select_all: None,
        filters: Vec::new(),
        empty: "No settings profiles".to_owned(),
    };
    Ok(Profiles { table }.render())
}

/// The create and edit page.
#[derive(Page)]
#[page("devices/ProfileForm")]
pub struct ProfileForm {
    title: String,
    actions: Vec<Action>,
    form: Form,
}

fn form(url: String, method: Method, values: BTreeMap<String, Value>, submit: &str) -> Form {
    let mut sections = vec![FormSection::new(
        None,
        vec![
            Field::callout(
                "requires",
                Some(&lang::get!("Requires M3U TV :version or later", version = MIN_APP_VERSION)),
                lang::get!("Older versions ignore profiles. Settings left as \"Not managed\" keep the app's own behavior."),
                Tone::Info,
            )
            .column_span_full(),
            Field::text("name", "Profile Name"),
            Field::textarea("description", "Description"),
            Field::toggle("is_default", "Default profile").help(
                "Applies to your own login, alias logins and Playlist Auths without a profile. Only one profile can be the default.",
            ),
        ],
    )];
    sections.extend(settings_sections());
    Form {
        url,
        method,
        tabs: vec![FormTab {
            name: "profile".to_owned(),
            label: "Settings Profile".to_owned(),
            icon: None,
            sections,
        }],
        values,
        submit_label: submit.to_owned(),
    }
    .rules_from::<ProfileInput>()
}

/// A profile's values, its settings as the mode and value fields.
fn values(profile: Option<&Profile>) -> BTreeMap<String, Value> {
    let mut values = BTreeMap::new();
    values.insert(
        "name".to_owned(),
        json!(profile.and_then(|profile| profile.name.clone())),
    );
    values.insert(
        "description".to_owned(),
        json!(profile.and_then(|profile| profile.description.clone())),
    );
    values.insert(
        "is_default".to_owned(),
        json!(profile.and_then(|profile| profile.is_default).unwrap_or(false)),
    );
    let settings = profile.and_then(|profile| profile.settings.as_ref());
    for definition in DEFINITIONS {
        let entry = settings.and_then(|settings| settings.get(definition.key));
        values.insert(
            mode_field(definition.key),
            entry
                .and_then(|entry| entry.get("mode"))
                .cloned()
                .unwrap_or(Value::Null),
        );
        let value = entry
            .and_then(|entry| entry.get("value"))
            .cloned()
            .unwrap_or(Value::Null);
        // Selects hold their value as text (the preview delay is a number)
        let value = match (&definition.kind, value) {
            (Kind::Options(_), Value::Number(number)) => json!(number.to_string()),
            (Kind::Bool, Value::Null) => json!(false),
            (_, value) => value,
        };
        values.insert(value_field(definition.key), value);
    }
    values
}

pub async fn create(Authenticated(user): Authenticated<User>) -> laravel::Result<laravel::inertia::Page> {
    access(&user).await?;
    Ok(ProfileForm {
        title: lang::get!("New Profile"),
        actions: Vec::new(),
        form: form("/devices/profiles".to_owned(), Method::Post, values(None), "Create"),
    }
    .render())
}

pub async fn edit(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
) -> laravel::Result<laravel::inertia::Page> {
    let profile = find(&user, id).await?;
    Ok(ProfileForm {
        title: profile.name.clone().unwrap_or_default(),
        actions: vec![
            Action::delete("delete", "Delete", format!("/devices/profiles/{id}?to=index")).confirm(
                "Delete",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        ],
        form: form(
            format!("/devices/profiles/{id}"),
            Method::Put,
            values(Some(&profile)),
            "Save changes",
        ),
    }
    .render())
}

#[laravel::input]
#[validate(anyone)]
pub struct ProfileInput {
    #[validate(required, max_length(255), label = "Profile Name")]
    name: String,
    #[validate(max_length(255))]
    description: Option<String>,
    #[serde(default)]
    is_default: Option<bool>,
}

/// The settings' mode and value fields, which sit beside the profile's own in the body.
fn posted_fields(request: &Request) -> laravel::Result<BTreeMap<String, Value>> {
    Ok(request.json::<Map<String, Value>>()?.into_iter().collect())
}

/// The posted settings, as the profile's `settings` column holds them before normalizing.
fn posted_settings(posted: &BTreeMap<String, Value>) -> Value {
    let mut settings = Map::new();
    for definition in DEFINITIONS {
        let Some(mode) = posted.get(&mode_field(definition.key)).filter(|mode| !mode.is_null()) else {
            continue;
        };
        settings.insert(
            definition.key.to_owned(),
            json!({
                "mode": mode,
                "value": posted.get(&value_field(definition.key)).cloned().unwrap_or(Value::Null),
            }),
        );
    }
    Value::Object(crate::xtream::client_config::normalize_settings(Some(&Value::Object(
        settings,
    ))))
}

/// `saved`: one default per owner, then the profile's devices told.
async fn after_save(user: &User, id: i64, became_default: bool, was_default: bool) -> laravel::Result<()> {
    if became_default {
        db::table("tv_client_profiles")
            .filter(col("user_id").eq(user.id) & col("id").ne(id) & col("is_default").eq(true))
            .update(Values::new().set("is_default", false))
            .await?;
    }
    crate::tv_notifications::notify_profile_changed(id, user.id, became_default || was_default).await
}

pub async fn store(
    Authenticated(user): Authenticated<User>,
    submitted: ValidRequest<ProfileInput>,
) -> laravel::Result<Redirect> {
    access(&user).await?;
    let posted = posted_fields(submitted.request())?;
    let (input, _) = submitted.into_parts();
    let now = fresh_timestamp().await?;
    let is_default = input.is_default.unwrap_or(false);
    let id: i64 = db::table("tv_client_profiles")
        .insert_get_id(
            Values::new()
                .set("user_id", user.id)
                .set("name", input.name.trim().to_owned())
                .set("description", input.description.clone())
                .set("is_default", is_default)
                .set("settings", posted_settings(&posted))
                .set("created_at", now)
                .set("updated_at", now),
            "id",
        )
        .await?;
    after_save(&user, id, is_default, false).await?;
    toast("success", "Created", None)?;
    Ok(Redirect::to("/devices/profiles"))
}

pub async fn update(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    submitted: ValidRequest<ProfileInput>,
) -> laravel::Result<Redirect> {
    let profile = find(&user, id).await?;
    let posted = posted_fields(submitted.request())?;
    let (input, _) = submitted.into_parts();
    let was_default = profile.is_default.unwrap_or(false);
    let is_default = input.is_default.unwrap_or(false);
    db::table("tv_client_profiles")
        .filter(col("id").eq(profile.id))
        .update(
            Values::new()
                .set("name", input.name.trim().to_owned())
                .set("description", input.description.clone())
                .set("is_default", is_default)
                .set("settings", posted_settings(&posted))
                .set("updated_at", fresh_timestamp().await?),
        )
        .await?;
    after_save(&user, profile.id, is_default && !was_default, was_default).await?;
    toast("success", "Saved", None)?;
    Ok(Redirect::back())
}

/// `deleting`: the devices told first.
async fn delete(user: &User, profile: Profile) -> laravel::Result<()> {
    crate::tv_notifications::notify_profile_changed(profile.id, user.id, profile.is_default.unwrap_or(false)).await?;
    db::table("tv_client_profiles")
        .filter(col("id").eq(profile.id))
        .delete()
        .await?;
    Ok(())
}

pub async fn destroy(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Query(after): Query<resource::list::AfterDelete>,
) -> laravel::Result<Redirect> {
    let profile = find(&user, id).await?;
    delete(&user, profile).await?;
    toast("success", "Deleted", None)?;
    Ok(if after.to.as_deref() == Some("index") {
        Redirect::to("/devices/profiles")
    } else {
        Redirect::back()
    })
}

pub async fn destroy_selected(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<Selected>,
) -> laravel::Result<Redirect> {
    access(&user).await?;
    let ids: Vec<i64> = input.keys.iter().filter_map(|key| key.parse().ok()).collect();
    for profile in owned(&user).filter(Profile::id.is_in(ids)).get().await? {
        delete(&user, profile).await?;
    }
    toast("success", "Deleted", None)?;
    Ok(Redirect::back())
}
