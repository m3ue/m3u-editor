//! Settings > TV App (`ManageTvAppSettings`): the M3U TV web app (install, update, roll back
//! and remove), mobile push notifications, device pairing and the notification channels, with
//! the header's test notification.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::db::{self, col};
use laravel::prelude::*;
use laravel::time::Timestamp;
use laravel::validation::Sometimes;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Changes, SettingsPage, admin, hidden_pages};
use crate::http::handlers::ui::resource::list::since;
use crate::http::handlers::ui::resource::{
    Action, Choice, Field, FieldAction, Form, FormSection, FormTab, Icon, Method, Tone, toast,
};
use crate::jobs::InstallM3uTvWebApp;
use crate::models::User;
use crate::playlist::output::Kind;
use crate::support::settings::GeneralSettings;
use crate::support::{app_time, lang};
use crate::tv_notifications::{self, Audience, Recipient, TvNotification};
use crate::tv_web_app;

/// The playlists a test notification may go to, by morph alias.
const TARGET_KINDS: &[(&str, &str)] = &[
    ("playlist", "Playlist"),
    ("custom_playlist", "Custom Playlist"),
    ("merged_playlist", "Merged Playlist"),
    ("alias", "Alias"),
];

/// A notification channel the TV app offers (a `tv_notification_channels` item).
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Channel {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub label: Option<String>,
}

fn channels(settings: &GeneralSettings) -> Vec<Channel> {
    settings
        .value("tv_notification_channels")
        .and_then(|channels| serde_json::from_value(channels.clone()).ok())
        .unwrap_or_default()
}

/// A user's playlists of a kind, as `(id, name)`.
async fn targets(user_id: i64, kind: Kind) -> laravel::Result<Vec<(String, String)>> {
    let rows: Vec<(i64, Option<String>)> = match kind {
        // `PlaylistAlias::whereHas('playlist', ...)`: aliases of the user's playlists
        Kind::Alias => {
            db::table("playlist_aliases")
                .select(["playlist_aliases.id", "playlist_aliases.name"])
                .join("playlists", col("playlists.id").eq(col("playlist_aliases.playlist_id")))
                .filter(col("playlists.user_id").eq(user_id))
                .get()
                .await?
        }
        _ => {
            db::table(kind.table())
                .select(["id", "name"])
                .filter(col("user_id").eq(user_id))
                .get()
                .await?
        }
    };
    Ok(rows
        .into_iter()
        .map(|(id, name)| (id.to_string(), name.unwrap_or_default()))
        .collect())
}

fn choices(items: &[(String, String)]) -> Vec<Choice> {
    items.iter().map(|(value, label)| Choice::new(value, label)).collect()
}

#[derive(db::FromRow)]
struct Device {
    id: i64,
    notifiable_type: String,
    notifiable_id: i64,
    platform: String,
    last_seen_at: Option<Timestamp>,
}

/// The 50 most recently registered devices, labeled "Playlist (platform, 2 days ago)".
async fn device_choices(timezone: &laravel::time::tz::TimeZone) -> laravel::Result<Vec<(String, String)>> {
    let devices: Vec<Device> = db::table("push_device_tokens")
        .select(["id", "notifiable_type", "notifiable_id", "platform", "last_seen_at"])
        .order_by(col("created_at").desc())
        .limit(50)
        .get()
        .await?;
    let now = app_time::instant();
    let mut items = Vec::new();
    for device in devices {
        let name = match Kind::from_morph(&device.notifiable_type) {
            Some(kind) => db::table(kind.table())
                .select(["name"])
                .filter(col("id").eq(device.notifiable_id))
                .first::<(Option<String>,)>()
                .await?
                .and_then(|(name,)| name)
                .unwrap_or_default(),
            None => String::new(),
        };
        let seen = device
            .last_seen_at
            .map(|at| since(at, now, timezone))
            .unwrap_or_default();
        items.push((device.id.to_string(), format!("{name} ({}, {seen})", device.platform)));
    }
    Ok(items)
}

/// "1.2.0 (build 34)", or "Not installed".
fn version_label(version: Option<(&str, &str)>) -> String {
    match version {
        None => lang::get("Not installed"),
        Some((version, build)) => lang::trans(":version (build :build)", &[("version", &version), ("build", &build)]),
    }
}

