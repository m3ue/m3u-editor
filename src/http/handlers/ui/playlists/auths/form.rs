//! A Playlist Auth's create and edit form (`PlaylistAuthResource::getForm()`): the login, its
//! limits and the playlist it's assigned to, then the proxy, requests, DVR, AIOStreams, library
//! publishing and M3U TV access.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel::validation::{InvalidInput, Sometimes};
use laravel_rust_wayfinder::Page;
use serde_json::{Value, json};

use super::super::default_auth::UrlSafeCredential;
use super::{PLAYLIST_KINDS, assignments, find, now};
use crate::http::handlers::ui::resource::{Action, Choice, Field, Form, FormSection, FormTab, Method, toast};
use crate::models::{PlaylistAuth, User};
use crate::playlist::actions::assign_auths_to;
use crate::support::settings::GeneralSettings;
use laravel::lang;

/// An auth's form page.
#[derive(Page)]
#[page("playlist-auths/Edit")]
pub struct Edit {
    title: String,
    actions: Vec<Action>,
    form: Form,
}

/// `config('dvr.dvr_enabled', true) && config('proxy.proxy_integration_enabled', true)`.
fn dvr_available() -> bool {
    crate::xtream::features::dvr_enabled() && crate::xtream::features::proxy_integration_enabled()
}

/// The AIOStreams section shows with the integration on and one of the user's AIOStreams
/// servers enabled.
async fn aiostreams_available(user: &User) -> laravel::Result<bool> {
    if !crate::config::aiostreams_enabled() {
        return Ok(false);
    }
    db::table("media_server_integrations")
        .filter(col("user_id").eq(user.id) & col("type").eq("aiostreams") & col("enabled").eq(true))
        .exists()
        .await
}

/// `TvClientProfileResource::isEnabled()`: the enhanced Xtream API output is on.
async fn tv_profiles_available() -> laravel::Result<bool> {
    Ok(GeneralSettings::load().await?.bool("app_output_enabled", true))
}

#[derive(db::FromRow)]
struct Named {
    id: i64,
    name: String,
}

/// The user's rows of `table` by name, as choices.
async fn named(table: &str, user: &User) -> laravel::Result<Vec<Choice>> {
    let rows: Vec<Named> = db::table(table)
        .select(["id", "name"])
        .filter(col("user_id").eq(user.id))
        .order_by(col("name").asc())
        .get()
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| Choice::new(&row.id.to_string(), &row.name))
        .collect())
}

/// The "Assigned to Playlist" options (`morph|id`): the auth's own assignment first ("Currently
/// Assigned"), then the user's playlists, and their custom and merged playlists and aliases that
/// no other auth has.
async fn playlist_options(user: &User, auth: Option<&PlaylistAuth>) -> laravel::Result<Vec<(String, String)>> {
    let own = auth.map_or(0, |auth| auth.id);
    let mut options: Vec<(String, String)> = Vec::new();
    if let Some(auth) = auth
        && let Some((morph, id, name)) = assignments(&[auth.id]).await?.remove(&auth.id)
    {
        let label = PLAYLIST_KINDS
            .iter()
            .find(|kind| kind.0 == morph)
            .map_or("Unknown", |kind| kind.3);
        options.push((
            format!("{morph}|{id}"),
            format!("{name} ({label}) - Currently Assigned"),
        ));
    }
    for (morph, class, table, label) in PLAYLIST_KINDS {
        let mut query = db::table(table)
            .select(["id", "name"])
            .filter(col("user_id").eq(user.id))
            .order_by(col("id").asc());
        if morph != "playlist" {
            let taken: Vec<i64> = db::table("authenticatables")
                .filter(col("authenticatable_type").is_in(vec![morph, class]) & col("playlist_auth_id").ne(own))
                .pluck("authenticatable_id")
                .await?;
            query = query.filter(col("id").is_not_in(taken));
        }
        for row in query.get::<Named>().await? {
            let key = format!("{morph}|{}", row.id);
            if !options.iter().any(|(existing, _)| *existing == key) {
                options.push((key, format!("{} ({label})", row.name)));
            }
        }
    }
    Ok(options)
}

