<?php

namespace App\Panel\Merges;

use App\Jobs\MergeChannels;
use App\Jobs\MergeEpisodes;
use App\Models\Group;
use App\Models\Playlist;
use App\Models\User;
use App\Panel\QueuedPanelAction;
use App\Services\PlaylistService;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Validator;

/**
 * Merge Same ID (live or VOD channels, optionally one group's) or Merge Series, with the
 * merge form's options (`PlaylistService::getMergeFormSchema()`), in the background.
 */
class MergeItems extends QueuedPanelAction
{
    public const PATH = 'merges/merge';

    protected function validated(User $user, array $input): array
    {
        $options = Validator::make($input, [
            'content_type' => ['required', 'in:live,vod,series'],
            'playlist_id' => ['required', 'integer'],
            'group_id' => ['sometimes', 'nullable', 'integer'],
            'failover_playlists' => ['sometimes', 'nullable', 'array'],
        ])->validate();
        $this->authorizedOne($user, $options['playlist_id'], Playlist::class);
        if (isset($options['group_id'])) {
            $this->authorizedOne($user, $options['group_id'], Group::class);
        }

        return $input;
    }

    public function queue(User $user, array $input): void
    {
        $failoverPlaylists = collect($input['failover_playlists'] ?? []);
        Bus::dispatch($input['content_type'] === 'series'
            ? new MergeEpisodes(
                user: $user,
                playlists: $failoverPlaylists,
                playlistId: (int) $input['playlist_id'],
                deactivateFailoverEpisodes: (bool) ($input['deactivate_failover_channels'] ?? false),
                forceCompleteRemerge: (bool) ($input['force_complete_remerge'] ?? false),
            )
            : new MergeChannels(
                user: $user,
                playlists: $failoverPlaylists,
                playlistId: (int) $input['playlist_id'],
                checkResolution: (bool) ($input['by_resolution'] ?? false),
                deactivateFailoverChannels: (bool) ($input['deactivate_failover_channels'] ?? false),
                forceCompleteRemerge: (bool) ($input['force_complete_remerge'] ?? false),
                preferCatchupAsPrimary: (bool) ($input['prefer_catchup_as_primary'] ?? false),
                groupId: isset($input['group_id']) ? (int) $input['group_id'] : null,
                weightedConfig: PlaylistService::buildMergeWeightedConfig($input),
                fallbackMergeConfig: PlaylistService::buildMergeFallbackConfig($input),
                contentType: $input['content_type'],
                mergeKey: $input['merge_key'] ?? 'stream_id',
            ));
    }
}
