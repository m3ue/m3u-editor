<?php

namespace App\Panel\Playlists;

use App\Enums\Status;
use App\Jobs\ProcessVodChannels;
use App\Models\Playlist;
use App\Models\User;
use App\Panel\PanelAction;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Validator;

/**
 * Fetch the provider's VOD metadata for playlists' enabled VOD channels: only what's
 * missing, or every one again when overwriting.
 */
class ProcessPlaylistVod extends PanelAction
{
    public const PATH = 'playlists/process-vod';

    /**
     * @param  array<string, mixed>  $input
     * @return array{processing: list<int>}
     */
    public function handle(User $user, array $input): array
    {
        $overwrite = (bool) (Validator::make($input, [
            'overwrite_existing' => ['sometimes', 'boolean'],
        ])->validate()['overwrite_existing'] ?? false);

        $playlists = $this->authorized($user, $input, Playlist::class);
        foreach ($playlists as $playlist) {
            $playlist->update([
                'status' => Status::Processing,
                'progress' => 0,
            ]);
            Bus::dispatch(new ProcessVodChannels(playlist: $playlist, force: $overwrite));
        }

        return ['processing' => $playlists->modelKeys()];
    }
}
