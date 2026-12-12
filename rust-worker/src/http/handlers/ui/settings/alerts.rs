//! Settings > Alerts (`ManageAlertSettings`): where error alerts go (Discord, Slack, Telegram and
//! email), with a test alert each, and the extra notifications to opt in to.

use std::collections::BTreeMap;

use laravel::auth::Authenticated;
use laravel::prelude::*;
use laravel::validation::Sometimes;
use serde_json::{Value, json};

use super::{Changes, SettingsPage, admin, hidden_pages, stored};
use crate::http::handlers::ui::resource::{Field, FieldAction, Form, FormSection, FormTab, Icon, Method, Tone, toast};
use crate::jobs::{send_chat, send_email};
use crate::models::User;
use crate::support::alerts::{Chat, EMAIL_SUBJECT};
use crate::support::settings::GeneralSettings;

/// The Slack app manifest the setup guide has users paste.
const SLACK_MANIFEST: &str = r##"{
    "display_information": {
        "name": "m3u editor",
        "description": "Alerts and notifications from m3u editor",
        "background_color": "#000000"
    },
    "features": {
        "bot_user": {
            "display_name": "m3u editor",
            "always_online": false
        }
    },
    "oauth_config": {
        "scopes": {
            "bot": [
                "incoming-webhook"
            ]
        }
    },
    "settings": {
        "org_deploy_enabled": false,
        "socket_mode_enabled": false,
        "is_hosted": false,
        "token_rotation_enabled": false
    }
}"##;

const SLACK_GUIDE: &str = "Create a Slack App using the manifest below, then paste the generated webhook URL into the field below.

1. Go to api.slack.com/apps and click Create New App
2. Choose From an app manifest
3. Select your workspace and click Next
4. Switch to the JSON tab, paste the manifest below, then click Next, then Create
5. In the app settings, go to Incoming Webhooks and toggle it On
6. Click Add New Webhook to Workspace, select a channel, then click Allow
7. Copy the Webhook URL from the list and paste it into the field below
8. Optional: To add the m3u editor icon go to Basic Information > Display Information and upload the icon from https://raw.githubusercontent.com/m3ue/m3u-editor/refs/heads/master/public/logo.png

App Manifest (JSON):";

const TELEGRAM_GUIDE: &str = "Create a Telegram bot and find the chat ID to send alerts to.

