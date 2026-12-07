<?php

namespace App\Panel\Vod;

use App\Facades\SortFacade;
use App\Models\Playlist;
use App\Models\User;
use App\Panel\PanelAction;
use Illuminate\Support\Facades\Validator;
use Illuminate\Validation\Rule;

/**
 * Sort by Release Date: each playlist's VOD channels numbered newest (`DESC`) or oldest
 * (`ASC`) first.
 */
class SortVodByReleaseDate extends PanelAction
{
    public const PATH = 'vod/sort-release-date';

    /**
     * @param  array<string, mixed>  $input
     * @return array{sorted: list<int>}
     */
    public function handle(User $user, array $input): array
    {
        $options = Validator::make($input, ['sort' => ['required', Rule::in(['ASC', 'DESC'])]])->validate();
        $playlists = $this->authorized($user, $input, Playlist::class);
        foreach ($playlists as $playlist) {
            SortFacade::bulkSortPlaylistVodByReleaseDate($playlist, $options['sort']);
        }

        return ['sorted' => $playlists->modelKeys()];
    }
}
