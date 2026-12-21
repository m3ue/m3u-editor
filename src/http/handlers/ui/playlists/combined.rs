//! What the Custom Playlists' and Merged Playlists' pages share: their tables hold the same
//! columns (a custom playlist adds `processing_config`), and their forms (`getForm()`) the same
//! General, Auth and Output tabs, with the DVR, Requests and AIOStreams tabs, so both are read,
//! drawn, saved and deleted here, by their `Kind`.

use std::collections::BTreeMap;

use laravel::db::{self, Values, col};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel::validation::{InvalidInput, Sometimes, invalid};
use serde_json::{Value, json};

use super::default_auth::{self, UrlSafeCredential};
use super::sources::can_use_proxy;
use super::sources::output::{Header, TITLE_SOURCES, TitleSource, items, pairs, profile_id, xtream_format_locked};
use super::tabs::{self as playlist_tabs, Owner};
use crate::http::handlers::ui::resource::{Field, Form, FormSection, FormTab, Icon, Method};
use crate::models::User;
use crate::playlist::short_urls;
use crate::proxy::stream_profile::StreamProfile;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, json as php_json, lang};

/// The default user agent (`TextInput::make('user_agent')->default(...)`).
const USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/115.0.0.0 Safari/537.36";

/// Which of the two a page is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Custom,
    Merged,
}

impl Kind {
    pub(super) fn table(self) -> &'static str {
        match self {
            Self::Custom => "custom_playlists",
            Self::Merged => "merged_playlists",
        }
    }

    /// The list page's path.
    pub(super) fn path(self) -> &'static str {
        match self {
            Self::Custom => "/custom-playlists",
            Self::Merged => "/merged-playlists",
        }
    }

    /// The morph alias (`Relation::morphMap()`).
    pub(super) fn morph(self) -> &'static str {
        match self {
            Self::Custom => "custom_playlist",
            Self::Merged => "merged_playlist",
        }
    }

    /// The foreign key the DVR, request and alias rows point at it with.
    pub(super) fn owner_column(self) -> &'static str {
        match self {
            Self::Custom => "custom_playlist_id",
            Self::Merged => "merged_playlist_id",
        }
    }

    pub(super) fn owner(self, id: i64) -> Owner {
        match self {
            Self::Custom => Owner::CustomPlaylist(id),
            Self::Merged => Owner::MergedPlaylist(id),
        }
    }

    pub(super) fn output(self) -> crate::playlist::output::Kind {
        match self {
            Self::Custom => crate::playlist::output::Kind::Custom,
            Self::Merged => crate::playlist::output::Kind::Merged,
        }
    }
}

/// A custom or merged playlist's row: the columns the two tables share.
#[derive(db::FromRow, Clone, Debug, PartialEq)]
pub(crate) struct CombinedPlaylist {
    pub id: i64,
    pub name: String,
    pub uuid: String,
    pub user_id: i64,
    pub created_at: Option<Timestamp>,
    pub updated_at: Option<Timestamp>,
    pub auto_channel_increment: bool,
    pub channel_start: i32,
    pub enable_proxy: bool,
    pub streams: i32,
    pub id_channel_by: String,
    pub dummy_epg: bool,
    pub dummy_epg_length: Option<String>,
    pub short_urls_enabled: bool,
    pub short_urls: Option<Value>,
    pub user_agent: Option<String>,
    pub enable_logo_proxy: bool,
    pub stream_profile_id: Option<i64>,
    pub custom_headers: Option<Value>,
    pub vod_stream_profile_id: Option<i64>,
    pub strict_live_ts: Option<bool>,
    pub available_streams: i32,
    pub use_sticky_session: Option<bool>,
    pub disable_m3u_xtream_format: bool,
    pub output_tvg_type: bool,
    pub dummy_epg_fallback_order: Option<Value>,
    pub aiostreams_integration_id: Option<i64>,
    pub force_channel_numbering: bool,
    pub dummy_epg_days: Option<i16>,
    pub hdhr_enabled: bool,
    pub m3u_enabled: bool,
    pub xapi_enabled: bool,
    pub xmltv_enabled: bool,
    pub sort_by_channel_number: bool,
    pub default_auth_mode: String,
    pub default_auth_password: Option<String>,
    pub internal_auth_secret: Option<String>,
}

