//! `QueueMonitorServiceProvider`: each job attempt recorded in `queue_monitor` for the Job
//! Monitor. The worker announces an attempt only once it ends, so a row is written then, its
//! start worked back from the attempt's duration (the jobs running now are Horizon's reserved
//! ones). Monitoring never fails the job: errors are logged and dropped.

use laravel::event::{Event, listener};
use laravel::model::{create, update};
use laravel::queue::events::{JobFailed, JobInfo, JobOutcome, JobProcessed};
use laravel::time::Timestamp;

use crate::models::QueueMonitor;
use crate::support::app_time;
use crate::support::settings::GeneralSettings;

/// The longest exception message kept (`mb_strcut($message, 0, 65535)`).
const MAX_MESSAGE_BYTES: usize = 65_535;

/// A job attempt, as the monitor records it.
#[derive(Clone, Debug)]
pub struct Attempt {
    pub job_id: String,
    pub name: String,
    pub queue: String,
    pub attempt: i16,
}

impl From<&JobInfo> for Attempt {
    fn from(job: &JobInfo) -> Self {
        Self {
            job_id: job.id.to_string(),
            name: job.name.clone(),
            queue: job.queue.clone(),
            attempt: i16::try_from(job.attempt).unwrap_or(i16::MAX),
        }
    }
}

/// The row this attempt's `JobFailed` just wrote, which its `JobProcessed` follows. A manual retry
/// runs the same job from attempt 1 again, so an older row isn't this attempt's.
async fn failure_row(job: &Attempt, started_at: Timestamp) -> laravel::Result<Option<QueueMonitor>> {
    let latest = QueueMonitor::query()
        .filter(QueueMonitor::job_id.eq(job.job_id.clone()))
        .filter(QueueMonitor::attempt.eq(job.attempt))
        .order_by(QueueMonitor::id.desc())
        .first()
        .await?;
    Ok(latest.filter(|row| {
        row.failed && row.exception_message.is_some() && row.finished_at.is_some_and(|finished| finished >= started_at)
    }))
}

/// `mb_strcut()`: at most `MAX_MESSAGE_BYTES` bytes, cut on a character boundary.
fn cut(message: &str) -> String {
    if message.len() <= MAX_MESSAGE_BYTES {
        return message.to_owned();
    }
    let mut end = MAX_MESSAGE_BYTES;
    while !message.is_char_boundary(end) {
        end -= 1;
    }
    message[..end].to_owned()
}

/// Now, as the editor writes it: its wall clock, to the second.
async fn wall_now() -> laravel::Result<Timestamp> {
    let timezone = GeneralSettings::load().await?.timezone();
    Ok(app_time::to_second(app_time::now(&timezone)))
}

/// Writes the attempt's row, started `ran_for` ago, or finishes the one its failure (announced
/// first, with the `message`) already wrote.
pub async fn record(
    job: &Attempt,
    ran_for: std::time::Duration,
    failed: bool,
    message: Option<String>,
) -> laravel::Result<()> {
    let now = wall_now().await?;
    let started_at = now.checked_sub(ran_for).map_or(now, app_time::to_second);
    let written = if failed && message.is_none() {
        failure_row(job, started_at).await?
    } else {
        None
    };
    match written {
        Some(row) => {
            update!(QueueMonitor::query().filter(QueueMonitor::id.eq(row.id)) {
                started_at: Some(started_at),
                finished_at: Some(now),
                updated_at: Some(now),
            })
            .await?;
        }
        None => {
            create!(QueueMonitor {
                job_id: job.job_id.clone(),
                name: Some(job.name.clone()),
                queue: Some(job.queue.clone()),
                batch_id: None,
                batch_name: None,
                started_at: Some(started_at),
                finished_at: Some(now),
                failed,
                attempt: job.attempt,
                progress: 100,
                exception_message: message,
                created_at: Some(now),
                updated_at: Some(now),
            })
            .await?;
        }
    }
    Ok(())
}

/// `Queue::after()` and `Queue::exceptionOccurred()`: an attempt that ran, succeeded or not.
#[listener]
pub async fn record_processed_job(event: Event<JobProcessed>) {
    if event.outcome == JobOutcome::Debounced {
        return;
    }
    let failed = matches!(event.outcome, JobOutcome::Retrying | JobOutcome::Failed);
    if let Err(error) = record(&Attempt::from(&event.job), event.duration.into(), failed, None).await {
        tracing::warn!(%error, job = %event.job.name, "couldn't record the job in the Job Monitor");
    }
}

/// `Queue::failing()`: a job that failed for good, with its error.
#[listener]
pub async fn record_failed_job(event: Event<JobFailed>) {
    let message = cut(&event.error.to_string());
    if let Err(error) = record(
        &Attempt::from(&event.job),
        std::time::Duration::ZERO,
        true,
        Some(message),
    )
    .await
    {
        tracing::warn!(%error, job = %event.job.name, "couldn't record the failed job in the Job Monitor");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cuts_long_messages_on_a_character_boundary() {
        assert_eq!(cut("short"), "short");
        let long = "é".repeat(40_000);
        let kept = cut(&long);
        assert!(kept.len() <= MAX_MESSAGE_BYTES);
        assert!(kept.chars().all(|character| character == 'é'));
    }
}
