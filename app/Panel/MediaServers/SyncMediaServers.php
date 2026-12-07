<?php

namespace App\Panel\MediaServers;

use App\Jobs\SyncMediaServer;
use App\Models\MediaServerIntegration;
use App\Models\User;
use App\Panel\PanelAction;

/**
 * Start a sync of media servers: each is marked processing with its progress back at 0,
 * then its `SyncMediaServer` job is queued.
 */
class SyncMediaServers extends PanelAction
{
    public const PATH = 'media-servers/sync';

    /**
     * @param  array<string, mixed>  $input
     * @return array{syncing: list<int>}
     */
    public function handle(User $user, array $input): array
    {
        $ids = $this->owned($user, $input, MediaServerIntegration::class);
        foreach ($ids as $id) {
            MediaServerIntegration::query()->findOrFail($id)->update([
                'status' => 'processing',
                'progress' => 0,
                'movie_progress' => 0,
                'series_progress' => 0,
            ]);
            SyncMediaServer::dispatch($id);
        }

        return ['syncing' => $ids];
    }
}