1. Open Telegram and start a chat with @BotFather (https://t.me/BotFather)
2. Send /newbot and follow the prompts to name your bot
3. Copy the bot token BotFather gives you and paste it below
4. Start a chat with your new bot and send it any message (for group alerts, add the bot to the group and post a message there)
5. Open https://api.telegram.org/bot<YOUR_BOT_TOKEN>/getUpdates in your browser
6. Find \"chat\":{\"id\":...} in the response and paste that ID below (group IDs are negative numbers)";

/// A "Send test alert" button, posting the fields it names.
fn test_button(channel: &str, sends: &[&str]) -> Field {
    Field::buttons_row(
        &format!("{channel}_actions"),
        vec![
            FieldAction::new(
                &format!("test_{channel}_alert"),
                "Send test alert",
                format!("/settings/alerts/test-{channel}"),
            )
            .icon(Icon::Send)
            .sends(sends),
        ],
    )
    .column_span_full()
    .visible_when(&format!("{channel}_alerts_enabled"))
}

pub async fn show(user: Authenticated<User>) -> laravel::Result<laravel::inertia::Page> {
    admin(&user)?;
    let settings = GeneralSettings::load().await?;

    let mut values = BTreeMap::new();
    for (name, default) in [
        ("discord_alerts_enabled", json!(false)),
        ("discord_webhook_url", Value::Null),
        ("slack_alerts_enabled", json!(false)),
        ("slack_webhook_url", Value::Null),
        ("telegram_alerts_enabled", json!(false)),
        ("telegram_bot_token", Value::Null),
        ("telegram_chat_id", Value::Null),
        ("email_alerts_enabled", json!(false)),
        ("email_alerts_recipients", json!([])),
        ("alerts_on_job_failed", json!(false)),
        ("alerts_on_import_failed", json!(false)),
        ("alerts_on_sync_invalidated", json!(false)),
        ("alerts_on_subscription_expiring", json!(false)),
        ("subscription_expiry_warning_days", json!(7)),
    ] {
        values.insert(name.to_owned(), stored(&settings, name, default));
    }
    if values.get("email_alerts_recipients").is_some_and(Value::is_null) {
        values.insert("email_alerts_recipients".into(), json!([]));
    }

    // `$hasAlertChannel`: the job and sync toggles show while any channel is on
    let no_channel = [
        ("discord_alerts_enabled", json!(false)),
        ("slack_alerts_enabled", json!(false)),
        ("telegram_alerts_enabled", json!(false)),
        ("email_alerts_enabled", json!(false)),
    ];

    let tabs = vec![
        FormTab::new(
            "discord",
            "Discord",
            vec![
                FormSection::new(
                    Some("Discord"),
                    vec![
                        Field::toggle("discord_alerts_enabled", "Enable Discord alerts")
                            .help("When enabled, error-level log entries will be forwarded to your Discord channel."),
                        Field::text("discord_webhook_url", "Discord Webhook URL")
                            .placeholder("https://discord.com/api/webhooks/...")
                            .help("Create an Incoming Webhook in your Discord server settings and paste the URL here.")
                            .visible_when("discord_alerts_enabled"),
                        test_button("discord", &["discord_webhook_url"]),
                    ],
                )
                .description("Send alerts to a Discord channel via an incoming webhook."),
            ],
        )
        .icon(Icon::MessageSquare),
        FormTab::new(
            "slack",
            "Slack",
            vec![
                FormSection::new(
                    Some("Slack"),
                    vec![
                        Field::toggle("slack_alerts_enabled", "Enable Slack alerts")
                            .help("When enabled, error-level log entries will be forwarded to your Slack channel."),
                        Field::callout("slack_guide", Some("Setup Guide"), SLACK_GUIDE, Tone::Info)
                            .callout_code(SLACK_MANIFEST)
                            .visible_when("slack_alerts_enabled"),
                        Field::text("slack_webhook_url", "Slack Webhook URL")
                            .placeholder("https://hooks.slack.com/services/...")
                            .link("Open Slack Apps", "https://api.slack.com/apps")
                            .help("Follow the setup guide above to create a Slack App and generate a webhook URL.")
                            .visible_when("slack_alerts_enabled"),
                        test_button("slack", &["slack_webhook_url"]),
                    ],
                )
                .description("Send alerts to a Slack channel via an incoming webhook."),
            ],
        )
        .icon(Icon::Hash),
        FormTab::new(
            "telegram",
            "Telegram",
            vec![
                FormSection::new(
                    Some("Telegram"),
                    vec![
                        Field::toggle("telegram_alerts_enabled", "Enable Telegram alerts")
                            .help("When enabled, error-level log entries will be forwarded to your Telegram chat."),
                        Field::callout("telegram_guide", Some("Setup Guide"), TELEGRAM_GUIDE, Tone::Info)
                            .visible_when("telegram_alerts_enabled"),
                        Field::password("telegram_bot_token", "Telegram Bot Token")
                            .placeholder("123456789:ABC-DEF1234ghIkl-zyx57W2v1u123ew11")
                            .help("The bot token you received from BotFather.")
                            .visible_when("telegram_alerts_enabled"),
                        Field::text("telegram_chat_id", "Telegram Chat ID")
                            .placeholder("e.g. 123456789 or -100123456789")
                            .help("The ID of the chat, group or channel to send alerts to.")
                            .visible_when("telegram_alerts_enabled"),
                        test_button("telegram", &["telegram_bot_token", "telegram_chat_id"]),
                    ],
                )
                .description("Send alerts to a Telegram chat via a bot."),
            ],
        )
        .icon(Icon::Send),
        FormTab::new(
            "email",
            "Email",
            vec![
                FormSection::new(
                    Some("Email"),
                    vec![
                        Field::toggle("email_alerts_enabled", "Enable email alerts")
                            .help("When enabled, error-level log entries will be emailed to the recipients below."),
                        Field::callout(
                            "smtp_callout",
                            Some("Uses the shared SMTP settings"),
                            "Email is sent through the SMTP server configured under Settings > SMTP.",
                            Tone::Info,
                        )
                        .visible_when("email_alerts_enabled"),
                        Field::buttons_row(
                            "smtp_link",
                            vec![
                                FieldAction::link("open_smtp_settings", "SMTP settings", "/settings/smtp", false)
                                    .icon(Icon::ExternalLink),
                            ],
                        )
                        .visible_when("email_alerts_enabled"),
                        Field::tags("email_alerts_recipients", "Recipients", &[])
                            .placeholder("Add an email address")
                            .help("Email addresses that receive alerts. Press Enter after each address.")
                            .visible_when("email_alerts_enabled"),
                        test_button("email", &["email_alerts_recipients"]),
                    ],
                )
                .description("Send alerts by email using the shared SMTP settings."),
            ],
        )
        .icon(Icon::Mail),
        FormTab::new(
            "additional",
            "Additional Notifications",
            vec![
                FormSection::new(
                    Some("Additional Notifications"),
                    vec![
                        Field::toggle("alerts_on_job_failed", "Notify on queued job failures")
                            .help("Sends an alert whenever a queued job (import, sync, probe, etc.) fails permanently after all retry attempts.")
                            .hidden_when_all(&no_channel),
                        Field::toggle("alerts_on_import_failed", "Notify on playlist import failures")
                            .help("Sends an alert when a playlist sync fails entirely, e.g. all provider URLs were unreachable.")
                            .hidden_when_all(&no_channel),
                        Field::toggle("alerts_on_sync_invalidated", "Notify on invalidated playlist syncs")
                            .help("Sends an alert when a playlist sync is canceled because it would have removed more channels, groups or series than the invalidation threshold allows.")
                            .hidden_when_all(&no_channel),
                        Field::toggle("alerts_on_subscription_expiring", "Notify on expiring subscriptions")
                            .help("Creates an in-app notification and forwards it to enabled alert channels when an Xtream subscription is close to expiring."),
                        Field::number(
                            "subscription_expiry_warning_days",
                            "Subscription expiry warning",
                            Some(1),
                            Some(365),
                        )
                        .required()
                        .suffix("days before expiry")
                        .help("Choose how many days before the provider expiry date the warning should be sent.")
                        .visible_when("alerts_on_subscription_expiring"),
                    ],
                )
                .description("Opt in to targeted notifications beyond the default error log forwarding."),
            ],
        )
        .icon(Icon::BellRing),
    ];

    let form = Form {
        url: "/settings/alerts".into(),
        method: Method::Put,
        tabs,
        values,
        submit_label: "Save changes".into(),
    };

    Ok(SettingsPage {
        title: "Alerts".into(),
        page: "alerts".into(),
        form,
        header_actions: Vec::new(),
        hidden_pages: hidden_pages(),
    }
    .render())
}

/// The page's fields, each sent unless it's hidden.
#[laravel::input]
#[validate(anyone)]
pub struct AlertsForm {
    discord_alerts_enabled: Sometimes<bool>,
    #[validate(url, label = "Discord Webhook URL")]
    discord_webhook_url: Sometimes<Option<String>>,
    slack_alerts_enabled: Sometimes<bool>,
    #[validate(url, label = "Slack Webhook URL")]
    slack_webhook_url: Sometimes<Option<String>>,
    telegram_alerts_enabled: Sometimes<bool>,
    telegram_bot_token: Sometimes<Option<String>>,
    telegram_chat_id: Sometimes<Option<String>>,
    email_alerts_enabled: Sometimes<bool>,
    #[validate(required_if(email_alerts_enabled, true), each(email), label = "Recipients")]
    email_alerts_recipients: Sometimes<Vec<String>>,
    alerts_on_job_failed: Sometimes<bool>,
    alerts_on_import_failed: Sometimes<bool>,
    alerts_on_sync_invalidated: Sometimes<bool>,
    alerts_on_subscription_expiring: Sometimes<bool>,
    #[validate(required, min_value(1), max_value(365), label = "Subscription expiry warning")]
    subscription_expiry_warning_days: Sometimes<i64>,
}

pub async fn update(user: Authenticated<User>, Valid(input): Valid<AlertsForm>) -> laravel::Result<Redirect> {
    admin(&user)?;
    let mut changes = Changes::default();
    changes.put("discord_alerts_enabled", &input.discord_alerts_enabled);
    changes.put("discord_webhook_url", &input.discord_webhook_url);
    changes.put("slack_alerts_enabled", &input.slack_alerts_enabled);
    changes.put("slack_webhook_url", &input.slack_webhook_url);
    changes.put("telegram_alerts_enabled", &input.telegram_alerts_enabled);
    changes.put("telegram_bot_token", &input.telegram_bot_token);
    changes.put("telegram_chat_id", &input.telegram_chat_id);
    changes.put("email_alerts_enabled", &input.email_alerts_enabled);
    changes.put("email_alerts_recipients", &input.email_alerts_recipients);
    changes.put("alerts_on_job_failed", &input.alerts_on_job_failed);
    changes.put("alerts_on_import_failed", &input.alerts_on_import_failed);
    changes.put("alerts_on_sync_invalidated", &input.alerts_on_sync_invalidated);
    changes.put(
        "alerts_on_subscription_expiring",
        &input.alerts_on_subscription_expiring,
    );
    changes.put(
        "subscription_expiry_warning_days",
        &input.subscription_expiry_warning_days,
    );
    changes.save().await?;
    Ok(Redirect::back())
}

/// What a test alert sends: the fields its button names.
#[laravel::input]
#[validate(anyone)]
pub struct TestAlertInput {
    discord_webhook_url: Option<String>,
    slack_webhook_url: Option<String>,
    telegram_bot_token: Option<String>,
    telegram_chat_id: Option<String>,
    email_alerts_recipients: Option<Vec<String>>,
}

/// The test message, with the channel's name.
fn test_message(channel: &str) -> String {
    format!("[TEST] This is a test alert from m3u-editor. Your {channel} integration is working correctly.")
}

fn filled(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.trim().is_empty())
}

