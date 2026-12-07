<?php

namespace App\Panel\CustomPlaylists;

use App\Jobs\AddItemsToCustomPlaylist;
use App\Models\Channel;
use App\Models\CustomPlaylist;
use App\Models\Series;
use App\Models\User;
use App\Panel\QueuedPanelAction;
use Illuminate\Support\Arr;
use Illuminate\Support\Facades\Validator;

/**
 * Add to Custom Playlist: the selected channels, VOD or series (`type`) added to one of the
 * user's custom playlists, under an existing, new or their original group (`mode`), in the
 * background.
 */
class AddToCustomPlaylist extends QueuedPanelAction
{
    public const PATH = 'custom-playlists/add-items';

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

        return [...$options, 'ids' => $this->owned($user, $input, $options['type'] === 'series' ? Series::class : Channel::class)];
    }

    public function queue(User $user, array $input): void
    {
        AddItemsToCustomPlaylist::dispatch(
            userId: $user->id,
            itemIds: array_map(intval(...), $input['ids']),
            customPlaylistId: (int) $input['playlist'],
            data: Arr::except($input, ['ids', 'type']),
            type: $input['type'],
        );
    }
}