/// The columns the form saves.
macro_rules! saved_columns {
    ($callback:ident, $playlist:expr) => {
        $callback!(
            $playlist,
            name,
            uuid,
            short_urls_enabled,
            short_urls,
            user_agent,
            hdhr_enabled,
            m3u_enabled,
            xapi_enabled,
            xmltv_enabled,
            disable_m3u_xtream_format,
            output_tvg_type,
            auto_channel_increment,
            force_channel_numbering,
            channel_start,
            sort_by_channel_number,
            dummy_epg,
            id_channel_by,
            dummy_epg_length,
            dummy_epg_days,
            dummy_epg_fallback_order,
            enable_proxy,
            enable_logo_proxy,
            streams,
            available_streams,
            strict_live_ts,
            use_sticky_session,
            stream_profile_id,
            vod_stream_profile_id,
            custom_headers,
            default_auth_mode,
            default_auth_password,
            internal_auth_secret,
            aiostreams_integration_id,
        )
    };
}

/// The user's playlist of this kind (`HasUserFiltering`), else a 404.
pub(crate) async fn find(kind: Kind, user: &User, id: i64) -> laravel::Result<CombinedPlaylist> {
    db::table(kind.table())
        .filter(col("id").eq(id) & col("user_id").eq(user.id))
        .first::<CombinedPlaylist>()
        .await?
        .or_abort(404)
}

/// The selected playlists of this kind that are the user's.
pub(super) async fn selected(kind: Kind, user: &User, keys: &[String]) -> laravel::Result<Vec<CombinedPlaylist>> {
    let ids: Vec<i64> = keys.iter().filter_map(|key| key.parse().ok()).collect();
    db::table(kind.table())
        .filter(col("id").is_in(ids) & col("user_id").eq(user.id))
        .get::<CombinedPlaylist>()
        .await
}

/// An unsaved playlist with the form's defaults (the create form's).
pub(super) fn blank(user: &User) -> CombinedPlaylist {
    CombinedPlaylist {
        id: 0,
        name: String::new(),
        uuid: String::new(),
        user_id: user.id,
        created_at: None,
        updated_at: None,
        auto_channel_increment: false,
        channel_start: 1,
        enable_proxy: false,
        streams: 1,
        id_channel_by: "stream_id".to_owned(),
        dummy_epg: false,
        dummy_epg_length: Some("120".to_owned()),
        short_urls_enabled: false,
        short_urls: None,
        user_agent: Some(USER_AGENT.to_owned()),
        enable_logo_proxy: false,
        stream_profile_id: None,
        custom_headers: Some(json!([])),
        vod_stream_profile_id: None,
        strict_live_ts: Some(false),
        available_streams: 0,
        use_sticky_session: Some(false),
        disable_m3u_xtream_format: false,
        output_tvg_type: false,
        dummy_epg_fallback_order: None,
        aiostreams_integration_id: None,
        force_channel_numbering: false,
        dummy_epg_days: Some(5),
        hdhr_enabled: true,
        m3u_enabled: true,
        xapi_enabled: true,
        xmltv_enabled: true,
        sort_by_channel_number: false,
        default_auth_mode: "uuid".to_owned(),
        default_auth_password: None,
        internal_auth_secret: None,
    }
}

/// The settings fields (`$schema`): the name and user agent, and on edit the short URLs and
/// the identifier.
fn general_fields(creating: bool) -> Vec<Field> {
    let mut fields = vec![
        Field::text("name", "Name")
            .required()
            .help("Enter the name of the playlist. Internal use only."),
        Field::text("user_agent", "User agent")
            .required()
            .help("User agent string to use for making requests."),
    ];
    if !creating {
        fields.extend([
            Field::toggle("short_urls_enabled", "Use Short URLs")
                .column_span(2)
                .help("When enabled, short URLs will be used for the playlist links. Save changes to generate the short URLs (or remove them)."),
            Field::toggle("edit_uuid", "View/Update Unique Identifier").column_span_full(),
            Field::text("uuid", "Unique Identifier")
                .required()
                .column_span_full()
                .visible_when("edit_uuid")
                .help("3-36 characters. Only letters, numbers, hyphens, and underscores are allowed.")
                .hint("Be careful changing this value as this will change the URLs for the Playlist, its EPG, and HDHR."),
        ]);
    }
    fields
}

