use laravel::queue::{Queueable, job};
use serde_json::{Value, json};

use crate::playlist::find_replace::{self, Options};
use crate::support::{app_time, callbacks};

/// Queued by the editor's Find & Replace jobs (and their resets) in place of their work. The
/// editor's `FindReplaceRun` sends the job's notification and resumes its chain.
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
                report("handle", json!(counts), self.context).await
            }
            Err(message) => failed(&message, self.context).await,
        }
    }

    async fn failed(self, error: &laravel::Error) -> laravel::Result<()> {
        failed(&error.to_string(), self.context).await
    }
}

async fn report(method: &str, result: Value, context: Value) -> laravel::Result<()> {
    callbacks::push(
        "default",
        &format!("App\\Jobs\\RustWorker\\FindReplaceRun@{method}"),
        json!({"result": result, "context": context}),
    )
    .await
}

async fn failed(message: &str, context: Value) -> laravel::Result<()> {
    report("failed", json!({"message": message}), context).await
}
