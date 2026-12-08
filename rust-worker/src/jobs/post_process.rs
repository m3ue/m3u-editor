use laravel::queue::{Queueable, job};

use crate::post_process::{self, Target};

/// `RunPostProcess`: one post process run for a playlist or EPG event, queued by the editor's
/// listeners (`RustWorker::runPostProcesses()`) and by the worker's own syncs
/// (`post_process::dispatch()`).
#[derive(Queueable)]
pub struct RunPostProcess {
    pub post_process_id: i64,
    pub target: Target,
    #[serde(default)]
    pub sync_status_id: Option<i64>,
}

#[job(name = "post-process.run", tries = 1, timeout = 15.minutes())]
impl RunPostProcess {
    async fn handle(self) -> laravel::Result<()> {
        post_process::run(self.post_process_id, &self.target, self.sync_status_id).await
    }
}
