<?php

namespace App\Jobs\RustWorker;

use App\Enums\SyncRunStatus;
use App\Models\SyncRun;
use App\Services\RustWorker;
use App\Services\SyncPipelineService;
use Exception;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Log;

/**
 * Pushed onto the `import` queue by the Rust worker when a playlist's saved rules failed for a
 * sync pipeline phase: fails the run, as the phase chain's `->catch()` does. A run queued
 * outside the pipeline runs the catch callbacks of the chain its PHP job was part of.
 */
class PlaylistRulesFailed
{
    /**
     * @param  array{playlist_id: int, kind: string, result: array{message: string}, context: array{sync_run_id: ?int, chain?: ?string}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        if (($data['context']['sync_run_id'] ?? null) === null) {
            Log::error("Rust worker {$data['kind']} run failed for playlist {$data['playlist_id']}: {$data['result']['message']}");
            app(RustWorker::class)->failChain($data['context']['chain'] ?? null, new Exception($data['result']['message']));
            $job->delete();

            return;
        }

        $run = SyncRun::find($data['context']['sync_run_id']);
        if ($run !== null && $run->status === SyncRunStatus::Running->value) {
            app(SyncPipelineService::class)->fail($run, "Chain job failed: {$data['result']['message']}");
        }

        $job->delete();
    }
}