/// A test alert's outcome: sent (and where to look), or its failure.
fn sent(result: laravel::Result<()>, check: &str, failure: Option<&str>) -> laravel::Result<Redirect> {
    match result {
        Ok(()) => toast("success", "Test Alert Sent", Some(check))?,
        Err(error) => {
            let body = failure.map_or_else(|| error.to_string(), str::to_owned);
            toast("error", "Failed to Send Alert", Some(&body))?;
        }
    }
    Ok(Redirect::back())
}

pub async fn test_discord(user: Authenticated<User>, Valid(input): Valid<TestAlertInput>) -> laravel::Result<Redirect> {
    admin(&user)?;
    let Some(webhook_url) = filled(input.discord_webhook_url) else {
        toast(
            "warning",
            "No Webhook URL",
            Some("Please enter a Discord webhook URL first."),
        )?;
        return Ok(Redirect::back());
    };
    let result = send_chat(&Chat::Discord { webhook_url }, &test_message("Discord")).await;
    sent(result, "Check your Discord channel for the test message.", None)
}

pub async fn test_slack(user: Authenticated<User>, Valid(input): Valid<TestAlertInput>) -> laravel::Result<Redirect> {
    admin(&user)?;
    let Some(webhook_url) = filled(input.slack_webhook_url) else {
        toast(
            "warning",
            "No Webhook URL",
            Some("Please enter a Slack webhook URL first."),
        )?;
        return Ok(Redirect::back());
    };
    let result = send_chat(&Chat::Slack { webhook_url }, &test_message("Slack")).await;
    sent(result, "Check your Slack channel for the test message.", None)
}

