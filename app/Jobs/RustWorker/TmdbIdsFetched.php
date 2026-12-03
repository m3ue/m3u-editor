<?php

namespace App\Jobs\RustWorker;

use App\Enums\SyncRunPhase;
use App\Jobs\FetchTmdbIds;
use App\Models\User;
use App\Services\SyncPipelineService;
use Filament\Notifications\Notification;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Log;

/**
 * Pushed onto the `import` queue by the Rust worker once it looked up a playlist's TMDB ids for
 * a sync pipeline phase (`playlist.fetch-tmdb-ids`): sends the completion notification the
 * batch's finally() sends, reclassifies genre groups and completes the phase. A failed run
 * notifies and completes the phase instead of stalling it.
 */
class TmdbIdsFetched
{
    /**
     * @param  array{playlist_id: int, stage: string, result: array<string, mixed>, context: array{sync_run_id: int, completion_phase: string, batched: bool, send_completion_notification: bool, user_id: int|null}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $context = $data['context'];
        $phase = SyncRunPhase::from($context['completion_phase']);
        $user = $context['user_id'] ? User::find($context['user_id']) : null;

        if ($data['stage'] === 'failed') {
            Log::error('FetchTmdbIds: Rust worker lookup failed', ['playlist_id' => $data['playlist_id'], 'error' => $data['result']['message'] ?? null]);
            if ($user !== null) {
                Notification::make()
                    ->danger()
                    ->title('TMDB Metadata Fetch Failed')
                    ->body('An error occurred while fetching TMDB metadata: '.($data['result']['message'] ?? 'unknown error'))
                    ->broadcast($user)
                    ->sendToDatabase($user);
            }
        } else {
            $stats = [
                'found' => (int) $data['result']['found'],
                'not_found' => (int) $data['result']['not_found'],
                'skipped' => (int) $data['result']['skipped'],
                'errors' => (int) $data['result']['errors'],
            ];
            // A batch always reports when it finishes; a single job only when asked to
            if ($context['batched'] || $context['send_completion_notification']) {
                FetchTmdbIds::notifyBatchCompleted($user, $stats);
            }
        }

        $isVod = $phase === SyncRunPhase::VodTmdb;
        FetchTmdbIds::reclassifyGroupsForPlaylistIds(
            $isVod ? [$data['playlist_id']] : [],
            $isVod ? [] : [$data['playlist_id']],
        );

        app(SyncPipelineService::class)->completePhase((int) $context['sync_run_id'], $phase);

        $job->delete();
    }
}
