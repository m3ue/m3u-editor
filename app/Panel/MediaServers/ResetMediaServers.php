<?php

namespace App\Panel\MediaServers;

use App\Models\MediaServerIntegration;
use App\Models\User;
use App\Panel\PanelAction;

/**
 * Reset media servers' sync status so they can be synced again: the status goes back to
 * idle and the progress and totals to 0.
 */
class ResetMediaServers extends PanelAction
{
    public const PATH = 'media-servers/reset';

    /**
     * The columns a reset puts back.
     */
    public const IDLE = [
        'status' => 'idle',
        'progress' => 0,
        'movie_progress' => 0,
        'series_progress' => 0,
        'total_movies' => 0,
        'total_series' => 0,
    ];

    /**
     * @param  array<string, mixed>  $input
     * @return array{reset: list<int>}
     */
    public function handle(User $user, array $input): array
    {
        $ids = $this->owned($user, $input, MediaServerIntegration::class);
        foreach ($ids as $id) {
            MediaServerIntegration::query()->findOrFail($id)->update(self::IDLE);
        }

        return ['reset' => $ids];
    }
}
