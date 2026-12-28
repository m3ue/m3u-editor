//! Settings > General (`ManageGeneralSettings`): layout and display options, the allowed
//! playlist domains, private addresses and the Xtream API panel's details.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::time::tz::TimeZone;
use laravel::validation::{Field as InputField, RuleError, Sometimes, ValidationRule};
use serde_json::{Value, json};

use super::{Changes, ENV_HINT, SettingsPage, admin, stored};
use crate::http::handlers::ui::resource::{Action, Field, Form, FormSection, FormTab, Icon, Method};
use crate::models::User;
use crate::notifications::Notification;
use crate::support::php_date_format;
use crate::support::settings::GeneralSettings;
use laravel::lang;

/// The preset date formats (`DATE_FORMAT_PRESETS`), with their labels.
const DATE_FORMAT_PRESETS: &[(&str, &str)] = &[
    ("Y-m-d H:i:s", "Default"),
    ("d/m/Y H:i", "Short"),
    ("D, d M Y H:i:s", "Long"),
    ("M j, Y g:i A", "Human Readable"),
    ("g:i A m/d/Y", "12-Hour AM/PM"),
];
const DEFAULT_DATE_FORMAT: &str = "Y-m-d H:i:s";
const CUSTOM: &str = "__custom__";

/// The page content widths (Filament's `Width` values) and their labels.
const CONTENT_WIDTHS: &[(&str, &str)] = &[
    ("screen-lg", "Large (1024px)"),
    ("screen-xl", "XL (1280px)"),
    ("screen-2xl", "2XL (1536px)"),
    ("wide", "Wide (1920px)"),
    ("full", "Full"),
];

/// The date the format previews show (`mktime(14, 30, 0, 1, 15, 2024)`).
fn preview(format: &str) -> String {
    // 2024-01-15 14:30:00 UTC
    let at = Timestamp::from_second(1_705_329_000)
        .expect("a valid instant")
        .to_zoned_datetime(TimeZone::UTC);
    php_date_format::format(&at, format)
}

fn options(items: &[(&str, &str)]) -> Vec<(String, String)> {
    items
        .iter()
        .map(|(value, label)| ((*value).to_owned(), (*label).to_owned()))
        .collect()
}

