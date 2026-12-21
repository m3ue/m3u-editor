//! A Playlist Alias's create and edit pages (`CreatePlaylistAlias`, `EditPlaylistAlias`): the
//! General (with its source playlist), Auth, Providers, Channel Filter (`filter`) and Output
//! tabs, the Providers' connection test, and the provider URLs of a source playlist.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel::validation::{InvalidInput, Sometimes, invalid};
use laravel_rust_wayfinder::Page;
use serde_json::{Value, json};

use super::super::default_auth::{self, UrlSafeCredential};
use super::super::sources::can_use_proxy;
use super::super::sources::output::{Header, items, pairs, profile_id};
use super::filter::{self, FilterForm};
use super::{AliasRow, MORPH, PATH, TABLE};
use crate::http::handlers::ui::resource::list::fresh_timestamp;
use crate::http::handlers::ui::resource::rules::UrlIsAllowed;
use crate::http::handlers::ui::resource::{
    Action, Choice, Field, FieldAction, Form, FormSection, FormTab, Icon, Method, fill_form, toast,
};
use crate::models::User;
use crate::playlist::short_urls;
use crate::proxy::stream_profile::StreamProfile;
use crate::support::{app_time, json as php_json, lang};

/// The default user agent (`TextInput::make('user_agent')->default(...)`).
const USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/115.0.0.0 Safari/537.36";

/// The create and edit page.
#[derive(Page)]
#[page("aliases/Edit")]
pub struct Edit {
    title: String,
    actions: Vec<Action>,
    form: Form,
}

/// An unsaved alias with the form's defaults.
pub(super) fn blank(user: &User) -> AliasRow {
    AliasRow {
        id: 0,
        user_id: user.id,
        playlist_id: None,
        custom_playlist_id: None,
        merged_playlist_id: None,
        name: String::new(),
        uuid: String::new(),
        description: None,
        user_agent: USER_AGENT.to_owned(),
        xtream_config: None,
        inherit_dns_failover: true,
        username: None,
        password: None,
        expires_at: None,
        group_filter: None,
        hdhr_enabled: true,
        m3u_enabled: true,
        xapi_enabled: true,
        xmltv_enabled: true,
        m3u_url_template: None,
        enable_proxy: false,
        enable_logo_proxy: false,
        streams: 0,
        available_streams: 0,
        strict_live_ts: Some(false),
        use_sticky_session: Some(false),
        stream_profile_id: None,
        vod_stream_profile_id: None,
        custom_headers: Some(json!([])),
        short_urls_enabled: false,
        short_urls: None,
        default_auth_mode: "uuid".to_owned(),
        default_auth_password: None,
        internal_auth_secret: None,
        xtream_status: None,
        created_at: None,
        updated_at: None,
    }
}

/// The columns the form saves (and Duplicate copies).
macro_rules! saved_columns {
    ($callback:ident, $alias:expr) => {
        $callback!(
            $alias,
            playlist_id,
            custom_playlist_id,
            merged_playlist_id,
            name,
            uuid,
            description,
            user_agent,
            xtream_config,
            inherit_dns_failover,
            username,
            password,
            expires_at,
            group_filter,
            hdhr_enabled,
            m3u_enabled,
            xapi_enabled,
            xmltv_enabled,
            m3u_url_template,
            enable_proxy,
            enable_logo_proxy,
            streams,
            available_streams,
            strict_live_ts,
            use_sticky_session,
            stream_profile_id,
            vod_stream_profile_id,
            custom_headers,
            short_urls_enabled,
            short_urls,
            default_auth_mode,
            default_auth_password,
            internal_auth_secret,
            xtream_status,
        )
    };
}

/// `create($data)`: every saved column inserted, with the model's `creating` hook (a new ordered
/// UUID), then the `created` hook's admin viewer. Returns the new id.
pub(super) async fn insert(alias: &AliasRow, now: Timestamp) -> laravel::Result<i64> {
    let mut alias = alias.clone();
    alias.uuid = crate::support::strings::ordered_uuid(app_time::instant());
    // A copy's short URLs are its own, made when it's next saved with them on
    alias.short_urls = None;
    macro_rules! every {
        ($alias:expr, $($column:ident),* $(,)?) => {{
            let mut values = Values::new();
            $(values = values.set(stringify!($column), $alias.$column.clone());)*
            values
        }};
    }
    let values = saved_columns!(every, alias)
        .set("user_id", alias.user_id)
        .set("created_at", now)
        .set("updated_at", now);
    let id = db::table(TABLE).insert_get_id(values, "id").await?;
    crate::models::PlaylistViewer::create_admin(MORPH, id, now).await?;
    Ok(id)
}

/// The source playlist's kind (`source_type`).
fn source_type(alias: &AliasRow) -> &'static str {
    if alias.custom_playlist_id.is_some() {
        "custom_playlist"
    } else if alias.merged_playlist_id.is_some() {
        "merged_playlist"
    } else {
        "playlist"
    }
}

/// `sourcePlaylistOptions()`: the user's playlists of each kind, by name.
async fn source_options(user: &User, table: &str) -> laravel::Result<Vec<Choice>> {
    #[derive(db::FromRow)]
    struct Named {
        id: i64,
        name: String,
    }
    let found: Vec<Named> = db::table(table)
        .select(["id", "name"])
        .filter(col("user_id").eq(user.id))
        .order_by(col("name").asc())
        .get()
        .await?;
    Ok(found
        .iter()
        .map(|playlist| Choice::new(&playlist.id.to_string(), &playlist.name))
        .collect())
}

