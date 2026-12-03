<?php

namespace App\Jobs\RustWorker;

use App\Enums\SyncRunPhase;
use App\Jobs\SyncSeriesStrmFiles;
use App\Jobs\SyncVodStrmFiles;
use App\Models\Playlist;
use App\Models\User;
use App\Services\SyncPipelineService;
use App\Settings\GeneralSettings;
use Filament\Notifications\Notification;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Log;

/**
 * Pushed onto the `import` queue by the Rust worker once it synced a playlist's VOD or series STRM
 * files and cleaned up after them (`playlist.sync-vod-strm`, `playlist.sync-series-strm`): runs
 * the rest of SyncVodStrmFiles' or SyncSeriesStrmFiles' cleanup job (media server refresh, notification, post-processes, phase completion). A failed
 * run is logged and its phase completed, so the sync moves on.
 */
class StrmFilesSynced
{
    /**
     * @param  array{playlist_id: int, kind: string, stage: string, result: array<string, mixed>, context: array{sync_run_id: int, completion_phase: string, notify?: bool}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $phase = SyncRunPhase::from($data['context']['completion_phase']);
        $runId = (int) $data['context']['sync_run_id'];

        if ($data['stage'] === 'failed') {
            Log::error('STRM Sync: Rust worker sync failed', ['playlist_id' => $data['playlist_id'], 'error' => $data['result']['message'] ?? null]);
            app(SyncPipelineService::class)->completePhase($runId, $phase);
            $job->delete();

            return;
        }

        $playlist = Playlist::find($data['playlist_id']);

        if ($data['kind'] === 'series') {
            // The per-series errors PHP's catch would have notified
            $user = $playlist !== null ? User::find($playlist->user_id) : null;
            foreach ($data['result']['errors'] ?? [] as $error) {
                if ($user !== null) {
                    Notification::make()
                        ->danger()
                        ->title("Error sync .strm files for series \"{$error['series_name']}\"")
                        ->body("Error: {$error['message']}")
                        ->broadcast($user)
                        ->sendToDatabase($user);
                }
            }

            (new SyncSeriesStrmFiles(
                notify: (bool) ($data['context']['notify'] ?? true),
                playlist_id: $data['playlist_id'],
                user_id: $playlist?->user_id,
                isCleanupJob: true,
                syncRunId: $runId,
                completionPhase: $phase,
            ))->finishSync(app(GeneralSettings::class));

            $job->delete();

            return;
        }

        (new SyncVodStrmFiles(
            notify: (bool) ($data['context']['notify'] ?? true),
            playlist_id: $data['playlist_id'],
            user_id: $playlist?->user_id,
            isCleanupJob: true,
            syncRunId: $runId,
            completionPhase: $phase,
        ))->finishSync(app(GeneralSettings::class));

        $job->delete();
    }
}