pub async fn show(user: Authenticated<User>) -> laravel::Result<laravel::inertia::Page> {
    admin(&user)?;
    let settings = GeneralSettings::load().await?;
    let editor = crate::config::editor();
    let env_wan = editor.show_wan_details();
    let env_timezone = editor.timezone_override().map(str::to_owned);
    let env_domains = editor.allowed_playlist_domains();
    let env_sources = editor.private_source_urls_allowed();

    let mut values = BTreeMap::new();
    for (name, default) in [
        ("content_width", json!(crate::http::handlers::ui::DEFAULT_CONTENT_WIDTH)),
        ("show_queue_indicator", json!(true)),
        ("output_wan_address", json!(false)),
        ("privacy_mode", json!(false)),
        ("suppress_success_notifications", json!(false)),
        ("app_timezone", Value::Null),
        ("allowed_urls", json!([])),
        ("allow_private_addresses", json!(false)),
        ("allow_private_sources", json!(false)),
        ("app_output_enabled", json!(true)),
        ("xtream_api_message", json!("")),
    ] {
        values.insert(name.to_owned(), stored(&settings, name, default));
    }
    // `mutateFormDataBeforeFill()`: a format that isn't a preset is a custom one
    let date_format = settings.string("date_format");
    match date_format.as_deref() {
        Some(format) if !DATE_FORMAT_PRESETS.iter().any(|(preset, _)| *preset == format) => {
            values.insert("date_format_preset".into(), json!(CUSTOM));
            values.insert("date_format_custom".into(), json!(format));
        }
        format => {
            values.insert(
                "date_format_preset".into(),
                json!(format.unwrap_or(DEFAULT_DATE_FORMAT)),
            );
        }
    }
    let details = settings.value("xtream_api_details");
    for (field, key) in [("xtream_http_port", "http_port"), ("xtream_https_port", "https_port")] {
        let port = details
            .and_then(|details| details.get(key))
            .cloned()
            .unwrap_or(Value::Null);
        values.insert(field.to_owned(), port);
    }
    // The environment's values win, and show as they are
    if let Some(wan) = env_wan {
        values.insert("output_wan_address".into(), json!(wan));
    }
    if let Some(zone) = &env_timezone {
        values.insert("app_timezone".into(), json!(zone));
    }
    if let Some(sources) = env_sources {
        values.insert("allow_private_sources".into(), json!(sources));
    }
    if let Some(domains) = &env_domains {
        values.insert("allowed_urls".into(), json!(domains));
    }

    let mut date_formats: Vec<(String, String)> = DATE_FORMAT_PRESETS
        .iter()
        .map(|(format, label)| ((*format).to_owned(), format!("{label} - {}", preview(format))))
        .collect();
    date_formats.push((CUSTOM.to_owned(), "Custom...".to_owned()));

    let locked = |field: Field, by_env: bool| {
        if by_env {
            field.disabled(true).hint(ENV_HINT)
        } else {
            field
        }
    };

    let form = Form {
        url: "/settings/general".into(),
        method: Method::Put,
        tabs: vec![FormTab::new(
            "general",
            "General",
            vec![
                FormSection::new(
                    Some("Layout"),
                    vec![
                        Field::select("content_width", "Max width of the page content", options(CONTENT_WIDTHS))
                            .help("How wide every page's content may grow on large screens"),
                    ],
                )
                .columns(2),
                FormSection::new(
                    Some("Top bar"),
                    vec![
                        Field::toggle("show_queue_indicator", "Show queue indicator")
                            .help("Show the live queue status indicator in the top navigation bar"),
                        locked(
                            Field::toggle("output_wan_address", "Output WAN address in menu")
                                .help("Show the WAN address of this server in the top navigation bar."),
                            env_wan.is_some(),
                        ),
                    ],
                )
                .columns(2),
                FormSection::new(
                    Some("Privacy & notifications"),
                    vec![
                        Field::toggle("privacy_mode", "Privacy mode")
                            .help("Blur URLs and credentials across the app. Hover over a value to reveal it."),
                        Field::toggle("suppress_success_notifications", "Suppress success notifications").help(
                            "Hide success and informational notifications from background tasks (errors and warnings are always shown).",
                        ),
                    ],
                )
                .columns(2),
                FormSection::new(
                    Some("Date & time"),
                    vec![
                        locked(
                            Field::text("app_timezone", "Application Timezone")
                                .placeholder("UTC")
                                .help("Leave empty to use the server default (UTC). Applies to all dates and times in the app.")
                                .link("Accepted Values", "https://www.php.net/manual/en/timezones.php"),
                            env_timezone.is_some(),
                        ),
                        Field::select("date_format_preset", "Date Format", date_formats)
                            .default(DEFAULT_DATE_FORMAT)
                            .help("Format applied to dates throughout the application (e.g. next sync, last synced)."),
                        Field::text("date_format_custom", "Custom Date Format String")
                            .placeholder("e.g. d/m/Y H:i:s")
                            .help("Enter a PHP date format string. See the link above for accepted characters.")
                            .link("PHP Date Formats", "https://www.php.net/manual/en/datetime.format.php")
                            .visible_when_equals("date_format_preset", CUSTOM),
                    ],
                )
                .columns(2),
                FormSection::new(
                    Some("Allowed Playlist Domains"),
                    vec![
                        locked(
                            Field::tags("allowed_urls", "Allowed domains", &[])
                                .placeholder(if env_domains.is_some() { "" } else { "*.example.com*" })
                                .help("When set, playlist URLs must match one of these domains. Wildcards are supported, e.g. *.example.com*.")
                                .column_span_full(),
                            env_domains.is_some(),
                        ),
                    ],
                )
                .description("Restrict playlist URLs to specific domains. Leave empty to allow all domains."),
                FormSection::new(
                    Some("Private addresses"),
                    vec![
                        Field::toggle("allow_private_addresses", "Allow private servers and channels for all users")
                            .help("Applies to Emby, Jellyfin, Plex, WebDAV, AIOStreams, Radarr, Sonarr and channel URLs.")
                            .column_span_full(),
                        locked(
                            Field::toggle("allow_private_sources", "Allow private playlist and EPG sources for all users")
                                .help("Applies to M3U playlists, Xtream accounts and EPGs, such as Threadfin or a tuner. Every user's channels can then use private addresses too.")
                                .column_span_full(),
                            env_sources.is_some(),
                        ),
                    ],
                )
                .description("Lets users who aren't admins use addresses on your local network. This also lets them reach other services there, so turn these on only if you trust every user. Admins can always use private addresses."),
                FormSection::new(
                    Some("Xtream API Panel Settings"),
                    vec![
                        Field::toggle("app_output_enabled", "Enhanced output enabled")
                            .help("When enabled, the application will output additional Xtream API fields for the M3U TV app.")
                            .link("TV App settings", "/settings/tv-app")
                            .column_span_full(),
                        Field::number("xtream_http_port", "HTTP Port", None, None)
                            .placeholder(editor.app_port.as_deref().unwrap_or("36400"))
                            .help("Returned as \"server_info.http_port\" in \"player_api.php\" responses. Leave empty to use APP_PORT (default)."),
                        Field::number("xtream_https_port", "HTTPS Port", None, None)
                            .placeholder("443")
                            .help("Returned as \"server_info.https_port\" in \"player_api.php\" responses. Leave empty to use 443 (default)."),
                        Field::textarea("xtream_api_message", "Xtream API panel message")
                            .help("Returned as \"user_info.message\" in \"player_api.php\" responses.")
                            .column_span_full(),
                    ],
                )
                .columns(2),
            ],
        )],
        values,
        submit_label: "Save changes".into(),
    }
    .rules_from::<GeneralForm>();

    Ok(SettingsPage {
        title: "General".into(),
        page: "general".into(),
        form,
        hidden_pages: super::hidden_pages(),
        header_actions: vec![
            Action::post("test_websocket", "Test WebSocket", "/settings/general/test-websocket")
                .icon(Icon::Signal)
                .confirm("Test WebSocket", None, "Submit")
                .field(
                    Field::text("message", "Message")
                        .default("Testing WebSocket connection")
                        .help("Sent through the WebSocket server as a pop-up notification. If nothing appears, check your WebSocket configuration."),
                )
                .rules_from::<TestWebSocket>(),
        ],
    }
    .render())
}