/// The General tab.
async fn general_tab(alias: &AliasRow, user: &User) -> laravel::Result<FormTab> {
    let creating = alias.id == 0;
    let mut fields = vec![
        Field::text("name", "Name")
            .required()
            .help("Enter the name of the alias. Internal use only."),
        Field::text("user_agent", "User agent")
            .required()
            .help("User agent string to use for making requests."),
        Field::textarea("description", "Description")
            .column_span_full()
            .help("Optional description for your reference."),
    ];
    if !creating {
        fields.extend([
            Field::toggle("edit_uuid", "View/Update Unique Identifier").column_span_full(),
            Field::text("uuid", "Unique Identifier")
                .required()
                .column_span_full()
                .visible_when("edit_uuid")
                .help("3-36 characters. Only letters, numbers, hyphens, and underscores are allowed.")
                .hint(
                    "Be careful changing this value as this will change the URLs for the Playlist, its EPG, and HDHR.",
                ),
        ]);
    }
    let standard = source_options(user, "playlists").await?;
    let custom = source_options(user, "custom_playlists").await?;
    let merged = source_options(user, "merged_playlists").await?;
    let multiple = "Multiple provider credentials can be configured to match source providers.";
    let source = vec![
        Field::select(
            "source_type",
            "Playlist type",
            pairs(&[
                ("playlist", "Standard Playlist"),
                ("custom_playlist", "Custom Playlist"),
                ("merged_playlist", "Merged Playlist"),
            ]),
        )
        .required()
        .default("playlist")
        .sets_on_change(None, &[("source_id", json!(""))])
        .help("Choose the kind of playlist this alias points at. Changing it clears the selected playlist."),
        Field::select(
            "source_id",
            "Playlist",
            standard
                .iter()
                .map(|choice| (choice.value.clone(), choice.label.clone())),
        )
        .required()
        .options_when("source_type", "playlist", standard)
        .options_when("source_type", "custom_playlist", custom)
        .options_when("source_type", "merged_playlist", merged)
        .help_when_all(&[("source_type", json!("custom_playlist"))], multiple)
        .help_when_all(&[("source_type", json!("merged_playlist"))], multiple)
        .help("Only one set of alternative credentials can be configured."),
    ];
    let mut sections = vec![FormSection::new(Some("General"), fields).columns(2)];
    let mut source_section = FormSection::new(Some("Source Playlist"), source).columns(2);
    if !creating {
        source_section = source_section.description(
            "Pointing the alias at another playlist clears its channel filter and bouquets when you save.",
        );
    }
    sections.push(source_section);
    Ok(FormTab::new("general", "General", sections).icon(Icon::Settings))
}

/// The Auth tab.
fn auth_tab() -> FormTab {
    FormTab::new(
        "auth",
        "Auth",
        vec![
            FormSection::new(
                Some("Auth (optional)"),
                vec![
                    Field::text("username", "Username").help(
                        "Optional: Set credentials to access this alias via Xtream API. Must be unique across all aliases and playlist auths.",
                    ),
                    Field::password("password", "Password").generate_url_safe(),
                    Field::datetime("expires_at", "Expiration (date & time)")
                        .column_span_full()
                        .help("If set, this alias credentials will stop working at that exact time."),
                ],
            )
            .columns(2),
            default_auth::section(),
        ],
    )
    .icon(Icon::KeyRound)
}

/// The Providers tab.
fn providers_tab(alias: &AliasRow) -> FormTab {
    let record = if alias.id == 0 {
        "create".to_owned()
    } else {
        alias.id.to_string()
    };
    FormTab::new(
        "providers",
        "Providers",
        vec![
            FormSection::new(
                Some("Provider Credentials"),
                vec![
                    Field::toggle("inherit_dns_failover", "Inherit DNS failover from source playlist")
                        .column_span_full()
                        .help("When enabled, if the source playlist fails over to a new URL, this alias will automatically follow the new URL while keeping its own credentials."),
                    Field::buttons_row(
                        "provider_actions",
                        vec![
                            FieldAction::new(
                                "provider_urls",
                                "Use the source playlist's provider URLs",
                                format!("{PATH}/provider-urls"),
                            )
                            .icon(Icon::RefreshCw)
                            .sends(&["source_type", "source_id"])
                            .confirm(
                                "Use the source playlist's provider URLs",
                                Some("Replace the providers below with one entry per provider URL of the selected playlist?"),
                                "Replace",
                            ),
                        ],
                    )
                    .column_span_full(),
                    Field::repeater(
                        "xtream_config",
                        "Providers",
                        vec![
                            Field::text("url", "Provider URL")
                                .required()
                                .column_span(2)
                                .help("The provider URL the source streams use, in <url>:<port> format - without trailing slash (/)."),
                            Field::text("username", "Xtream API Username"),
                            Field::password("password", "Xtream API Password"),
                            Field::toggle("replace_url_enabled", "Replace provider URL")
                                .column_span(2)
                                .help("Send streams from this provider to a different URL, e.g. a VPN-only address. The rest of the stream URL is kept. Credentials are optional when enabled - leave them empty to keep the provider's own."),
                            Field::text("replace_url", "Replacement URL")
                                .required()
                                .visible_when("replace_url_enabled")
                                .column_span(2)
                                .help("Clients receive this URL in place of the provider URL. When the proxy is enabled, the proxy fetches from it instead, so it must be reachable from the proxy server."),
                        ],
                        2,
                    )
                    .repeater_items(
                        "Add to providers",
                        &["url"],
                        "New provider",
                        BTreeMap::from([
                            ("url".to_owned(), json!("")),
                            ("username".to_owned(), json!("")),
                            ("password".to_owned(), json!("")),
                            ("replace_url_enabled".to_owned(), json!(false)),
                            ("replace_url".to_owned(), json!("")),
                        ]),
                    )
                    .item_action(
                        FieldAction::new(
                            "test_xtream_connection",
                            "Test connection",
                            format!("{PATH}/{record}/test-xtream"),
                        )
                        .icon(Icon::Signal)
                        .tooltip("Test Xtream API connection using the credentials below")
                        .sends(&["user_agent", "source_type", "source_id"]),
                    )
                    .column_span_full()
                    .info("The provider URL decides which streams an entry applies to: the Xtream API URL for Xtream playlists, or the start of the stream URLs (e.g. http://provider.com:8080) for M3U playlists. Streams that match no entry are left unchanged.")
                    .help("Each entry applies to the streams from its provider URL. Swap in different credentials, replace the provider URL clients receive, or both."),
                ],
            ),
        ],
    )
    .icon(Icon::Server)
}

