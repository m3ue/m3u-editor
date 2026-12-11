use laravel::queue::{Attempt, Queueable, job};
use laravel::time::ToSpan;
use serde_json::{Value, json};

use crate::models::Network;
use crate::network::schedule::{self, Options};
use crate::support::{app_time, callbacks, lock::RedisLock};

/// Queued by the editor's `RegenerateNetworkSchedule` in place of
/// `NetworkScheduleService::generateSchedule()`, and by the panel's Generate Schedule
/// (`requested()`). The editor's `NetworkScheduleGenerated` sends its notifications and
/// restarts the broadcast when asked to.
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

        let (method, result) = match outcome {
            Ok(programmes) => ("handle", json!({"programmes": programmes})),
            Err(error) => ("failed", json!({"message": error.to_string()})),
        };
        callbacks::push(
            "default",
            &format!("App\\Jobs\\RustWorker\\NetworkScheduleGenerated@{method}"),
            json!({"result": result, "context": self.context}),
        )
        .await
    }
}
