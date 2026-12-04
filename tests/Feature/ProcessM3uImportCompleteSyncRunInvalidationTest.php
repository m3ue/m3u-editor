<?php

/**
 * Regression coverage for threshold-invalidated imports leaving their
 * correlated SyncRun stuck "running" with no finished_at, even though the
 * playlist and sync log already record the cancellation.
 *
 * The Rust worker's completion finds the sync invalidated and writes the canceled log;
 * App\Jobs\RustWorker\PlaylistImportCompleted then cancels it through
 * ProcessM3uImportComplete::markCanceled(), which must give the run a terminal
 * status and finished_at.
 */

use App\Enums\Status;
use App\Enums\SyncRunPhase;
use App\Enums\SyncRunStatus;
use App\Jobs\RustWorker\PlaylistImportCompleted;
use App\Models\Playlist;
use App\Models\SyncRun;
use App\Models\User;
use Illuminate\Contracts\Queue\Job as QueueJob;

it('terminates the correlated SyncRun when threshold invalidation cancels the import', function () {
    $user = User::factory()->create();
    $playlist = Playlist::withoutEvents(
        fn () => Playlist::factory()->for($user)->create(['xtream' => true])
    );

    $run = SyncRun::factory()->for($playlist)->create([
        'status' => SyncRunStatus::Running->value,
        'current_phase' => SyncRunPhase::Import->value,
        'phases' => [SyncRunPhase::Import->value],
        'phase_statuses' => [SyncRunPhase::Import->value => 'running'],
        'finished_at' => null,
    ]);
    $job = Mockery::mock(QueueJob::class);
    $job->shouldReceive('delete')->once();

    (new PlaylistImportCompleted)->handle($job, [
        'playlist_id' => $playlist->id,
        'batch_no' => 'new-batch-uuid',
        'result' => [
            'outcome' => 'canceled',
            'completed_in' => 1.0,
            'reason' => 'Removed channel count (2) exceeds the threshold (1)',
            'message' => 'Playlist Sync Invalidated: Removed channel count (2) exceeds the threshold (1)',
        ],
        'context' => [
            'queued_at' => microtime(true) - 5,
            'started_at' => microtime(true) - 5,
            'is_new' => false,
            'sync_run_id' => $run->id,
            'live_enabled' => true,
            'vod_enabled' => false,
            'series_categories' => [],
            'previous_series_batch_no' => null,
        ],
    ]);

    $run->refresh();

    expect($run->status)->toBe(SyncRunStatus::Failed->value)
        ->and($run->finished_at)->not->toBeNull()
        ->and($playlist->fresh()->status)->toBe(Status::Failed);
});
