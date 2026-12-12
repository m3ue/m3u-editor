//! Settings > Proxy (`ManageProxySettings`): the proxy's URLs, failover and recovery, watch
//! history and the in-app player's transcoding, with the proxy's connection test, API key
//! and links. Hidden while the proxy integration is off.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::prelude::*;
use laravel::validation::Sometimes;
use serde_json::{Value, json};

use super::{Changes, SettingsPage, admin, stored};
use crate::http::handlers::ui::resource::{
    Action, Field, FieldAction, Form, FormSection, FormTab, Icon, Method, persistent_toast, toast,
};
use crate::models::User;
use crate::proxy::stream_profile::StreamProfile;
use crate::proxy::{client, failover, streams};
use crate::support::json as php;
use crate::support::settings::GeneralSettings;

const ENV_HINT: &str = "Already set by environment variable!";

/// An `env()` value that's set, not empty and not `null`.
fn env_set(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.is_empty() && !matches!(value.trim().to_lowercase().as_str(), "null" | "(null)"))
}

/// `canAccess()`: admins, while the proxy integration is on.
fn access(user: &User) -> laravel::Result<()> {
    admin(user)?;
    laravel::abort_if(!crate::xtream::features::proxy_integration_enabled(), 403)
}

/// What the environment sets over the page's fields.
struct Overrides {
    url_override: Option<String>,
    include_logos: Option<bool>,
    resolver_url: Option<String>,
}

impl Overrides {
    fn load() -> Self {
        let editor = crate::config::editor();
        Self {
            url_override: env_set(editor.proxy_url_override.clone()),
            include_logos: env_set(editor.proxy_url_override_include_logos.clone())
                .map(|value| crate::xtream::features::php_env_truthy(&value)),
            resolver_url: env_set(editor.m3u_proxy_failover_resolver_url.clone()),
        }
    }
}

/// The proxy's public address: `M3U_PROXY_PUBLIC_URL`, else the editor's `/m3u-proxy`.
fn public_url(request: &Request) -> String {
    env_set(crate::config::editor().m3u_proxy_public_url)
        .map(|url| url.trim_end_matches('/').to_owned())
        .unwrap_or_else(|| format!("{}/m3u-proxy", crate::http::base_url::root_url(request)))
}

