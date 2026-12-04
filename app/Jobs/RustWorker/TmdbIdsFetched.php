<?php

namespace App\Jobs\RustWorker;

use App\Enums\SyncRunPhase;
use App\Jobs\FetchTmdbIds;
use App\Models\User;
use App\Services\SyncPipelineService;
use Filament\Notifications\Notification;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Log;

/**
 * Pushed onto the `import` queue by the Rust worker once it looked up TMDB ids for a
 * FetchTmdbIds run (`playlist.fetch-tmdb-ids`): sends the completion notification the batch's
 * finally() sent (a run the size of a batch always reports, a smaller one when asked to),
 * reclassifies the touched playlists' genre groups, then completes the sync pipeline phase or
 * runs the job's post-completion jobs. A failed run notifies; a pipeline phase still completes
 * instead of stalling, and a batch-sized run still runs what follows, as the batch's finally()
 * did.
 */
class TmdbIdsFetched
{
    /**
     * @param  array{playlist_id: int, stage: string, result: array<string, mixed>, context: array{sync_run_id: int|null, completion_phase: string|null, batched: bool, send_completion_notification: bool, user_id: int|null, vod_playlist_ids?: array<int>, series_playlist_ids?: array<int>, post_completion?: string|null}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $context = $data['context'];
        $phase = filled($context['completion_phase'] ?? null) ? SyncRunPhase::from($context['completion_phase']) : null;
        $user = $context['user_id'] ? User::find($context['user_id']) : null;
        $failed = $data['stage'] === 'failed';

        if ($failed) {
            Log::error('FetchTmdbIds: Rust worker lookup failed', ['playlist_id' => $data['playlist_id'], 'error' => $data['result']['message'] ?? null]);
            if ($user !== null) {
                Notification::make()
                    ->danger()
                    ->title('TMDB Metadata Fetch Failed')
                    ->body('An error occurred while fetching TMDB metadata: '.($data['result']['message'] ?? 'unknown error'))
                    ->broadcast($user)
                    ->sendToDatabase($user);
            }
        } elseif ($context['batched'] || $context['send_completion_notification']) {
            FetchTmdbIds::notifyBatchCompleted($user, [
                'found' => (int) $data['result']['found'],
                'not_found' => (int) $data['result']['not_found'],
                'skipped' => (int) $data['result']['skipped'],
                'errors' => (int) $data['result']['errors'],
            ]);
        }

        // A pipeline phase's run covers its one playlist
        $isVodPhase = $phase === SyncRunPhase::VodTmdb;
        FetchTmdbIds::reclassifyGroupsForPlaylistIds(
            $context['vod_playlist_ids'] ?? ($phase !== null && $isVodPhase ? [$data['playlist_id']] : []),
            $context['series_playlist_ids'] ?? ($phase !== null && ! $isVodPhase ? [$data['playlist_id']] : []),
        );

        if ($context['sync_run_id'] && $phase !== null) {
            app(SyncPipelineService::class)->completePhase((int) $context['sync_run_id'], $phase);
        } elseif (filled($context['post_completion'] ?? null) && (! $failed || $context['batched'])) {
            Bus::chain(unserialize(base64_decode((string) $context['post_completion'])))->dispatch();
        }

        $job->delete();
    }
}