/// The form (`getForm()`).
async fn form(user: &User, auth: Option<&PlaylistAuth>) -> laravel::Result<Form> {
    let mut sections = vec![
        FormSection::new(
            None,
            vec![
                Field::text("name", "Name")
                    .help("Used to reference this auth internally.")
                    .column_span(3),
                Field::toggle("enabled", "Enabled").on().column_span(3),
                Field::text("username", "Username").column_span(2),
                Field::password("password", "Password")
                    .generate_url_safe()
                    .column_span(2),
                Field::datetime("expires_at", "Expiration (date & time)")
                    .info("If set, this account will stop working at that exact time.")
                    .column_span(2),
                Field::number("max_connections", "Max Connections", Some(1), None)
                    .info("Leave blank for unlimited. Only enforced when the assigned playlist has the proxy enabled.")
                    .help("Maximum number of concurrent streams for this auth user.")
                    .column_span(3),
                Field::toggle("stop_oldest_on_limit", "Stop Oldest Stream on Limit")
                    .info("Leave unchecked to use the global setting. Only applies when the assigned playlist has the proxy enabled.")
                    .help("When at max connections, stop the oldest stream to allow the new one. When off, use the global setting.")
                    .column_span(3),
                Field::select("assigned_playlist", "Assigned to Playlist", playlist_options(user, auth).await?)
                    .placeholder("Select a playlist or leave empty")
                    .help("Assign this auth to a specific playlist. Each auth can only be assigned to one playlist at a time.")
                    .column_span_full(),
            ],
        )
        .columns(6),
    ];
    if user.can_use_proxy() {
        sections.push(
            FormSection::new(
                Some("Proxy Access"),
                vec![
                    Field::toggle("proxy_enabled", "Enable Proxy")
                        .help("Allow this user's clients to see and use the proxy, including per-device transcoding profile selection.")
                        .column_span_full(),
                    Field::buttons(
                        "proxy_profile_access",
                        "Transcoding Profile Access",
                        vec![
                            Choice::new("all", "All profiles"),
                            Choice::new("selected", "Selected profiles"),
                            Choice::new("none", "None (direct proxy only)"),
                        ],
                    )
                    .default("all")
                    .help("Which transcoding profiles this user may apply when streaming through the proxy.")
                    .visible_when("proxy_enabled")
                    .column_span_full(),
                    Field::multi_select("proxy_stream_profile_ids", "Allowed Profiles", named("stream_profiles", user).await?)
                        .help("Only these profiles will be offered to (and accepted from) this user.")
                        .visible_when("proxy_enabled")
                        .visible_when_equals("proxy_profile_access", "selected")
                        .column_span_full(),
                ],
            )
            .description("Advertise the m3u proxy to compatible clients (e.g. the TV app) authenticating with this user, allowing them to enable proxied playback and select a transcoding profile.")
            .columns(2),
        );
    }
    sections.push(
        FormSection::new(
            Some("Content Requests"),
            vec![
                Field::toggle("request_enabled", "Enable Content Requests")
                    .help("Allow this user to request content when the assigned playlist and ARR integration also allow user requests.")
                    .column_span_full(),
                Field::toggle("auto_approve_requests", "Auto-approve Content Requests")
                    .help("Disable to require admin approval before media is added to Sonarr/Radarr.")
                    .info("When enabled, content requests from this user are sent directly to Sonarr/Radarr. When disabled, requests are held for admin approval in the Download Queue.")
                    .visible_when("request_enabled")
                    .column_span_full(),
            ],
        )
        .description("Control whether this user can browse and request content from Sonarr and Radarr.")
        .columns(2),
    );
    if dvr_available() {
        sections.push(
            FormSection::new(
                Some("DVR Access"),
                vec![
                    Field::toggle("dvr_enabled", "Enable DVR")
                        .help("Allow this user to view and schedule recordings when the assigned playlist also has DVR enabled.")
                        .column_span_full(),
                    Field::number("dvr_max_concurrent_recordings", "Max Concurrent Recordings", Some(1), Some(99))
                        .placeholder("Inherit from DVR settings")
                        .help("Override the maximum number of simultaneous recordings for this user. Leave empty to use the playlist's DVR setting.")
                        .visible_when("dvr_enabled"),
                    Field::number("dvr_storage_quota_gb", "Storage Quota (GB)", Some(1), None)
                        .placeholder("No quota")
                        .help("Maximum total disk space this user's recordings may use. Leave empty for unlimited.")
                        .visible_when("dvr_enabled"),
                ],
            )
            .description("Control whether this user can schedule and manage DVR recordings.")
            .columns(2),
        );
    }
    if aiostreams_available(user).await? {
        sections.push(
            FormSection::new(
                Some("AIOStreams Access"),
                vec![
                    Field::toggle("aiostreams_enabled", "Enable AIOStreams")
                        .help("Allow this user to browse and stream AIOStreams catalogs when the assigned playlist also has AIOStreams enabled.")
                        .column_span_full(),
                ],
            )
            .description("Control whether this user can access AIOStreams content from the assigned playlist.")
            .columns(2),
        );
    }
    if user.has_permission("use_integrations") {
        sections.push(
            FormSection::new(
                Some("Library Publishing Access"),
                vec![Field::toggle("library_publishing_enabled", "Enable Library Publishing").column_span_full()],
            )
            .description("Allow this credential to read managed Emby publishing catalogs and report sync results.")
            .columns(2),
        );
    }
    if tv_profiles_available().await? {
        let profiles = named("tv_client_profiles", user)
            .await?
            .into_iter()
            .map(|choice| (choice.value, choice.label));
        sections.push(
            FormSection::new(
                Some("M3U TV"),
                vec![
                    Field::select("tv_client_profile_id", "Settings Profile", profiles)
                        .placeholder("Use the default profile")
                        .help("Leave empty to use your default Settings Profile, if you have one.")
                        .column_span_full(),
                ],
            )
            .description("Manage the M3U TV app settings for this user with a Settings Profile.")
            .columns(2),
        );
    }

    let (url, method, submit) = match auth {
        Some(auth) => (format!("/playlist-auths/{}", auth.id), Method::Put, "Save changes"),
        None => ("/playlist-auths".to_owned(), Method::Post, "Create"),
    };
    let assigned = match auth {
        Some(auth) => assignments(&[auth.id])
            .await?
            .remove(&auth.id)
            .map(|(morph, id, _)| format!("{morph}|{id}")),
        None => None,
    };
    Ok(Form {
        url,
        method,
        tabs: vec![FormTab::new("auth", "Playlist Auth", sections)],
        values: values(auth, assigned),
        submit_label: submit.to_owned(),
    }
    .rules_from::<AuthForm>())
}

