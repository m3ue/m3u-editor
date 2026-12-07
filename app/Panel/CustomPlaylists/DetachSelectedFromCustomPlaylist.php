<?php

namespace App\Panel\CustomPlaylists;

use App\Jobs\DetachItemsFromCustomPlaylist;
use App\Models\Channel;
use App\Models\CustomPlaylist;
use App\Models\Series;
use App\Models\User;
use App\Panel\QueuedPanelAction;
use Illuminate\Support\Facades\Validator;

/**
 * Detach Selected (bulk): takes the items out of the custom playlist in the background.
 */
class DetachSelectedFromCustomPlaylist extends QueuedPanelAction
{
    public const PATH = 'custom-playlists/detach-items';

    protected function validated(User $user, array $input): array
    {
        $options = Validator::make($input, [
            'type' => ['required', 'in:channel,vod,series'],
            'playlist' => ['required', 'integer'],
        ])->validate();
        $this->authorizedOne($user, $options['playlist'], CustomPlaylist::class);

        return [...$options, 'ids' => $this->owned($user, $input, $options['type'] === 'series' ? Series::class : Channel::class)];
    }

    public function queue(User $user, array $input): void
    {
        DetachItemsFromCustomPlaylist::dispatch(
            userId: $user->id,
            itemIds: array_map(intval(...), $input['ids']),
            customPlaylistId: (int) $input['playlist'],
            type: $input['type'],
        );
    }
}
