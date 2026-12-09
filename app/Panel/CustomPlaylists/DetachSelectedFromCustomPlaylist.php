<?php

namespace App\Panel\CustomPlaylists;

use App\Models\Channel;
use App\Models\CustomPlaylist;
use App\Models\Series;
use App\Models\User;
use App\Panel\QueuedPanelAction;
use App\Services\RustWorker;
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
        app(RustWorker::class)->editCustomPlaylist('detach-items', $user->id, (int) $input['playlist'], $input['ids'], [], $input['type']);
    }
}
