<?php

namespace App\Panel\Tmdb;

use App\Models\Playlist;
use App\Models\User;
use App\Panel\QueuedPanelAction;
use App\Services\RustWorker;
use Illuminate\Support\Facades\Validator;

/**
 * Reclassify to TMDB Genres: moves a playlist's enabled VOD channels (`vod`) or series
 * (`series`) into the group or category of their TMDB genre, in the background, then tells
 * the user.
 */
class ReclassifyTmdbGenres extends QueuedPanelAction
{
    public const PATH = 'tmdb/reclassify';

    protected function validated(User $user, array $input): array
    {
        $validated = Validator::make($input, [
            'type' => ['required', 'in:vod,series'],
            'playlist_id' => ['required', 'integer'],
        ])->validate();
        $this->authorizedOne($user, $validated['playlist_id'], Playlist::class);

        return $validated;
    }

    public function queue(User $user, array $input): void
    {
        // The Rust worker reclassifies and notifies (`tmdb.reclassify`)
        app(RustWorker::class)->push('tmdb.reclassify', [
            'kind' => $input['type'],
            'playlist_id' => (int) $input['playlist_id'],
            'user_id' => $user->id,
        ]);
    }
}
