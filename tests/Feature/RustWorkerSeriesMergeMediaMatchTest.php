<?php

/**
 * The opt-in hand-off of the sync pipeline's Series Merge and Media Source Match phases to the
 * Rust worker, and the handlers the worker queues back. The Rust side's merge and matching are
 * checked against MergeEpisodes and MediaSourceMatchService by the recorded parity runs.
 */

use App\Enums\SyncRunPhase;
use App\Enums\SyncRunStatus;
use App\Jobs\MergeEpisodes;
use App\Jobs\RustWorker\MediaSourcesMatched;
use App\Models\Playlist;
use App\Models\SyncRun;
use App\Models\User;
use App\Services\SyncPipelineService;
use Illuminate\Contracts\Queue\Job as QueueJob;
use Illuminate\Support\Facades\Bus;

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
