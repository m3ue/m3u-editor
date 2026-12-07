<?php

namespace App\Panel\Tmdb;

use App\Jobs\FetchTmdbIds;
use App\Models\Category;
use App\Models\Channel;
use App\Models\Group;
use App\Models\Playlist;
use App\Models\Series;
use App\Models\User;
use App\Panel\PanelAction;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Validator;
use Illuminate\Validation\Rule;

/**
 * Search TMDB for the enabled VOD channels ('vod') or series ('series') of playlists, of VOD
 * groups or series categories ('groups'), the selected VOD channels or series ('items'), or
 * all the user's playlists ('all', which takes no ids), and fetch their metadata, in the
 * background.
 */
class FetchTmdbMetadata extends PanelAction
{
    public const PATH = 'tmdb/fetch';

    /**
     * @param  array<string, mixed>  $input
     * @return array{fetching: list<int>}
     */
    public function handle(User $user, array $input): array
    {
        $options = Validator::make($input, [
            'type' => ['required', Rule::in(['vod', 'series'])],
            'scope' => ['required', Rule::in(['playlist', 'groups', 'items', 'all'])],
            'overwrite_existing' => ['sometimes', 'boolean'],
        ])->validate();
        $isVod = $options['type'] === 'vod';
        $overwrite = (bool) ($options['overwrite_existing'] ?? false);

        if ($options['scope'] === 'all') {
            Bus::dispatch(new FetchTmdbIds(
                allVodPlaylists: $isVod,
                allSeriesPlaylists: ! $isVod,
                overwriteExisting: $overwrite,
                user: $user,
            ));

            return ['fetching' => []];
        }

        if ($options['scope'] === 'items') {
            $ids = $this->owned($user, $input, $isVod ? Channel::class : Series::class);
            Bus::dispatch(new FetchTmdbIds(
                vodChannelIds: $isVod ? $ids : null,
                seriesIds: $isVod ? null : $ids,
                overwriteExisting: $overwrite,
                user: $user,
            ));

            return ['fetching' => $ids];
        }

        if ($options['scope'] === 'groups') {
            $ids = $this->authorized($user, $input, $isVod ? Group::class : Category::class)->modelKeys();
            Bus::dispatch(new FetchTmdbIds(
                overwriteExisting: $overwrite,
                user: $user,
                vodGroupIds: $isVod ? $ids : null,
                seriesCategoryIds: $isVod ? null : $ids,
            ));

            return ['fetching' => $ids];
        }

        $playlists = $this->authorized($user, $input, Playlist::class);
        foreach ($playlists as $playlist) {
            Bus::dispatch(new FetchTmdbIds(
                vodPlaylistId: $isVod ? $playlist->id : null,
                seriesPlaylistId: $isVod ? null : $playlist->id,
                overwriteExisting: $overwrite,
                user: $user,
            ));
        }

        return ['fetching' => $playlists->modelKeys()];
    }
}