pub async fn show(user: Authenticated<User>) -> laravel::Result<laravel::inertia::Page> {
    admin(&user)?;
    let settings = GeneralSettings::load().await?;
    let timezone = settings.timezone();
    let app_output = settings.bool("app_output_enabled", true);
    let relay_on = settings.bool("push_relay_enabled", true);
    let pairing_on = settings.bool("device_pairing_enabled", true);

    let mut values = BTreeMap::new();
    values.insert("push_relay_enabled".to_owned(), json!(relay_on));
    values.insert("device_pairing_enabled".to_owned(), json!(pairing_on));
    let channel_items = channels(&settings);
    values.insert("tv_notification_channels".to_owned(), json!(channel_items));

    // The web app's state
    let installed = tv_web_app::installed();
    let latest = tv_web_app::latest_release(false).await;
    let installed_label = version_label(
        installed
            .as_ref()
            .map(|installed| (installed.version.as_str(), installed.build_number.as_str())),
    );
    let latest_label = match &latest {
        None => lang::get("No release with a web build found"),
        Some(latest) if latest.compatible => {
            version_label(Some((latest.version.as_str(), latest.build_number.as_str())))
        }
        Some(latest) => lang::trans(
            ":version (needs M3U Editor :editor or newer)",
            &[("version", &latest.version), ("editor", &latest.min_editor_version)],
        ),
    };
    let mut web_actions = Vec::new();
    if tv_web_app::serving_root().is_some() {
        web_actions.push(FieldAction::link("open_web_app", "Open", "/m3u-tv/", true).icon(Icon::ExternalLink));
    }
    if tv_web_app::update_available().await {
        let description = lang::trans(
            "Download and install M3U TV :version? It runs in the background and you will be notified when it finishes.",
            &[(
                "version",
                &latest.as_ref().map(|latest| latest.version.clone()).unwrap_or_default(),
            )],
        );
        let label = if installed.is_none() { "Install" } else { "Update" };
        web_actions.push(
            FieldAction::new("install_web_app", label, "/settings/tv-app/web-app/install")
                .icon(Icon::Download)
                .confirm(label, Some(&description), "Confirm"),
        );
    }
    web_actions.push(
        FieldAction::new(
            "check_web_app_updates",
            "Check for updates",
            "/settings/tv-app/web-app/check",
        )
        .icon(Icon::RefreshCw),
    );
    if installed.as_ref().is_some_and(|installed| installed.has_previous) {
        web_actions.push(
            FieldAction::new("rollback_web_app", "Roll back", "/settings/tv-app/web-app/rollback")
                .icon(Icon::Undo2)
                .confirm(
                    "Roll back",
                    Some("Switch back to the previously installed web app version?"),
                    "Confirm",
                ),
        );
    }
    if installed.is_some() {
        web_actions.push(
            FieldAction::new("remove_web_app", "Remove", "/settings/tv-app/web-app/remove")
                .icon(Icon::Trash2)
                .confirm(
                    "Remove",
                    Some("Remove the installed web app? /m3u-tv/ stops working until it is installed again."),
                    "Confirm",
                ),
        );
    }

    // Push notifications' buttons
    let mut push_actions = vec![
        FieldAction::link("manage_devices", "Manage Devices", "/devices/registered", false)
            .icon(Icon::Smartphone)
            .visible_when_equals("push_relay_enabled", true),
    ];
    if tv_notifications::relay_enabled(&settings) {
        push_actions.push(
            FieldAction::new(
                "test_push_relay",
                "Send Push Notification",
                "/settings/tv-app/test-push",
            )
            .icon(Icon::Send)
            .sends(&["device_id"])
            .visible_when_equals("push_relay_enabled", true),
        );
    }
    let status_url = crate::config::editor()
        .push_relay_status_monitor_url
        .unwrap_or_else(|| "https://stats.uptimerobot.com/Zw57JMIDc2".into());
    push_actions.push(
        FieldAction::link("view_relay_status", "View Relay Status", status_url, true)
            .icon(Icon::ExternalLink)
            .visible_when_equals("push_relay_enabled", true),
    );
    let mut push_fields = vec![Field::toggle("push_relay_enabled", "Enable push relay").help(
        "When enabled, TV notifications are also forwarded to registered mobile devices through the public relay.",
    )];
    if tv_notifications::relay_enabled(&settings) {
        push_fields.push(
            Field::select("device_id", "Registered device", device_choices(&timezone).await?)
                .visible_when("push_relay_enabled"),
        );
    }
    push_fields.push(Field::buttons_row("push_actions", push_actions).column_span_full());

    let output_disabled =
        "Enhanced Xtream API output is disabled. Please enable that in the \"General\" settings tab to use the TV app.";
    let mut web_fields = Vec::new();
    if !app_output {
        web_fields.push(Field::callout("output_disabled", None, output_disabled, Tone::Warning).column_span_full());
    }
    web_fields.extend([
        Field::display("web_app_installed_version", "Installed version", installed_label),
        Field::display("web_app_latest_version", "Latest release", latest_label),
        Field::buttons_row("web_app_actions", web_actions).column_span_full(),
    ]);

    let mut pairing_fields = Vec::new();
    if !app_output {
        pairing_fields.push(
            Field::callout(
                "pairing_output_disabled",
                None,
                "Device pairing requires enhanced Xtream API output, since every M3U TV feature depends on it. Enable \"Enhanced output enabled\" above to use pairing.",
                Tone::Warning,
            )
            .column_span_full(),
        );
    }
    pairing_fields.push(
        Field::toggle("device_pairing_enabled", "Enable device pairing")
            .help("Lets M3U TV request pairing codes and shows the \"Device Pairing\" tab under Devices. Turning it off rejects pending requests.")
            .disabled(!app_output),
    );
    if app_output {
        pairing_fields.push(
            Field::buttons_row(
                "pairing_actions",
                vec![
                    FieldAction::link("pair_device", "Pair a Device", "/devices/pairing", false)
                        .icon(Icon::QrCode)
                        .visible_when_equals("device_pairing_enabled", true),
                ],
            )
            .column_span_full(),
        );
    }

    let form = Form {
        url: "/settings/tv-app".into(),
        method: Method::Put,
        tabs: vec![FormTab::new(
            "tv-app",
            "TV App",
            vec![
                FormSection::new(Some("Web App"), web_fields)
                    .description("Play M3U TV in your browser at /m3u-tv/. Updates separately from M3U Editor.")
                    .columns(2),
                FormSection::new(Some("Push Notifications (Mobile)"), push_fields)
                    .description("Deliver TV notifications to phone/tablet devices when the app is backgrounded or closed."),
                FormSection::new(Some("Device Pairing"), pairing_fields)
                    .description("Sign M3U TV in with a short pairing code instead of typing a password on the remote."),
                FormSection::new(
                    Some("Notification Channels"),
                    vec![
                        Field::repeater(
                            "tv_notification_channels",
                            "Default Notification Channels",
                            vec![
                                Field::text("name", "Channel slug")
                                    .required()
                                    .placeholder("dvr_recording_completed")
                                    .help("Lowercase letters, numbers, and underscores only."),
                                Field::text("label", "Display label")
                                    .placeholder("DVR Recording Completed")
                                    .help("Optional - shown in the TV app instead of the raw slug."),
                            ],
                            2,
                        )
                        .repeater_items(
                            "Add channel",
                            &["label", "name"],
                            "New channel",
                            BTreeMap::from([("name".to_owned(), json!("")), ("label".to_owned(), json!(""))]),
                        )
                        .reorderable()
                        .column_span_full(),
                    ],
                )
                .description("Channels users can subscribe to in the TV app. Unlisted channels still appear once a notification uses them."),
            ],
        )],
        values,
        submit_label: "Save changes".into(),
    };

    // The header's test notification: its target picker follows the picked playlist type
    let mut target = Field::select("notifiable_id", "Target", targets(user.id, Kind::Standard).await?).required();
    for (morph, _) in TARGET_KINDS {
        let kind = Kind::from_morph(morph).expect("a known morph");
        target = target.options_when("notifiable_type", *morph, choices(&targets(user.id, kind).await?));
    }
    let channel_options: Vec<(String, String)> = channel_items
        .iter()
        .filter(|channel| !channel.name.is_empty())
        .map(|channel| {
            let label = channel
                .label
                .clone()
                .filter(|label| !label.is_empty())
                .unwrap_or_else(|| channel.name.clone());
            (channel.name.clone(), label)
        })
        .collect();
    let levels = vec![
        Choice::new("info", "Info").icon(Icon::CircleHelp),
        Choice::new("success", "Success").icon(Icon::CircleCheck),
        Choice::new("warning", "Warning").icon(Icon::TriangleAlert),
        Choice::new("danger", "Danger").icon(Icon::CircleX),
    ];
    let tv_releases_url = crate::support::version::dev_config("tv_releases_url")
        .unwrap_or_else(|| "https://m3ue.sparkison.dev/tv".into());

    Ok(SettingsPage {
        title: "TV App".into(),
        page: "tv-app".into(),
        form,
        header_actions: vec![
            Action::post("send_tv_notification", "Send Notification", "/settings/tv-app/notify")
                .icon(Icon::Send)
                .confirm(
                    "Send Notification",
                    Some("Send a test notification to a playlist target to verify the TV app notification system is connected and working."),
                    "Submit",
                )
                .field(
                    Field::select(
                        "notifiable_type",
                        "Playlist type",
                        TARGET_KINDS
                            .iter()
                            .map(|(value, label)| ((*value).to_owned(), (*label).to_owned())),
                    )
                    .required()
                    .default("playlist"),
                )
                .field(target)
                .field(Field::buttons("status", "Level", levels).required().default("info"))
                .field(Field::text("title", "Title").required().placeholder("Notification title"))
                .field(Field::textarea("body", "Message").placeholder("Optional message body"))
                .field(
                    Field::select("channel", "Channel", channel_options)
                        .required()
                        .default("general")
                        .help("Category tag for the notification."),
                )
                .field(
                    Field::toggle("admin_only", "Admin only")
                        .help("When enabled, only admin-scope TV sessions will receive this notification."),
                ),
            Action::link("get_tv_app", "Get the app", tv_releases_url).icon(Icon::ExternalLink),
        ],
        hidden_pages: hidden_pages(),
    }
    .render())
}