/// `ValidDateFormat`: a PHP date format of at most 100 characters, with at least one of its
/// format characters. An empty one is left to the save, which falls back to the default.
pub struct ValidDateFormat;

impl ValidationRule for ValidDateFormat {
    async fn validate(&self, field: &InputField<'_>) -> Result<(), RuleError> {
        let Some(format) = field
            .value
            .and_then(|value| value.as_str())
            .filter(|format| !format.is_empty())
        else {
            return Ok(());
        };
        if format.len() > 100 {
            return Err(field.reject("The :attribute must not exceed 100 characters."));
        }
        if !format
            .chars()
            .any(|char| "YymdjnJDlNwzWFMtLoGgHhisaABZUcru".contains(char))
        {
            return Err(field.reject(
                "The :attribute must contain at least one valid PHP date format character (e.g. Y, m, d, H, i, s).",
            ));
        }
        Ok(())
    }
}

/// The page's fields, each sent unless it's hidden.
#[laravel::input]
#[validate(anyone)]
pub struct GeneralForm {
    #[validate(
        one_of(["screen-md", "screen-lg", "screen-xl", "screen-2xl", "full"]),
        label = "Max width of the page content"
    )]
    content_width: Sometimes<Option<String>>,
    show_queue_indicator: Sometimes<bool>,
    output_wan_address: Sometimes<bool>,
    privacy_mode: Sometimes<bool>,
    suppress_success_notifications: Sometimes<bool>,
    app_timezone: Sometimes<Option<String>>,
    #[validate(required, label = "Date Format")]
    date_format_preset: Sometimes<Option<String>>,
    #[validate(ValidDateFormat, label = "Custom Date Format String")]
    date_format_custom: Sometimes<Option<String>>,
    allowed_urls: Sometimes<Vec<String>>,
    allow_private_addresses: Sometimes<bool>,
    allow_private_sources: Sometimes<bool>,
    app_output_enabled: Sometimes<bool>,
    xtream_http_port: Sometimes<Option<i64>>,
    xtream_https_port: Sometimes<Option<i64>>,
    xtream_api_message: Sometimes<Option<String>>,
}

