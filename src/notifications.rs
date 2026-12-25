//! Filament's notifications (`Filament\Notifications\Notification`), sent as the editor's
//! panel reads them: a `notifications` row for the bell (`->sendToDatabase($user)`) and a
//! broadcast on the user's private channel for the toast (`->broadcast($user)`).
//!
//! PHP queues the broadcast (`BroadcastNotification` is `ShouldQueue`); the worker is already
//! off the request, so it publishes immediately.

use laravel::broadcast;
use laravel::db::{self, Values};
use laravel::str;
use serde_json::{Value, json};

use crate::support::app_time;
use crate::support::settings::GeneralSettings;

/// `$notification->status(...)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Success,
    Danger,
    Warning,
    Info,
}

impl Status {
    fn name(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Danger => "danger",
            Self::Warning => "warning",
            Self::Info => "info",
        }
    }

    /// `HasIcon::getIcon()`'s default for the status.
    fn icon(self) -> &'static str {
        match self {
            Self::Success => "heroicon-o-check-circle",
            Self::Danger => "heroicon-o-x-circle",
            Self::Warning => "heroicon-o-exclamation-circle",
            Self::Info => "heroicon-o-information-circle",
        }
    }
}

/// A notification under construction, as `Notification::make()` builds it.
#[derive(Clone, Debug, Default)]
pub struct Notification {
    status: Option<Status>,
    title: Option<String>,
    body: Option<String>,
    icon: Option<String>,
    color: Option<String>,
    persistent: bool,
    /// A page it opens: the button's label, and the path.
    link: Option<(String, String)>,
}

impl Notification {
    pub fn make() -> Self {
        Self::default()
    }

    pub fn success() -> Self {
        Self::make().status(Status::Success)
    }

    pub fn danger() -> Self {
        Self::make().status(Status::Danger)
    }

    pub fn warning() -> Self {
        Self::make().status(Status::Warning)
    }

    pub fn info() -> Self {
        Self::make().status(Status::Info)
    }

    pub fn status(mut self, status: Status) -> Self {
        self.status = Some(status);
        self
    }

    pub fn title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    pub fn body(mut self, body: impl Into<String>) -> Self {
        self.body = Some(body.into());
        self
    }

    pub fn icon(mut self, icon: impl Into<String>) -> Self {
        self.icon = Some(icon.into());
        self
    }

    pub fn color(mut self, color: impl Into<String>) -> Self {
        self.color = Some(color.into());
        self
    }

    /// A button to one of the app's pages (`path`), in the toast and the bell's list.
    pub fn link(mut self, label: impl Into<String>, path: impl Into<String>) -> Self {
        self.link = Some((label.into(), path.into()));
        self
    }

    /// `->persistent()`: the toast stays until it's closed.
    pub fn persistent(mut self) -> Self {
        self.persistent = true;
        self
    }

    /// `toArray()` without its `id`, with the given `duration`.
    fn message(&self, duration: Value) -> Value {
        let status = self.status.map(Status::name);
        let actions: Vec<Value> = self
            .link
            .iter()
            .map(|(label, url)| json!({"name": "open", "label": label, "url": url}))
            .collect();
        json!({
            "actions": actions,
            "body": self.body,
            "color": self.color,
            "duration": duration,
            "icon": self.icon.as_deref().or(self.status.map(Status::icon)),
            "iconColor": status,
            "iconSize": null,
            "status": status,
            "title": self.title,
            "view": null,
            "viewData": [],
            "format": "filament",
        })
    }

