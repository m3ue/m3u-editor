<?php

namespace App\Panel\EpgMaps;

use App\Jobs\BuildEpgMapCandidatesJob;
use App\Models\User;
use App\Panel\PanelAction;
use Illuminate\Support\Facades\Bus;

/**
 * Build (or Rebuild) Candidates: the map's candidate list is cleared and scored again in the
 * background.
 */
class BuildEpgMapCandidates extends PanelAction
{
    use ReviewsEpgMap;

    public const PATH = 'epg-maps/candidates/build';

    /**
     * @param  array<string, mixed>  $input
     * @return array{building: int}
     */
    public function handle(User $user, array $input): array
    {
        $map = $this->reviewable($user, $input);
        $map->candidates()->delete();
        $map->update([
            'candidates_building' => true,
            'candidates_built_at' => now(),
            'candidates_progress' => 0,
        ]);
        Bus::dispatch(new BuildEpgMapCandidatesJob($map->id));

        return ['building' => $map->id];
    }
}
