<?php

/**
 * The opt-in hand-off of the sync pipeline's Series Metadata phase to the Rust worker, and the
 * callback that completes or fails it. The Rust side's writes are checked against the PHP jobs
 * by the recorded parity runs against a fake Xtream panel.
 */

use App\Enums\Status;
use App\Enums\SyncRunPhase;
use App\Enums\SyncRunStatus;
use App\Jobs\CheckSeriesImportProgress;
use App\Jobs\ProcessM3uImportSeriesEpisodes;
use App\Jobs\RustWorker\SeriesMetadataFetched;
use App\Models\Category;
use App\Models\Playlist;
use App\Models\Series;
use App\Models\SyncRun;
use App\Models\User;
use App\Services\RustWorker;
use App\Services\SyncPipelineService;
use App\Services\XtreamService;
use App\Settings\GeneralSettings;
use Illuminate\Contracts\Queue\Job as QueueJob;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Notification;

beforeEach(function () {
    Bus::fake();
    Notification::fake();

    $this->user = User::factory()->create();
    $this->playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create([
        'xtream' => true,
        'xtream_config' => ['url' => 'http://provider.test', 'username' => 'user', 'password' => 'pass'],
        'preserve_series_metadata' => true,
    ]));
    $category = Category::factory()->create(['user_id' => $this->user->id, 'playlist_id' => $this->playlist->id]);
    Series::factory()->count(2)->create([
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'category_id' => $category->id,
        'enabled' => true,
        'last_metadata_fetch' => null,
    ]);
    $this->run = SyncRun::factory()->create([
        'playlist_id' => $this->playlist->id,
        'status' => SyncRunStatus::Running->value,
        'phases' => [SyncRunPhase::SeriesMetadata->value, SyncRunPhase::SyncCompleted->value],
        'phase_statuses' => [],
        'context' => ['playlist_id' => $this->playlist->id],
        'finished_at' => null,
    ]);
    $this->callback = function (string $stage, array $result): void {
        $job = Mockery::mock(QueueJob::class);
        $job->shouldReceive('delete')->once();

        (new SeriesMetadataFetched)->handle($job, [
            'playlist_id' => $this->playlist->id,
            'stage' => $stage,
            'result' => $result,
            'context' => ['sync_run_id' => $this->run->id, 'total' => 2, 'notify' => true, 'overwrite_existing' => false, 'sync_stream_files' => false, 'started_at' => microtime(true)],
        ]);
    };
});

it('hands the series batches of a sync run to the Rust worker', function () {
    $this->mock(RustWorker::class, function ($mock) {
        $mock->shouldReceive('isEnabled')->andReturnTrue();
        $mock->shouldReceive('fetchSeriesMetadata')->once()->withArgs(
            fn (Playlist $playlist, array $options, array $context): bool => $options['total'] === 2
                && $options['preserve_series_metadata'] === true
                && $context['sync_run_id'] === $this->run->id
                && $context['total'] === 2
        );
    });

    (new ProcessM3uImportSeriesEpisodes(playlist_id: $this->playlist->id, user_id: $this->user->id, syncRunId: $this->run->id))
        ->handle(app(GeneralSettings::class));

    Bus::assertNotDispatched(ProcessM3uImportSeriesEpisodes::class);
});

it('keeps the PHP batches of a run handled inline, outside the sync pipeline', function () {
    $this->partialMock(RustWorker::class, fn ($mock) => $mock->shouldReceive('isEnabled')->andReturnTrue());

    (new ProcessM3uImportSeriesEpisodes(playlist_id: $this->playlist->id, user_id: $this->user->id))
        ->handle(app(GeneralSettings::class));

    Bus::assertChained([ProcessM3uImportSeriesEpisodes::class, CheckSeriesImportProgress::class]);
});

it('completes the phase and the playlist when every series was fetched', function () {
    $pipeline = Mockery::mock(SyncPipelineService::class);
    $pipeline->shouldReceive('completePhase')->once()->with($this->run->id, SyncRunPhase::SeriesMetadata);
    app()->instance(SyncPipelineService::class, $pipeline);

    ($this->callback)('completed', ['processed' => 2, 'failed_series' => null, 'rate_limited' => false, 'cooldown_started' => false, 'promoted_url' => null]);

    expect($this->playlist->fresh()->status)->toBe(Status::Completed)
        ->and($this->playlist->fresh()->series_progress)->toEqual(100);
});

it('fails the run with the series that could not be fetched', function () {
    ($this->callback)('completed', ['processed' => 1, 'failed_series' => ['id' => 42, 'name' => 'Lost'], 'rate_limited' => false, 'cooldown_started' => false, 'promoted_url' => null]);

    expect($this->run->fresh()->status)->toBe(SyncRunStatus::Failed->value)
        ->and($this->playlist->fresh()->errors)->toContain('Series metadata fetch failed for series 42 (Lost)');
});

it('records the cooldown and fails the run when the account is rate limited', function () {
    ($this->callback)('completed', ['processed' => 0, 'failed_series' => null, 'rate_limited' => true, 'cooldown_started' => true, 'promoted_url' => null]);

    expect($this->run->fresh()->status)->toBe(SyncRunStatus::Failed->value)
        ->and(app(XtreamService::class)->init(playlist: $this->playlist)->isRateLimited())->toBeTrue();
});