/// A notification channel the form sent.
#[laravel::input]
#[validate(anyone)]
#[derive(Clone, Debug)]
pub struct ChannelItem {
    #[validate(required, regex(r"^[a-z0-9_]+$"), label = "Channel slug")]
    name: String,
    #[serde(default)]
    label: Option<String>,
}

/// The page's fields, each sent unless it's hidden.
#[laravel::input]
#[validate(anyone)]
pub struct TvAppForm {
    push_relay_enabled: Sometimes<bool>,
    device_pairing_enabled: Sometimes<bool>,
    tv_notification_channels: Sometimes<Vec<ChannelItem>>,
}

pub async fn update(user: Authenticated<User>, Valid(input): Valid<TvAppForm>) -> laravel::Result<Redirect> {
    admin(&user)?;
    let app_output = GeneralSettings::load().await?.bool("app_output_enabled", true);
    let mut changes = Changes::default();
    changes.put("push_relay_enabled", &input.push_relay_enabled);
    // A disabled toggle isn't sent by Filament, so its value stays
    if app_output {
        changes.put("device_pairing_enabled", &input.device_pairing_enabled);
    }
    if let Sometimes::Present(items) = &input.tv_notification_channels {
        let channels: Vec<Value> = items
            .iter()
            .map(|item| json!({"name": item.name, "label": item.label}))
            .collect();
        changes.set("tv_notification_channels", Value::Array(channels));
    }
    changes.save().await?;
    Ok(Redirect::back())
}

