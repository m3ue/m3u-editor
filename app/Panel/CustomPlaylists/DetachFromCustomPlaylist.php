<?php

namespace App\Panel\CustomPlaylists;

use App\Models\Channel;
use App\Models\CustomPlaylist;
use App\Models\Series;
use App\Models\User;
use App\Panel\PanelAction;
use Illuminate\Support\Facades\Validator;

/**
 * Detach (row): takes the items out of the custom playlist and off its groups (channels and
 * VOD) or categories (series) right away.
 */
class DetachFromCustomPlaylist extends PanelAction
{
    public const PATH = 'custom-playlists/detach';

    /**
     * @param  array<string, mixed>  $input
     * @return array{detached: int}
     */
    public function handle(User $user, array $input): array
    {
        $options = Validator::make($input, [
            'type' => ['required', 'in:channel,vod,series'],
            'playlist' => ['required', 'integer'],
        ])->validate();
        /** @var CustomPlaylist $playlist */
        $playlist = $this->authorizedOne($user, $options['playlist'], CustomPlaylist::class);
        $series = $options['type'] === 'series';
        $ids = $this->owned($user, $input, $series ? Series::class : Channel::class);

        $tags = $series ? $playlist->categoryTags()->get() : $playlist->groupTags()->get();
        $detached = 0;
        foreach (($series ? Series::query() : Channel::query())->whereKey($ids)->get() as $item) {
            $item->detachTags($tags);
            $detached += $series ? $playlist->series()->detach($item->id) : $playlist->channels()->detach($item->id);
        }

        return ['detached' => $detached];
    }
}
