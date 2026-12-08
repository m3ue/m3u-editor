use laravel::queue::{Queueable, job};

use crate::models::SyncRunPhase;
use crate::playlist::sync_pipeline;

/// `CompleteSyncPhase`: a sync run's phase is done, so the pipeline moves on to the next one
/// (`SyncPipelineService::completePhase()`, which the editor now hands over here).
#[derive(Queueable)]
pub struct CompleteSyncPhase {
    pub sync_run_id: i64,
    pub phase: SyncRunPhase,
}

#[job(name = "sync.complete-phase", tries = 3)]
impl CompleteSyncPhase {
    async fn handle(self) -> laravel::Result<()> {
        sync_pipeline::complete_phase(self.sync_run_id, self.phase).await
    }
}
