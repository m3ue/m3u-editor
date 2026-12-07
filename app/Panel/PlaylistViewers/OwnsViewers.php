<?php

namespace App\Panel\PlaylistViewers;

use App\Models\PlaylistViewer;
use App\Models\User;

/**
 * Viewers as the Playlist Viewers list scopes them: only those of the user's own playlists
 * (admins included), whatever their playlist's type.
 */
trait OwnsViewers
{
    /**
     * Checks each of `$viewerIds` belongs to one of the user's playlists: a missing viewer is
     * a 404, another user's a 403, the first in order deciding.
     *
     * @param  list<int>  $viewerIds
     */
    protected function ownViewers(User $user, array $viewerIds, string $missing = 'PlaylistViewer not found.'): void
    {
        $viewers = PlaylistViewer::query()->whereKey($viewerIds)->with('viewerable')->get()->keyBy('id');
        foreach ($viewerIds as $id) {
            $viewer = $viewers->get($id) ?? abort(404, $missing);
            abort_unless((int) $viewer->viewerable?->getAttribute('user_id') === $user->id, 403, 'This action is unauthorized.');
        }
    }
}
