<?php

namespace App\Jobs\RustWorker;

use App\Jobs\UpdateXtreamStats;
use App\Models\Playlist;
use App\Models\PlaylistAlias;
use Illuminate\Contracts\Queue\Job;

/**
 * Pushed onto the `default` queue by the Rust worker once it called an account's userInfo()
 * for UpdateXtreamStats (`xtream.stats`): stores and caches the status, or clears the cache
 * entry after a failure so the next run retries, and starts the account's cooldown on a 429.
 */
class XtreamStatsFetched
{
    /**
     * @param  array{result: array{info: mixed, error: ?string, cooldown_started: bool, promoted_url: ?string}, context: array{type: string, id: int}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $context = $data['context'];
        $result = $data['result'];
        $playlist = $context['type'] === 'playlist' ? Playlist::find($context['id']) : PlaylistAlias::find($context['id']);
        if ($playlist !== null) {
            $stats = new UpdateXtreamStats($playlist);
            if ($result['cooldown_started']) {
                $stats->xtreamService($playlist, $context['type'])?->startRateLimitCooldown();
            }

            if ($result['error'] !== null) {
                $stats->fetchFailed($context['type'], $result['error']);
            } else {
                // `userInfo() ?: []`
                $info = $result['info'];
                $stats->storeStatus(is_array($info) ? $info : ($info ? (array) $info : []));
            }
        }

        $job->delete();
    }
}
