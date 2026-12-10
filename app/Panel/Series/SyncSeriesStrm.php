<?php

namespace App\Panel\Series;

use App\Models\Series;
use App\Models\User;
use App\Panel\QueuedPanelAction;
use App\Services\RustWorker;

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
            app(RustWorker::class)->runFollowUps([['step' => 'series_strm', 'ids' => array_map(intval(...), $input['ids'])]]);

            return;
        }

        app(RustWorker::class)->runFollowUps([[
            'step' => 'series_strm',
            'all_playlists' => (bool) ($input['all_playlists'] ?? false),
            'playlist_id' => isset($input['playlist_id']) ? (int) $input['playlist_id'] : null,
            'user_id' => $user->id,
        ]]);
    }
}
