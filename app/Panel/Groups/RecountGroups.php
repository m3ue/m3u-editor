<?php

namespace App\Panel\Groups;

use App\Facades\SortFacade;
use App\Models\Group;
use App\Models\User;
use App\Panel\PanelAction;
use Illuminate\Support\Facades\Validator;

/**
 * Renumber the channels of the selected groups from `start`, the groups in their sort order
 * (then name, then id), each group's channels by sort. `active_only` numbers only the enabled
 * channels.
 */
class RecountGroups extends PanelAction
{
    public const PATH = 'groups/recount';

    /**
     * @param  array<string, mixed>  $input
     * @return array{groups: int}
     */
    public function handle(User $user, array $input): array
    {
        $options = Validator::make($input, [
            'start' => ['required', 'integer'],
            'active_only' => ['sometimes', 'boolean'],
        ])->validate();
        $groups = $this->authorized($user, $input, Group::class);

        SortFacade::bulkRecountGroupsByOrder($groups, (int) $options['start'], (bool) ($options['active_only'] ?? false));

        return ['groups' => $groups->count()];
    }
}
