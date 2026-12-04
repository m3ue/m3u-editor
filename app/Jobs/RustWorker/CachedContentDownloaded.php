<?php

namespace App\Jobs\RustWorker;

use App\Enums\CachedContentFileStatus;
use App\Jobs\DownloadCachedContentFile;
use App\Models\CachedContentFile;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Cache;

/**
 * Pushed onto the `default` queue by the Rust worker once a cached content download ended
 * (`cache.download`): releases the playlist's download lock DownloadCachedContentFile took,
 * clears a cancellation flag, and after a failure its job would have retried, queues the next
 * attempt (or gives up). The worker already wrote the row.
 */
class CachedContentDownloaded
{
    /**
     * @param  array{result: array{status: string, message: string|null, retry: bool}, context: array{file_id: int, lock_key: string, lock_owner: string, exceptions: int, give_up_at: int|null}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $context = $data['context'];
        $result = $data['result'];
        Cache::restoreLock($context['lock_key'], $context['lock_owner'])->release();

        if ($result['status'] === 'cancelled') {
            Cache::forget(CachedContentFile::cancellationCacheKey($context['file_id']));
        } elseif ($result['status'] === 'failed' && $result['retry']) {
            DownloadCachedContentFile::afterFailedAttempt($context['file_id'], $context['exceptions'], $context['give_up_at'], (string) $result['message']);
        }

        $job->delete();
    }

    /**
     * The worker's run itself failed (before it could finish the row): counts as a failed
     * attempt.
     *
     * @param  array{result: array{message: string}, context: array{file_id: int, lock_key: string, lock_owner: string, exceptions: int, give_up_at: int|null}}  $data
     */
    public function failed(Job $job, array $data): void
    {
        $context = $data['context'];
        Cache::restoreLock($context['lock_key'], $context['lock_owner'])->release();

        // As the PHP job did before rethrowing, so the next attempt can claim the row
        $file = CachedContentFile::find($context['file_id']);
        if ($file && $file->status !== CachedContentFileStatus::Failed) {
            (new DownloadCachedContentFile($file->id))->markFailed($file, 'Unexpected error: '.$data['result']['message']);
        }
        DownloadCachedContentFile::afterFailedAttempt($context['file_id'], $context['exceptions'], $context['give_up_at'], $data['result']['message']);

        $job->delete();
    }
}
