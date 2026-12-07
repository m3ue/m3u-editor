<?php

namespace App\Panel\Playlists;

use App\Models\Playlist;
use App\Models\User;
use App\Panel\PanelAction;
use App\Services\EpgCacheService;

/**
 * The Channels page's Undo EPG Map: clears the EPG channel of every live channel of a
 * playlist, and the playlist's cached EPG file.
 */
class UnmapPlaylistEpg extends PanelAction
{
    public const PATH = 'playlists/unmap-epg';

    /**
     * @param  array<string, mixed>  $input
     * @return array{unmapped: int}
     */
    public function handle(User $user, array $input): array
    {
        $unmapped = 0;
        foreach ($this->authorized($user, $input, Playlist::class) as $playlist) {
            $unmapped += $playlist->live_channels()->update(['epg_channel_id' => null]);
            EpgCacheService::clearPlaylistEpgCacheFile($playlist);
        }

        return ['unmapped' => $unmapped];
    }
}
