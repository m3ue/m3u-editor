use laravel::http::client;
use laravel::queue::{Queueable, job};
use laravel::time::ToSpan;
use serde_json::json;

use crate::mail::AlertMail;
use crate::support::alerts::Chat;

/// One alert for a chat channel: `SendToDiscordChannelJob`, `SendToSlackChannelJob` or the
/// `TelegramAlert` notification.
#[derive(Queueable)]
pub struct SendChatAlert {
    pub chat: Chat,
    pub message: String,
}

#[job(name = "alerts.chat", tries = 3)]
impl SendChatAlert {
    async fn handle(self) -> laravel::Result<()> {
        send_chat(&self.chat, &self.message).await
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        tracing::error!("Alert job failed: {error}");
        Ok(())
    }
}

/// Sends one chat alert; Settings > Alerts' test buttons send theirs this way too.
pub async fn send_chat(chat: &Chat, message: &str) -> laravel::Result<()> {
    match chat {
        Chat::Discord { webhook_url } => {
            // `DiscordAlert::parseNewline()` turns a literal `\n` into a line break
            let content = message.replace("\\n", "\n");
            let response = client::post(webhook_url)
                .timeout(30.seconds())
                .json(json!({"content": content, "tts": false}))
                .await?;
            delivered(&response)
        }
        Chat::Slack { webhook_url } => {
            let response = client::post(webhook_url)
                .timeout(30.seconds())
                .json(json!({"type": "mrkdwn", "text": message}))
                .await?;
            delivered(&response)
        }
        Chat::Telegram { bot_token, chat_id } => {
            // Plain text (no parse mode), so forwarded log content can't break Telegram's
            // Markdown entity parsing
            let response = client::post(format!("https://api.telegram.org/bot{bot_token}/sendMessage"))
                .timeout(30.seconds())
                .form([("text", message), ("chat_id", chat_id.as_str())])
                .await?;
            delivered(&response)
        }
    }
}

/// An alert counts as sent only when the service accepted it (PHP never checked, so a test
/// reported success on any answer, #1912).
fn delivered(response: &client::Response) -> laravel::Result<()> {
    if response.successful() {
        return Ok(());
    }
    Err(laravel::Error::msg(format!(
        "The alert was not accepted (HTTP {})",
        response.status()
    )))
}

/// `SendAlertEmail::handle()`: the alert mailed to `recipients`, while SMTP is set up.
pub async fn send_email(recipients: Vec<String>, subject: String, body: String) -> laravel::Result<()> {
    if recipients.is_empty() || !crate::mail::SmtpSettings::load().await?.is_configured() {
        return Ok(());
    }
    laravel::mail::to(recipients).send(AlertMail { subject, body }).await?;
    Ok(())
}

/// `SendAlertEmail`: the alert mailed through Settings > SMTP.
#[derive(Queueable)]
pub struct SendAlertEmail {
    pub recipients: Vec<String>,
    pub subject: String,
    pub body: String,
}

#[job(name = "alerts.email", tries = 3)]
impl SendAlertEmail {
    async fn handle(self) -> laravel::Result<()> {
        send_email(self.recipients, self.subject, self.body).await
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        tracing::error!("Email alert job failed: {error}");
        Ok(())
    }
}
