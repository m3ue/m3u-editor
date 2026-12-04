<?php

namespace App\Jobs\RustWorker;

use App\Jobs\GenerateEpgCache;
use App\Models\Epg;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Log;

/**
 * Pushed onto the `import` queue when the Rust worker's `epg.generate-cache` job fails
 * permanently, or its `epg.populate-dvr` job fails: fails the cache (GenerateEpgCache::cacheFailed()).
 */
class EpgCacheGenerationFailed
{
    /**
     * @param  array{epg_id: int, error: string, context: array{has_dvr: bool, notify: bool, started_at: float}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $epg = Epg::find($data['epg_id']);
        if ($epg !== null) {
            Log::error("Failed to cache EPG data for {$epg->name}: {$data['error']}");
            (new GenerateEpgCache($epg->uuid, notify: $data['context']['notify']))->cacheFailed($epg);
        }

        $job->delete();
    }
}