/// The output sections (`$outputScheme`).
/// `pooled`: a custom playlist with pooled sources, whose proxy is required.
async fn output_sections(user: &User, pooled: bool) -> laravel::Result<Vec<FormSection>> {
    let toggle = |name: &str, label: &str| Field::toggle(name, label);
    let locked = xtream_format_locked();
    let mut sections = vec![
        FormSection::new(
            Some("Playlist Output"),
            vec![
                toggle("hdhr_enabled", "HDHR"),
                toggle("m3u_enabled", "M3U"),
                toggle("xapi_enabled", "Xtream API"),
                toggle("xmltv_enabled", "XMLTV (EPG)"),
            ],
        )
        .description("Determines how the playlist is output")
        .columns(4),
        FormSection::new(
            None,
            vec![
                toggle("disable_m3u_xtream_format", "Disable Xtream URL format in M3U output")
                    .info("When enabled, the provider's original stream URL will be used directly in M3U output instead of the internal Xtream-format URL.")
                    .help(if locked {
                        "Already set by environment variable!"
                    } else {
                        "Output the provider URL directly in M3U instead of routing through the internal Xtream URL format."
                    })
                    .disabled(locked),
                toggle("output_tvg_type", "Enable TVG Type Output")
                    .info("This can be used by clients to better categorize channels.")
                    .help("When enabled, a <tvg-type> tag will be included in the M3U output based on the channel type (live, vod, series)."),
            ],
        )
        .columns(2),
        FormSection::new(
            None,
            vec![
                toggle("auto_channel_increment", "Auto channel number increment")
                    .help("If no channel number is set, output an automatically incrementing number."),
                toggle("force_channel_numbering", "Force channel number override")
                    .visible_when("auto_channel_increment")
                    .info("When enabled, the incrementing channel number always replaces the number provided by the source feed, instead of only filling in missing numbers.")
                    .help("Always assign an incrementing channel number, overriding any number provided by the source."),
                Field::number("channel_start", "Channel start", Some(1), None)
                    .required()
                    .visible_when("auto_channel_increment")
                    .help("The starting channel number."),
                toggle("sort_by_channel_number", "Sort by channel number")
                    .info("Channels without a number are output last, in the standard group order.")
                    .help("Output channels ordered by channel number instead of by group."),
            ],
        )
        .columns(3),
        FormSection::new(
            Some("EPG Output"),
            vec![
                toggle("dummy_epg", "Enable dummy EPG").help("When enabled, dummy EPG data will be generated for the number of days set below. Thus, it is possible to assign channels for which no EPG data is available. As program information, the channel name and the set program length are used."),
                Field::select(
                    "id_channel_by",
                    "Preferred TVG ID output",
                    pairs(&[
                        ("stream_id", "TVG ID/Stream ID (default)"),
                        ("channel_id", "Channel ID (recommended for HDHR)"),
                        ("number", "Channel Number"),
                        ("name", "Channel Name"),
                        ("title", "Channel Title"),
                    ]),
                )
                .required()
                .column_span(2)
                .help("How you would like to ID your channels in the EPG."),
            ],
        )
        .description("EPG output options")
        .columns(3),
        FormSection::new(
            None,
            vec![
                Field::number("dummy_epg_length", "Dummy program length (in minutes)", Some(1), None).required(),
                Field::number("dummy_epg_days", "Dummy EPG length (in days)", Some(1), Some(14))
                    .column_span(2)
                    .help("How many days of dummy EPG data to generate. AED profiles can override this per profile."),
                Field::repeater(
                    "dummy_epg_fallback_order",
                    "Dummy EPG Title Source",
                    vec![Field::select("method", "Field", pairs(&TITLE_SOURCES)).required().column_span_full()],
                    1,
                )
                .repeater_items(
                    "Add title source",
                    &["method"],
                    "New title source",
                    BTreeMap::from([("method".to_owned(), json!(""))]),
                )
                .reorderable()
                .help("Which field to use as the programme title for dummy EPG entries. Tried in order - first non-empty value wins. Leave empty to use the channel title.")
                .column_span_full(),
            ],
        )
        .visible_when("dummy_epg")
        .columns(3),
    ];

    let mut streaming = Vec::new();
    if can_use_proxy(user) {
        streaming.extend([
            if pooled {
                toggle("enable_proxy", "Enable Stream Proxy")
                    .help("Proxy mode is required because this playlist contains channels from source playlists with Provider Profiles enabled.")
                    .disabled(true)
            } else {
                toggle("enable_proxy", "Enable Stream Proxy").help("When enabled, all streams will be proxied through the application. This allows for better compatibility with various clients and enables features such as stream limiting and output format selection.")
            },
            toggle("enable_logo_proxy", "Enable Logo Proxy").help("When enabled, channel logos will be proxied through the application. Logos will be cached for up to 30 days to reduce bandwidth and speed up loading times."),
        ]);
    }
    streaming.push(
        Field::number("streams", "HDHR/Xtream API Streams", Some(1), None)
            .required()
            .column_span_full()
            .info("This value is also used when generating the Xtream API user info response.")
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
    Ok(sections)
}

/// The form: on create, the settings and output sections in one; on edit, the General, Auth
/// and Output tabs, then the DVR, Requests and AIOStreams tabs the user may see.
/// `extra` adds a kind's own tabs, with their values, before Output (a custom playlist's
/// Processing tab).
/// `hasPooledSourcePlaylists()` for a saved custom playlist: its proxy is required.
async fn pooled(kind: Kind, playlist: &CombinedPlaylist) -> laravel::Result<bool> {
    if kind != Kind::Custom || playlist.id == 0 {
        return Ok(false);
    }
    super::custom::has_pooled_sources(playlist.id).await
}

pub(super) async fn form(
    kind: Kind,
    playlist: &CombinedPlaylist,
    user: &User,
    extra: (Vec<FormTab>, Vec<(String, Value)>),
) -> laravel::Result<Form> {
    let creating = playlist.id == 0;
    let mut values = values(playlist);
    let pooled = pooled(kind, playlist).await?;
    if pooled {
        values.insert("enable_proxy".to_owned(), json!(true));
    }
    let output = output_sections(user, pooled).await?;
    if creating {
        let mut sections = vec![FormSection::new(None, general_fields(true)).columns(2)];
        sections.extend(output);
        return Ok(Form {
            url: kind.path().to_owned(),
            method: Method::Post,
            tabs: vec![FormTab::new("general", "General", sections)],
            values,
            submit_label: lang::trans("Create", &[]),
        }
        .rules_from::<CombinedForm>()
        .rules_from::<playlist_tabs::PlaylistTabsForm>());
    }

    let (auths, assigned) = default_auth::auth_choices(kind.morph(), playlist.id, Some(playlist.user_id)).await?;
    values.insert("assigned_auth_ids".to_owned(), json!(assigned));
    let mut tabs = vec![
        FormTab::new(
            "general",
            "General",
            vec![FormSection::new(Some("Playlist Settings"), general_fields(false)).columns(3)],
        )
        .icon(Icon::Settings),
        FormTab::new(
            "auth",
            "Auth",
            vec![
                FormSection::new(
                    Some("Auth"),
                    vec![
                        Field::multi_select("assigned_auth_ids", "Assigned Auths", auths)
                            .placeholder("Select auths or leave empty")
                            .help("Only unassigned auths are available. Each auth can only be assigned to one playlist at a time."),
                    ],
                )
                .description("Add and manage authentication."),
                default_auth::section(),
            ],
        )
        .icon(Icon::KeyRound),
    ];
    // A kind's own tabs (a custom playlist's Processing) come before Output
    let (extra_tabs, extra_values) = extra;
    tabs.extend(extra_tabs);
    values.extend(extra_values);
    tabs.push(FormTab::new("output", "Output", output).icon(Icon::ArrowUpRight));
    let settings = GeneralSettings::load().await?;
    tabs.extend(playlist_tabs::tabs(user, &settings).await?);
    values.extend(playlist_tabs::values(kind.owner(playlist.id), playlist.aiostreams_integration_id).await?);
    Ok(Form {
        url: format!("{}/{}", kind.path(), playlist.id),
        method: Method::Put,
        tabs,
        values,
        submit_label: lang::trans("Save changes", &[]),
    }
    .rules_from::<CombinedForm>()
    .rules_from::<playlist_tabs::PlaylistTabsForm>())
}

/// The form's starting values.
fn values(playlist: &CombinedPlaylist) -> BTreeMap<String, Value> {
    let text = |value: &Value, name: &str| value.get(name).map(php_json::to_string).unwrap_or_default();
    let headers: Vec<Value> = items(playlist.custom_headers.as_ref())
        .iter()
        .map(|header| json!({"header": text(header, "header"), "value": text(header, "value")}))
        .collect();
    let title_sources: Vec<Value> = items(playlist.dummy_epg_fallback_order.as_ref())
        .iter()
        .map(|source| json!({"method": text(source, "method")}))
        .collect();
    let id = |id: Option<i64>| id.map_or_else(String::new, |id| id.to_string());
    let dummy_length = playlist
        .dummy_epg_length
        .as_deref()
        .map_or(120, crate::support::numbers::int);
    [
        ("name", json!(playlist.name)),
        ("user_agent", json!(playlist.user_agent)),
        ("short_urls_enabled", json!(playlist.short_urls_enabled)),
        ("edit_uuid", json!(false)),
        ("uuid", json!(playlist.uuid)),
        ("hdhr_enabled", json!(playlist.hdhr_enabled)),
        ("m3u_enabled", json!(playlist.m3u_enabled)),
        ("xapi_enabled", json!(playlist.xapi_enabled)),
        ("xmltv_enabled", json!(playlist.xmltv_enabled)),
        // `afterStateHydrated()`: on while the environment sets it
        (
            "disable_m3u_xtream_format",
            json!(xtream_format_locked() || playlist.disable_m3u_xtream_format),
        ),
        ("output_tvg_type", json!(playlist.output_tvg_type)),
        ("auto_channel_increment", json!(playlist.auto_channel_increment)),
        ("force_channel_numbering", json!(playlist.force_channel_numbering)),
        ("channel_start", json!(playlist.channel_start)),
        ("sort_by_channel_number", json!(playlist.sort_by_channel_number)),
        ("dummy_epg", json!(playlist.dummy_epg)),
        ("id_channel_by", json!(playlist.id_channel_by)),
        ("dummy_epg_length", json!(dummy_length)),
        ("dummy_epg_days", json!(playlist.dummy_epg_days)),
        ("dummy_epg_fallback_order", json!(title_sources)),
        ("enable_proxy", json!(playlist.enable_proxy)),
        ("enable_logo_proxy", json!(playlist.enable_logo_proxy)),
        ("streams", json!(playlist.streams)),
        ("available_streams", json!(playlist.available_streams)),
        ("strict_live_ts", json!(playlist.strict_live_ts.unwrap_or(false))),
        (
            "use_sticky_session",
            json!(playlist.use_sticky_session.unwrap_or(false)),
        ),
        ("stream_profile_id", json!(id(playlist.stream_profile_id))),
        ("vod_stream_profile_id", json!(id(playlist.vod_stream_profile_id))),
        ("custom_headers", json!(headers)),
        ("default_auth_mode", json!(playlist.default_auth_mode)),
        ("default_auth_password", json!(playlist.default_auth_password)),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_owned(), value))
    .collect()
}

