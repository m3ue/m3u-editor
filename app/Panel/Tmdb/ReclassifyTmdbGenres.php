<?php

namespace App\Panel\Tmdb;

use App\Models\Playlist;
use App\Models\User;
use App\Panel\QueuedPanelAction;
use App\Services\GenreGroupReclassifyService;
use Filament\Notifications\Notification;
use Illuminate\Support\Facades\Validator;

/**
 * Reclassify to TMDB Genres: moves a playlist's enabled VOD channels (`vod`) or series
 * (`series`) into the group or category of their TMDB genre, in the background, then tells
 * the user.
 */
class ReclassifyTmdbGenres extends QueuedPanelAction
{
    public const PATH = 'tmdb/reclassify';

    protected function validated(User $user, array $input): array
    {
        $validated = Validator::make($input, [
            'type' => ['required', 'in:vod,series'],
            'playlist_id' => ['required', 'integer'],
        ])->validate();
        $this->authorizedOne($user, $validated['playlist_id'], Playlist::class);

        return $validated;
    }

    public function queue(User $user, array $input): void
    {
        $playlist = Playlist::find($input['playlist_id']);
        if (! $playlist) {
            return;
        }

        $vod = $input['type'] === 'vod';
        $vod ? GenreGroupReclassifyService::reclassifyVodGroups($playlist) : GenreGroupReclassifyService::reclassifyCategories($playlist);

        Notification::make()
            ->success()
            ->title($vod ? __('Groups Reclassified') : __('Categories Reclassified'))
            ->body($vod
                ? __('Channels in non-genre-matching groups have been moved to Uncategorized.')
                : __('Series in non-genre-matching categories have been moved to Uncategorized.'))
            ->broadcast($user)
            ->sendToDatabase($user);
    }
}
