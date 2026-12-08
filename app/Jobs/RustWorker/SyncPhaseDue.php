<?php

namespace App\Jobs\RustWorker;

use App\Enums\SyncRunPhase;
use App\Models\SyncRun;
use App\Services\SyncPipelineService;
use Illuminate\Contracts\Queue\Job;

/**
 * Pushed onto the `import` queue by the Rust worker when a sync run moved on to a phase whose
 * jobs it doesn't build itself yet: dispatches it (SyncPipelineService::dispatchPhase()).
 */
class SyncPhaseDue
{
    /**
     * @param  array{sync_run_id: int, phase: string}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $run = SyncRun::find($data['sync_run_id']);
        if ($run !== null) {
            app(SyncPipelineService::class)->dispatchPhase($run, SyncRunPhase::from($data['phase']));
        }

        $job->delete();
    }
}
