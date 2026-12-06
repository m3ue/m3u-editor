<?php

namespace App\Panel\Playlists;

use App\Models\Playlist;
use App\Models\User;
use Illuminate\Database\Eloquent\Collection;
use Illuminate\Support\Facades\Gate;
use Illuminate\Support\Facades\Validator;

trait LoadsPlaylists
{
    /**
     * The playlists named by `ids`, in that order, once each is one the user may update.
     *
     * @param  array<string, mixed>  $input
     * @return Collection<int, Playlist>
     */
    private function playlists(User $user, array $input): Collection
    {
        $ids = Validator::make($input, [
            'ids' => ['required', 'array', 'min:1'],
            'ids.*' => ['required', 'integer', 'distinct'],
        ])->validate()['ids'];

        $found = Playlist::query()->whereKey($ids)->get()->keyBy('id');
        $playlists = new Collection;
        foreach ($ids as $id) {
            $playlist = $found->get($id) ?? abort(404, 'Playlist not found.');
            Gate::forUser($user)->authorize('update', $playlist);
            $playlists->push($playlist);
        }

        return $playlists;
    }
}
