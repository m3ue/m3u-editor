//! The source form's Output tab (the panel's `$outputFields`): what the outputs offer, the
//! stream proxy, cached downloads and the EPG.

use std::collections::BTreeMap;

use laravel::prelude::*;
use laravel::validation::{InvalidInput, Sometimes};
use serde_json::{Value, json};

use super::resource::{Field, FieldAction, FormSection, FormTab, Icon, fill_form, toast};
use crate::models::{Playlist, User};
use crate::proxy::stream_profile::StreamProfile;
use crate::support::settings::GeneralSettings;
use crate::support::{json as php_json, lang};

/// `ManageCacheSettings::cacheRetentionOptions()`.
const RETENTION_MODES: [(&str, &str); 3] = [
    ("automatic", "Automatic (remove when content leaves the playlist)"),
    ("never-expire", "Never expire"),
    ("manual", "Manual"),
];

/// The Dummy EPG Title Source fields.
const TITLE_SOURCES: [(&str, &str); 4] = [
    ("stream_id", "TVG ID / Stream ID"),
    ("name", "Channel Name"),
    ("title", "Channel Title"),
    ("number", "Channel Number"),
];

fn pairs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(value, label)| ((*value).to_owned(), (*label).to_owned()))
        .collect()
}

/// `config('app.disable_m3u_xtream_format')`: the toggle is locked on.
fn xtream_format_locked() -> bool {
    crate::playlist::output::m3u::xtream_format_disabled_globally()
}

/// The user's stream profiles (`StreamProfile::where('user_id', ...)->pluck('name', 'id')`).
async fn stream_profiles(user_id: i64) -> laravel::Result<Vec<(String, String)>> {
    Ok(StreamProfile::query()
        .filter(StreamProfile::user_id.eq(user_id))
        .order_by(StreamProfile::id.asc())
        .get()
        .await?
        .into_iter()
        .map(|profile| (profile.id.to_string(), profile.name.unwrap_or_default()))
        .collect())
}