/// What the header's test notification sends.
#[laravel::input]
#[validate(anyone)]
pub struct TestNotification {
    #[validate(
        required,
        one_of("playlist", "custom_playlist", "merged_playlist", "alias"),
        label = "Playlist type"
    )]
    notifiable_type: String,
    #[validate(required, label = "Target")]
    notifiable_id: String,
    #[validate(required, one_of("info", "success", "warning", "danger"), label = "Level")]
    status: String,
    #[validate(required, label = "Title")]
    title: String,
    #[serde(default)]
    body: Option<String>,
    #[validate(required, label = "Channel")]
    channel: String,
    #[serde(default)]
    admin_only: bool,
}

/// "Send Notification": a TV notification to one of the user's playlists.
pub async fn notify(user: Authenticated<User>, Valid(input): Valid<TestNotification>) -> laravel::Result<Redirect> {
    admin(&user)?;
    let id = input.notifiable_id.parse::<i64>().unwrap_or_default();
    let kind = Kind::from_morph(&input.notifiable_type).unwrap_or(Kind::Standard);
    // Only a target the picker offered (one of the user's own)
    let offered = targets(user.id, kind)
        .await?
        .into_iter()
        .find(|(value, _)| *value == id.to_string());
    let recipient = match offered {
        Some(_) => Recipient::find(kind.morph(), id).await?,
        None => None,
    };
    let (Some(recipient), Some((_, name))) = (recipient, offered) else {
        toast(
            "error",
            "Target not found",
            Some("The selected playlist could not be found."),
        )?;
        return Ok(Redirect::back());
    };
    let timezone = GeneralSettings::load().await?.timezone();
    TvNotification {
        title: input.title,
        body: input.body.filter(|body| !body.is_empty()),
        status: input.status,
    }
    .broadcast(
        &recipient,
        &input.channel,
        if input.admin_only {
            Audience::AdminOnly
        } else {
            Audience::Everyone
        },
        None,
        &timezone,
    )
    .await?;
    let body = format!("Dispatched to \"{name}\" on channel \"{}\".", input.channel);
    toast("success", "Notification sent", Some(&body))?;
    Ok(Redirect::back())
}

