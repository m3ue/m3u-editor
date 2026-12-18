//! `AlertService`: a message sent to every alert channel the General Settings turn on
//! (Discord, Slack, Telegram and email), each delivered by its own queued job so a broken
//! channel never holds up the others.

use crate::jobs::{SendAlertEmail, SendChatAlert};
use crate::mail::SmtpSettings;
use crate::support::settings::GeneralSettings;

/// `AlertService::EMAIL_SUBJECT`.
pub const EMAIL_SUBJECT: &str = "m3u editor alert";

/// Where a chat alert goes.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "channel", rename_all = "snake_case")]
pub enum Chat {
    /// `SendToDiscordChannelJob`: the webhook's `content`.
    Discord { webhook_url: String },
    /// `SendToSlackChannelJob`: a `mrkdwn` text.
    Slack { webhook_url: String },
    /// `TelegramAlert`: plain text through the bot API.
    Telegram { bot_token: String, chat_id: String },
}

/// The channels a settings snapshot turns on.
struct Channels {
    chats: Vec<Chat>,
    email: Vec<String>,
}

async fn channels(settings: &GeneralSettings) -> laravel::Result<Channels> {
    let filled = |name: &str| settings.string(name).filter(|value| !value.is_empty());
    let mut chats = Vec::new();
    if settings.bool("discord_alerts_enabled", false)
        && let Some(webhook_url) = filled("discord_webhook_url")
    {
        chats.push(Chat::Discord { webhook_url });
    }
    if settings.bool("slack_alerts_enabled", false)
        && let Some(webhook_url) = filled("slack_webhook_url")
    {
        chats.push(Chat::Slack { webhook_url });
    }
    if settings.bool("telegram_alerts_enabled", false)
        && let (Some(bot_token), Some(chat_id)) = (filled("telegram_bot_token"), filled("telegram_chat_id"))
    {
        chats.push(Chat::Telegram { bot_token, chat_id });
    }

    // `emailConfigured()`: recipients, trimmed and non-empty, and SMTP filled in
    let recipients: Vec<String> = match settings.value("email_alerts_recipients") {
        Some(serde_json::Value::Array(items)) => items.iter().map(crate::support::json::to_string).collect(),
        Some(serde_json::Value::Null) | None => Vec::new(),
        Some(value) => vec![crate::support::json::to_string(value)],
    }
    .into_iter()
    .map(|address| address.trim().to_owned())
    .filter(|address| !address.is_empty())
    .collect();
    let email = if settings.bool("email_alerts_enabled", false)
        && !recipients.is_empty()
        && SmtpSettings::load().await?.is_configured()
    {
        recipients
    } else {
        Vec::new()
    };
    Ok(Channels { chats, email })
}

/// `AlertService::isEnabled()`: at least one channel is on and set up.
pub async fn is_enabled(settings: &GeneralSettings) -> laravel::Result<bool> {
    let channels = channels(settings).await?;
    Ok(!channels.chats.is_empty() || !channels.email.is_empty())
}

/// `AlertService::send()`: the message queued for each channel that's on. Failures are logged,
/// never raised, as the editor ignores them.
pub async fn send(message: &str) {
    if let Err(error) = queue(message).await {
        tracing::warn!("alert not sent: {error}");
    }
}

async fn queue(message: &str) -> laravel::Result<()> {
    let channels = channels(&GeneralSettings::load().await?).await?;
    for chat in channels.chats {
        SendChatAlert {
            chat,
            message: message.to_owned(),
        }
        .dispatch()
        .await?;
    }
    if !channels.email.is_empty() {
        SendAlertEmail {
            recipients: channels.email,
            subject: EMAIL_SUBJECT.into(),
            body: message.to_owned(),
        }
        .dispatch()
        .await?;
    }
    Ok(())
}