pub async fn update(user: Authenticated<User>, Valid(input): Valid<GeneralForm>) -> laravel::Result<Redirect> {
    admin(&user)?;
    let editor = crate::config::editor();
    let mut changes = Changes::default();
    changes.put("content_width", &input.content_width);
    changes.put("show_queue_indicator", &input.show_queue_indicator);
    changes.put("privacy_mode", &input.privacy_mode);
    changes.put("suppress_success_notifications", &input.suppress_success_notifications);
    changes.put("allow_private_addresses", &input.allow_private_addresses);
    changes.put("app_output_enabled", &input.app_output_enabled);
    changes.put("xtream_api_message", &input.xtream_api_message);
    // A value the environment sets isn't saved (`dehydrated()`)
    if editor.show_wan_details().is_none() {
        changes.put("output_wan_address", &input.output_wan_address);
    }
    if editor.timezone_override().is_none() {
        changes.put("app_timezone", &input.app_timezone);
    }
    if editor.allowed_playlist_domains().is_none() {
        changes.put("allowed_urls", &input.allowed_urls);
    }
    if editor.private_source_urls_allowed().is_none() {
        changes.put("allow_private_sources", &input.allow_private_sources);
    }
    // `mutateFormDataBeforeSave()`: the preset, or the custom format (else the default)
    if let Sometimes::Present(preset) = &input.date_format_preset {
        let format = match preset.as_deref() {
            Some(CUSTOM) => input
                .date_format_custom
                .present()
                .cloned()
                .flatten()
                .filter(|format| !format.is_empty())
                .unwrap_or_else(|| DEFAULT_DATE_FORMAT.to_owned()),
            Some(preset) if DATE_FORMAT_PRESETS.iter().any(|(format, _)| *format == preset) => preset.to_owned(),
            _ => DEFAULT_DATE_FORMAT.to_owned(),
        };
        changes.set("date_format", json!(format));
    }
    if !input.xtream_http_port.is_missing() || !input.xtream_https_port.is_missing() {
        let port = |value: &Sometimes<Option<i64>>| json!(value.present().copied().flatten());
        changes.set(
            "xtream_api_details",
            json!({
                "http_port": port(&input.xtream_http_port),
                "https_port": port(&input.xtream_https_port),
            }),
        );
    }
    changes.save().await?;
    Ok(Redirect::back())
}

/// The message the "Test WebSocket" action sends.
#[laravel::input]
#[validate(anyone)]
pub struct TestWebSocket {
    #[validate(required, label = "Message")]
    message: String,
}

/// "Test WebSocket": a persistent notification broadcast to the admin, through Reverb.
pub async fn test_websocket(
    user: Authenticated<User>,
    Valid(input): Valid<TestWebSocket>,
) -> laravel::Result<Redirect> {
    admin(&user)?;
    Notification::success()
        .title(lang::get!("WebSocket Connection Test"))
        .body(input.message)
        .persistent()
        .broadcast(user.id)
        .await;
    Ok(Redirect::back())
}
