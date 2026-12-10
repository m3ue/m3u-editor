<?php

namespace App\Panel\Tmdb;

use App\Models\Category;
use App\Models\Channel;
use App\Models\Group;
use App\Models\Playlist;
use App\Models\Series;
use App\Models\User;
use App\Panel\PanelAction;
use App\Services\RustWorker;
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
        // FetchTmdbIds' lookup of a scope, on the worker
        $lookup = fn (array $scope): string => app(RustWorker::class)->runFollowUps([
            ['step' => 'tmdb_lookup', ...$scope, 'overwrite_existing' => $overwrite, 'user_id' => $user->id],
        ]);

        if ($options['scope'] === 'all') {
            $lookup([
                'all_vod_playlists' => $isVod,
                'all_series_playlists' => ! $isVod,
            ]);

            return ['fetching' => []];
        }

        if ($options['scope'] === 'items') {
            $ids = $this->owned($user, $input, $isVod ? Channel::class : Series::class);
            $lookup([
                'vod_channel_ids' => $isVod ? $ids : null,
                'series_ids' => $isVod ? null : $ids,
            ]);

            return ['fetching' => $ids];
        }

        if ($options['scope'] === 'groups') {
            $ids = $this->authorized($user, $input, $isVod ? Group::class : Category::class)->modelKeys();
            $lookup([
                'vod_group_ids' => $isVod ? $ids : null,
                'series_category_ids' => $isVod ? null : $ids,
            ]);

            return ['fetching' => $ids];
        }

        $playlists = $this->authorized($user, $input, Playlist::class);
        foreach ($playlists as $playlist) {
            $lookup([
                'vod_playlist_id' => $isVod ? $playlist->id : null,
                'series_playlist_id' => $isVod ? null : $playlist->id,
            ]);
        }

        return ['fetching' => $playlists->modelKeys()];
    }
}
