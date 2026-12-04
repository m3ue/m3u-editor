<?php

/**
 * The opt-in hand-off of the sync pipeline's Dynamic Groups phase to the Rust worker (it
 * collects each rule's TMDB ids), the callback that writes the groups with them, and the TMDB
 * rate limit both workers share.
 */

use App\Enums\Status;
use App\Enums\SyncRunPhase;
use App\Enums\SyncRunStatus;
use App\Jobs\RustWorker\DynamicGroupIdsCollected;
use App\Jobs\SyncDynamicGroups;
use App\Models\Channel;
use App\Models\DynamicGroup;
use App\Models\Playlist;
use App\Models\SyncRun;
use App\Models\User;
use App\Services\RustWorker;
use App\Services\SyncPipelineService;
use App\Services\TmdbService;
use App\Settings\GeneralSettings;
use Illuminate\Contracts\Queue\Job as QueueJob;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\DB;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Redis;

beforeEach(function () {
    Bus::fake();
    Http::preventStrayRequests();

    $this->user = User::factory()->create();
    $this->playlist = Playlist::factory()->for($this->user)->createQuietly([
        'status' => Status::Completed,
        'dynamic_groups_config' => [
            ['type' => 'vod', 'source' => 'trending', 'name' => 'Trending', 'enabled' => true, 'tmdb_params' => ['time_window' => 'day']],
            ['type' => 'vod', 'source' => 'popular', 'name' => 'Off', 'enabled' => false],
            ['type' => 'series', 'source' => 'popular', 'name' => '', 'enabled' => true],
            ['type' => 'series', 'source' => 'tmdb_network', 'name' => 'HBO', 'enabled' => true, 'tmdb_params' => ['network_id' => 49]],
        ],
    ]);
    $this->run = SyncRun::factory()->create([
        'playlist_id' => $this->playlist->id,
        'status' => SyncRunStatus::Running->value,
        'phases' => [SyncRunPhase::DynamicGroups->value, SyncRunPhase::SyncCompleted->value],
        'phase_statuses' => [],
        'context' => ['playlist_id' => $this->playlist->id],
        'finished_at' => null,
    ]);

    $settings = new GeneralSettings;
    $settings->tmdb_api_key = 'fake-api-key';
    $settings->tmdb_language = 'en-US';
    $settings->tmdb_rate_limit = 40;
    $settings->tmdb_confidence_threshold = 80;
    app()->instance(GeneralSettings::class, $settings);
    app()->instance(TmdbService::class, new TmdbService($settings));
});

it('lists the enabled, valid rules for the Rust worker by their index', function () {
    expect(SyncDynamicGroups::rustRules($this->playlist))->toBe([
        ['index' => 0, 'type' => 'vod', 'source' => 'trending', 'params' => ['time_window' => 'day']],
        ['index' => 3, 'type' => 'series', 'source' => 'tmdb_network', 'params' => ['network_id' => 49]],
    ]);
});

it('hands the Dynamic Groups phase to the Rust worker with the TMDB settings', function () {
    $this->mock(RustWorker::class, function ($mock) {
        $mock->shouldReceive('isEnabled')->andReturnTrue();
        $mock->shouldReceive('collectDynamicGroupIds')->once()->withArgs(
            fn (Playlist $playlist, array $tmdb, array $rules, array $context): bool => $tmdb === ['api_key' => 'fake-api-key', 'language' => 'en-US', 'rate_limit' => 40]
                && count($rules) === 2
                && $context === ['sync_run_id' => $this->run->id]
        );
    });

    app(SyncPipelineService::class)->dispatchPhase($this->run, SyncRunPhase::DynamicGroups);

    Bus::assertNotDispatched(SyncDynamicGroups::class);
});

