<?php

namespace App\Panel\Playlists;

use App\Models\Playlist;
use App\Models\User;
use App\Panel\PanelAction;

/**
 * Permanently delete every series of playlists (their seasons and episodes go with them).
 */
class PurgePlaylistSeries extends PanelAction
{
    public const PATH = 'playlists/purge-series';

    /**
     * @param  array<string, mixed>  $input
     * @return array{purged: int}
     */
    public function handle(User $user, array $input): array
    {
        $purged = 0;
        foreach ($this->authorized($user, $input, Playlist::class) as $playlist) {
            $purged += $playlist->series()->delete();
        }

        return ['purged' => $purged];
    }
}