/// `Rule::unique()` on the identifier, across every kind of playlist: their outputs are found
/// by it. The panel checked only the `playlists` table (ignoring a source that happened to share
/// the record's id), which let two custom or merged playlists take the same one.
async fn uuid_taken(kind: Kind, id: i64, uuid: &str) -> laravel::Result<bool> {
    for table in ["playlists", "custom_playlists", "merged_playlists", "playlist_aliases"] {
        let mut query = db::table(table).filter(col("uuid").eq(uuid));
        if table == kind.table() {
            query = query.filter(col("id").ne(id));
        }
        if query.exists().await? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// The form's fields, each sent only while it's drawn.
#[laravel::input]
#[validate(anyone)]
pub struct CombinedForm {
    #[validate(required, max_length(255), label = "Name")]
    name: Sometimes<String>,
    #[validate(required, max_length(255), label = "User agent")]
    user_agent: Sometimes<String>,
    short_urls_enabled: Sometimes<bool>,
    #[validate(
        required,
        min_length(3),
        max_length(36),
        regex(r"\A[a-zA-Z0-9_\-]+\z"),
        label = "Unique Identifier"
    )]
    uuid: Sometimes<String>,
    assigned_auth_ids: Sometimes<Vec<String>>,
    #[validate(one_of(["disabled", "uuid", "custom"]), label = "Default login")]
    default_auth_mode: Sometimes<String>,
    #[validate(required, min_length(4), UrlSafeCredential, label = "Custom Password")]
    default_auth_password: Sometimes<String>,
    hdhr_enabled: Sometimes<bool>,
    m3u_enabled: Sometimes<bool>,
    xapi_enabled: Sometimes<bool>,
    xmltv_enabled: Sometimes<bool>,
    disable_m3u_xtream_format: Sometimes<bool>,
    output_tvg_type: Sometimes<bool>,
    auto_channel_increment: Sometimes<bool>,
    force_channel_numbering: Sometimes<bool>,
    #[validate(min_value(1), label = "Channel start")]
    channel_start: Sometimes<Option<i32>>,
    sort_by_channel_number: Sometimes<bool>,
    dummy_epg: Sometimes<bool>,
    #[validate(
        one_of(["stream_id", "channel_id", "number", "name", "title"]),
        label = "Preferred TVG ID output"
    )]
    id_channel_by: Sometimes<String>,
    #[validate(min_value(1), label = "Dummy program length (in minutes)")]
    dummy_epg_length: Sometimes<i64>,
    #[validate(min_value(1), max_value(14), label = "Dummy EPG length (in days)")]
    dummy_epg_days: Sometimes<Option<i16>>,
    dummy_epg_fallback_order: Sometimes<Vec<TitleSource>>,
    enable_proxy: Sometimes<bool>,
    enable_logo_proxy: Sometimes<bool>,
    #[validate(min_value(1), label = "HDHR/Xtream API Streams")]
    streams: Sometimes<i32>,
    #[validate(min_value(0), label = "Available Streams")]
    available_streams: Sometimes<i32>,
    strict_live_ts: Sometimes<bool>,
    use_sticky_session: Sometimes<bool>,
    stream_profile_id: Sometimes<Option<String>>,
    vod_stream_profile_id: Sometimes<Option<String>>,
    custom_headers: Sometimes<Vec<Header>>,
}

