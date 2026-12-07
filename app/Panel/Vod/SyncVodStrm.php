<?php

namespace App\Panel\Vod;

use App\Jobs\SyncVodStrmFiles;
use App\Models\Channel;
use App\Models\Playlist;
use App\Models\User;
use App\Panel\QueuedPanelAction;
use Illuminate\Support\Facades\Bus;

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
            Bus::dispatch(new SyncVodStrmFiles(channel_ids: array_map(intval(...), $input['ids'])));

            return;
        }

        Bus::dispatch(new SyncVodStrmFiles(playlist: Playlist::find($input['playlist_id'])));
    }
}
