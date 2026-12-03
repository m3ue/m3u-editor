<?php

namespace App\Jobs\RustWorker;

use App\Services\PlaylistService;
use Illuminate\Contracts\Queue\Job;

/**
 * Pushed onto the `import` queue by the Rust worker once it ran a custom playlist add/detach
 * job's chunks (`custom-playlist.items`): sends the batch's notification, as its `finally()` does.
 */
class CustomPlaylistItemsProcessed
{
    /**
     * @param  array{result: array{total: int, failed: int}, context: array{userId: int, completedTitle: string, completedBody: string, failedTitle: string}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $context = $data['context'];
        PlaylistService::finishCustomPlaylistBatch(
            $context['userId'],
            (int) $data['result']['failed'],
            (int) $data['result']['total'],
            $context['completedTitle'],
            $context['completedBody'],
            $context['failedTitle'],
        );

        $job->delete();
    }
}
