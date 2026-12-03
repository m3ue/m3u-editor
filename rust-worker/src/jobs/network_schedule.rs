use laravel::queue::{Attempt, Queueable, job};
use laravel::time::ToSpan;
use serde_json::{Value, json};

use crate::network::schedule::{self as network_schedule, Options};
use crate::support::lock::RedisLock;
use crate::support::{app_time, callbacks};

/// Queued by the editor's `RegenerateNetworkSchedule` in place of
/// `NetworkScheduleService::generateSchedule()`. The editor's `NetworkScheduleGenerated`
/// sends its notifications and restarts the broadcast when asked to.
#[derive(Queueable)]
pub struct GenerateNetworkSchedule {
    pub options: Options,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub context: Value,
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
        let outcome = network_schedule::generate(&self.options, &timezone).await;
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
