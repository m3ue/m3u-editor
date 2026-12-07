<?php

namespace App\Panel\Groups;

use App\Facades\SortFacade;
use App\Models\Group;
use App\Models\User;
use App\Panel\PanelAction;
use Illuminate\Support\Facades\Validator;

/**
 * Sort the channels of each selected group by `column` (title, name, stream id or channel
 * number, naturally, or VOD release date), `ASC` or `DESC`.
 */
class SortGroups extends PanelAction
{
    public const PATH = 'groups/sort';

    /**
     * @param  array<string, mixed>  $input
     * @return array{sorted: list<int>}
     */
    public function handle(User $user, array $input): array
    {
        $options = Validator::make($input, [
            'column' => ['required', 'in:title,name,stream_id,channel,release_date'],
            'sort' => ['required', 'in:ASC,DESC'],
        ])->validate();
        $groups = $this->authorized($user, $input, Group::class);

        foreach ($groups as $group) {
            $options['column'] === 'release_date'
                ? SortFacade::bulkSortGroupChannelsByReleaseDate($group, $options['sort'])
                : SortFacade::bulkSortGroupChannels($group, $options['sort'], $options['column']);
        }

        return ['sorted' => $groups->modelKeys()];
    }
}
