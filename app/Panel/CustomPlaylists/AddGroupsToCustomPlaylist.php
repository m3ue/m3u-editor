<?php

namespace App\Panel\CustomPlaylists;

use App\Jobs\AddGroupsToCustomPlaylist as AddGroupsJob;
use App\Models\Category;
use App\Models\CustomPlaylist;
use App\Models\Group;
use App\Models\User;
use App\Panel\QueuedPanelAction;
use Illuminate\Support\Arr;
use Illuminate\Support\Facades\Validator;

/**
 * Add to Custom Playlist for whole groups (`channel` or `vod`) or series categories
 * (`series`): every item in them joins the custom playlist, in the background.
 */
class AddGroupsToCustomPlaylist extends QueuedPanelAction
{
    public const PATH = 'custom-playlists/add-groups';

    protected function validated(User $user, array $input): array
    {
        $options = Validator::make($input, [
            'type' => ['required', 'in:channel,vod,series'],
            'playlist' => ['required', 'integer'],
            'mode' => ['sometimes', 'in:select,create,original'],
            'category' => ['sometimes', 'nullable', 'string'],
            'new_category' => ['sometimes', 'nullable', 'string'],
        ])->validate();
        $this->authorizedOne($user, $options['playlist'], CustomPlaylist::class);

        return [...$options, 'ids' => $this->owned($user, $input, $options['type'] === 'series' ? Category::class : Group::class)];
    }

    public function queue(User $user, array $input): void
    {
        AddGroupsJob::dispatch(
            userId: $user->id,
            groupIds: array_map(intval(...), $input['ids']),
            customPlaylistId: (int) $input['playlist'],
            data: Arr::except($input, ['ids', 'type']),
            type: $input['type'],
        );
    }
}