pub async fn show(user: Authenticated<User>, request: Request) -> laravel::Result<laravel::inertia::Page> {
    access(&user)?;
    let settings = GeneralSettings::load().await?;
    let editor = crate::config::editor();
    let overrides = Overrides::load();
    let embedded = !editor.external_proxy_enabled();

    let mut values = BTreeMap::new();
    for (name, default) in [
        ("url_override", json!("")),
        ("m3u_proxy_public_url_auto_resolve", json!(false)),
        ("proxy_stop_oldest_on_limit", json!(false)),
        ("url_override_include_logos", json!(true)),
        ("failover_resolver_url", json!("")),
        ("enable_failover_resolver", json!(false)),
        ("failover_fail_conditions_enabled", json!(false)),
        ("failover_fail_conditions", json!([])),
        ("failover_fail_conditions_timeout", json!(5)),
        ("silent_close_retry_enabled", json!(false)),
        ("silent_close_retry_window", json!(60)),
        ("enable_silence_detection", json!(false)),
        ("silence_threshold_db", json!(-50.0)),
        ("silence_duration", json!(3.0)),
        ("silence_check_interval", json!(10.0)),
        ("silence_failover_threshold", json!(3)),
        ("silence_monitoring_grace_period", json!(15.0)),
        ("proxy_normalization_encoder", json!("cpu")),
        ("proxy_track_watch_history", json!(false)),
        ("proxy_watch_history_retention_days", json!(30)),
        ("max_concurrent_floating_players", Value::Null),
    ] {
        values.insert(name.to_owned(), stored(&settings, name, default));
    }
    // The setting, else the legacy `M3U_PROXY_NORMALIZE_LIVE_OUTPUT` default
    values.insert(
        "proxy_normalize_live_output".into(),
        json!(
            settings
                .value("proxy_normalize_live_output")
                .map_or_else(|| editor.normalize_live_output(), php::truthy)
        ),
    );
    for name in ["default_stream_profile_id", "default_vod_stream_profile_id"] {
        let id = settings.value(name).map(php::to_string);
        values.insert(name.to_owned(), json!(id));
    }
    if let Some(url) = &overrides.url_override {
        values.insert("url_override".into(), json!(url));
    }
    if let Some(include) = overrides.include_logos {
        values.insert("url_override_include_logos".into(), json!(include));
    }
    if let Some(url) = &overrides.resolver_url {
        values.insert("failover_resolver_url".into(), json!(url));
        values.insert("enable_failover_resolver".into(), json!(true));
    }

    let locked = |field: Field, by_env: bool| {
        if by_env {
            field.disabled(true).hint(ENV_HINT)
        } else {
            field
        }
    };
    let profiles = StreamProfile::choices(user.id).await?;
    let app_port = editor.app_port.clone().unwrap_or_else(|| "36400".into());

    let mut include_logos = locked(
        Field::toggle("url_override_include_logos", "Include logos in proxy URL override")
            .info("This is useful for Plex which need HTTPS for logo images. When using a domain with HTTPS for the frontend, but proxy URL override points to a local HTTP address, Plex may not load the logos due to HTTPS requirements. By enabling this option you can keep the stream proxy override for local access while logos still use the HTTPS domain URL that Plex requires.")
            .help("Whether or not to use the URL override for logos and images too (default is enabled).")
            .column_span_full(),
        overrides.include_logos.is_some(),
    );
    if overrides.url_override.is_none() {
        include_logos = include_logos.hidden_when_all(&[("url_override", json!(["", null]))]);
    }

    let form = Form {
        url: "/settings/proxy".into(),
        method: Method::Put,
        tabs: vec![FormTab::new(
            "proxy",
            "Proxy",
            vec![
                FormSection::new(
                    Some("URL & Connection"),
                    vec![
                        locked(
                            Field::text("url_override", "Override URL")
                                .info("If you would like the proxied streams to use a different base URL than the configured app url. Useful for local network access or when using a TLD for access, but prefer LAN address for streaming.")
                                .placeholder("http://192.168.0.123:36400")
                                .help("Leave empty to use the configured app url (default).")
                                .column_span_full(),
                            overrides.url_override.is_some(),
                        ),
                        Field::toggle("m3u_proxy_public_url_auto_resolve", "Resolve proxy public URL dynamically at request time")
                            .info("When enabled, the application will resolve the public-facing proxy URL using the incoming request host/scheme instead of the APP_URL or the configured Override URL (if set).")
                            .help("Useful for multi-host access (VPN/Tailscale/etc.)")
                            .column_span_full(),
                        Field::toggle("proxy_stop_oldest_on_limit", "Stop oldest stream when limit reached")
                            .info("When a playlist has a connection limit and it's reached, enabling this will automatically stop the oldest active stream to make room for the new request. This is useful for single-connection providers where you want instant channel switching. Note: This may cause issues if multiple clients share the same playlist - the newest request always wins.")
                            .help("Stop the oldest stream when a playlist reaches its connection limit.")
                            .column_span_full(),
                        include_logos,
                    ],
                )
                .description("Configure how the proxy is accessed and how stream URLs are resolved."),
                FormSection::new(
                    Some("Failover & Recovery"),
                    vec![
                        locked(
                            Field::text("failover_resolver_url", "Resolver URL")
                                .info("This should be the LAN address of the editor for the proxy to access. The resolver URL is used for advanced failover logic, webhook registration for pooled providers, and Network Broadcasting features. This URL should point to the m3u-editor instance that the proxy can access.")
                                .placeholder(&if embedded { format!("http://127.0.0.1:{app_port}") } else { "http://m3u-editor:36400".to_owned() })
                                .help(if embedded {
                                    "Domain the proxy can use to access the editor for failover resolution and webhook registration, e.g.: \"http://127.0.0.1:36400\" or \"http://localhost:36400\"."
                                } else {
                                    "Domain the proxy can use to access the editor for failover resolution and webhook registration, e.g.: \"http://m3u-editor:36400\", \"http://192.168.0.101:36400\", \"http://your-domain.dev\", etc."
                                })
                                .action(
                                    FieldAction::new("test_failover_connection", "Test connection", "/settings/proxy/test-resolver")
                                        .icon(Icon::Signal)
                                        .sends(&["failover_resolver_url"]),
                                )
                                .column_span_full(),
                            overrides.resolver_url.is_some(),
                        ),
                        locked(
                            Field::toggle("enable_failover_resolver", "Enable advanced failover logic")
                                .link("Learn More", "https://m3ue.sparkison.dev/docs/proxy/failover#advanced-failover-m3u-editor")
                                .info("When enabled, the proxy will make a call to the editor to determine which failover to use based on available capacity. When disabled, a list of failover URLs will be sent to the proxy and it will loop through them without any capacity checks when a stream failure occurs.")
                                .help("Use to enable advanced failover checking and resolution (Resolver URL is required).")
                                .column_span_full(),
                            overrides.resolver_url.is_some(),
                        ),
                    ],
                )
                .description("Configure how the proxy handles stream failures, including advanced resolver logic and fail conditions."),
                FormSection::new(
                    Some("Playlist fail conditions"),
                    vec![
                        Field::toggle("failover_fail_conditions_enabled", "Enable playlist fail conditions")
                            .info("When enabled, playlists returning specific HTTP status codes will be temporarily marked as invalid during failover resolution. This enables account-level failover by skipping all channels from a failing playlist/account.")
                            .help("Mark playlists as temporarily unavailable when specific HTTP errors are encountered during failover.")
                            .column_span_full(),
                        Field::tags("failover_fail_conditions", "HTTP status codes", &[])
                            .placeholder("e.g. 403, 404, 502, 503")
                            .help("Playlists that return these codes are temporarily skipped during failover.")
                            .visible_when("failover_fail_conditions_enabled")
                            .column_span_full(),
                        Field::number("failover_fail_conditions_timeout", "Invalid timeout (minutes)", Some(1), None)
                            .help("How long (in minutes) a playlist remains marked as invalid before being retried.")
                            .visible_when("failover_fail_conditions_enabled")
                            .column_span_full(),
                        Field::buttons_row(
                            "clear_failed_playlists",
                            vec![
                                FieldAction::new("clear_failed_playlists", "Clear failed playlists", "/settings/proxy/clear-failed-playlists")
                                    .icon(Icon::RefreshCw)
                                    .confirm(
                                        "Clear failed playlists",
                                        Some("This will clear all playlists currently marked as invalid, allowing them to be used for failover again immediately."),
                                        "Clear all",
                                    ),
                            ],
                        )
                        .visible_when("failover_fail_conditions_enabled")
                        .column_span_full(),
                    ],
                )
                .visible_when("enable_failover_resolver"),
                FormSection::new(
                    None,
                    vec![
                        Field::toggle("silent_close_retry_enabled", "Retry the same stream before failing over")
                            .info("Providers often drop a live connection while the channel itself is fine. Reconnecting to the same stream avoids switching to a different failover feed mid-playback, which can make players freeze or reconnect. If the stream drops again within the retry window, or the retry delivers no data, the proxy fails over as normal.")
                            .help("When a provider closes a healthy live stream, reconnect to it once before using a failover. Requires a recent m3u-proxy version.")
                            .column_span_full(),
                        Field::number("silent_close_retry_window", "Retry window (seconds)", Some(1), None)
                            .suffix("s")
                            .help("If the stream drops again within this many seconds of a retry, fail over instead of retrying. Default: 60 seconds.")
                            .visible_when("silent_close_retry_enabled")
                            .column_span_full(),
                        Field::toggle("enable_silence_detection", "Enable silence detection")
                            .link("Learn More", "https://m3ue.sparkison.dev/docs/proxy/silence-detection")
                            .info("When enabled, the proxy will monitor live streams for silent audio. If silence is detected for the configured number of consecutive checks, a failover is triggered.")
                            .help("Automatically trigger failover when a stream's audio goes silent. Disabled by default.")
                            .column_span_full(),
                    ],
                ),
                FormSection::new(
                    Some("Silence Detection Settings"),
                    vec![
                        Field::number("silence_threshold_db", "Silence threshold (dB)", None, None)
                            .step(0.1)
                            .suffix("dB")
                            .info("Audio level below which audio is considered silent. -50 dB is a good default; raise to -40 dB for stricter detection.")
                            .help("Audio level (in dB) below which audio is considered silent. Default: -50 dB."),
                        Field::number("silence_duration", "Silence duration (seconds)", None, None)
                            .step(0.5)
                            .suffix("s")
                            .help("Minimum continuous silence within a check window to count as a silent check. Default: 3 seconds."),
                        Field::number("silence_check_interval", "Check interval (seconds)", None, None)
                            .suffix("s")
                            .help("How often to run silence analysis. Each window buffers stream data and analyses it with ffmpeg. Default: 10 seconds."),
                        Field::number("silence_failover_threshold", "Consecutive silent checks before failover", Some(1), None)
                            .help("Number of consecutive silent checks required before triggering failover. Prevents failover on brief silent moments. Default: 3."),
                        Field::number("silence_monitoring_grace_period", "Monitoring grace period (seconds)", None, None)
                            .suffix("s")
                            .help("Delay after stream start before silence monitoring begins. Allows for initial buffering and audio decoder startup. Default: 15 seconds."),
                    ],
                )
                .visible_when("enable_silence_detection")
                .columns(2),
                FormSection::new(
                    None,
                    vec![
                        Field::toggle("proxy_normalize_live_output", "Normalize live MPEG-TS output")
                            .info("Persistent FFmpeg normalization for compatible live MPEG-TS inputs. Adds transcoding overhead for smoother failover. Channels may inherit, enable or disable it. Excludes VOD, HLS, DASH, catchup and Stream Profiles. Saving overrides the legacy M3U_PROXY_NORMALIZE_LIVE_OUTPUT default, even when that environment variable is false.")
                            .column_span_full(),
                        Field::select(
                            "proxy_normalization_encoder",
                            "Live normalization encoder",
                            [
                                ("cpu".to_owned(), "CPU (libx264)".to_owned()),
                                ("vaapi".to_owned(), "GPU (VAAPI)".to_owned()),
                                ("qsv".to_owned(), "Intel Quick Sync (QSV)".to_owned()),
                            ],
                        )
                        .required()
                        .info("CPU is the default and retains the proxy CPU custom profile configuration. VAAPI requires a compatible GPU; QSV requires a compatible Intel GPU with Quick Sync support. QSV currently supports single-program H.264 input with one AAC or AC-3 audio stream, using software decoding and deinterlacing with hardware encoding. Both GPU modes require a render device available to the proxy worker and use worker-owned presets and hardware probes. Applies only to normalized live streams, not Stream Profiles.")
                        .visible_when("proxy_normalize_live_output")
                        .column_span_full(),
                    ],
                ),
                FormSection::new(
                    Some("Watch History"),
                    vec![
                        Field::toggle("proxy_track_watch_history", "Track watch history")
                            .help("Records live channels, movies and episodes streamed through the proxy, with the Playlist Auth, player and watch time.")
                            .info("Built from the proxy's webhooks, so they must reach M3U Editor. It can only be turned on once \"Test webhooks\" passes."),
                        Field::buttons_row(
                            "test_webhooks",
                            vec![
                                FieldAction::new("test_webhooks", "Test webhooks", "/settings/proxy/test-webhooks")
                                    .icon(Icon::Signal),
                            ],
                        )
                        .column_span_full(),
                        Field::number("proxy_watch_history_retention_days", "Keep history for", Some(0), Some(3650))
                            .required()
                            .suffix("days")
                            .help("Older entries are removed once a day. Enter 0 to never remove.")
                            .visible_when("proxy_track_watch_history"),
                    ],
                )
                .description("Keep a history of who watched what through the proxy, under Proxy > Watch History.")
                .columns(2),
                FormSection::new(
                    Some("In-App Player Transcoding"),
                    vec![
                        Field::select("default_stream_profile_id", "Default Live Transcoding Profile", profiles.clone())
                            .link("Manage Profiles", "/stream-profiles")
                            .help("Used by the in-app player for Live content unless a channel has its own profile. Leave empty for no transcoding (some streams may not play).")
                            .column_span(2),
                        Field::select("default_vod_stream_profile_id", "VOD and Series Transcoding Profile", profiles)
                            .link("Manage Profiles", "/stream-profiles")
                            .help("Used by the in-app player for VOD and Series unless a channel has its own profile. Leave empty for no transcoding (some streams may not play).")
                            .column_span(2),
                        Field::number("max_concurrent_floating_players", "Max Concurrent Players", Some(0), None)
                            .placeholder("0")
                            .info("Set to 0 (or clear value) for unlimited.")
                            .help("Maximum number of players that can be open at once."),
                    ],
                )
                .description("Select the default transcoding profiles used when playing streams in the in-app player.")
                .columns(4),
            ],
        )],
        values,
        submit_label: "Save changes".into(),
    };

    let docs = format!("{}/docs", public_url(&request));
    let mut header_actions =
        vec![Action::post("test_connection", "Test connection", "/settings/proxy/test-connection").icon(Icon::Signal)];
    if client::api_token().is_some() {
        header_actions.push(Action::post("get_api_key", "API key", "/settings/proxy/api-key").icon(Icon::KeyRound));
    }
    header_actions.push(Action::link("m3u_proxy_info", "API docs", docs).icon(Icon::ExternalLink));
    header_actions
        .push(Action::link("github", "GitHub", "https://github.com/sparkison/m3u-proxy").icon(Icon::ExternalLink));

    Ok(SettingsPage {
        title: "Proxy".into(),
        page: "proxy".into(),
        form,
        header_actions,
        hidden_pages: super::hidden_pages(),
    }
    .render())
}

