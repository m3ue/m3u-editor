//! `AlertOnJobFailed`: a job that failed for good sends an alert to the channels Settings >
//! Alerts has on, while its "Notify on queued job failures" is on.

use laravel::event::{Event, listener};
use laravel::queue::Job;
use laravel::queue::events::{JobFailed, JobInfo};

use crate::jobs::{SendAlertEmail, SendChatAlert};
use crate::support::alerts;
use crate::support::json::json_encode_unescaped_slashes;
use crate::support::settings::GeneralSettings;

#[listener]
pub async fn alert_on_failed_job(event: Event<JobFailed>) {
    // A failed alert delivery never sends another alert, or a broken channel would loop forever
    if is_delivery_job(&event.job.name) {
        return;
    }
    let Ok(settings) = GeneralSettings::load().await else {
        return;
    };
    if !settings.bool("alerts_on_job_failed", false) || !alerts::is_enabled(&settings).await.unwrap_or(false) {
        return;
    }
    alerts::send(&message(&event.job, &event.error.to_string())).await;
}

/// `AlertService::isDeliveryJob()`.
fn is_delivery_job(name: &str) -> bool {
    [SendChatAlert::NAME, SendAlertEmail::NAME].contains(&name)
}

/// The alert, with its context as PHP's `JSON_PRETTY_PRINT | JSON_UNESCAPED_SLASHES` writes it.
fn message(job: &JobInfo, error: &str) -> String {
    let context = format!(
        "{{\n    \"job\": {},\n    \"queue\": {},\n    \"connection\": {}\n}}",
        json_encode_unescaped_slashes(&job.name),
        json_encode_unescaped_slashes(&job.queue),
        json_encode_unescaped_slashes(&job.connection),
    );
    format!("[JOB FAILED] {}: {error}\n```\n{context}\n```", job.name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delivery_jobs_never_alert() {
        assert!(is_delivery_job(SendChatAlert::NAME));
        assert!(is_delivery_job(SendAlertEmail::NAME));
        assert!(!is_delivery_job("App\\Jobs\\ProcessM3uImport"));
    }
}
