<?php

namespace App\Jobs\RustWorker;

use App\Enums\SyncRunStatus;
use App\Models\SyncRun;
use App\Services\SyncPipelineService;
use Illuminate\Contracts\Queue\Job;

/**
 * Pushed onto the `import` queue by the Rust worker when a playlist's saved rules failed for a
 * sync pipeline phase: fails the run, as the phase chain's `->catch()` does.
 */
class PlaylistRulesFailed
{
    /**
     * @param  array{playlist_id: int, kind: string, result: array{message: string}, context: array{sync_run_id: int}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $run = SyncRun::find($data['context']['sync_run_id']);
        if ($run !== null && $run->status === SyncRunStatus::Running->value) {
            app(SyncPipelineService::class)->fail($run, "Chain job failed: {$data['result']['message']}");
        }

        $job->delete();
    }
}
