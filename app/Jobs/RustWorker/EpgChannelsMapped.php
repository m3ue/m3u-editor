<?php

namespace App\Jobs\RustWorker;

use App\Jobs\MapEpgToChannelsComplete;
use App\Jobs\MapPlaylistChannelsToEpg;
use App\Jobs\Middleware\SkipIfSyncReset;
use App\Models\Epg;
use App\Models\EpgMap;
use Carbon\Carbon;
use Exception;
use Illuminate\Contracts\Queue\Job;

/**
 * Pushed onto the `import` queue by the Rust worker once it mapped an EPG map's channels
 * (`epg.map-channels`): queues MapEpgToChannelsComplete, guarded like the rest of the mapping
 * chain. When the run failed, fails the map as the chain's `catch()` does.
 */
class EpgChannelsMapped
{
    /**
     * @param  array{result: array{mapped: int}, context: array{epg_id: int, map_id: int, batch_no: string, channel_count: int, start: string, queued_at: float}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $context = $data['context'];
        $epg = Epg::find($context['epg_id']);
        if ($epg !== null) {
            [$complete] = (new SkipIfSyncReset(EpgMap::class, $context['map_id'], (float) $context['queued_at']))->guard([
                new MapEpgToChannelsComplete($epg, 0, $context['channel_count'], (int) $data['result']['mapped'], $context['batch_no'], Carbon::parse($context['start'])),
            ]);
            dispatch($complete)->onConnection('redis')->onQueue('import');
        }

        $job->delete();
    }

    /**
     * @param  array{result: array{message: string}, context: array{epg_id: int, map_id: int}}  $data
     */
    public function failed(Job $job, array $data): void
    {
        $epg = Epg::find($data['context']['epg_id']);
        $map = EpgMap::find($data['context']['map_id']);
        if ($epg !== null && $map !== null) {
            MapPlaylistChannelsToEpg::mappingFailed($epg, $map, new Exception($data['result']['message']));
        }

        $job->delete();
    }
}
