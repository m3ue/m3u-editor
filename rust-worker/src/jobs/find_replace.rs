use laravel::queue::{Queueable, job};
use serde_json::Value;

use crate::notifications::{Notification, existing_user};
use crate::playlist::find_replace::{self, Counts, Options};
use crate::support::numbers::float_to_string;
use crate::support::{app_time, callbacks};

/// Queued by the editor's Find & Replace jobs (and their resets) in place of their work: runs
/// it, sends the job's notification, then resumes the chain the job was part of. A failed run
/// runs the chain's catch callbacks instead, as the failed PHP job would.
#[derive(Queueable)]
pub struct FindAndReplace {
    pub options: Options,
    #[serde(default)]
    pub timezone: Option<String>,
    #[serde(default)]
    pub context: Value,
}

#[job(name = "find-replace", tries = 1, timeout = 30.minutes())]
impl FindAndReplace {
    async fn handle(self) -> laravel::Result<()> {
        let timezone = app_time::timezone(self.timezone.as_deref());
        match find_replace::run(&self.options, &timezone).await {
            Ok(counts) => {
                tracing::info!(
                    target = self.options.target,
                    reset = self.options.reset,
                    updated = counts.updated,
                    "ran find & replace in {}s",
                    counts.completed_in
                );
                completed(&counts, &self.context).await
            }
            Err(message) => failed(&message, &self.context).await,
        }
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        failed(&error.to_string(), &self.context).await
    }
}

/// `FindReplaceRun::handle()`: the job's notification (when it notifies), then its chain.
async fn completed(counts: &Counts, context: &Value) -> laravel::Result<()> {
    let notify = context.get("notify").and_then(Value::as_bool).unwrap_or(false);
    let job = context.get("job").and_then(Value::as_str).unwrap_or_default();
    if notify && let Some(notice) = Notice::of(job) {
        let user_id = context.get("user_id").and_then(Value::as_i64);
        if let Some(user_id) = existing_user(user_id).await? {
            notice.send(user_id, counts).await?;
        }
    }
    callbacks::resume_chain(context).await
}

/// `FindReplaceRun::failed()`.
async fn failed(message: &str, context: &Value) -> laravel::Result<()> {
    let job = context.get("job").and_then(Value::as_str).unwrap_or_default();
    tracing::error!("Rust worker {job} run failed: {message}");
    callbacks::fail_chain(context, message).await
}

/// A Find & Replace job's `notifyCompleted()`: a toast and a database notification, each with
/// its own wording.
struct Notice {
    /// "Channel", "Series", "Group", "Category" or "Epg Channel".
    subject: &'static str,
    /// What was updated: "channels", "series" and so on.
    items: &'static str,
    reset: bool,
    /// Whether the reset's database body ends with a period (some of PHP's don't).
    period: bool,
}

impl Notice {
    /// The jobs that hand their work to the worker (`FindReplaceRun::JOBS`).
    fn of(job: &str) -> Option<Self> {
        let notice = |subject, items, reset, period| {
            Some(Self {
                subject,
                items,
                reset,
                period,
            })
        };
        match job.strip_prefix("App\\Jobs\\")? {
            "ChannelFindAndReplace" => notice("Channel", "channels", false, true),
            "ChannelFindAndReplaceReset" => notice("Channel", "channels", true, false),
            "SeriesFindAndReplace" => notice("Series", "series", false, true),
            "GroupFindAndReplace" => notice("Group", "groups", false, true),
            "GroupFindAndReplaceReset" => notice("Group", "groups", true, true),
            "CategoryFindAndReplace" => notice("Category", "categories", false, true),
            "CategoryFindAndReplaceReset" => notice("Category", "categories", true, true),
            "EpgChannelFindAndReplace" => notice("Epg Channel", "epg channels", false, true),
            "EpgChannelFindAndReplaceReset" => notice("Epg Channel", "epg channels", true, false),
            _ => None,
        }
    }

    async fn send(&self, user_id: i64, counts: &Counts) -> laravel::Result<()> {
        let Self { subject, items, .. } = self;
        let updated = counts.updated;
        let seconds = float_to_string(counts.completed_in);
        let (toast_title, toast_body, title, body) = if self.reset {
            let period = if self.period { "." } else { "" };
            (
                "Find & Replace reset",
                format!("{subject} find & replace reset has completed successfully. {updated} {items} updated."),
                "Find & Replace reset completed",
                format!(
                    "{subject} find & replace reset has completed successfully. {updated} {items} updated in {seconds} seconds{period}"
                ),
            )
        } else {
            (
                "Find & Replace completed",
                format!("{subject} find & replace has completed successfully. {updated} {items} updated."),
                "Find & Replace completed",
                format!(
                    "{subject} find & replace has completed successfully. Operation completed in {seconds} seconds and updated {updated} {items}."
                ),
            )
        };
        Notification::success()
            .title(toast_title)
            .body(toast_body)
            .broadcast(user_id)
            .await;
        Notification::success()
            .title(title)
            .body(body)
            .send_to_database(user_id)
            .await?;
        Ok(())
    }
}
