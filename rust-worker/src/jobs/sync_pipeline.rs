use laravel::queue::{Queueable, job};
use serde_json::Value;

use crate::models::SyncRunPhase;
use crate::playlist::sync_listener::{self, Synced};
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

/// `SyncPipelineService::startRun()` for a run the editor built (an import queued outside
/// `startImport()`): the run starts at its first pending phase.
#[derive(Queueable)]
pub struct StartSyncRun {
    pub sync_run_id: i64,
}

#[job(name = "sync.start-run", tries = 3)]
impl StartSyncRun {
    async fn handle(self) -> laravel::Result<()> {
        sync_pipeline::start_run(self.sync_run_id).await
    }
}

/// `SyncCompleted`'s listener (`SyncListener`): a playlist, custom playlist or EPG finished
/// syncing. Queued by the editor's event and by the worker's own sync runs.
#[derive(Queueable)]
pub struct SyncCompleted {
    pub model: Synced,
    pub id: i64,
    #[serde(default)]
    pub sync_run_id: Option<i64>,
}

#[job(name = "sync.completed", tries = 1)]
impl SyncCompleted {
    async fn handle(self) -> laravel::Result<()> {
        sync_listener::completed(self.model, self.id, self.sync_run_id).await
    }
}

/// Work the editor's jobs still do (`http::panel::request_job()`), as a step of a chain: the
/// steps after it start once the editor has it queued, as they did after the PHP job's
/// `handle()` handed its work on.
#[derive(Queueable)]
pub struct RequestEditorJob {
    pub job: String,
    pub data: Value,
}

#[job(name = "editor.request-job", tries = 3)]
impl RequestEditorJob {
    async fn handle(self) -> laravel::Result<()> {
        crate::http::handlers::panel::request_job(&self.job, self.data).await
    }
}