/// A prepared save: the playlist as it will be saved, and what's saved beside it.
pub(super) struct Prepared {
    pub after: CombinedPlaylist,
    pub assigned_auth_ids: Sometimes<Vec<String>>,
    pub tabs: playlist_tabs::PlaylistTabsForm,
}

/// The form's values onto a copy of the playlist (a blank one, creating), once every check
/// passes: nothing is saved yet.
pub(super) async fn prepare(
    kind: Kind,
    user: &User,
    playlist: &CombinedPlaylist,
    request: &Request,
) -> laravel::Result<Prepared> {
    let input: CombinedForm = request.validate().await?;
    let tabs: playlist_tabs::PlaylistTabsForm = request.validate().await?;
    let mut after = playlist.clone();

    let mut errors = InvalidInput::new();
    let live_profile = profile_id(&mut errors, "stream_profile_id", &input.stream_profile_id, user.id).await?;
    let vod_profile = profile_id(
        &mut errors,
        "vod_stream_profile_id",
        &input.vod_stream_profile_id,
        user.id,
    )
    .await?;
    // `required()` while the increment is on (hidden, and not sent, while it's off)
    let increments = match &input.auto_channel_increment {
        Sometimes::Present(on) => *on,
        Sometimes::Missing => after.auto_channel_increment,
    };
    if increments && matches!(input.channel_start, Sometimes::Present(None)) {
        errors.add(
            "channel_start".to_owned(),
            lang::trans(
                "The :attribute field is required.",
                &[("attribute", &lang::trans("Channel start", &[]))],
            ),
        );
    }
    if let Sometimes::Present(uuid) = &input.uuid
        && uuid_taken(kind, playlist.id, uuid).await?
    {
        errors.add(
            "uuid".to_owned(),
            lang::trans(
                "The :attribute has already been taken.",
                &[("attribute", &lang::trans("Unique Identifier", &[]))],
            ),
        );
    }
    if !errors.is_empty() {
        return Err(errors.into());
    }
    if let Some(integration) = tabs.check(user).await? {
        after.aiostreams_integration_id = integration;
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
        short_urls_enabled,
        uuid,
        default_auth_mode,
        hdhr_enabled,
        m3u_enabled,
        xapi_enabled,
        xmltv_enabled,
        output_tvg_type,
        auto_channel_increment,
        force_channel_numbering,
        sort_by_channel_number,
        dummy_epg,
        id_channel_by,
        dummy_epg_days,
        streams,
        available_streams,
    );
    if let Sometimes::Present(password) = input.default_auth_password {
        if default_auth::password_taken(user.id, &password, (kind.table(), playlist.id)).await? {
            invalid!(default_auth_password => lang::trans("Another of your playlists already uses this password.", &[]));
        }
        after.default_auth_password = Some(password);
    }
    if let Sometimes::Present(agent) = input.user_agent {
        after.user_agent = Some(agent);
    }
    // Without proxy access the proxy switches aren't drawn, and keep their columns
    if can_use_proxy(user) {
        set!(enable_proxy, enable_logo_proxy);
    }
    // `dehydrateStateUsing()`: held on while a custom playlist has pooled sources
    if pooled(kind, playlist).await? {
        after.enable_proxy = true;
    }
    // The locked toggle keeps its column (the panel's disabled toggle didn't save)
    if let Sometimes::Present(disabled) = input.disable_m3u_xtream_format
        && !xtream_format_locked()
    {
        after.disable_m3u_xtream_format = disabled;
    }
    if let Sometimes::Present(Some(start)) = input.channel_start {
        after.channel_start = start;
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
    if let Sometimes::Present(length) = input.dummy_epg_length {
        after.dummy_epg_length = Some(length.to_string());
    }
    if let Sometimes::Present(headers) = input.custom_headers {
        after.custom_headers = Some(
            headers
                .iter()
                .map(|header| json!({"header": header.header, "value": header.value}))
                .collect(),
        );
    }
    if let Sometimes::Present(sources) = input.dummy_epg_fallback_order {
        after.dummy_epg_fallback_order = Some(sources.iter().map(|source| json!({"method": source.method})).collect());
    }
    Ok(Prepared {
        after,
        assigned_auth_ids: input.assigned_auth_ids,
        tabs,
    })
}

/// `$record->update($data)`: the columns `after` changes, with the model's `updating` hooks
/// (the short URLs made or removed as their switch or the UUID changes, and a new default
/// login rotating the internal token), then its `updated` hook
/// (`EpgCacheService::clearIfTvgIdsRenumbered()`). Nothing happens when nothing changed.
/// Returns the saved playlist.
pub(crate) async fn save(
    kind: Kind,
    before: &CombinedPlaylist,
    after: &CombinedPlaylist,
    root: &str,
    now: Timestamp,
) -> laravel::Result<CombinedPlaylist> {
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
        return Ok(after.clone());
    }

    let mut after = after.clone();
    // `HasDefaultAuth`'s `saving`: a new default login rotates the internal token
    if before.default_auth_mode != after.default_auth_mode
        || before.default_auth_password != after.default_auth_password
    {
        after.internal_auth_secret = Some(laravel::str::random(40));
    }
    let uuid_changed = before.uuid != after.uuid;
    if before.short_urls_enabled != after.short_urls_enabled || (uuid_changed && after.short_urls_enabled) {
        // `generateShortUrl()`, removing the old UUID's
        if uuid_changed || !after.short_urls_enabled {
            short_urls::remove(&before.uuid).await?;
        }
        after.short_urls = if after.short_urls_enabled {
            Some(short_urls::generate(&after.uuid, root, app_time::column(now, &TimeZone::UTC)).await?)
        } else {
            None
        };
    }
    let (values, changed) = saved_columns!(changed, after);
    db::table(kind.table())
        .filter(col("id").eq(before.id))
        .update(values.set("updated_at", now))
        .await?;
    if kind == Kind::Custom && uuid_changed {
        // A custom playlist's group and category tags are typed by its UUID
        for (old, new) in [
            (before.uuid.clone(), after.uuid.clone()),
            (format!("{}-category", before.uuid), format!("{}-category", after.uuid)),
        ] {
            db::table("tags")
                .filter(col("type").eq(old))
                .update(Values::new().set("type", new))
                .await?;
        }
    }
    clear_if_tvg_ids_renumbered(kind, &after, &changed).await?;
    Ok(after)
}

