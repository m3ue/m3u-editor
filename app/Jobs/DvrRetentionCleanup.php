<?php

namespace App\Jobs;

use App\Services\DvrRetentionService;
use App\Services\RustWorker;
use Illuminate\Contracts\Queue\ShouldBeUnique;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;

/**
 * DvrRetentionCleanup: enforce the keepLast, retention_days and disk quota policies.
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

    public function handle(): void
    {
        // The Rust worker enforces the policies on the settings' local disks;
        // App\Jobs\RustWorker\DvrRetentionEnforced sends the notifications
        app(RustWorker::class)->push('dvr.retention', [
            'options' => ['default_disk' => config('dvr.storage_disk'), 'disks' => DvrRetentionService::localDisks()],
            'timezone' => date_default_timezone_get(),
            'context' => [],
        ]);
    }
}
