use laravel::queue::{Attempt, Queueable, job};
use laravel::time::ToSpan;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::jobs::ControlNetworkBroadcast;
use crate::models::Network;
use crate::network::schedule::{self, Options};
use crate::notifications::{Notification, existing_user};
use crate::support::{app_time, lock::RedisLock};
use laravel::lang;

/// Queued by the editor's `RegenerateNetworkSchedule` in place of
/// `NetworkScheduleService::generateSchedule()`, and by the panel's Generate Schedule
/// (`requested()`). Once generated it sends the owner's notifications and restarts the
/// broadcast when asked to (`RegenerateNetworkSchedule::generated()`).
#[derive(Queueable)]
pub struct GenerateNetworkSchedule {
    pub options: Options,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub context: Value,
}

impl GenerateNetworkSchedule {
    /// `GenerateNetworkSchedules::queueRegeneration()`: a schedule the user asked for, so its
    /// owner is notified, and a fresh one (`reset`) restarts a running broadcast once it's
    /// generated. The app's timezone, as `date_default_timezone_get()` sends it.
    pub fn requested(network: &Network, reset: bool) -> Self {
        Self {
            options: Options {
                network_id: network.id,
                force_reset: reset,
                now: None,
            },
            timezone: app_time::timezone(None).iana_name().map(str::to_owned),
            context: json!({
                "network_id": network.id,
                "force_reset": reset,
                "notify": true,
                "restart_broadcast": reset && network.is_broadcasting(),
            }),
        }
    }

    /// `RegenerateNetworkSchedule::dispatch($id, requested: true)` (the hourly regeneration):
    /// no reset, notification or broadcast restart.
    pub fn requested_quietly(network_id: i64) -> Self {
        Self {
            options: Options {
                network_id,
                force_reset: false,
                now: None,
            },
            timezone: app_time::timezone(None).iana_name().map(str::to_owned),
            context: json!({
                "network_id": network_id,
                "force_reset": false,
                "notify": false,
                "restart_broadcast": false,
            }),
        }
    }
}

#[job(name = "network.schedule", timeout = 10.minutes(), retry_for = 1.hours(), max_errors = 1)]
impl GenerateNetworkSchedule {
    async fn handle(self, attempt: &Attempt) -> laravel::Result<()> {
        // One generation per network at a time (a content change and a button press can
        // overlap): wait for the other to finish rather than drop this request
        let Some(lock) = RedisLock::acquire(format!("network-schedule:{}", self.options.network_id), 600).await? else {
            attempt.release(5.seconds());
            return Ok(());
        };

        let timezone = app_time::timezone(self.timezone.as_deref());
        let outcome = schedule::generate(&self.options, &timezone).await;
        lock.release().await?;

        let context: Context = serde_json::from_value(self.context).unwrap_or_default();
        let Some(network) = Network::find(self.options.network_id).await? else {
            return Ok(());
        };
        match outcome {
            Ok(programmes) => generated(&network, programmes, &context).await,
            Err(error) => generation_failed(&network, &error.to_string(), context.notify).await,
        }
    }
}

/// What the request asked for once the schedule is generated.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Context {
    force_reset: bool,
    notify: bool,
    restart_broadcast: bool,
}

/// `RegenerateNetworkSchedule::generated()`: the log, a broadcast restart when asked for, and
/// the owner's notification.
async fn generated(network: &Network, programmes: impl std::fmt::Display, context: &Context) -> laravel::Result<()> {
    tracing::info!(
        network_id = network.id,
        network_name = network.name,
        programmes = %programmes,
        "Regenerated network schedule"
    );
    if context.restart_broadcast {
        let restart = ControlNetworkBroadcast {
            network_id: network.id,
            action: "restart".into(),
            uuid: None,
            notify: false,
        };
        if let Err(error) = restart.dispatch().await {
            tracing::error!(
                network_id = network.id,
                error = %error,
                "Failed to restart broadcast after schedule generation"
            );
        }
    }
    if !context.notify {
        return Ok(());
    }
    let Some(user_id) = existing_user(Some(network.user_id)).await? else {
        return Ok(());
    };
    let body = if context.force_reset {
        lang::get!("Fresh schedule generated for :name.", name = network.name)
    } else {
        lang::get!("Schedule generated for :name.", name = network.name)
    };
    Notification::success()
        .title(lang::get!("Schedule Generated"))
        .body(body)
        .send_to(user_id)
        .await
}

/// `RegenerateNetworkSchedule::generationFailed()`: the log and, when asked for, the owner's
/// notification (its details in the database one).
async fn generation_failed(network: &Network, message: &str, notify: bool) -> laravel::Result<()> {
    tracing::error!(
        network_id = network.id,
        network_name = network.name,
        error = message,
        "Failed to regenerate network schedule"
    );
    if !notify {
        return Ok(());
    }
    let Some(user_id) = existing_user(Some(network.user_id)).await? else {
        return Ok(());
    };
    Notification::danger()
        .title(lang::get!("Schedule generation failed"))
        .body(lang::get!("Please view your notifications for details."))
        .broadcast(user_id)
        .await;
    Notification::danger()
        .title(lang::get!("Schedule generation failed"))
        .body(format!("{}: {message}", network.name))
        .send_to_database(user_id)
        .await?;
    Ok(())
}
