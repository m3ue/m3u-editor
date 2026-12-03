<?php

namespace App\Jobs\RustWorker;

use App\Jobs\BuildEpgMapCandidatesJob;
use App\Models\EpgMap;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Log;

/**
 * Pushed onto the `default` queue by the Rust worker once it built an EPG map's review
 * candidates (`epg.build-map-candidates`): marks the review ready and notifies, as
 * BuildEpgMapCandidatesJob does. A failed build clears the building flag so the UI stops
 * waiting.
 */
class EpgMapCandidatesBuilt
{
    /**
     * @param  array{result: array{reviewed: int}, context: array{map_id: int}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $map = EpgMap::find($data['context']['map_id']);
        if ($map !== null) {
            BuildEpgMapCandidatesJob::completed($map);
        }

        $job->delete();
    }

    /**
     * @param  array{result: array{message: string}, context: array{map_id: int}}  $data
     */
    public function failed(Job $job, array $data): void
    {
        Log::error("Rust worker EPG map candidate build failed for map {$data['context']['map_id']}: {$data['result']['message']}");
        EpgMap::whereKey($data['context']['map_id'])->update(['candidates_building' => false]);
        $job->delete();
    }
}
