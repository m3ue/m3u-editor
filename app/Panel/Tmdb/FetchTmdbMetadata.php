<?php

namespace App\Panel\Tmdb;

use App\Jobs\FetchTmdbIds;
use App\Models\Category;
use App\Models\Group;
use App\Models\Playlist;
use App\Models\User;
use App\Panel\PanelAction;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Validator;
use Illuminate\Validation\Rule;

/**
 * Search TMDB for the enabled VOD channels ('vod') or series ('series') of playlists, or of
 * VOD groups or series categories ('groups'), and fetch their metadata, in the background.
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
            'scope' => ['required', Rule::in(['playlist', 'groups'])],
            'overwrite_existing' => ['sometimes', 'boolean'],
        ])->validate();
        $isVod = $options['type'] === 'vod';
        $overwrite = (bool) ($options['overwrite_existing'] ?? false);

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