pub async fn test_telegram(
    user: Authenticated<User>,
    Valid(input): Valid<TestAlertInput>,
) -> laravel::Result<Redirect> {
    admin(&user)?;
    let (Some(bot_token), Some(chat_id)) = (filled(input.telegram_bot_token), filled(input.telegram_chat_id)) else {
        toast(
            "warning",
            "Missing Bot Token or Chat ID",
            Some("Please enter a Telegram bot token and chat ID first."),
        )?;
        return Ok(Redirect::back());
    };
    let result = send_chat(&Chat::Telegram { bot_token, chat_id }, &test_message("Telegram")).await;
    sent(
        result,
        "Check your Telegram chat for the test message.",
        Some("Could not send the test alert. Check your bot token and chat ID and try again."),
    )
}

pub async fn test_email(user: Authenticated<User>, Valid(input): Valid<TestAlertInput>) -> laravel::Result<Redirect> {
    admin(&user)?;
    let recipients: Vec<String> = input
        .email_alerts_recipients
        .unwrap_or_default()
        .into_iter()
        .filter(|recipient| !recipient.is_empty())
        .collect();
    if recipients.is_empty() {
        toast(
            "warning",
            "No Recipients",
            Some("Please add at least one email recipient first."),
        )?;
        return Ok(Redirect::back());
    }
    if !crate::mail::SmtpSettings::load().await?.is_configured() {
        toast(
            "warning",
            "SMTP Not Configured",
            Some("Configure the SMTP settings under Settings > SMTP first."),
        )?;
        return Ok(Redirect::back());
    }
    // Sent inline through the path queued alerts use, so errors surface here
    let result = send_email(recipients, EMAIL_SUBJECT.to_owned(), test_message("email alert")).await;
    sent(
        result,
        "Check your inbox for the test message.",
        Some("Could not send the test alert. Check your SMTP settings and recipients and try again."),
    )
}