/// The Output tab.
async fn output_tab(user: &User) -> laravel::Result<FormTab> {
    let toggle = |name: &str, label: &str| Field::toggle(name, label);
    let mut sections = vec![
        FormSection::new(
            Some("Playlist Output"),
            vec![
                toggle("hdhr_enabled", "HDHR"),
                toggle("m3u_enabled", "M3U"),
                toggle("xapi_enabled", "Xtream API"),
                toggle("xmltv_enabled", "XMLTV (EPG)"),
                Field::text("m3u_url_template", "Custom stream URL format (M3U only)")
                    .placeholder("pipe:///path/to/wrapper.sh '{url}'")
                    .column_span_full()
                    .info("{url} is replaced with the stream URL, and {url_encoded} with a URL-encoded version for use as a query parameter. In shell commands, put single quotes around {url}.")
                    .help("Add text around every stream URL in the M3U of this alias, e.g. http://proxy/?url={url_encoded}. Leave empty to use the normal URL."),
            ],
        )
        .description("Determines how the playlist is output")
        .columns(4),
    ];
    let mut streaming = Vec::new();
    if can_use_proxy(user) {
        streaming.extend([
            toggle("enable_proxy", "Enable Stream Proxy").help("When enabled, all streams will be proxied through the application. This allows for better compatibility with various clients and enables features such as stream limiting and output format selection."),
            toggle("enable_logo_proxy", "Enable Logo Proxy").help("When enabled, channel logos will be proxied through the application. Logos will be cached for up to 30 days to reduce bandwidth and speed up loading times."),
        ]);
    }
    streaming.push(
        Field::number("streams", "HDHR/Xtream API Streams", Some(0), None)
            .required()
            .column_span_full()
            .info("Enter 0 to use to use provider defined value. This value is also used when generating the Xtream API user info response.")
            .help("Number of streams available for HDHR and Xtream API service (if using)."),
    );
    sections.push(
        FormSection::new(Some("Streaming Output"), streaming)
            .description("Output processing options")
            .columns(2),
    );
    sections.push(
        FormSection::new(
            None,
            vec![
                Field::number("available_streams", "Available Streams", Some(0), None)
                    .required()
                    .hint("Set to 0 for unlimited streams.")
                    .help("Number of streams available for this provider. If set to a value other than 0, will prevent any streams from starting if the number of active streams exceeds this value."),
                toggle("strict_live_ts", "Enable Strict Live TS Handling")
                    .link("Learn More", "https://m3ue.sparkison.dev/docs/proxy/strict-live-ts")
                    .help("Enhanced stability for direct (non-transcoded) live MPEG-TS streams with PVR clients like Kodi and HDHomeRun. Has no effect on streams that use a transcoding profile."),
                toggle("use_sticky_session", "Enable Sticky Session Handler")
                    .link("Learn More", "https://m3ue.sparkison.dev/docs/proxy/sticky-sessions")
                    .help("Lock clients to specific backend origins after redirects to prevent playback loops when load balancers bounce between origins. Disable if your provider doesn't use load balancing."),
            ],
        )
        .visible_when("enable_proxy")
        .columns(3),
    );
    let profiles = StreamProfile::choices(user.id).await?;
    sections.push(
        FormSection::new(
            Some("Transcoding Settings (optional)"),
            vec![
                Field::select("stream_profile_id", "Live Streaming Profile", profiles.clone())
                    .placeholder("Leave empty for direct stream proxying")
                    .help("Select a transcoding profile to apply to Live streams for external clients (VLC, Kodi, etc.). Does not affect the in-app player. Leave empty for direct stream proxying."),
                Field::select("vod_stream_profile_id", "VOD and Series Streaming Profile", profiles)
                    .placeholder("Leave empty for direct stream proxying")
                    .info("Time seeking is not supported when transcoding VOD or Series streams. This is a limitation of live-transcoding. Leave empty to allow time seeking.")
                    .help("Select a transcoding profile to apply to VOD and Series streams for external clients (VLC, Kodi, etc.). Does not affect the in-app player. Leave empty for direct stream proxying."),
            ],
        )
        .visible_when("enable_proxy")
        .columns(2),
    );
    sections.push(
        FormSection::new(
            Some("HTTP Headers (optional)"),
            vec![
                Field::repeater(
                    "custom_headers",
                    "",
                    vec![
                        Field::text("header", "Header")
                            .required()
                            .placeholder("e.g. Authorization"),
                        Field::text("value", "Value")
                            .required()
                            .placeholder("e.g. Bearer abc123"),
                    ],
                    2,
                )
                .repeater_items(
                    "Add to custom headers",
                    &["header"],
                    "New header",
                    BTreeMap::from([("header".to_owned(), json!("")), ("value".to_owned(), json!(""))]),
                )
                .help("Add any custom headers to include when streaming a channel/episode.")
                .column_span_full(),
            ],
        )
        .visible_when("enable_proxy"),
    );
    Ok(FormTab::new("output", "Output", sections).icon(Icon::ArrowUpRight))
}