/// `EpgCacheService::clearIfTvgIdsRenumbered()`: number-based tvg-ids follow the output
/// numbering, so toggling the forced numbering (or the number sort while it's on) clears the
/// playlist's and its aliases' cached guides.
async fn clear_if_tvg_ids_renumbered(kind: Kind, playlist: &CombinedPlaylist, changed: &[&str]) -> laravel::Result<()> {
    if playlist.id_channel_by != "number" {
        return Ok(());
    }
    let renumbered = changed.contains(&"force_channel_numbering")
        || (playlist.force_channel_numbering && changed.contains(&"sort_by_channel_number"));
    if !renumbered {
        return Ok(());
    }
    let aliases: Vec<i64> = db::table("playlist_aliases")
        .filter(col(kind.owner_column()).eq(playlist.id))
        .pluck("id")
        .await?;
    crate::playlist::output::epg::bulk_delete_cache_files(&[
        (kind.table(), &[playlist.id]),
        ("playlist_aliases", &aliases),
    ])
    .await
}

/// `create($data)`: every saved column inserted, with the model's `creating` hook (the owner and
/// a new ordered UUID), then the `created` hook's admin viewer. Returns the new id.
pub(super) async fn create(kind: Kind, playlist: &CombinedPlaylist, now: Timestamp) -> laravel::Result<i64> {
    let mut playlist = playlist.clone();
    playlist.uuid = crate::support::strings::ordered_uuid(app_time::instant());
    macro_rules! every {
        ($playlist:expr, $($column:ident),* $(,)?) => {{
            let mut values = Values::new();
            $(values = values.set(stringify!($column), $playlist.$column.clone());)*
            values
        }};
    }
    let values = saved_columns!(every, playlist)
        .set("user_id", playlist.user_id)
        .set("created_at", now)
        .set("updated_at", now);
    let id = db::table(kind.table()).insert_get_id(values, "id").await?;
    crate::models::PlaylistViewer::create_admin(kind.morph(), id, now).await?;
    Ok(id)
}

