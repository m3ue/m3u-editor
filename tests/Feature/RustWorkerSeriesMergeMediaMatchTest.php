<?php

/**
 * The opt-in hand-off of the sync pipeline's Series Merge and Media Source Match phases to the
 * Rust worker, and the handlers the worker queues back. The Rust side's merge and matching are
 * checked against MergeEpisodes and MediaSourceMatchService by the recorded parity runs.
 */

use App\Enums\SyncRunPhase;
use App\Enums\SyncRunStatus;
use App\Jobs\CompleteSyncPhase;
use App\Jobs\MatchMediaServerSources;
use App\Jobs\MergeEpisodes;
use App\Jobs\RustWorker\MediaSourcesMatched;
use App\Jobs\RustWorker\PlaylistRulesRun;
use App\Models\Playlist;
use App\Models\SyncRun;
use App\Models\User;
use App\Services\RustWorker;
use App\Services\SyncPipelineService;
use Filament\Notifications\DatabaseNotification;
use Illuminate\Contracts\Queue\Job as QueueJob;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Notification;

beforeEach(function () {
    Bus::fake();

    $this->user = User::factory()->create();
    $this->failover = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create());
    $this->playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create([
        'auto_merge_config' => [
            'merge_series' => true,
            'failover_playlists' => [['playlist_failover_id' => $this->failover->id]],
        ],
    ]));
    $this->run = SyncRun::factory()->create([
        'playlist_id' => $this->playlist->id,
        'status' => SyncRunStatus::Running->value,
        'phases' => [SyncRunPhase::SeriesMerge->value, SyncRunPhase::MediaSourceMatch->value, SyncRunPhase::SyncCompleted->value],
        'phase_statuses' => [],
        'context' => ['playlist_id' => $this->playlist->id],
        'finished_at' => null,
    ]);
    $this->queueJob = function (): QueueJob {
        $job = Mockery::mock(QueueJob::class);
        $job->shouldReceive('delete')->once();

        return $job;
    };
});

it('hands the Series Merge phase to the Rust worker with the merge\'s playlists in priority order', function () {
    $this->mock(RustWorker::class, function ($mock) {
        $mock->shouldReceive('isEnabled')->andReturnTrue();
        $mock->shouldReceive('mergeSeries')->once()->withArgs(fn (Playlist $playlist, MergeEpisodes $merge, array $context): bool => $playlist->is($this->playlist)
            && $context === ['sync_run_id' => $this->run->id]
            && $merge->rustOptions() === [
                'user_id' => $this->user->id,
                'playlist_ids' => [$this->playlist->id, $this->failover->id],
                'deactivate_failover_episodes' => false,
                'force_complete_remerge' => false,
            ]);
    });

    app(SyncPipelineService::class)->dispatchPhase($this->run, SyncRunPhase::SeriesMerge);

    Bus::assertNotDispatched(MergeEpisodes::class);
});

it('keeps the PHP series merge when the Rust worker is off', function () {
    $this->mock(RustWorker::class, function ($mock) {
        $mock->shouldReceive('isEnabled')->andReturnFalse();
        $mock->shouldNotReceive('mergeSeries');
    });

    app(SyncPipelineService::class)->dispatchPhase($this->run, SyncRunPhase::SeriesMerge);

    Bus::assertChained([MergeEpisodes::class, CompleteSyncPhase::class]);
});

it('notifies and completes the Series Merge phase from the Rust worker\'s counts', function () {
    Notification::fake();

    (new PlaylistRulesRun)->handle(($this->queueJob)(), [
        'playlist_id' => $this->playlist->id,
        'kind' => 'series_merge',
        'result' => ['linked_series' => 3, 'processed_episodes' => 24, 'deactivated_episodes' => 5],
        'context' => ['sync_run_id' => $this->run->id],
    ]);

    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => str_contains(json_encode($notification->data), '3 series linked, 24 episode failover relationship(s) created or updated.')
        && str_contains(json_encode($notification->data), '5 failover episode(s) deactivated.'));
    Bus::assertDispatched(CompleteSyncPhase::class, fn (CompleteSyncPhase $job): bool => $job->phase === SyncRunPhase::SeriesMerge);
});

it('hands the Media Source Match phase to the Rust worker', function () {
    $this->mock(RustWorker::class, function ($mock) {
        $mock->shouldReceive('isEnabled')->andReturnTrue();
        $mock->shouldReceive('matchMediaSources')->once()->withArgs(fn (Playlist $playlist, array $context): bool => $playlist->is($this->playlist)
            && $context === ['sync_run_id' => $this->run->id]);
    });

    app(SyncPipelineService::class)->dispatchPhase($this->run, SyncRunPhase::MediaSourceMatch);

    Bus::assertNotDispatched(MatchMediaServerSources::class);
});

it('completes the Media Source Match phase whatever the Rust run\'s outcome', function (array $result) {
    $this->mock(SyncPipelineService::class, function ($mock) {
        $mock->shouldReceive('completePhase')->once()->with($this->run->id, SyncRunPhase::MediaSourceMatch);
    });

    (new MediaSourcesMatched)->handle(($this->queueJob)(), [
        'playlist_id' => $this->playlist->id,
        'kind' => 'media_source_match',
        'result' => $result,
        'context' => ['sync_run_id' => $this->run->id],
    ]);
})->with([
    'rebuilt' => [['rebuilt' => ['movies' => 2, 'episodes' => 5, 'changed' => true]]],
    'playlist gone' => [['rebuilt' => null]],
    'failed' => [['error' => 'connection refused']],
]);