/// The alias's provider entries (the `xtream_config` accessor: a legacy single entry, or the
/// list's entries with a URL), each with every field.
fn provider_entries(config: Option<&Value>) -> Vec<Value> {
    let entries: Vec<&Value> = match config {
        Some(Value::Object(entry)) if entry.contains_key("url") => vec![config.unwrap_or(&Value::Null)],
        Some(Value::Array(list)) => list.iter().collect(),
        Some(Value::Object(map)) => map.values().collect(),
        _ => Vec::new(),
    };
    let text = |entry: &Value, key: &str| {
        entry
            .get(key)
            .filter(|value| !value.is_null())
            .map(php_json::to_string)
            .unwrap_or_default()
    };
    entries
        .into_iter()
        .filter(|entry| entry.get("url").is_some_and(php_json::truthy))
        .map(|entry| {
            json!({
                "url": text(entry, "url"),
                "username": text(entry, "username"),
                "password": text(entry, "password"),
                "replace_url_enabled": entry.get("replace_url_enabled").is_some_and(php_json::truthy),
                "replace_url": text(entry, "replace_url"),
            })
        })
        .collect()
}

/// The form's starting values.
fn values(alias: &AliasRow) -> BTreeMap<String, Value> {
    let text = |value: &Value, name: &str| value.get(name).map(php_json::to_string).unwrap_or_default();
    let headers: Vec<Value> = items(alias.custom_headers.as_ref())
        .iter()
        .map(|header| json!({"header": text(header, "header"), "value": text(header, "value")}))
        .collect();
    let id = |id: Option<i64>| id.map_or_else(String::new, |id| id.to_string());
    let expires_at = alias.expires_at.map(|at| {
        at.to_zoned_datetime(TimeZone::UTC)
            .datetime()
            .strftime("%Y-%m-%dT%H:%M")
            .to_string()
    });
    [
        ("name", json!(alias.name)),
        ("user_agent", json!(alias.user_agent)),
        ("description", json!(alias.description)),
        ("edit_uuid", json!(false)),
        ("uuid", json!(alias.uuid)),
        ("source_type", json!(source_type(alias))),
        (
            "source_id",
            json!(id(alias
                .custom_playlist_id
                .or(alias.merged_playlist_id)
                .or(alias.playlist_id))),
        ),
        ("username", json!(alias.username)),
        ("password", json!(alias.password)),
        ("expires_at", json!(expires_at)),
        ("default_auth_mode", json!(alias.default_auth_mode)),
        ("default_auth_password", json!(alias.default_auth_password)),
        ("inherit_dns_failover", json!(alias.inherit_dns_failover)),
        ("xtream_config", json!(provider_entries(alias.xtream_config.as_ref()))),
        ("hdhr_enabled", json!(alias.hdhr_enabled)),
        ("m3u_enabled", json!(alias.m3u_enabled)),
        ("xapi_enabled", json!(alias.xapi_enabled)),
        ("xmltv_enabled", json!(alias.xmltv_enabled)),
        ("m3u_url_template", json!(alias.m3u_url_template)),
        ("enable_proxy", json!(alias.enable_proxy)),
        ("enable_logo_proxy", json!(alias.enable_logo_proxy)),
        ("streams", json!(alias.streams)),
        ("available_streams", json!(alias.available_streams)),
        ("strict_live_ts", json!(alias.strict_live_ts.unwrap_or(false))),
        ("use_sticky_session", json!(alias.use_sticky_session.unwrap_or(false))),
        ("stream_profile_id", json!(id(alias.stream_profile_id))),
        ("vod_stream_profile_id", json!(id(alias.vod_stream_profile_id))),
        ("custom_headers", json!(headers)),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_owned(), value))
    .collect()
}