/// "Assigned Auths" saved: only those the field offered.
pub(super) async fn assign_auths(
    kind: Kind,
    playlist: &CombinedPlaylist,
    picked: Sometimes<Vec<String>>,
    now: Timestamp,
) -> laravel::Result<()> {
    let Sometimes::Present(picked) = picked else {
        return Ok(());
    };
    let (offered, current) = default_auth::auth_choices(kind.morph(), playlist.id, Some(playlist.user_id)).await?;
    let picked: Vec<i64> = picked
        .iter()
        .filter(|id| offered.iter().any(|choice| &choice.value == *id))
        .filter_map(|id| id.parse().ok())
        .collect();
    let current: Vec<i64> = current.iter().filter_map(|id| id.parse().ok()).collect();
    crate::playlist::actions::assign_auths_to(kind.morph(), playlist.id, &current, &picked, now).await
}

/// `$record->delete()`: the `deleting` hook (its short URLs, its DVR recordings through their
/// own delete, its viewers; a custom playlist's tags too), then the row, whose foreign keys
/// cascade, and the cached guide it leaves behind.
pub(super) async fn delete(kind: Kind, playlist: &CombinedPlaylist) -> laravel::Result<()> {
    short_urls::remove(&playlist.uuid).await?;
    crate::playlist::actions::delete_dvr_recordings(kind.owner_column(), playlist.id).await?;
    if kind == Kind::Custom {
        db::table("tags")
            .filter(col("type").eq(playlist.uuid.as_str()) | col("type").eq(format!("{}-category", playlist.uuid)))
            .delete()
            .await?;
    }
    db::table("playlist_viewers")
        .filter(col("viewerable_type").eq(kind.morph()) & col("viewerable_id").eq(playlist.id))
        .delete()
        .await?;
    db::table("authenticatables")
        .filter(col("authenticatable_type").eq(kind.morph()) & col("authenticatable_id").eq(playlist.id))
        .delete()
        .await?;
    db::table(kind.table())
        .filter(col("id").eq(playlist.id))
        .delete()
        .await?;
    crate::playlist::output::epg::bulk_delete_cache_files(&[(kind.table(), &[playlist.id])]).await
}

/// The playlist's M3U, EPG (plain or gzipped) or HDHomeRun URL (`PlaylistFacade::getUrls()`).
pub(super) async fn link(
    kind: Kind,
    playlist: &CombinedPlaylist,
    link: &str,
    request: &Request,
) -> laravel::Result<Redirect> {
    let output = crate::playlist::output::find(kind.output(), playlist.id)
        .await?
        .or_abort(404)?;
    let now = app_time::now(&GeneralSettings::load().await?.timezone());
    let root = crate::http::base_url::root_url(request);
    let urls = crate::playlist::output::urls::urls(&output, &root, now)
        .await?
        .or_abort(404)?;
    let url = match link {
        "m3u" => urls.m3u,
        "epg" => urls.epg,
        "epg-gzip" => Some(urls.epg_zip),
        "hdhr" => urls.hdhr,
        _ => None,
    };
    Ok(Redirect::to(url.or_abort(404)?))
}