/// The page's fields, each sent unless it's hidden.
#[laravel::input]
#[validate(anyone)]
pub struct ProxyForm {
    #[validate(url, label = "Override URL")]
    url_override: Sometimes<Option<String>>,
    m3u_proxy_public_url_auto_resolve: Sometimes<bool>,
    proxy_stop_oldest_on_limit: Sometimes<bool>,
    url_override_include_logos: Sometimes<bool>,
    #[validate(url, label = "Resolver URL")]
    failover_resolver_url: Sometimes<Option<String>>,
    enable_failover_resolver: Sometimes<bool>,
    failover_fail_conditions_enabled: Sometimes<bool>,
    failover_fail_conditions: Sometimes<Vec<String>>,
    #[validate(min_value(1), label = "Invalid timeout (minutes)")]
    failover_fail_conditions_timeout: Sometimes<Option<i64>>,
    silent_close_retry_enabled: Sometimes<bool>,
    #[validate(min_value(1), label = "Retry window (seconds)")]
    silent_close_retry_window: Sometimes<Option<i64>>,
    enable_silence_detection: Sometimes<bool>,
    silence_threshold_db: Sometimes<Option<f64>>,
    silence_duration: Sometimes<Option<f64>>,
    silence_check_interval: Sometimes<Option<f64>>,
    #[validate(min_value(1), label = "Consecutive silent checks before failover")]
    silence_failover_threshold: Sometimes<Option<i64>>,
    silence_monitoring_grace_period: Sometimes<Option<f64>>,
    proxy_normalize_live_output: Sometimes<bool>,
    #[validate(required, one_of("cpu", "vaapi", "qsv"), label = "Live normalization encoder")]
    proxy_normalization_encoder: Sometimes<String>,
    proxy_track_watch_history: Sometimes<bool>,
    #[validate(required, min_value(0), max_value(3650), label = "Keep history for")]
    proxy_watch_history_retention_days: Sometimes<i64>,
    default_stream_profile_id: Sometimes<Option<String>>,
    default_vod_stream_profile_id: Sometimes<Option<String>>,
    #[validate(min_value(0), label = "Max Concurrent Players")]
    max_concurrent_floating_players: Sometimes<Option<i64>>,
}