/// The form: General, Auth, Providers, Channel Filter (once it points at a playlist) and Output.
async fn form(alias: &AliasRow, user: &User) -> laravel::Result<Form> {
    let creating = alias.id == 0;
    let mut values = values(alias);
    let mut tabs = vec![general_tab(alias, user).await?, auth_tab(), providers_tab(alias)];
    if !creating && let Some((tab, filter_values)) = filter::tab(alias, user).await? {
        tabs.push(tab);
        values.extend(filter_values);
    }
    tabs.push(output_tab(user).await?);
    let form = if creating {
        Form {
            url: PATH.to_owned(),
            method: Method::Post,
            tabs,
            values,
            submit_label: lang::trans("Create", &[]),
        }
    } else {
        Form {
            url: format!("{PATH}/{}", alias.id),
            method: Method::Put,
            tabs,
            values,
            submit_label: lang::trans("Save changes", &[]),
        }
    };
    Ok(form.rules_from::<AliasForm>().rules_from::<FilterForm>())
}

pub async fn create(Authenticated(user): Authenticated<User>) -> laravel::Result<laravel::inertia::Page> {
    let alias = blank(&user);
    Ok(Edit {
        title: lang::trans("New playlist alias", &[]),
        actions: Vec::new(),
        form: form(&alias, &user).await?,
    }
    .render())
}

pub async fn edit(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
) -> laravel::Result<laravel::inertia::Page> {
    let alias = super::find(&user, id).await?;
    Ok(Edit {
        title: alias.name.clone(),
        actions: vec![
            Action::delete("delete", "Delete", format!("{PATH}/{id}?to=index"))
                .icon(Icon::Trash2)
                .confirm("Delete", Some("Are you sure you would like to do this?"), "Delete"),
        ],
        form: form(&alias, &user).await?,
    }
    .render())
}

/// A provider entry.
#[laravel::input]
pub struct ProviderItem {
    #[validate(required, max_length(4000), url, UrlIsAllowed, label = "Provider URL")]
    url: Option<String>,
    #[validate(max_length(255), label = "Xtream API Username")]
    username: Option<String>,
    #[validate(max_length(255), label = "Xtream API Password")]
    password: Option<String>,
    replace_url_enabled: Option<bool>,
    #[validate(max_length(4000), url, UrlIsAllowed, label = "Replacement URL")]
    replace_url: Option<String>,
}

/// The form's fields, each sent only while it's drawn.
#[laravel::input]
#[validate(anyone)]
pub struct AliasForm {
    #[validate(required, max_length(255), label = "Name")]
    name: Sometimes<String>,
    #[validate(required, label = "User agent")]
    user_agent: Sometimes<String>,
    description: Sometimes<Option<String>>,
    #[validate(
        required,
        min_length(3),
        max_length(36),
        regex(r"\A[a-zA-Z0-9_\-]+\z"),
        label = "Unique Identifier"
    )]
    uuid: Sometimes<String>,
    #[validate(
        required,
        one_of(["playlist", "custom_playlist", "merged_playlist"]),
        label = "Playlist type"
    )]
    source_type: Sometimes<String>,
    #[validate(required, label = "Playlist")]
    source_id: Sometimes<String>,
    #[validate(max_length(255), UrlSafeCredential, label = "Username")]
    username: Sometimes<Option<String>>,
    #[validate(max_length(255), UrlSafeCredential, label = "Password")]
    password: Sometimes<Option<String>>,
    expires_at: Sometimes<Option<String>>,
    #[validate(one_of(["disabled", "uuid", "custom"]), label = "Default login")]
    default_auth_mode: Sometimes<String>,
    #[validate(required, min_length(4), UrlSafeCredential, label = "Custom Password")]
    default_auth_password: Sometimes<String>,
    inherit_dns_failover: Sometimes<bool>,
    xtream_config: Sometimes<Vec<ProviderItem>>,
    hdhr_enabled: Sometimes<bool>,
    m3u_enabled: Sometimes<bool>,
    xapi_enabled: Sometimes<bool>,
    xmltv_enabled: Sometimes<bool>,
    #[validate(max_length(2000), label = "Custom stream URL format (M3U only)")]
    m3u_url_template: Sometimes<Option<String>>,
    enable_proxy: Sometimes<bool>,
    enable_logo_proxy: Sometimes<bool>,
    #[validate(min_value(0), label = "HDHR/Xtream API Streams")]
    streams: Sometimes<i32>,
    #[validate(min_value(0), label = "Available Streams")]
    available_streams: Sometimes<i32>,
    strict_live_ts: Sometimes<bool>,
    use_sticky_session: Sometimes<bool>,
    stream_profile_id: Sometimes<Option<String>>,
    vod_stream_profile_id: Sometimes<Option<String>>,
    custom_headers: Sometimes<Vec<Header>>,
}

/// A field's message, by `key`, for `label`.
fn message(key: &str, label: &str, extra: &[(&str, &(dyn ToString + Sync))]) -> String {
    let attribute = lang::trans(label, &[]);
    let mut replacements: Vec<(&str, &(dyn ToString + Sync))> = vec![("attribute", &attribute)];
    replacements.extend_from_slice(extra);
    lang::trans(key, &replacements)
}

