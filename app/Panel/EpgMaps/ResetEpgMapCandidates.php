<?php

namespace App\Panel\EpgMaps;

use App\Models\EpgMap;
use App\Models\User;
use App\Panel\PanelAction;
use Illuminate\Support\Facades\Validator;

/**
 * Reset Candidates: clears a stuck build's state and the map's candidate list.
 */
class ResetEpgMapCandidates extends PanelAction
{
    public const PATH = 'epg-maps/candidates/reset';

    /**
     * @param  array<string, mixed>  $input
     * @return array{reset: int}
     */
    public function handle(User $user, array $input): array
    {
        $id = Validator::make($input, ['map' => ['required', 'integer']])->validate()['map'];
        /** @var EpgMap $map */
        $map = $this->authorizedOne($user, $id, EpgMap::class);
        $map->update(['candidates_building' => false]);
        $map->candidates()->delete();

        return ['reset' => $map->id];
    }
}
