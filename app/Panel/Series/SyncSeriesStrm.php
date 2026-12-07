<?php

namespace App\Panel\Series;

use App\Jobs\SyncSeriesStrmFiles;
use App\Models\Series;
use App\Models\User;
use App\Panel\QueuedPanelAction;
use Illuminate\Support\Facades\Bus;

/**
 * Sync Series .strm files: the selected series (`ids`, a run per playlist as each owner's),
 * one playlist's (`playlist_id`), or all the user's (`all_playlists`), in the background.
 */
class SyncSeriesStrm extends QueuedPanelAction
{
    public const PATH = 'series/sync-strm';

    protected function validated(User $user, array $input): array
    {
        return $this->scope($user, $input, Series::class);
    }

    public function queue(User $user, array $input): void
    {
        if (array_key_exists('ids', $input)) {
            Bus::dispatch(new SyncSeriesStrmFiles(series_ids: array_map(intval(...), $input['ids'])));

            return;
        }

        Bus::dispatch(new SyncSeriesStrmFiles(
            all_playlists: (bool) ($input['all_playlists'] ?? false),
            playlist_id: isset($input['playlist_id']) ? (int) $input['playlist_id'] : null,
            user_id: $user->id,
        ));
    }
}