it('writes the groups from the collected ids without calling TMDB', function () {
    $channel = Channel::factory()->create([
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'is_vod' => true,
        'enabled' => true,
        'tmdb_id' => '100',
    ]);
    $pipeline = Mockery::mock(SyncPipelineService::class);
    $pipeline->shouldReceive('completePhase')->once()->with($this->run->id, SyncRunPhase::DynamicGroups);
    app()->instance(SyncPipelineService::class, $pipeline);
    $job = Mockery::mock(QueueJob::class);
    $job->shouldReceive('delete')->once();

    (new DynamicGroupIdsCollected)->handle($job, [
        'playlist_id' => $this->playlist->id,
        'stage' => 'completed',
        'result' => ['ids' => ['0' => ['100', '200'], '3' => []]],
        'context' => ['sync_run_id' => $this->run->id],
    ]);

    $group = DynamicGroup::where('playlist_id', $this->playlist->id)->where('name', 'Trending')->firstOrFail();
    expect($group->enabled)->toBeTrue()
        ->and(DB::table('dynamic_group_items')->where('dynamic_group_id', $group->id)->pluck('item_id')->all())->toBe([$channel->id])
        ->and(DynamicGroup::where('playlist_id', $this->playlist->id)->where('name', 'Off')->value('enabled'))->toBeFalse();
});

it('keeps every rule\'s members and completes the phase when the Rust worker failed', function () {
    $pipeline = Mockery::mock(SyncPipelineService::class);
    $pipeline->shouldReceive('completePhase')->once()->with($this->run->id, SyncRunPhase::DynamicGroups);
    app()->instance(SyncPipelineService::class, $pipeline);
    $job = Mockery::mock(QueueJob::class);
    $job->shouldReceive('delete')->once();

    (new DynamicGroupIdsCollected)->handle($job, [
        'playlist_id' => $this->playlist->id,
        'stage' => 'failed',
        'result' => ['message' => 'timed out'],
        'context' => ['sync_run_id' => $this->run->id],
    ]);

    // Nothing was collected, so no enabled rule gets a group (a disabled one always has its row)
    Bus::assertNotDispatched(SyncDynamicGroups::class);
    expect(DynamicGroup::where('playlist_id', $this->playlist->id)->where('enabled', true)->count())->toBe(0);
});

it('takes its TMDB slots from the limit it shares with the Rust worker', function () {
    $this->mock(RustWorker::class, fn ($mock) => $mock->shouldReceive('isEnabled')->andReturnTrue());
    $connection = Mockery::mock();
    $connection->shouldReceive('command')->twice()->withArgs(
        fn (string $command, array $arguments): bool => $command === 'eval' && $arguments[2] === 'tmdb_requests:window' && $arguments[3] === 40
    )->andReturn(5, 0);
    Redis::shouldReceive('connection')->with('rust-worker')->andReturn($connection);
    Http::fake(['https://api.themoviedb.org/3/movie/popular*' => Http::response(['results' => [['id' => 7, 'title' => 'Seven']]])]);

    expect(app(TmdbService::class)->getPopularMovies())->toHaveCount(1);
});

it('hands a queued refresh outside the pipeline to the Rust worker, without a run', function () {
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('isEnabled')->andReturnTrue();
    $worker->shouldReceive('collectDynamicGroupIds')->once()->withArgs(fn (Playlist $playlist, array $tmdb, array $rules, array $context): bool => $playlist->is($this->playlist)
        && count($rules) === 2
        && $context === ['sync_run_id' => null]);
    app()->instance(RustWorker::class, $worker);

    $job = new SyncDynamicGroups(playlistId: $this->playlist->id);
    $job->setJob(Mockery::mock(QueueJob::class));
    $job->handle();

    expect(DynamicGroup::count())->toBe(0);
});

it('writes the groups from a refresh outside the pipeline without completing a phase', function () {
    $this->mock(SyncPipelineService::class)->shouldNotReceive('completePhase');
    $queueJob = Mockery::mock(QueueJob::class);
    $queueJob->shouldReceive('delete')->once();

    (new DynamicGroupIdsCollected)->handle($queueJob, [
        'playlist_id' => $this->playlist->id,
        'stage' => 'completed',
        'result' => ['ids' => ['0' => ['100'], '3' => []]],
        'context' => ['sync_run_id' => null],
    ]);

    expect(DynamicGroup::where('playlist_id', $this->playlist->id)->where('name', 'Trending')->value('enabled'))->toBeTrue();
});