/// A profile id the user picked, when it's one of theirs.
async fn profile_id(user: &User, value: &Sometimes<Option<String>>) -> laravel::Result<Option<Value>> {
    let Sometimes::Present(value) = value else {
        return Ok(None);
    };
    let Some(id) = value.as_deref().and_then(|id| id.parse::<i64>().ok()) else {
        return Ok(Some(Value::Null));
    };
    let mine = StreamProfile::query()
        .filter(StreamProfile::id.eq(id) & StreamProfile::user_id.eq(user.id))
        .exists()
        .await?;
    Ok(Some(if mine { json!(id) } else { Value::Null }))
}

pub async fn update(user: Authenticated<User>, Valid(input): Valid<ProxyForm>) -> laravel::Result<Redirect> {
    access(&user)?;
    let settings = GeneralSettings::load().await?;
    let overrides = Overrides::load();

    // "Resolver URL" is required while advanced failover is on
    let resolver_blank = input
        .failover_resolver_url
        .present()
        .cloned()
        .flatten()
        .is_none_or(|url| url.is_empty());
    if overrides.resolver_url.is_none() && input.enable_failover_resolver.present() == Some(&true) && resolver_blank {
        laravel::validation::invalid!(failover_resolver_url => "The Resolver URL field is required.");
    }
    // Watch history can only be turned on once the proxy's webhooks reach the editor (checked
    // only when turning it on, so saving never fails on a proxy that's briefly down)
    if input.proxy_track_watch_history.present() == Some(&true) && !settings.bool("proxy_track_watch_history", false) {
        let check = client::check_webhook(streams::webhook_url(&settings).as_deref()).await;
        if !check.ok {
            let message = crate::support::lang::trans(
                "Watch history needs the proxy's webhooks to reach M3U Editor. :reason",
                &[("reason", &check.message)],
            );
            laravel::validation::invalid!(proxy_track_watch_history => message);
        }
    }

    let mut changes = Changes::default();
    changes.put(
        "m3u_proxy_public_url_auto_resolve",
        &input.m3u_proxy_public_url_auto_resolve,
    );
    changes.put("proxy_stop_oldest_on_limit", &input.proxy_stop_oldest_on_limit);
    changes.put(
        "failover_fail_conditions_enabled",
        &input.failover_fail_conditions_enabled,
    );
    changes.put("failover_fail_conditions", &input.failover_fail_conditions);
    changes.put(
        "failover_fail_conditions_timeout",
        &input.failover_fail_conditions_timeout,
    );
    changes.put("silent_close_retry_enabled", &input.silent_close_retry_enabled);
    changes.put("silent_close_retry_window", &input.silent_close_retry_window);
    changes.put("enable_silence_detection", &input.enable_silence_detection);
    changes.put("silence_threshold_db", &input.silence_threshold_db);
    changes.put("silence_duration", &input.silence_duration);
    changes.put("silence_check_interval", &input.silence_check_interval);
    changes.put("silence_failover_threshold", &input.silence_failover_threshold);
    changes.put(
        "silence_monitoring_grace_period",
        &input.silence_monitoring_grace_period,
    );
    changes.put("proxy_normalize_live_output", &input.proxy_normalize_live_output);
    changes.put("proxy_normalization_encoder", &input.proxy_normalization_encoder);
    changes.put("proxy_track_watch_history", &input.proxy_track_watch_history);
    changes.put(
        "proxy_watch_history_retention_days",
        &input.proxy_watch_history_retention_days,
    );
    changes.put(
        "max_concurrent_floating_players",
        &input.max_concurrent_floating_players,
    );
    // A value the environment sets isn't saved (`dehydrated()`)
    if overrides.url_override.is_none() {
        changes.put("url_override", &input.url_override);
    }
    if overrides.include_logos.is_none() {
        changes.put("url_override_include_logos", &input.url_override_include_logos);
    }
    if overrides.resolver_url.is_none() {
        changes.put("failover_resolver_url", &input.failover_resolver_url);
        changes.put("enable_failover_resolver", &input.enable_failover_resolver);
    }
    for (name, value) in [
        ("default_stream_profile_id", &input.default_stream_profile_id),
        ("default_vod_stream_profile_id", &input.default_vod_stream_profile_id),
    ] {
        if let Some(id) = profile_id(&user, value).await? {
            changes.set(name, id);
        }
    }
    changes.save().await?;
    Ok(Redirect::back())
}