/// Whether another alias, a playlist or a playlist auth holds the value.
async fn taken(tables: &[&str], column: &str, value: &str, alias_id: i64) -> laravel::Result<bool> {
    for table in tables {
        let mut query = db::table(*table).filter(col(column).eq(value));
        if *table == TABLE {
            query = query.filter(col("id").ne(alias_id));
        }
        if query.exists().await? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The form's values onto a copy of the alias (a blank one, creating), once every check passes,
/// with the Channel Filter tab's.
async fn prepare(user: &User, alias: &AliasRow, request: &Request) -> laravel::Result<(AliasRow, filter::Saved)> {
    let input: AliasForm = request.validate().await?;
    let filter_input: FilterForm = request.validate().await?;
    let mut after = alias.clone();
    let mut errors = InvalidInput::new();
    let filled = |value: &Option<String>| value.as_deref().is_some_and(|value| !value.trim().is_empty());

    // The source playlist: one of the user's own (`ownedSourceIdField()`)
    if let (Sometimes::Present(kind), Sometimes::Present(id)) = (&input.source_type, &input.source_id) {
        let table = match kind.as_str() {
            "custom_playlist" => "custom_playlists",
            "merged_playlist" => "merged_playlists",
            _ => "playlists",
        };
        let id: Option<i64> = id.parse().ok();
        let owned = match id {
            Some(id) => {
                db::table(table)
                    .filter(col("id").eq(id) & col("user_id").eq(user.id))
                    .exists()
                    .await?
            }
            None => false,
        };
        if owned {
            after.playlist_id = id.filter(|_| table == "playlists");
            after.custom_playlist_id = id.filter(|_| table == "custom_playlists");
            after.merged_playlist_id = id.filter(|_| table == "merged_playlists");
        } else {
            errors.add(
                "source_id".to_owned(),
                message("The selected :attribute is invalid.", "Playlist", &[]),
            );
        }
    }

    if let Sometimes::Present(uuid) = &input.uuid
        && taken(
            &["playlists", "custom_playlists", "merged_playlists", TABLE],
            "uuid",
            uuid,
            alias.id,
        )
        .await?
    {
        errors.add(
            "uuid".to_owned(),
            message("The :attribute has already been taken.", "Unique Identifier", &[]),
        );
    }
    if let Sometimes::Present(Some(username)) = &input.username
        && !username.is_empty()
        && taken(&[TABLE, "playlist_auths"], "username", username, alias.id).await?
    {
        errors.add(
            "username".to_owned(),
            message("The :attribute has already been taken.", "Username", &[]),
        );
    }
    let mut expires_at = after.expires_at;
    if let Sometimes::Present(picked) = &input.expires_at {
        expires_at = match picked.as_deref().filter(|picked| !picked.is_empty()) {
            None => None,
            Some(picked) => match picked
                .get(..16)
                .unwrap_or(picked)
                .parse::<laravel::time::civil::DateTime>()
            {
                Ok(at) => at.to_zoned_datetime(TimeZone::UTC).ok().map(|at| at.timestamp()),
                Err(_) => {
                    errors.add(
                        "expires_at".to_owned(),
                        message(
                            "The :attribute field must be a valid date.",
                            "Expiration (date & time)",
                            &[],
                        ),
                    );
                    None
                }
            },
        };
    }
    if let Sometimes::Present(Some(template)) = &input.m3u_url_template
        && !template.is_empty()
        && (template.contains(['\r', '\n']) || !(template.contains("{url}") || template.contains("{url_encoded}")))
    {
        errors.add(
            "m3u_url_template".to_owned(),
            lang::trans(
                "The format must be a single line and contain {url} or {url_encoded}.",
                &[],
            ),
        );
    }
    if let Sometimes::Present(providers) = &input.xtream_config {
        let standard = after.custom_playlist_id.is_none() && after.merged_playlist_id.is_none();
        if providers.is_empty() {
            errors.add(
                "xtream_config".to_owned(),
                message(
                    "The :attribute field must have at least :min items.",
                    "Providers",
                    &[("min", &1)],
                ),
            );
        } else if standard && providers.len() > 1 {
            errors.add(
                "xtream_config".to_owned(),
                message(
                    "The :attribute field must not have more than :max items.",
                    "Providers",
                    &[("max", &1)],
                ),
            );
        }
        // Credentials are optional only when the entry replaces the provider URL, and then
        // go as a pair
        for (index, provider) in providers.iter().enumerate() {
            let replaces = provider.replace_url_enabled.unwrap_or(false);
            if (!replaces || filled(&provider.password)) && !filled(&provider.username) {
                errors.add(
                    format!("xtream_config.{index}.username"),
                    message("The :attribute field is required.", "Xtream API Username", &[]),
                );
            }
            if (!replaces || filled(&provider.username)) && !filled(&provider.password) {
                errors.add(
                    format!("xtream_config.{index}.password"),
                    message("The :attribute field is required.", "Xtream API Password", &[]),
                );
            }
            if replaces && !filled(&provider.replace_url) {
                errors.add(
                    format!("xtream_config.{index}.replace_url"),
                    message("The :attribute field is required.", "Replacement URL", &[]),
                );
            }
        }
    }
    let live_profile = profile_id(&mut errors, "stream_profile_id", &input.stream_profile_id, user.id).await?;
    let vod_profile = profile_id(
        &mut errors,
        "vod_stream_profile_id",
        &input.vod_stream_profile_id,
        user.id,
    )
    .await?;
    if !errors.is_empty() {
        return Err(errors.into());
    }

    macro_rules! set {
        ($($field:ident),* $(,)?) => {
            $(if let Sometimes::Present(value) = input.$field {
                after.$field = value;
            })*
        };
    }
    set!(
        name,
        user_agent,
        description,
        uuid,
        username,
        password,
        default_auth_mode,
        inherit_dns_failover,
        hdhr_enabled,
        m3u_enabled,
        xapi_enabled,
        xmltv_enabled,
        m3u_url_template,
        streams,
        available_streams,
    );
    after.expires_at = expires_at;
    // Blank optional texts save as null (`ConvertEmptyStringsToNull`)
    for value in [
        &mut after.description,
        &mut after.username,
        &mut after.password,
        &mut after.m3u_url_template,
    ] {
        if value.as_deref() == Some("") {
            *value = None;
        }
    }
    if let Sometimes::Present(password) = input.default_auth_password {
        if default_auth::password_taken(user.id, &password, (TABLE, alias.id)).await? {
            invalid!(default_auth_password => lang::trans("Another of your playlists already uses this password.", &[]));
        }
        after.default_auth_password = Some(password);
    }
    // Without proxy access the proxy switches aren't drawn, and keep their columns
    if can_use_proxy(user) {
        set!(enable_proxy, enable_logo_proxy);
    }
    if let Sometimes::Present(on) = input.strict_live_ts {
        after.strict_live_ts = Some(on);
    }
    if let Sometimes::Present(on) = input.use_sticky_session {
        after.use_sticky_session = Some(on);
    }
    if let Some(id) = live_profile {
        after.stream_profile_id = id;
    }
    if let Some(id) = vod_profile {
        after.vod_stream_profile_id = id;
    }
    if let Sometimes::Present(headers) = input.custom_headers {
        after.custom_headers = Some(
            headers
                .iter()
                .map(|header| json!({"header": header.header, "value": header.value}))
                .collect(),
        );
    }
    if let Sometimes::Present(providers) = input.xtream_config {
        after.xtream_config = Some(
            providers
                .into_iter()
                .map(|provider| {
                    let replaces = provider.replace_url_enabled.unwrap_or(false);
                    json!({
                        "url": provider.url,
                        "username": provider.username.unwrap_or_default(),
                        "password": provider.password.unwrap_or_default(),
                        "replace_url_enabled": replaces,
                        "replace_url": if replaces { provider.replace_url } else { None },
                    })
                })
                .collect(),
        );
    }
    let saved = filter::prepare(alias, &after, user, filter_input).await?;
    if let Some(group_filter) = &saved.group_filter {
        after.group_filter = Some(group_filter.clone());
    }
    Ok((after, saved))
}

/// Create it, then on to its edit page (`getRedirectUrl()`).
pub async fn store(Authenticated(user): Authenticated<User>, request: Request) -> laravel::Result<Redirect> {
    let (after, _) = prepare(&user, &blank(&user), &request).await?;
    let id = insert(&after, fresh_timestamp().await?).await?;
    toast("success", "Created", None)?;
    Ok(Redirect::to(format!("{PATH}/{id}/edit")))
}

pub async fn update(
    Authenticated(user): Authenticated<User>,
    Params(id): Params<i64>,
    request: Request,
) -> laravel::Result<Redirect> {
    let before = super::find(&user, id).await?;
    let (after, saved) = prepare(&user, &before, &request).await?;
    let root = crate::http::base_url::root_url(&request);
    save(&before, &after, &root, fresh_timestamp().await?).await?;
    if let Some(bouquets) = saved.bouquets {
        filter::sync_bouquets(id, &bouquets).await?;
    }
    toast("success", "Saved", None)?;
    Ok(Redirect::back())
}

/// `$record->update($data)`: the columns `after` changes, with the model's `updating` hooks (the
/// short URLs remade for a new UUID, a new default login rotating the internal token, and a new
/// target clearing the cached guide). Nothing happens when nothing changed.
pub(crate) async fn save(before: &AliasRow, after: &AliasRow, root: &str, now: Timestamp) -> laravel::Result<()> {
    macro_rules! changed {
        ($after:expr, $($column:ident),* $(,)?) => {{
            let mut values = Values::new();
            let mut changed = Vec::new();
            $(
                if before.$column != $after.$column {
                    values = values.set(stringify!($column), $after.$column.clone());
                    changed.push(stringify!($column));
                }
            )*
            (values, changed)
        }};
    }
    if saved_columns!(changed, after).1.is_empty() {
        return Ok(());
    }
    let mut after = after.clone();
    // `HasDefaultAuth`'s `saving`: a new default login rotates the internal token
    if before.default_auth_mode != after.default_auth_mode
        || before.default_auth_password != after.default_auth_password
    {
        after.internal_auth_secret = Some(laravel::str::random(40));
    }
    if before.uuid != after.uuid && after.short_urls_enabled {
        short_urls::remove(&before.uuid).await?;
        after.short_urls = Some(short_urls::generate(&after.uuid, root, app_time::column(now, &TimeZone::UTC)).await?);
    }
    let (values, _) = saved_columns!(changed, after);
    db::table(TABLE)
        .filter(col("id").eq(before.id))
        .update(values.set("updated_at", now))
        .await?;
    let retargeted = (before.playlist_id, before.custom_playlist_id, before.merged_playlist_id)
        != (after.playlist_id, after.custom_playlist_id, after.merged_playlist_id);
    if retargeted {
        crate::playlist::output::epg::bulk_delete_cache_files(&[(TABLE, &[before.id])]).await?;
    }
    Ok(())
}

#[laravel::input]
#[validate(anyone)]
pub struct SourceInput {
    source_type: Option<String>,
    source_id: Option<String>,
}

/// "Use the source playlist's provider URLs" (`initializeXtreamConfigFor*()`): one entry per
/// provider URL of the picked playlist (each source's, for a custom or merged playlist).
pub async fn provider_urls(
    Authenticated(user): Authenticated<User>,
    Valid(input): Valid<SourceInput>,
) -> laravel::Result<Redirect> {
    let Some(id) = input.source_id.as_deref().and_then(|id| id.parse::<i64>().ok()) else {
        toast("warning", "Select a playlist first", None)?;
        return Ok(Redirect::back());
    };
    let (table, sources) = match input.source_type.as_deref() {
        Some("custom_playlist") => (
            "custom_playlists",
            // `getSourcePlaylists()`: the playlists its channels come from
            db::table("channel_custom_playlist")
                .join(
                    "channels",
                    col("channels.id").eq(col("channel_custom_playlist.channel_id")),
                )
                .filter(
                    col("channel_custom_playlist.custom_playlist_id").eq(id)
                        & col("channels.playlist_id").is_not_null(),
                )
                .distinct()
                .pluck::<i64>("channels.playlist_id")
                .await?,
        ),
        Some("merged_playlist") => (
            "merged_playlists",
            db::table("merged_playlist_playlist")
                .filter(col("merged_playlist_id").eq(id))
                .order_by(col("id").asc())
                .pluck::<i64>("playlist_id")
                .await?,
        ),
        _ => ("playlists", vec![id]),
    };
    let owned = db::table(table)
        .filter(col("id").eq(id) & col("user_id").eq(user.id))
        .exists()
        .await?;
    laravel::abort_unless(owned, 404)?;
    let mut urls: Vec<String> = Vec::new();
    for playlist in sources {
        if let Some(url) = provider_url(playlist).await?
            && !urls.iter().any(|known| known.eq_ignore_ascii_case(&url))
        {
            urls.push(url);
        }
    }
    if urls.is_empty() {
        urls.push(String::new());
    }
    let entries: Vec<Value> = urls
        .into_iter()
        .map(|url| {
            json!({
                "url": url,
                "username": "",
                "password": "",
                "replace_url_enabled": false,
                "replace_url": "",
            })
        })
        .collect();
    fill_form(BTreeMap::from([("xtream_config".to_owned(), json!(entries))]))?;
    Ok(Redirect::back())
}

/// `Playlist::getProviderUrlForAlias()`: its Xtream URL, else the server of its first stream URL.
async fn provider_url(playlist_id: i64) -> laravel::Result<Option<String>> {
    let config: Option<Value> = db::table("playlists")
        .filter(col("id").eq(playlist_id))
        .value("xtream_config")
        .await?;
    if let Some(url) = config
        .as_ref()
        .and_then(|config| config.get("url"))
        .filter(|url| php_json::truthy(url))
    {
        return Ok(Some(php_json::to_string(url).trim_end_matches('/').to_owned()));
    }
    let stream: Option<String> = db::table("channels")
        .filter(col("playlist_id").eq(playlist_id) & col("url").is_not_null())
        .value("url")
        .await?;
    Ok(stream
        .as_deref()
        .and_then(crate::playlist::output::alias::parse_xtream_stream_url)
        .map(|(url, _, _)| url.trim_end_matches('/').to_owned()))
}

#[laravel::input]
#[validate(anyone)]
pub struct ConnectionTest {
    user_agent: Option<String>,
    source_type: Option<String>,
    source_id: Option<String>,
    value: Option<Value>,
}

/// A provider's "Test connection": its URL and credentials, with the alias's user agent and
/// (for a standard playlist) its source's SSL setting.
pub async fn test_xtream(
    Authenticated(user): Authenticated<User>,
    Params(record): Params<String>,
    Valid(input): Valid<ConnectionTest>,
) -> laravel::Result<Redirect> {
    super::find_or_new(&user, &record).await?;
    let entry = input.value.clone().unwrap_or(Value::Null);
    let text = |key: &str| {
        entry
            .get(key)
            .filter(|value| php_json::truthy(value))
            .map(php_json::to_string)
    };
    let (Some(url), Some(username), Some(password)) = (text("url"), text("username"), text("password")) else {
        toast(
            "warning",
            "Missing Credentials",
            Some("Please fill in the Xtream API URL, username, and password before testing."),
        )?;
        return Ok(Redirect::back());
    };
    let disable_ssl = match (input.source_type.as_deref(), input.source_id.as_deref()) {
        (Some("playlist"), Some(id)) => match id.parse::<i64>() {
            Ok(id) => db::table("playlists")
                .filter(col("id").eq(id) & col("user_id").eq(user.id))
                .value::<Option<bool>>("disable_ssl_verification")
                .await?
                .flatten(),
            Err(_) => None,
        },
        _ => None,
    };
    super::super::sources::form::test_connection(
        (url, username, password),
        input.user_agent.clone(),
        disable_ssl,
        "No valid response from the Xtream API. Check your URL, username, and password.",
    )
    .await?;
    Ok(Redirect::back())
}
