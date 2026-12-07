<?php

namespace App\Panel\CustomPlaylists;

use App\Facades\SortFacade;
use App\Jobs\SyncPlexDvrJob;
use App\Models\Channel;
use App\Models\CustomPlaylist;
use App\Models\User;
use App\Panel\PanelAction;
use Illuminate\Support\Facades\Validator;

/**
 * Renumber Channels: numbers the selected channels inside the custom playlist only, in their
 * custom playlist order, from `start`.
 */
class RecountCustomPlaylist extends PanelAction
{
    public const PATH = 'custom-playlists/recount';

    /**
     * @param  array<string, mixed>  $input
     * @return array{recounted: int}
     */
    public function handle(User $user, array $input): array
    {
        $options = Validator::make($input, [
            'playlist' => ['required', 'integer'],
            'start' => ['required', 'integer'],
        ])->validate();
        /** @var CustomPlaylist $playlist */
        $playlist = $this->authorizedOne($user, $options['playlist'], CustomPlaylist::class);
        $ids = $this->owned($user, $input, Channel::class);

        SortFacade::bulkRecountCustomPlaylistChannels($playlist, Channel::query()->whereKey($ids)->get(['id']), (int) $options['start']);
        SyncPlexDvrJob::dispatchIfConfigured(trigger: 'custom_playlist_recount');

        return ['recounted' => count($ids)];
    }
}