/// A JSON list column's items as strings (the multi-select's values).
fn strings(value: Option<&Value>) -> Vec<String> {
    match value {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| match item {
                Value::String(text) => Some(text.clone()),
                Value::Number(number) => Some(number.to_string()),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// The form's values: a new auth's defaults, else the record's.
fn values(auth: Option<&PlaylistAuth>, assigned: Option<String>) -> BTreeMap<String, Value> {
    let Some(auth) = auth else {
        return BTreeMap::from([
            ("enabled".to_owned(), json!(true)),
            ("proxy_enabled".to_owned(), json!(false)),
            ("proxy_profile_access".to_owned(), json!("all")),
            ("request_enabled".to_owned(), json!(false)),
            ("auto_approve_requests".to_owned(), json!(false)),
            ("dvr_enabled".to_owned(), json!(false)),
            ("aiostreams_enabled".to_owned(), json!(false)),
            ("library_publishing_enabled".to_owned(), json!(false)),
        ]);
    };
    // The column holds the editor's wall clock, which reads back as UTC
    let expires_at = auth.expires_at.map(|at| {
        at.to_zoned_datetime(TimeZone::UTC)
            .datetime()
            .strftime("%Y-%m-%dT%H:%M")
            .to_string()
    });
    BTreeMap::from([
        ("name".to_owned(), json!(auth.name)),
        ("enabled".to_owned(), json!(auth.enabled.unwrap_or(true))),
        ("username".to_owned(), json!(auth.username)),
        ("password".to_owned(), json!(auth.password)),
        ("expires_at".to_owned(), json!(expires_at)),
        ("max_connections".to_owned(), json!(auth.max_connections)),
        (
            "stop_oldest_on_limit".to_owned(),
            json!(auth.stop_oldest_on_limit.unwrap_or(false)),
        ),
        ("assigned_playlist".to_owned(), json!(assigned)),
        ("proxy_enabled".to_owned(), json!(auth.proxy_enabled.unwrap_or(false))),
        (
            "proxy_profile_access".to_owned(),
            json!(auth.proxy_profile_access.as_deref().unwrap_or("all")),
        ),
        (
            "proxy_stream_profile_ids".to_owned(),
            json!(strings(auth.proxy_stream_profile_ids.as_ref())),
        ),
        (
            "request_enabled".to_owned(),
            json!(auth.request_enabled.unwrap_or(false)),
        ),
        (
            "auto_approve_requests".to_owned(),
            json!(auth.auto_approve_requests.unwrap_or(false)),
        ),
        ("dvr_enabled".to_owned(), json!(auth.dvr_enabled.unwrap_or(false))),
        (
            "dvr_max_concurrent_recordings".to_owned(),
            json!(auth.dvr_max_concurrent_recordings),
        ),
        ("dvr_storage_quota_gb".to_owned(), json!(auth.dvr_storage_quota_gb)),
        (
            "aiostreams_enabled".to_owned(),
            json!(auth.aiostreams_enabled.unwrap_or(false)),
        ),
        (
            "library_publishing_enabled".to_owned(),
            json!(auth.library_publishing_enabled.unwrap_or(false)),
        ),
        (
            "tv_client_profile_id".to_owned(),
            json!(auth.tv_client_profile_id.map(|id| id.to_string())),
        ),
    ])
}

/// The create page.
pub async fn create(Authenticated(user): Authenticated<User>) -> laravel::Result<laravel::inertia::Page> {
    Ok(Edit {
        title: lang::get!("New playlist auth"),
        actions: Vec::new(),
        form: form(&user, None).await?,
    }
    .render())
}

/// The edit page.
pub async fn edit(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
) -> laravel::Result<laravel::inertia::Page> {
    let auth = find(&user, id).await?;
    Ok(Edit {
        title: auth.name.clone().unwrap_or_default(),
        actions: vec![
            Action::delete("delete", "Delete", format!("/playlist-auths/{}", auth.id)).confirm(
                "Delete Playlist Auth",
                Some("Are you sure you would like to do this?"),
                "Delete",
            ),
        ],
        form: form(&user, Some(&auth)).await?,
    }
    .render())
}

/// The form, each field sent only while it shows.
#[laravel::input]
#[validate(anyone)]
pub struct AuthForm {
    #[validate(required, max_length(255), label = "Name")]
    name: String,
    enabled: Sometimes<bool>,
    #[validate(required, max_length(255), UrlSafeCredential, label = "Username")]
    username: String,
    #[validate(required, max_length(255), UrlSafeCredential, label = "Password")]
    password: String,
    expires_at: Sometimes<Option<String>>,
    #[validate(min_value(1), label = "Max Connections")]
    max_connections: Sometimes<Option<i64>>,
    stop_oldest_on_limit: Sometimes<bool>,
    assigned_playlist: Sometimes<Option<String>>,
    proxy_enabled: Sometimes<bool>,
    #[validate(one_of(["all", "selected", "none"]), label = "Transcoding Profile Access")]
    proxy_profile_access: Sometimes<Option<String>>,
    #[validate(required_if(proxy_profile_access, "selected").message("The :attribute field is required."), label = "Allowed Profiles")]
    proxy_stream_profile_ids: Sometimes<Vec<String>>,
    request_enabled: Sometimes<bool>,
    auto_approve_requests: Sometimes<bool>,
    dvr_enabled: Sometimes<bool>,
    #[validate(min_value(1), max_value(99), label = "Max Concurrent Recordings")]
    dvr_max_concurrent_recordings: Sometimes<Option<i64>>,
    #[validate(min_value(1), label = "Storage Quota (GB)")]
    dvr_storage_quota_gb: Sometimes<Option<i64>>,
    aiostreams_enabled: Sometimes<bool>,
    library_publishing_enabled: Sometimes<bool>,
    tv_client_profile_id: Sometimes<Option<Value>>,
}

/// A validation message with its attribute translated.
fn message(key: &str, label: &str) -> String {
    lang::get!(key, attribute = lang::get!(label))
}

/// An id sent as a number or a string.
fn id_of(value: Option<&Value>) -> Option<i64> {
    match value {
        Some(Value::Number(number)) => number.as_i64(),
        Some(Value::String(text)) => text.trim().parse().ok(),
        _ => None,
    }
}

/// `Rule::unique('playlist_auths')->ignore($record)` and `Rule::unique('playlist_aliases')`:
/// whether another login, besides the auth `own`, has this username.
pub(crate) async fn username_taken(username: &str, own: i64) -> laravel::Result<bool> {
    Ok(db::table("playlist_auths")
        .filter(col("username").eq(username) & col("id").ne(own))
        .exists()
        .await?
        || db::table("playlist_aliases")
            .filter(col("username").eq(username))
            .exists()
            .await?)
}

/// The checked form: the columns to save, and the picked playlist (`morph|id`) when the field
/// was sent (`Some(None)` clears the assignment).
#[allow(clippy::type_complexity)]
async fn prepare(
    user: &User,
    auth: Option<&PlaylistAuth>,
    input: AuthForm,
) -> laravel::Result<(Values, Option<Option<(&'static str, i64)>>)> {
    let mut errors = InvalidInput::new();
    let own = auth.map_or(0, |auth| auth.id);

    let username = input.username.trim().to_owned();
    if username_taken(&username, own).await? {
        errors.add(
            "username",
            message("The :attribute has already been taken.", "Username"),
        );
    }

    let mut values = Values::new()
        .set("name", input.name.trim().to_owned())
        .set("username", username)
        .set("password", input.password);

    if let Sometimes::Present(picked) = &input.expires_at {
        let expires_at: Option<Timestamp> = match picked.as_deref().filter(|picked| !picked.is_empty()) {
            None => None,
            Some(picked) => match picked
                .get(..16)
                .unwrap_or(picked)
                .replace(' ', "T")
                .parse::<laravel::time::civil::DateTime>()
            {
                Ok(at) => at.to_zoned_datetime(TimeZone::UTC).ok().map(|at| at.timestamp()),
                Err(_) => {
                    errors.add(
                        "expires_at",
                        message("The :attribute field must be a valid date.", "Expiration (date & time)"),
                    );
                    None
                }
            },
        };
        values = values.set("expires_at", expires_at);
    }
    for (column, value) in [
        ("enabled", input.enabled),
        ("stop_oldest_on_limit", input.stop_oldest_on_limit),
        ("proxy_enabled", input.proxy_enabled),
        ("request_enabled", input.request_enabled),
        ("auto_approve_requests", input.auto_approve_requests),
        ("dvr_enabled", input.dvr_enabled),
        ("aiostreams_enabled", input.aiostreams_enabled),
        ("library_publishing_enabled", input.library_publishing_enabled),
    ] {
        if let Sometimes::Present(on) = value {
            values = values.set(column, on);
        }
    }
    if let Sometimes::Present(limit) = input.max_connections {
        values = values.set("max_connections", limit.map(|limit| limit as i32));
    }
    if let Sometimes::Present(limit) = input.dvr_max_concurrent_recordings {
        values = values.set("dvr_max_concurrent_recordings", limit.map(|limit| limit as i16));
    }
    if let Sometimes::Present(quota) = input.dvr_storage_quota_gb {
        values = values.set("dvr_storage_quota_gb", quota.map(|quota| quota as i32));
    }
    if let Sometimes::Present(Some(access)) = &input.proxy_profile_access {
        values = values.set("proxy_profile_access", access.clone());
    }
    if let Sometimes::Present(picked) = input.proxy_stream_profile_ids {
        // Only the user's own profiles (the select's options)
        let owned: Vec<String> = db::table("stream_profiles")
            .filter(col("user_id").eq(user.id))
            .pluck::<i64>("id")
            .await?
            .into_iter()
            .map(|id| id.to_string())
            .collect();
        let picked: Vec<String> = picked.into_iter().filter(|id| owned.contains(id)).collect();
        if picked.is_empty() {
            errors.add(
                "proxy_stream_profile_ids",
                message("The :attribute field is required.", "Allowed Profiles"),
            );
        }
        values = values.set("proxy_stream_profile_ids", json!(picked));
    }
    if let Sometimes::Present(profile) = &input.tv_client_profile_id {
        let profile = match id_of(profile.as_ref()) {
            None => None,
            Some(id) => {
                let owned = db::table("tv_client_profiles")
                    .filter(col("id").eq(id) & col("user_id").eq(user.id))
                    .exists()
                    .await?;
                if !owned {
                    errors.add(
                        "tv_client_profile_id",
                        message("The selected :attribute is invalid.", "Settings Profile"),
                    );
                }
                owned.then_some(id)
            }
        };
        values = values.set("tv_client_profile_id", profile);
    }

    let assigned = match &input.assigned_playlist {
        Sometimes::Missing => None,
        Sometimes::Present(picked) => match picked.as_deref().filter(|picked| !picked.is_empty()) {
            None => Some(None),
            Some(picked) => {
                let offered = playlist_options(user, auth).await?;
                let parsed = picked.split_once('|').and_then(|(morph, id)| {
                    let morph = PLAYLIST_KINDS.iter().find(|kind| kind.0 == morph)?.0;
                    Some((morph, id.parse::<i64>().ok()?))
                });
                match parsed.filter(|_| offered.iter().any(|(key, _)| key == picked)) {
                    Some(playlist) => Some(Some(playlist)),
                    None => {
                        errors.add(
                            "assigned_playlist",
                            message("The selected :attribute is invalid.", "Assigned to Playlist"),
                        );
                        None
                    }
                }
            }
        },
    };

    if !errors.is_empty() {
        return Err(errors.into());
    }
    Ok((values, assigned))
}

/// `assignTo()` or `clearAssignment()`.
async fn assign(auth_id: i64, picked: Option<(&str, i64)>, now: Timestamp) -> laravel::Result<()> {
    match picked {
        Some((morph, id)) => assign_auths_to(morph, id, &[], &[auth_id], now).await,
        None => {
            db::table("authenticatables")
                .filter(col("playlist_auth_id").eq(auth_id))
                .delete()
                .await?;
            Ok(())
        }
    }
}

/// Create the auth (`CreateAction::using()`), assigned to the picked playlist.
pub async fn store(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<AuthForm>,
) -> laravel::Result<Redirect> {
    let (values, assigned) = prepare(&user, None, input).await?;
    let now = now().await?;
    let id: i64 = db::table("playlist_auths")
        .insert_get_id(
            values
                .set("user_id", user.id)
                .set("created_at", now)
                .set("updated_at", now),
            "id",
        )
        .await?;
    if let Some(Some(playlist)) = assigned {
        assign(id, Some(playlist), now).await?;
    }
    toast("success", "Playlist Auth created", None)?;
    Ok(Redirect::to("/playlist-auths"))
}

/// Save the auth and its assignment. A new Settings Profile tells its signed-in devices
/// (the model's `saved` hook).
pub async fn update(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    Valid(input): Valid<AuthForm>,
) -> laravel::Result<Redirect> {
    let auth = find(&user, id).await?;
    let (values, assigned) = prepare(&user, Some(&auth), input).await?;
    let now = now().await?;
    PlaylistAuth::query()
        .filter(PlaylistAuth::id.eq(auth.id))
        .update_values(values.set("updated_at", now))
        .await?;
    if let Some(picked) = assigned {
        let current = assignments(&[auth.id])
            .await?
            .remove(&auth.id)
            .map(|(morph, id, _)| (morph, id));
        if current != picked {
            assign(auth.id, picked, now).await?;
        }
    }
    let saved = find(&user, id).await?;
    if saved.tv_client_profile_id != auth.tv_client_profile_id {
        crate::tv_notifications::notify_playlist_auth_changed(auth.id).await?;
    }
    toast("success", "Saved", None)?;
    Ok(Redirect::back())
}
