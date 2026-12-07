<?php

namespace App\Panel\CustomPlaylists;

use App\Jobs\DuplicateCustomPlaylist as DuplicateCustomPlaylistJob;
use App\Models\CustomPlaylist;
use App\Models\User;
use App\Panel\QueuedPanelAction;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Validator;

/**
 * Duplicate: copies the custom playlist under a new name, in the background.
 */
class DuplicateCustomPlaylist extends QueuedPanelAction
{
    public const PATH = 'custom-playlists/duplicate';

    protected function validated(User $user, array $input): array
    {
        $options = Validator::make($input, [
            'playlist' => ['required', 'integer'],
            'name' => ['required', 'string'],
        ])->validate();
        $this->authorizedOne($user, $options['playlist'], CustomPlaylist::class);

        return $options;
    }

    public function queue(User $user, array $input): void
    {
        $playlist = CustomPlaylist::find($input['playlist']);
        if ($playlist) {
            Bus::dispatch(new DuplicateCustomPlaylistJob($playlist, $input['name']));
        }
    }
}
