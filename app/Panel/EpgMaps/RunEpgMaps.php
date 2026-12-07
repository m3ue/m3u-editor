<?php

namespace App\Panel\EpgMaps;

use App\Enums\Status;
use App\Jobs\MapPlaylistChannelsToEpg;
use App\Jobs\Middleware\SkipIfSyncReset;
use App\Models\EpgMap;
use App\Models\User;
use App\Panel\PanelAction;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Validator;

/**
 * Run Now and Restart Now: each EPG map runs again. A run skips the maps already pending or
 * processing; a restart (`restart`) stops the run in flight first and clears its `processing`
 * claim, so a run that died without finishing can start again.
 */
class RunEpgMaps extends PanelAction
{
    public const PATH = 'epg-maps/run';

    /**
     * @param  array<string, mixed>  $input
     * @return array{started: list<int>}
     */
    public function handle(User $user, array $input): array
    {
        $restart = (bool) (Validator::make($input, ['restart' => ['sometimes', 'boolean']])->validate()['restart'] ?? false);
        $started = [];
        foreach ($this->authorized($user, $input, EpgMap::class) as $map) {
            if (! $restart && in_array($map->status, [Status::Processing, Status::Pending], true)) {
                continue;
            }
            if ($restart) {
                // The old run's queued jobs are skipped, so they don't keep mapping beside this one
                SkipIfSyncReset::recordReset($map);
            }
            $map->update([
                'status' => Status::Processing,
                'progress' => 0,
                'processing' => false,
            ]);
            Bus::dispatch(new MapPlaylistChannelsToEpg(
                epg: $map->epg_id,
                playlist: $map->playlist_id,
                epgMapId: $map->id,
            ));
            $started[] = $map->id;
        }

        return ['started' => $started];
    }
}
