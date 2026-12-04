<?php

namespace App\Jobs\RustWorker;

use App\Jobs\GenerateEpgCache;
use App\Models\Epg;
use App\Services\EpgCacheService;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Log;

/**
 * Pushed onto the `import` queue by the Rust worker's `epg.populate-dvr` job once it has
 * written an EPG's DVR epg_programmes rows. Completes the cache's progress and, unless the rows
 * were repopulated on their own (the epg:populate-dvr command), finishes the cache build.
 */
class EpgDvrProgrammesPopulated
{
    /**
     * @param  array{epg_id: int, inserted: int, skipped: int, context: array{has_dvr: bool, notify: bool, started_at: float, standalone?: bool}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $epg = Epg::find($data['epg_id']);
        if ($epg !== null) {
            Log::debug("EPG programmes populated for DVR: {$data['inserted']} inserted, {$data['skipped']} skipped", [
                'epg_id' => $epg->id,
                'epg_name' => $epg->name,
            ]);

            app(EpgCacheService::class)->finishDvrPopulation($epg);
            if (! ($data['context']['standalone'] ?? false)) {
                (new GenerateEpgCache($epg->uuid, notify: $data['context']['notify']))
                    ->cacheGenerated($epg, microtime(true) - $data['context']['started_at']);
            }
        }

        $job->delete();
    }
}