/// The header's "Test connection": the proxy's `/info`, as a persistent toast of its details.
pub async fn test_connection(user: Authenticated<User>) -> laravel::Result<Redirect> {
    access(&user)?;
    let external = crate::config::editor().external_proxy_enabled();
    let Some(info) = client::proxy_info().await else {
        toast(
            "error",
            "Connection Failed",
            Some(
                "Could not connect to the m3u proxy instance. Please check the URL and ensure the service is running.",
            ),
        )?;
        return Ok(Redirect::back());
    };
    let text = |path: &[&str]| {
        let mut value = &info;
        for key in path {
            value = value.get(*key).unwrap_or(&Value::Null);
        }
        (!value.is_null()).then(|| php::to_string(value))
    };
    let enabled = |path: &[&str]| {
        let mut value = &info;
        for key in path {
            value = value.get(*key).unwrap_or(&Value::Null);
        }
        php::truthy(value)
    };
    let mut lines = vec![
        format!("Version: {}", text(&["version"]).unwrap_or_default()),
        String::new(),
    ];
    if external {
        lines.push("Deployment Mode: ✅ External".into());
        lines.push("Standalone external proxy service".into());
    } else {
        lines.push("Deployment Mode: ⚠️ Embedded".into());
        lines.push("Embedded proxy service".into());
    }
    lines.push(String::new());
    let hardware = enabled(&["hardware_acceleration", "enabled"]);
    lines.push(format!(
        "Hardware Acceleration: {}",
        if hardware { "✅ Enabled" } else { "❌ Disabled" }
    ));
    if hardware {
        lines.push(format!(
            "- Type: {}",
            text(&["hardware_acceleration", "type"]).unwrap_or_default()
        ));
        lines.push(format!(
            "- Device: {}",
            text(&["hardware_acceleration", "device"]).unwrap_or_default()
        ));
    }
    lines.push(String::new());
    lines.push("Transcoding: ✅ Available".into());
    lines.push(String::new());
    lines.push(format!(
        "FFmpeg Version: {}",
        text(&["ffmpeg_version"]).unwrap_or_else(|| "Unknown".into())
    ));
    lines.push(String::new());
    let installed =
        |path: &[&str]| text(path).map_or_else(|| "❌ Not installed".to_owned(), |version| format!("✅ {version}"));
    lines.push(format!("Streamlink: {}", installed(&["streamlink_version"])));
    lines.push(format!("yt-dlp: {}", installed(&["ytdlp_version"])));
    lines.push(String::new());
    let pooling = enabled(&["redis", "pooling_enabled"]);
    lines.push(format!(
        "Redis Pooling: {}",
        if pooling { "✅ Enabled" } else { "❌ Disabled" }
    ));
    if pooling {
        lines.push(format!(
            "- Max clients per stream: {}",
            text(&["redis", "max_clients_per_stream"]).unwrap_or_default()
        ));
        lines.push(format!(
            "- Sharing strategy: {}",
            text(&["redis", "sharing_strategy"]).unwrap_or_default()
        ));
    }
    persistent_toast("success", "Connection Successful", Some(lines.join("\n").trim_end()))?;
    Ok(Redirect::back())
}

