<?php

namespace App\Jobs\RustWorker;

use App\Jobs\SyncPlexDvrJob;
use Illuminate\Contracts\Queue\Job;

/**
 * Pushed onto the `default` queue by the Rust app's token API when a write it served
 * needs work that stays in the editor's jobs: the Channel observer's Plex DVR sync after
 * a channel's enabled status changed.
 */
class TokenApiJobRequested
{
    /**
     * @param  array{job: string, data: array<string, mixed>}  $data  `job` is plex_dvr_sync
     */
    public function handle(Job $job, array $data): void
    {
        match ($data['job']) {
            'plex_dvr_sync' => SyncPlexDvrJob::dispatchIfConfigured(trigger: 'channel_observer'),
            default => null,
        };

        $job->delete();
    }
}
