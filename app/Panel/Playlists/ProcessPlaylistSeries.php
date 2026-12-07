<?php

namespace App\Panel\Playlists;

use App\Enums\Status;
use App\Jobs\ProcessM3uImportSeries;
use App\Models\Playlist;
use App\Models\User;
use App\Panel\PanelAction;
use Illuminate\Support\Facades\Bus;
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
            Bus::dispatch(new ProcessM3uImportSeries($playlist, force: true, overwriteExisting: $overwrite));
        }

        return ['processing' => $playlists->modelKeys()];
    }
}
