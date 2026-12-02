<?php

namespace App\Jobs\RustWorker;

use App\Jobs\GenerateEpgCache;
use App\Models\Epg;
use App\Services\EpgCacheService;
use App\Services\RustWorker;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Log;
use Throwable;

/**
 * Pushed onto the `import` queue by the Rust worker's `epg.generate-cache` job once it has
 * written an EPG's channels.json and programmes.sqlite. Finishes the cache the way
 * EpgCacheService::cacheEpgData() and GenerateEpgCache do after their own parse, except that
 * DVR epg_programmes rows go back to the worker (`epg.populate-dvr`) when it is enabled.
 *
 * The worker pushes a raw `Class@method` payload, so this is a plain handler rather than a
 * queued job class, and it deletes its own queue job.
 */
class EpgCacheGenerated
{
    /**
     * @param  array{epg_id: int, stats: array{channels: int, programmes: int, date_count: int, date_range: array{min_date: ?string, max_date: ?string}, duplicates_removed: int}, context: array{has_dvr: bool, notify: bool, started_at: float}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $epg = Epg::find($data['epg_id']);
        if ($epg === null) {
            $job->delete();

            return;
        }

        $context = $data['context'];
        $stats = $data['stats'];
        $generator = new GenerateEpgCache($epg->uuid, notify: $context['notify']);

        // The same limits GenerateEpgCache sets for the DVR epg_programmes population
        ini_set('memory_limit', '2G');
        set_time_limit(0);

        if ($stats['duplicates_removed'] > 0) {
            Log::info("Removed {$stats['duplicates_removed']} exact duplicate programmes from EPG cache for {$epg->name}");
        }

        $cacheService = app(EpgCacheService::class);
        $rustWorker = app(RustWorker::class);
        $dvrInRust = $context['has_dvr'] && $rustWorker->isEnabled();

        try {
            $cacheService->finishCacheBuild($epg, $stats, $context['has_dvr'], populateDvr: ! $dvrInRust);

            // The DVR rows come from the store just written; EpgDvrProgrammesPopulated finishes the job
            if ($dvrInRust && ($storePath = $cacheService->getProgrammeStorePath($epg)) !== null) {
                $rustWorker->populateDvrProgrammes($epg, $storePath, $stats['programmes'], $context);
                $job->delete();

                return;
            }
            if ($dvrInRust) {
                $cacheService->populateDvrProgrammes($epg);
                $cacheService->finishDvrPopulation($epg);
            }
        } catch (Throwable $e) {
            Log::error("Failed to cache EPG data for {$epg->name}: {$e->getMessage()}");
            $generator->cacheFailed($epg);
            $job->delete();

            return;
        }

        $generator->cacheGenerated($epg, microtime(true) - $context['started_at']);
        $job->delete();
    }
}
