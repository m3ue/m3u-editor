<?php

namespace App\Traits;

use App\Jobs\Middleware\SkipIfSyncReset;
use Illuminate\Support\Facades\Log;
use RuntimeException;

/**
 * Lets a running import notice that the user reset its sync ("Reset status").
 * SkipIfSyncReset only checks when a job starts, and a download can outlast that.
 */
trait StopsAfterSyncReset
{
    abstract private function syncResetGuard(): SkipIfSyncReset;

    /**
     * End the import if the user reset its sync since it was queued. Called after
     * slow work, such as downloading or parsing, before the result is written.
     * The import's catch block sees the reset and ends quietly.
     */
    private function stopIfSyncReset(): void
    {
        if ($this->syncResetGuard()->wasResetSinceQueued()) {
            throw new RuntimeException('The sync was reset');
        }
    }

    /**
     * Whether a failure should go unreported because the user reset the sync
     * meanwhile: the reset already ended it and readied the model for the next.
     */
    private function ignoresFailureAfterReset(): bool
    {
        $guard = $this->syncResetGuard();
        if (! $guard->wasResetSinceQueued()) {
            return false;
        }

        Log::info('Stopping sync job: its sync was reset while it ran', [
            'job' => static::class,
            'model' => class_basename($guard->modelClass),
            'model_id' => $guard->modelId,
        ]);

        return true;
    }
}
