<?php

namespace App\Jobs\RustWorker;

use App\Jobs\QueueEpisodePrefetch;
use App\Models\Episode;
use App\Services\SeriesFailoverLinker;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Log;
use Throwable;

/**
 * Pushed onto the `default` queue by the Rust app when it serves an episode stream whose
 * playback side effects still live in PHP: linking the episode to its series' failover
 * series (SeriesFailoverLinker::repairEpisode()), or prefetching the next episodes into the
 * cache (QueueEpisodePrefetch::dispatchForPlayback()). Each keeps its own cooldown.
 */
class EpisodePlaybackRequested
{
    /**
     * @param  array{action: 'repair_failovers'|'prefetch', episode_id: int}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $episode = Episode::find((int) $data['episode_id']);

        if ($episode) {
            try {
                match ($data['action']) {
                    'repair_failovers' => app(SeriesFailoverLinker::class)->repairEpisode($episode),
                    'prefetch' => QueueEpisodePrefetch::dispatchForPlayback($episode),
                };
            } catch (Throwable $e) {
                Log::warning('Episode playback side effect failed', [
                    'episode_id' => $episode->id,
                    'action' => $data['action'],
                    'error' => $e->getMessage(),
                ]);
            }
        }

        $job->delete();
    }
}
