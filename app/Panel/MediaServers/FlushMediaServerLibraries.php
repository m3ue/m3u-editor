<?php

namespace App\Panel\MediaServers;

use App\Models\Category;
use App\Models\Channel;
use App\Models\Episode;
use App\Models\Group;
use App\Models\MediaServerIntegration;
use App\Models\Season;
use App\Models\Series;
use App\Models\User;
use App\Panel\PanelAction;
use App\Services\RustWorker;

/**
 * Flush media servers' libraries: every episode, season, series and category of the
 * integration's playlist goes, with its channels and groups that aren't custom, then the
 * status is reset and a fresh sync is queued.
 */
class FlushMediaServerLibraries extends PanelAction
{
    public const PATH = 'media-servers/flush';

    /**
     * @param  array<string, mixed>  $input
     * @return array{flushed: list<int>}
     */
    public function handle(User $user, array $input): array
    {
        $ids = $this->owned($user, $input, MediaServerIntegration::class);
        foreach ($ids as $id) {
            $integration = MediaServerIntegration::query()->findOrFail($id);
            $playlistId = $integration->playlist_id;
            if ($playlistId !== null) {
                Episode::where('playlist_id', $playlistId)->delete();
                Season::where('playlist_id', $playlistId)->delete();
                Series::where('playlist_id', $playlistId)->delete();
                Category::where('playlist_id', $playlistId)->delete();
                Channel::where('playlist_id', $playlistId)->where('is_custom', false)->delete();
                Group::where('playlist_id', $playlistId)->where('custom', false)->delete();
            }

            $integration->update([...ResetMediaServers::IDLE, 'sync_stats' => null]);

            // The worker skips it while a sync of this media server runs
            app(RustWorker::class)->syncMediaServer($id);
        }

        return ['flushed' => $ids];
    }
}
