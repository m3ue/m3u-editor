<?php

namespace App\Jobs;

use App\Services\DvrRetentionService;
use App\Services\RustWorker;
use Illuminate\Contracts\Queue\ShouldBeUnique;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Support\Facades\Log;

/**
 * DvrRetentionCleanup — Enforce keepLast, retention_days, and disk quota policies.
 *
 * Should be scheduled hourly.
 */
class DvrRetentionCleanup implements ShouldBeUnique, ShouldQueue
{
    use Queueable;

    public int $tries = 1;

    public int $timeout = 300;

    public function __construct()
    {
        $this->onQueue('dvr');
    }

    public function handle(DvrRetentionService $retention): void
    {
        // The Rust worker enforces the policies on the settings' local disks;
        // App\Jobs\RustWorker\DvrRetentionEnforced sends the notifications
        $rustWorker = app(RustWorker::class);
        if ($rustWorker->canHandOff($this) && ($disks = DvrRetentionService::localDisks()) !== null) {
            $rustWorker->push('dvr.retention', [
                'options' => ['default_disk' => config('dvr.storage_disk'), 'disks' => $disks],
                'timezone' => date_default_timezone_get(),
                'context' => [],
            ]);

            return;
        }

        Log::debug('DVR retention cleanup starting');
        $retention->runAll();
        Log::debug('DVR retention cleanup complete');
    }
}
