<?php

namespace App\Panel\Playlists;

use App\Enums\Status;
use App\Models\Playlist;
use App\Models\User;
use App\Panel\PanelAction;
use App\Services\RustWorker;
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
            app(RustWorker::class)->processVodMetadata($playlist->id, force: $overwrite);
        }

        return ['processing' => $playlists->modelKeys()];
    }
}
