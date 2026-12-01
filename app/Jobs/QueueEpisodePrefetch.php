<?php

namespace App\Jobs;

use App\Models\Episode;
use App\Services\CachedContentDispatchService;
use Illuminate\Contracts\Queue\ShouldBeUniqueUntilProcessing;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Support\Facades\Cache;

/**
 * Playback prefetch: queue cache downloads for the episodes after one that
 * just started playing. Dispatched from the Xtream series stream route so
 * the play request itself never waits on it.
 */
class QueueEpisodePrefetch implements ShouldBeUniqueUntilProcessing, ShouldQueue
{
    use Queueable;

    /**
     * Repeat plays (and player Range retries) of the same episode inside
     * this window queue nothing new.
     */
    private const int THROTTLE_SECONDS = 600;

    public $tries = 1;

    public function __construct(
        public int $episodeId,
    ) {}

    /**
     * Queue the prefetch for `$episode` when its playlist has it on, at most
     * once per episode per throttle window.
     */
    public static function dispatchForPlayback(Episode $episode): void
    {
        if ((int) ($episode->playlist?->cache_prefetch_episodes ?? 0) < 1
            || ! app(CachedContentDispatchService::class)->isEnabled()) {
            return;
        }

        if (! Cache::add("cache-prefetch:episode:{$episode->id}", true, self::THROTTLE_SECONDS)) {
            return;
        }

        static::dispatch($episode->id);
    }

    public function uniqueId(): string
    {
        return (string) $this->episodeId;
    }

    public function handle(CachedContentDispatchService $service): void
    {
        $episode = Episode::find($this->episodeId);
        if ($episode === null) {
            return;
        }

        $service->prefetchUpcomingEpisodes($episode);
    }
}
