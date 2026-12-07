<?php

namespace App\Panel\PlaylistViewers;

use App\Models\User;
use App\Models\ViewerWatchProgress;
use App\Panel\PanelAction;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Validator;

/**
 * Mark watched or unwatched: a watched entry is completed at its full duration (its position
 * kept when the duration is unknown), an unwatched one restarts from the beginning.
 */
class MarkWatchProgress extends PanelAction
{
    use OwnsViewers;

    public const PATH = 'watch-progress/mark';

    /**
     * @param  array<string, mixed>  $input
     * @return array{marked: list<int>}
     */
    public function handle(User $user, array $input): array
    {
        $watched = (bool) Validator::make($input, ['watched' => ['required', 'boolean']])->validate()['watched'];
        $ids = array_map(intval(...), $this->ids($input));
        $viewers = ViewerWatchProgress::query()->whereKey($ids)->pluck('playlist_viewer_id', 'id');
        foreach ($ids as $id) {
            $viewers->has($id) || abort(404, 'ViewerWatchProgress not found.');
        }
        $this->ownViewers($user, array_values(array_unique(array_map(fn (int $id) => (int) $viewers[$id], $ids))));

        // DB::raw: one update setting each row's position from its own duration, which the
        // query builder can only express as an expression.
        ViewerWatchProgress::query()->whereKey($ids)->update($watched
            ? ['completed' => true, 'position_seconds' => DB::raw('COALESCE(duration_seconds, position_seconds)')]
            : ['completed' => false, 'position_seconds' => 0]);

        return ['marked' => $ids];
    }
}
