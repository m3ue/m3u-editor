<?php

namespace App\Panel\Bouquets;

use App\Models\Bouquet;
use App\Models\User;
use App\Panel\PanelAction;

/**
 * Clean up missing: each bouquet's selections that no longer resolve to a group or category on
 * its target are removed.
 */
class CleanUpBouquets extends PanelAction
{
    public const PATH = 'bouquets/clean-up';

    /**
     * @param  array<string, mixed>  $input
     * @return array{removed: list<string>}
     */
    public function handle(User $user, array $input): array
    {
        $ids = $this->owned($user, $input, Bouquet::class);
        $bouquets = Bouquet::query()->findMany($ids)->keyBy('id');

        $removed = [];
        foreach ($ids as $id) {
            /** @var Bouquet $bouquet */
            $bouquet = $bouquets[$id];
            $removed = [...$removed, ...$bouquet->staleSelectionNames()];
            $bouquet->removeStaleSelectionNames();
        }

        return ['removed' => array_values(array_unique($removed))];
    }
}