pub(super) async fn tab(playlist: &Playlist, user: &User, settings: &GeneralSettings) -> laravel::Result<FormTab> {
    let toggle = |name: &str, label: &str| Field::toggle(name, label);
    let sync_logs_off = crate::config::editor().sync_logs_disabled();
    let mut sync_logs = toggle("sync_logs_enabled", "Enable Sync Logs")
        .help("Retain logs of playlist syncs. This is useful for debugging and tracking changes to the playlist. This can lead to increased sync time and storage usage depending on the size of the playlist.")
        .disabled(sync_logs_off);
    if sync_logs_off {
        sync_logs = sync_logs.hint("Sync logs disabled globally in settings");
    }
    let locked = xtream_format_locked();
    let xtream_format = toggle("disable_m3u_xtream_format", "Disable Xtream URL format in M3U output")
        .info("When enabled, the provider's original stream URL will be used directly in M3U output instead of the internal Xtream-format URL.")
        .help(if locked {
            "Already set by environment variable!"
        } else {
            "Output the provider URL directly in M3U instead of routing through the internal Xtream URL format."
        })
        .disabled(locked);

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
                sync_logs,
                toggle("auto_sort", "Channel Auto Sort")
                    .info("You will need to re-sync your playlist, or wait for the next scheduled sync, if changing this. This will overwrite any existing channel sort order customization for this playlist.")
                    .help("Automatically assign Channel sort number based on playlist order"),
                toggle("auto_sort_groups", "Group Auto Sort")
                    .info("You will need to re-sync your playlist, or wait for the next scheduled sync, if changing this. This will overwrite any existing group sort order customization for this playlist.")
                    .help("Automatically assign Group sort number based on playlist order"),
                toggle("auto_sort_categories", "Category Auto Sort")
                    .info("You will need to re-sync your playlist, or wait for the next scheduled sync, if changing this. This will overwrite any existing series category sort order customization for this playlist.")
                    .help("Automatically assign Series Category sort number based on provider order"),
                toggle("disable_catchup", "Disable catch-up")
                    .info("When enabled, catch-up attributes will be stripped from M3U output and Xtream API responses (tv_archive, tv_archive_duration, has_archive).")
                    .help("Strip all catch-up related attributes from the playlist output and Xtream API. Useful when your provider's catch-up doesn't work or is unreliable."),
                xtream_format,
                toggle("output_tvg_type", "Enable TVG Type Output")
                    .info("This can be used by clients to better categorize channels.")
                    .help("When enabled, a <tvg-type> tag will be included in the M3U output based on the channel type (live, vod, series)."),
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
    ];

    let mut streaming = Vec::new();
    if super::sources::can_use_proxy(user) {
        streaming.extend([
            toggle("enable_proxy", "Enable Stream Proxy")
                .help("When enabled, all streams will be proxied through the application. This allows for better compatibility with various clients and enables features such as stream limiting and output format selection.")
                .help_when_all(
                    &[("profiles_enabled", json!(true)), ("profiles_redirect", json!(true))],
                    "Proxy mode is off while Provider Profiles redirect players to the provider.",
                )
                .help_when_all(
                    &[("profiles_enabled", json!(true))],
                    "Proxy mode is required when Provider Profiles are enabled.",
                )
                .disabled_when("profiles_enabled", true),
            toggle("enable_logo_proxy", "Enable Logo Proxy").help("When enabled, channel logos will be proxied through the application. Logos will be cached for up to 30 days to reduce bandwidth and speed up loading times."),
        ]);
    }
    streaming.extend([
        Field::number("streams", "HDHR/Xtream API Streams", Some(0), None)
            .required()
            .info("Enter 0 to use to use provider defined value. This value is also used when generating the Xtream API user info response.")
            .help("Number of streams available for HDHR and Xtream API service (if using)."),
        Field::text("server_timezone", "Provider Timezone")
            .placeholder("Etc/UTC")
            .help("The portal/provider timezone (DST-aware). Needed to correctly use timeshift functionality.")
            .action(
                FieldAction::new(
                    "get_provider_value",
                    "Get from playlist status",
                    format!("{}/provider-timezone", super::sources::record_path(playlist)),
                )
                .icon(Icon::Clock),
            ),
    ]);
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
                    .help("Maximum proxy streams allowed. Applies regardless of Provider Profiles - set to 0 for unlimited. When Provider Profiles are enabled, this is the authoritative proxy-level limit while provider limits control routing."),
                toggle("strict_live_ts", "Enable Strict Live TS Handling")
                    .link("Learn More", "https://m3ue.sparkison.dev/docs/proxy/strict-live-ts")
                    .help("Enhanced stability for live MPEG-TS streams with PVR clients like Kodi and HDHomeRun (only used when not using transcoding profiles)."),
                toggle("use_sticky_session", "Enable Sticky Session Handler")
                    .link("Learn More", "https://m3ue.sparkison.dev/docs/proxy/sticky-sessions")
                    .help("Lock clients to specific backend origins after redirects to prevent playback loops when load balancers bounce between origins. Disable if your provider doesn't use load balancing."),
            ],
        )
        .visible_when("enable_proxy")
        .columns(3),
    );
    let profiles = stream_profiles(user.id).await?;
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
                .help("Custom headers to use when streaming via the proxy.")
                .column_span_full(),
            ],
        )
        .visible_when("enable_proxy"),
    );

    if crate::proxy::cached::is_enabled(settings) {
        let global = settings
            .string("cache_retention_mode")
            .filter(|mode| !mode.is_empty())
            .unwrap_or_else(|| "automatic".to_owned());
        let global = RETENTION_MODES
            .iter()
            .find(|(mode, _)| *mode == global)
            .unwrap_or(&RETENTION_MODES[0])
            .1;
        sections.push(
            FormSection::new(
                Some("Cache"),
                vec![
                    toggle("share_cache_across_playlists", "Share cache across playlists").help("Let your other playlists play this playlist's cached files for the same movie or episode instead of downloading their own copy. Only affects playlists you own."),
                    Field::select("cache_retention_mode", "Cache retention mode", pairs(&RETENTION_MODES))
                        .placeholder(&lang::trans(
                            "Use global default (:mode)",
                            &[("mode", &lang::trans(global, &[]))],
                        ))
                        .help("Overrides the global retention mode for this playlist. Leave empty to use the global setting."),
                    Field::number("cache_prefetch_episodes", "Prefetch next episodes", Some(0), Some(10))
                        .required()
                        .help("When an episode starts playing, download this many of the episodes after it in the background. 0 turns prefetch off."),
                    Field::number("cache_prefetch_keep_days", "Prefetch keep days", Some(1), Some(365))
                        .required()
                        .suffix("days")
                        .hidden_when_all(&[("cache_prefetch_episodes", json!("0"))])
                        .help("Prefetched episodes are removed after this many days without playback. Use Keep on Cached Downloads to hold one."),
                ],
            )
            .description("Options for cached VOD and episode downloads. Caching must be enabled in Settings > Cache.")
            .columns(2),
        );
    }

    sections.push(
        FormSection::new(
            Some("EPG Output"),
            vec![
                toggle("dummy_epg", "Enable dummy EPG").help("When enabled, dummy EPG data will be generated for the number of days set below. Thus, it is possible to assign channels for which no EPG data is available. As program information, the channel title and the set program length are used."),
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
                .help("How you would like to ID your channels in the EPG."),
            ],
        )
        .description("EPG output options")
        .columns(2),
    );
    sections.push(
        FormSection::new(
            None,
            vec![
                toggle("dummy_epg_category", "Channel group as category").help("When enabled, the channel group will be assigned to the dummy EPG as a <category> tag."),
                Field::number("dummy_epg_length", "Dummy program length (in minutes)", Some(1), None).required(),
                Field::number("dummy_epg_days", "Dummy EPG length (in days)", Some(1), Some(14))
                    .required()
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
    );

    Ok(FormTab::new("output", "Output", sections).icon(Icon::ArrowUpRight))
}

/// A JSON repeater's items as stored (a list, or the panel's UUID-keyed object).
fn items(value: Option<&Value>) -> Vec<Value> {
    crate::playlist::output::items(value)
        .into_iter()
        .filter(Value::is_object)
        .collect()
}

pub(super) fn values(playlist: &Playlist) -> Vec<(String, Value)> {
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
        ("hdhr_enabled", json!(playlist.hdhr_enabled)),
        ("m3u_enabled", json!(playlist.m3u_enabled)),
        ("xapi_enabled", json!(playlist.xapi_enabled)),
        ("xmltv_enabled", json!(playlist.xmltv_enabled)),
        ("sync_logs_enabled", json!(playlist.sync_logs_enabled)),
        ("auto_sort", json!(playlist.auto_sort)),
        ("auto_sort_groups", json!(playlist.auto_sort_groups)),
        ("auto_sort_categories", json!(playlist.auto_sort_categories)),
        ("disable_catchup", json!(playlist.disable_catchup)),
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
        ("enable_proxy", json!(playlist.enable_proxy)),
        ("enable_logo_proxy", json!(playlist.enable_logo_proxy)),
        ("streams", json!(playlist.streams)),
        (
            "server_timezone",
            json!(playlist.server_timezone.clone().unwrap_or_default()),
        ),
        ("available_streams", json!(playlist.available_streams)),
        ("strict_live_ts", json!(playlist.strict_live_ts.unwrap_or(false))),
        (
            "use_sticky_session",
            json!(playlist.use_sticky_session.unwrap_or(false)),
        ),
        ("stream_profile_id", json!(id(playlist.stream_profile_id))),
        ("vod_stream_profile_id", json!(id(playlist.vod_stream_profile_id))),
        ("custom_headers", json!(headers)),
        (
            "share_cache_across_playlists",
            json!(playlist.share_cache_across_playlists),
        ),
        (
            "cache_retention_mode",
            json!(playlist.cache_retention_mode.clone().unwrap_or_default()),
        ),
        ("cache_prefetch_episodes", json!(playlist.cache_prefetch_episodes)),
        ("cache_prefetch_keep_days", json!(playlist.cache_prefetch_keep_days)),
        ("dummy_epg", json!(playlist.dummy_epg)),
        ("id_channel_by", json!(playlist.id_channel_by)),
        ("dummy_epg_category", json!(playlist.dummy_epg_category)),
        ("dummy_epg_length", json!(dummy_length)),
        ("dummy_epg_days", json!(playlist.dummy_epg_days)),
        ("dummy_epg_fallback_order", json!(title_sources)),
    ]
    .into_iter()
    .map(|(name, value)| (name.to_owned(), value))
    .collect()
}

