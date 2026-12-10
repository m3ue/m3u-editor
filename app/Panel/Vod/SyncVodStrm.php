<?php

namespace App\Panel\Vod;

use App\Models\Channel;
use App\Models\Playlist;
use App\Models\User;
use App\Panel\QueuedPanelAction;
use App\Services\RustWorker;

/**
 * Sync VOD .strm files: the selected VOD channels (`ids`, a run per playlist as each owner's),
 * or one playlist's (`playlist_id`), in the background.
 */
class SyncVodStrm extends QueuedPanelAction
{
    public const PATH = 'vod/sync-strm';

    protected function validated(User $user, array $input): array
    {
        return $this->scope($user, $input, Channel::class);
    }

    public function queue(User $user, array $input): void
    {
        if (array_key_exists('ids', $input)) {
            app(RustWorker::class)->runFollowUps([['step' => 'vod_strm', 'ids' => array_map(intval(...), $input['ids'])]]);

            return;
        }

        app(RustWorker::class)->runFollowUps([['step' => 'vod_strm', 'playlist_id' => Playlist::find($input['playlist_id'])?->id]]);
    }
}
