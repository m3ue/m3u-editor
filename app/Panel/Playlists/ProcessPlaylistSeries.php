<?php

namespace App\Panel\Playlists;

use App\Enums\Status;
use App\Models\Playlist;
use App\Models\User;
use App\Panel\PanelAction;
use App\Services\RustWorker;
use Illuminate\Support\Facades\Validator;

/**
 * Fetch the provider's series metadata for playlists' enabled series, optionally
 * overwriting what's there (episodes and seasons are always fetched).
 */
class ProcessPlaylistSeries extends PanelAction
{
    public const PATH = 'playlists/process-series';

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
                'series_progress' => 0,
            ]);
            app(RustWorker::class)->processSeriesMetadata(['playlist_id' => $playlist->id, 'user_id' => $playlist->user_id, 'overwrite_existing' => $overwrite, 'import' => true]);
        }

        return ['processing' => $playlists->modelKeys()];
    }
}
