use laravel::queue::{Queueable, job};
use laravel::time::ToSpan;
use serde_json::{Value, json};

use crate::media::cached_content::{self, Options};
use crate::media::cached_content_attempt::{Attempt, Context, Next, transferred};
use crate::support::app_time;

/// The editor's `DownloadCachedContentFile`: an attempt at a row's download (on the worker's
/// `-cache` queue). It claims the row and takes its playlist's download lock, then queues the
/// transfer; a busy playlist waits for another attempt. The editor's first attempts still run
/// in the editor and queue the transfer the same way.
#[derive(Queueable)]
pub struct DownloadCachedContentFile {
    pub cached_content_file_id: i64,
    #[serde(default)]
    pub exceptions: i64,
    #[serde(default)]
    pub give_up_at: Option<i64>,
}

#[job(name = "cache.download-file", tries = 1, timeout = 5.minutes())]
impl DownloadCachedContentFile {
    async fn handle(self) -> laravel::Result<()> {
        let timezone = app_time::timezone(None);
        match self.attempt().run(&[], &timezone).await? {
            Next::Transfer(options, context) => {
                DownloadCachedContent {
                    options: *options,
                    timezone: None,
                    context: json!(context),
                }
                .dispatch()
                .on_queue(crate::config::cache_queue_name())
                .await?;
            }
            Next::Retry(attempt, delay) => Self::queue(attempt, delay).await?,
            Next::Stop => {}
        }
        Ok(())
    }

    /// The queue gave up on the attempt: the row is Failed.
    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        self.attempt()
            .failed(&error.to_string(), &app_time::timezone(None))
            .await
    }
}

impl DownloadCachedContentFile {
    fn attempt(&self) -> Attempt {
        Attempt {
            cached_content_file_id: self.cached_content_file_id,
            exceptions: self.exceptions,
            give_up_at: self.give_up_at,
        }
    }

    /// `queueAttempt()`: the attempt queued after `delay_seconds`.
    pub async fn queue(attempt: Attempt, delay_seconds: i64) -> laravel::Result<()> {
        Self {
            cached_content_file_id: attempt.cached_content_file_id,
            exceptions: attempt.exceptions,
            give_up_at: attempt.give_up_at,
        }
        .dispatch()
        .on_queue(crate::config::cache_queue_name())
        .delay(delay_seconds.seconds())
        .await?;
        Ok(())
    }
}

/// A claimed row's transfer (on the worker's `-cache` queue), queued by an attempt with its
/// playlist's download lock held. Once it ends the lock is released, and a failure worth it
/// is tried again.
#[derive(Queueable)]
pub struct DownloadCachedContent {
    pub options: Options,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub context: Value,
}

// The download keeps to the editor's 1-hour job timeout itself, and reports running past it
#[job(name = "cache.download", tries = 1, timeout = 65.minutes())]
impl DownloadCachedContent {
    async fn handle(self) -> laravel::Result<()> {
        let timezone = app_time::timezone(self.timezone.as_deref());
        let downloaded = cached_content::download(&self.options, &timezone).await;
        let context: Context = serde_json::from_value(self.context)?;
        if let Some((attempt, delay)) = transferred(&context, &downloaded, &timezone).await? {
            DownloadCachedContentFile::queue(attempt, delay).await?;
        }
        Ok(())
    }
}