/// A custom proxy header.
#[laravel::input]
pub struct Header {
    #[validate(required, label = "Header")]
    header: Option<String>,
    #[validate(required, label = "Value")]
    value: Option<String>,
}

/// A dummy EPG title source.
#[laravel::input]
pub struct TitleSource {
    #[validate(required, one_of("stream_id", "name", "title", "number"), label = "Field")]
    method: Option<String>,
}

/// The Output tab's fields, each kept when the form didn't draw it.
#[laravel::input]
#[validate(anyone)]
pub struct OutputForm {
    hdhr_enabled: Sometimes<bool>,
    m3u_enabled: Sometimes<bool>,
    xapi_enabled: Sometimes<bool>,
    xmltv_enabled: Sometimes<bool>,
    sync_logs_enabled: Sometimes<bool>,
    auto_sort: Sometimes<bool>,
    auto_sort_groups: Sometimes<bool>,
    auto_sort_categories: Sometimes<bool>,
    disable_catchup: Sometimes<bool>,
    disable_m3u_xtream_format: Sometimes<bool>,
    output_tvg_type: Sometimes<bool>,
    auto_channel_increment: Sometimes<bool>,
    force_channel_numbering: Sometimes<bool>,
    #[validate(min_value(1), label = "Channel start")]
    channel_start: Sometimes<Option<i32>>,
    sort_by_channel_number: Sometimes<bool>,
    enable_proxy: Sometimes<bool>,
    enable_logo_proxy: Sometimes<bool>,
    #[validate(min_value(0), label = "HDHR/Xtream API Streams")]
    streams: Sometimes<i32>,
    server_timezone: Sometimes<Option<String>>,
    #[validate(min_value(0), label = "Available Streams")]
    available_streams: Sometimes<i32>,
    strict_live_ts: Sometimes<bool>,
    use_sticky_session: Sometimes<bool>,
    stream_profile_id: Sometimes<Option<String>>,
    vod_stream_profile_id: Sometimes<Option<String>>,
    custom_headers: Sometimes<Vec<Header>>,
    share_cache_across_playlists: Sometimes<bool>,
    #[validate(one_of("automatic", "never-expire", "manual"), label = "Cache retention mode")]
    cache_retention_mode: Sometimes<Option<String>>,
    #[validate(min_value(0), max_value(10), label = "Prefetch next episodes")]
    cache_prefetch_episodes: Sometimes<i16>,
    #[validate(min_value(1), max_value(365), label = "Prefetch keep days")]
    cache_prefetch_keep_days: Sometimes<i16>,
    dummy_epg: Sometimes<bool>,
    #[validate(
        one_of("stream_id", "channel_id", "number", "name", "title"),
        label = "Preferred TVG ID output"
    )]
    id_channel_by: Sometimes<String>,
    dummy_epg_category: Sometimes<bool>,
    #[validate(min_value(1), label = "Dummy program length (in minutes)")]
    dummy_epg_length: Sometimes<i64>,
    #[validate(min_value(1), max_value(14), label = "Dummy EPG length (in days)")]
    dummy_epg_days: Sometimes<i16>,
    dummy_epg_fallback_order: Sometimes<Vec<TitleSource>>,
}

