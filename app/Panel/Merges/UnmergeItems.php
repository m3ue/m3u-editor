<?php

namespace App\Panel\Merges;

use App\Jobs\UnmergeChannels;
use App\Jobs\UnmergeEpisodes;
use App\Models\Group;
use App\Models\Playlist;
use App\Models\User;
use App\Panel\QueuedPanelAction;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Validator;

/**
 * Unmerge Same ID (all the user's channels, one playlist's or one group's) or Unmerge Series
 * (episodes), in the background.
 */
class UnmergeItems extends QueuedPanelAction
{
    public const PATH = 'merges/unmerge';

    protected function validated(User $user, array $input): array
    {
        $options = Validator::make($input, [
            'content_type' => ['required', 'in:live,vod,series'],
            'playlist_id' => ['sometimes', 'nullable', 'integer'],
            'group_id' => ['sometimes', 'nullable', 'integer'],
            'reactivate_channels' => ['sometimes', 'boolean'],
        ])->validate();
        if (isset($options['playlist_id'])) {
            $this->authorizedOne($user, $options['playlist_id'], Playlist::class);
        }
        if (isset($options['group_id'])) {
            $this->authorizedOne($user, $options['group_id'], Group::class);
        }

        return $options;
    }

    public function queue(User $user, array $input): void
    {
        $playlistId = isset($input['playlist_id']) ? (int) $input['playlist_id'] : null;
        $reactivate = (bool) ($input['reactivate_channels'] ?? false);
        Bus::dispatch($input['content_type'] === 'series'
            ? new UnmergeEpisodes(user: $user, playlistId: $playlistId, reactivateEpisodes: $reactivate)
            : new UnmergeChannels(
                user: $user,
                playlistId: $playlistId,
                groupId: isset($input['group_id']) ? (int) $input['group_id'] : null,
                reactivateChannels: $reactivate,
            ));
    }
}
