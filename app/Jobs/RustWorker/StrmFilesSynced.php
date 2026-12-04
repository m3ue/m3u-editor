<?php

namespace App\Jobs\RustWorker;

use App\Enums\SyncRunPhase;
use App\Jobs\ProbeStreams;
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
     * @param  array{playlist_id: int, kind: string, stage: string, result: array<string, mixed>, context: array{sync_run_id: ?int, completion_phase: ?string, notify?: bool, channel_ids?: ?list<int>, series_ids?: ?list<int>}}  $data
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

            // A selection finishes as the sync action did: refresh, notification, no playlist
            // post-processes or probe
            $seriesIds = $data['context']['series_ids'] ?? null;
            (new SyncSeriesStrmFiles(
                notify: (bool) ($data['context']['notify'] ?? true),
                playlist_id: $seriesIds === null ? $data['playlist_id'] : null,
                user_id: $playlist?->user_id,
                series_ids: $seriesIds,
                syncRunId: $runId,
                completionPhase: $phase,
            ))->finishSync(app(GeneralSettings::class));

            // Outside the pipeline, a playlist's sync is followed by its auto-probe
            if ($runId === null && $seriesIds === null && $playlist?->auto_probe_vod_streams) {
                dispatch(new ProbeStreams(playlistId: $playlist->id, isSeriesProbe: true));
            }

            $job->delete();

            return;
        }

        $channelIds = $data['context']['channel_ids'] ?? null;
        (new SyncVodStrmFiles(
            notify: (bool) ($data['context']['notify'] ?? true),
            playlist_id: $channelIds === null ? $data['playlist_id'] : null,
            user_id: $playlist?->user_id,
            channel_ids: $channelIds,
            syncRunId: $runId,
            completionPhase: $phase,
        ))->finishSync(app(GeneralSettings::class));

        // Outside the pipeline, a playlist's sync is followed by its auto-probe
        if ($runId === null && $channelIds === null && $playlist?->auto_probe_vod_streams) {
            dispatch(new ProbeStreams(playlistId: $playlist->id, isSeriesProbe: false));
        }

        $job->delete();
    }
}
