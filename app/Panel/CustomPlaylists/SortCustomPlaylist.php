<?php

namespace App\Panel\CustomPlaylists;

use App\Facades\SortFacade;
use App\Models\Channel;
use App\Models\CustomPlaylist;
use App\Models\User;
use App\Panel\PanelAction;
use Illuminate\Support\Facades\Validator;

/**
 * Sort Alpha: orders the selected channels inside the custom playlist only, by a whitelisted
 * column.
 */
class SortCustomPlaylist extends PanelAction
{
    public const PATH = 'custom-playlists/sort';

    /**
     * @param  array<string, mixed>  $input
     * @return array{sorted: int}
     */
    public function handle(User $user, array $input): array
    {
        $options = Validator::make($input, [
            'playlist' => ['required', 'integer'],
            'column' => ['required', 'in:title,name,stream_id,channel'],
            'sort' => ['required', 'in:ASC,DESC'],
        ])->validate();
        /** @var CustomPlaylist $playlist */
        $playlist = $this->authorizedOne($user, $options['playlist'], CustomPlaylist::class);
        $ids = $this->owned($user, $input, Channel::class);

        SortFacade::bulkSortAlphaCustomPlaylistChannels($playlist, Channel::query()->whereKey($ids)->get(['id']), $options['sort'], $options['column']);

        return ['sorted' => count($ids)];
    }
}