/// The header's "API key": the proxy's token, shown to the admin.
pub async fn api_key(user: Authenticated<User>) -> laravel::Result<Redirect> {
    access(&user)?;
    let token = client::api_token();
    toast("info", "Your m3u proxy API key", token.as_deref())?;
    Ok(Redirect::back())
}

/// What the resolver test sends: the form's Resolver URL.
#[laravel::input]
#[validate(anyone)]
pub struct ResolverInput {
    #[serde(default)]
    failover_resolver_url: Option<String>,
}

/// The Resolver URL's "Test connection": whether the proxy can reach the editor there (the
/// environment's URL wins).
pub async fn test_resolver(user: Authenticated<User>, Valid(input): Valid<ResolverInput>) -> laravel::Result<Redirect> {
    access(&user)?;
    let url = Overrides::load()
        .resolver_url
        .or(input.failover_resolver_url)
        .filter(|url| !url.is_empty());
    let Some(url) = url else {
        toast(
            "error",
            "Connection Failed",
            Some("Failover resolver URL is not configured"),
        )?;
        return Ok(Redirect::back());
    };
    let result = client::test_resolver(url.trim_end_matches('/')).await;
    if result.success {
        let tested = result.url_tested.unwrap_or(url);
        let body = format!("Proxy can reach the editor!\n\nURL tested: {tested}");
        persistent_toast("success", "Connection Successful", Some(&body))?;
    } else {
        let body = format!(
            "The proxy cannot reach the editor\n\n{}\n\nPlease verify the Failover Resolver URL is correct and accessible from the proxy container/service.",
            result.message
        );
        persistent_toast("error", "Connection Failed", Some(&body))?;
    }
    Ok(Redirect::back())
}

/// "Clear failed playlists": every playlist marked invalid for failover is eligible again.
pub async fn clear_failed_playlists(user: Authenticated<User>) -> laravel::Result<Redirect> {
    access(&user)?;
    let count = failover::clear_invalid_playlists().await?;
    let body = if count > 0 {
        format!("Cleared {count} invalid playlist(s). They are now eligible for failover again.")
    } else {
        "No invalid playlists found.".to_owned()
    };
    toast("success", "Failed playlists cleared", Some(&body))?;
    Ok(Redirect::back())
}

/// "Test webhooks" (`TestProxyWebhooksAction`): whether the proxy's webhooks reach the editor,
/// registering the webhook first if it's missing.
pub async fn test_webhooks(user: Authenticated<User>) -> laravel::Result<Redirect> {
    access(&user)?;
    let settings = GeneralSettings::load().await?;
    let check = client::check_webhook(streams::webhook_url(&settings).as_deref()).await;
    if check.ok {
        toast("success", "Webhooks are working", Some(&check.message))?;
    } else {
        toast("error", "Webhooks aren't reaching M3U Editor", Some(&check.message))?;
    }
    Ok(Redirect::back())
}