/// A picked stream profile's id, which must be the user's (the select offered only those).
async fn profile_id(
    errors: &mut InvalidInput,
    field: &str,
    picked: &Sometimes<Option<String>>,
    user_id: i64,
) -> laravel::Result<Option<Option<i64>>> {
    let Sometimes::Present(picked) = picked else {
        return Ok(None);
    };
    let Some(picked) = picked.as_deref().filter(|id| !id.is_empty()) else {
        return Ok(Some(None));
    };
    let owned = match picked.parse::<i64>() {
        Ok(id) => StreamProfile::query()
            .filter(StreamProfile::id.eq(id) & StreamProfile::user_id.eq(user_id))
            .exists()
            .await?
            .then_some(id),
        Err(_) => None,
    };
    if owned.is_none() {
        let label = if field == "stream_profile_id" {
            "Live Streaming Profile"
        } else {
            "VOD and Series Streaming Profile"
        };
        errors.add(
            field.to_owned(),
            lang::trans(
                "The selected :attribute is invalid.",
                &[("attribute", &lang::trans(label, &[]))],
            ),
        );
    }
    Ok(Some(owned))
}

/// The tab's values onto the playlist, after the checks the form's rules couldn't make.
pub(super) async fn apply(input: OutputForm, user: &User, after: &mut Playlist) -> laravel::Result<()> {
    let user_id = user.id;
    let mut errors = InvalidInput::new();
    let live_profile = profile_id(&mut errors, "stream_profile_id", &input.stream_profile_id, user_id).await?;
    let vod_profile = profile_id(
        &mut errors,
        "vod_stream_profile_id",
        &input.vod_stream_profile_id,
        user_id,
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
        hdhr_enabled,
        m3u_enabled,
        xapi_enabled,
        xmltv_enabled,
        auto_sort,
        auto_sort_groups,
        auto_sort_categories,
        disable_catchup,
        output_tvg_type,
        auto_channel_increment,
        force_channel_numbering,
        sort_by_channel_number,
        streams,
        available_streams,
        share_cache_across_playlists,
        cache_prefetch_episodes,
        cache_prefetch_keep_days,
        dummy_epg,
        id_channel_by,
        dummy_epg_category,
        dummy_epg_days,
    );
    // Without proxy access the proxy switches aren't drawn, and keep their columns
    if super::sources::can_use_proxy(user) {
        set!(enable_proxy, enable_logo_proxy);
    }
    // Locked fields keep their columns (the panel's disabled toggles didn't save)
    if let Sometimes::Present(enabled) = input.sync_logs_enabled
        && !crate::config::editor().sync_logs_disabled()
    {
        after.sync_logs_enabled = enabled;
    }
    if let Sometimes::Present(disabled) = input.disable_m3u_xtream_format
        && !xtream_format_locked()
    {
        after.disable_m3u_xtream_format = disabled;
    }
    if let Sometimes::Present(Some(start)) = input.channel_start {
        after.channel_start = start;
    }
    let filled = |value: Option<String>| value.filter(|value| !value.is_empty());
    if let Sometimes::Present(timezone) = input.server_timezone {
        after.server_timezone = filled(timezone);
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
    if let Sometimes::Present(mode) = input.cache_retention_mode {
        after.cache_retention_mode = filled(mode);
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
    Ok(())
}

/// "Get from playlist status" beside the Provider Timezone: the timezone the provider last
/// reported, filled into the form (saved with it).
pub async fn provider_timezone(
    user: laravel::auth::Authenticated<User>,
    Params(record): Params<String>,
) -> laravel::Result<Redirect> {
    let playlist = super::sources::find_or_new(&user, &record).await?;
    let timezone = playlist
        .xtream_status
        .as_ref()
        .and_then(|status| status.get("server_info"))
        .and_then(|info| info.get("timezone"))
        .filter(|timezone| php_json::truthy(timezone))
        .map(php_json::to_string);
    match timezone {
        Some(timezone) => {
            fill_form(BTreeMap::from([("server_timezone".to_owned(), json!(timezone))]))?;
            toast(
                "success",
                "Current Provider Timezone",
                Some(&lang::trans(
                    "Provider timezone retrieved from playlist status: :timezone. Press save changes to apply this value, or you can manually enter a different timezone if needed.",
                    &[("timezone", &timezone)],
                )),
            )?;
        }
        None => toast(
            "error",
            "Provider Timezone Not Found",
            Some(
                "Provider timezone not found in playlist status. Make sure the playlist is connected and has synced at least once to retrieve this information.",
            ),
        )?,
    }
    Ok(Redirect::back())
}
