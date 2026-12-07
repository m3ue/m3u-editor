<?php

namespace App\Panel\PlaylistViewers;

use App\Models\User;
use App\Models\ViewerWatchProgress;
use App\Panel\PanelAction;

/**
 * Clear watch progress: every Continue Watching entry and live watch count of each viewer is
 * removed.
 */
class ClearViewerWatchProgress extends PanelAction
{
    use OwnsViewers;

    public const PATH = 'playlist-viewers/clear-progress';

    /**
     * @param  array<string, mixed>  $input
     * @return array{cleared: list<int>}
     */
    public function handle(User $user, array $input): array
    {
        $ids = array_map(intval(...), $this->ids($input));
        $this->ownViewers($user, $ids);
        ViewerWatchProgress::query()->whereIn('playlist_viewer_id', $ids)->delete();

        return ['cleared' => $ids];
    }
}