/// What "Send Push Notification" sends: the picked device.
#[laravel::input]
#[validate(anyone)]
pub struct TestPush {
    #[serde(default)]
    device_id: Option<String>,
}

/// "Send Push Notification": a test push to one registered device.
pub async fn test_push(user: Authenticated<User>, Valid(input): Valid<TestPush>) -> laravel::Result<Redirect> {
    admin(&user)?;
    let device: Option<(String, String)> = match input.device_id.and_then(|id| id.parse::<i64>().ok()) {
        Some(id) => {
            db::table("push_device_tokens")
                .select(["token", "platform"])
                .filter(col("id").eq(id))
                .first()
                .await?
        }
        None => None,
    };
    let Some((token, platform)) = device else {
        toast("error", "Device not found", None)?;
        return Ok(Redirect::back());
    };
    let body = lang::get("This is a test push notification. Your push relay integration is working correctly.");
    match tv_notifications::send_push(&token, &platform, "[TEST] m3u editor", Some(&body)).await {
        Ok(()) => toast(
            "success",
            "Test Push Sent",
            Some("Check the device for the test notification."),
        )?,
        Err(error) => toast("error", "Failed to Send Push", Some(&error.to_string()))?,
    }
    Ok(Redirect::back())
}

/// "Install" or "Update": the latest web build, installed in the background.
pub async fn install_web_app(user: Authenticated<User>) -> laravel::Result<Redirect> {
    admin(&user)?;
    InstallM3uTvWebApp { user_id: user.id }.dispatch().await?;
    toast(
        "success",
        "Installing the M3U TV web app",
        Some("You will be notified when it finishes."),
    )?;
    Ok(Redirect::back())
}

/// "Check for updates": the latest release, fetched again.
pub async fn check_web_app(user: Authenticated<User>) -> laravel::Result<Redirect> {
    admin(&user)?;
    match tv_web_app::latest_release(true).await {
        Some(latest) => {
            let title = lang::trans("Latest web app release: :version", &[("version", &latest.version)]);
            toast("success", &title, None)?;
        }
        None => toast("warning", "No web app release found", None)?,
    }
    Ok(Redirect::back())
}

/// "Roll back": the previously installed build.
pub async fn rollback_web_app(user: Authenticated<User>) -> laravel::Result<Redirect> {
    admin(&user)?;
    match tv_web_app::rollback() {
        Ok(()) => toast("success", "Rolled back the M3U TV web app", None)?,
        Err(error) => toast("error", "Rollback failed", Some(&error.to_string()))?,
    }
    Ok(Redirect::back())
}

/// "Remove": every installed build.
pub async fn remove_web_app(user: Authenticated<User>) -> laravel::Result<Redirect> {
    admin(&user)?;
    tv_web_app::remove()?;
    toast("success", "Removed the M3U TV web app", None)?;
    Ok(Redirect::back())
}
