<?php

namespace App\Panel\Playlists;

use App\Jobs\DuplicatePlaylist;
use App\Models\Playlist;
use App\Models\User;
use App\Panel\PanelAction;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Validator;

/**
 * Copy a playlist under a new name, in the background (the Rust worker makes the copy and
 * App\Jobs\RustWorker\PlaylistDuplicated notifies).
 */
class DuplicatePlaylists extends PanelAction
{
    public const PATH = 'playlists/duplicate';

    /**
     * @param  array<string, mixed>  $input
     * @return array{duplicating: int}
     */
    public function handle(User $user, array $input): array
    {
        $name = Validator::make($input, [
            'name' => ['required', 'string'],
        ])->validate()['name'];

        $playlist = $this->authorized($user, $input, Playlist::class)->firstOrFail();
        Bus::dispatch(new DuplicatePlaylist($playlist, $name));

        return ['duplicating' => $playlist->id];
    }
}
