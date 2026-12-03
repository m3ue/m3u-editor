<?php

namespace App\Jobs\RustWorker;

use App\Enums\SyncRunPhase;
use App\Jobs\CheckSeriesStrmProgress;
use App\Jobs\CheckVodStrmProgress;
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
 * the rest of SyncVodStrmFiles' or SyncSeriesStrmFiles' cleanup job (media server refresh,
 * notification, post-processes, phase completion when the pipeline queued it). A failed run is
 * logged and its phase completed, so the sync moves on.
 */
class StrmFilesSynced
{
    /**
     * @param  array{playlist_id: int, kind: string, stage: string, result: array<string, mixed>, context: array{sync_run_id: ?int, completion_phase: ?string, notify?: bool}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        // A sync queued outside the pipeline has neither
        $phase = SyncRunPhase::tryFrom((string) ($data['context']['completion_phase'] ?? ''));
        $runId = isset($data['context']['sync_run_id']) ? (int) $data['context']['sync_run_id'] : null;

        if ($data['stage'] === 'failed') {
            Log::error('STRM Sync: Rust worker sync failed', ['playlist_id' => $data['playlist_id'], 'error' => $data['result']['message'] ?? null]);
            if ($runId !== null && $phase !== null) {
                app(SyncPipelineService::class)->completePhase($runId, $phase);
            }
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

            // Outside the pipeline, the sync's auto-probe follows, as CheckSeriesStrmProgress queues it
            if ($runId === null) {
                (new CheckSeriesStrmProgress(currentOffset: 0, totalSeries: 0, playlist_id: $data['playlist_id']))->dispatchSeriesProbe();
            }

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

        // Outside the pipeline, the sync's auto-probe follows, as CheckVodStrmProgress queues it
        if ($runId === null) {
            (new CheckVodStrmProgress(currentOffset: 0, totalChannels: 0, playlist_id: $data['playlist_id']))->dispatchVodProbe();
        }

        $job->delete();
    }
}
