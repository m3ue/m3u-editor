<?php

namespace App\Jobs\RustWorker;

use App\Jobs\SyncMediaServer;
use App\Models\MediaServerIntegration;
use Filament\Notifications\Notification;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Log;

/**
 * Pushed onto the `default` queue by the Rust worker once it synced an Emby/Jellyfin library
 * (`media-server.sync`): finishes SyncMediaServer (statuses, notifications, the follow-up
 * matching and metadata jobs) from the worker's stats.
 */
class MediaServerSynced
{
    /**
     * @param  array{result: array{stats: array<string, mixed>, target_deleted: bool, error: ?string, enabled_changed: bool}, context: array{integration_id: int, playlist_id: int}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        SyncMediaServer::finishFromRust($data['context']['integration_id'], $data['context']['playlist_id'], $data['result']);

        $job->delete();
    }

    /**
     * The worker's run itself failed (not a sync error it reported): SyncMediaServer::failed().
     *
     * @param  array{result: array{message: string}, context: array{integration_id: int, playlist_id: int}}  $data
     */
    public function failed(Job $job, array $data): void
    {
        $integration = MediaServerIntegration::find($data['context']['integration_id']);
        if ($integration) {
            $integration->update([
                'status' => 'failed',
                'progress' => 0,
                'movie_progress' => 0,
                'series_progress' => 0,
            ]);
            Notification::make()
                ->danger()
                ->title('Media Server Sync Failed')
                ->body("Sync job for {$integration->name} failed unexpectedly: {$data['result']['message']}")
                ->broadcast($integration->user)
                ->sendToDatabase($integration->user);
        }
        Log::error('SyncMediaServer: Job failed unexpectedly', [
            'integration_id' => $data['context']['integration_id'],
            'error' => $data['result']['message'],
        ]);

        $job->delete();
    }
}
