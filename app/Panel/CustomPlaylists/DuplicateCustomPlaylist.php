<?php

namespace App\Panel\CustomPlaylists;

use App\Models\CustomPlaylist;
use App\Models\User;
use App\Panel\QueuedPanelAction;
use App\Services\RustWorker;
use Illuminate\Support\Facades\Validator;

/**
 * Duplicate: copies the custom playlist under a new name, in the background (the Rust
 * worker's `custom-playlist.duplicate`).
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
        app(RustWorker::class)->duplicateCustomPlaylist((int) $input['playlist'], $input['name']);
    }
}
