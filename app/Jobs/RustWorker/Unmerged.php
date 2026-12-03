<?php

namespace App\Jobs\RustWorker;

use App\Jobs\UnmergeChannels;
use App\Jobs\UnmergeEpisodes;
use App\Models\User;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Log;

/**
 * Pushed onto the `default` queue by the Rust worker once it unmerged channels or episodes
 * (`unmerge`): sends the PHP job's completion notification.
 */
class Unmerged
{
    /**
     * @param  array{result: array{reactivated: int}, context: array{job: string, user_id: int, playlist_id: mixed, group_id?: mixed}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $context = $data['context'];
        $user = User::find($context['user_id']);
        if ($user !== null) {
            $unmerge = $context['job'] === UnmergeEpisodes::class
                ? new UnmergeEpisodes($user, $context['playlist_id'])
                : new UnmergeChannels($user, $context['playlist_id'], $context['group_id'] ?? null);
            $unmerge->sendCompletionNotification((int) $data['result']['reactivated']);
        }

        $job->delete();
    }

    /**
     * @param  array{result: array{message: string}, context: array{job: string}}  $data
     */
    public function failed(Job $job, array $data): void
    {
        Log::error("Rust worker {$data['context']['job']} run failed: {$data['result']['message']}");
        $job->delete();
    }
}