    /// `->broadcast($user)`: Laravel's `BroadcastNotificationCreated` on `App.Models.User.{id}`,
    /// the notification's data with its id and type. A failed broadcast is only logged, as
    /// PHP's queued one never fails the job that sent it.
    pub async fn broadcast(&self, user_id: i64) -> &Self {
        if self.suppressed().await {
            return self;
        }
        let mut payload = self.message(if self.persistent {
            json!("persistent")
        } else {
            json!(6000)
        });
        payload["id"] = json!(str::uuid().to_string());
        payload["type"] = json!("Filament\\Notifications\\BroadcastNotification");
        if let Err(error) = broadcast::private(format!("App.Models.User.{user_id}"))
            .send_now(
                "Illuminate\\Notifications\\Events\\BroadcastNotificationCreated",
                payload,
            )
            .await
        {
            tracing::warn!("Failed to broadcast a notification to user {user_id}: {error}");
        }
        self
    }

    /// `->sendToDatabase($user)`: the `notifications` row the panel's bell lists.
    pub async fn send_to_database(&self, user_id: i64) -> laravel::Result<&Self> {
        if self.suppressed().await {
            return Ok(self);
        }
        let timezone = GeneralSettings::load().await?.timezone();
        let now = app_time::to_second(app_time::now(&timezone));
        db::table("notifications")
            .insert(
                Values::new()
                    .set("id", str::uuid())
                    .set("type", "Filament\\Notifications\\DatabaseNotification")
                    .set("notifiable_type", "App\\Models\\User")
                    .set("notifiable_id", user_id)
                    .set("data", self.message(json!("persistent")))
                    .set("created_at", now)
                    .set("updated_at", now),
            )
            .await?;
        Ok(self)
    }

    /// The editor's `Notification` override: a success or info notification is dropped while
    /// Settings' `suppress_success_notifications` is on.
    async fn suppressed(&self) -> bool {
        if !matches!(self.status, Some(Status::Success | Status::Info)) {
            return false;
        }
        GeneralSettings::load()
            .await
            .is_ok_and(|settings| settings.bool("suppress_success_notifications", false))
    }

    /// `->broadcast($user)->sendToDatabase($user)`, the pair nearly every job sends, saved before
    /// it broadcasts, since the bell reloads its list when the broadcast arrives.
    pub async fn send_to(&self, user_id: i64) -> laravel::Result<()> {
        self.send_to_database(user_id).await?;
        self.broadcast(user_id).await;
        Ok(())
    }
}

/// `app:prune-old-notifications --days=7` (daily): notifications older than `days` deleted.
/// Returns how many.
pub async fn prune_older_than(days: i64) -> laravel::Result<u64> {
    let timezone = GeneralSettings::load().await?.timezone();
    let cutoff = app_time::now(&timezone) - laravel::time::ToSpan::hours(days * 24);
    db::table("notifications")
        .filter(laravel::db::col("created_at").lt(cutoff))
        .delete()
        .await
}

/// `User::find($id)`: the user, when the account still exists (a job notifies nobody
/// otherwise).
pub async fn existing_user(user_id: Option<i64>) -> laravel::Result<Option<i64>> {
    let Some(user_id) = user_id else {
        return Ok(None);
    };
    let exists = db::table("users").filter(db::col("id").eq(user_id)).exists().await?;
    Ok(exists.then_some(user_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_filaments_database_message() {
        let message = Notification::success()
            .title("T")
            .body("B")
            .message(json!("persistent"));
        assert_eq!(
            message.to_string(),
            r#"{"actions":[],"body":"B","color":null,"duration":"persistent","icon":"heroicon-o-check-circle","iconColor":"success","iconSize":null,"status":"success","title":"T","view":null,"viewData":[],"format":"filament"}"#
        );
    }

    #[test]
    fn a_custom_icon_keeps_the_status_color() {
        let message = Notification::success()
            .icon("heroicon-o-film")
            .color("gray")
            .message(json!(6000));
        assert_eq!(message["icon"], "heroicon-o-film");
        assert_eq!(message["iconColor"], "success");
        assert_eq!(message["color"], "gray");

        let plain = Notification::make().icon("heroicon-o-film").message(json!(6000));
        assert_eq!(plain["iconColor"], Value::Null);
    }
}
