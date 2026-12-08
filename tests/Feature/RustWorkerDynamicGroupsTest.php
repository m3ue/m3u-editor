<?php

/**
 * The Dynamic Groups refreshes the editor queues on the Rust worker (it collects each rule's
 * TMDB ids and writes the groups with them), and the TMDB rate limit both share.
 */

use App\Enums\Status;
use App\Enums\SyncRunPhase;
use App\Enums\SyncRunStatus;
use App\Jobs\SyncDynamicGroups;
use App\Models\Playlist;
use App\Models\SyncRun;
use App\Models\User;
use App\Services\RustWorker;
use App\Services\TmdbService;
use App\Settings\GeneralSettings;
use Illuminate\Support\Facades\Bus;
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

it('queues one delayed Rust worker refresh for a burst of form saves', function () {
    SyncDynamicGroups::queueRefresh($this->playlist->id);
    SyncDynamicGroups::queueRefresh($this->playlist->id);

    expect(app(RustWorker::class)->pushed)->toBe([[
        'job' => 'playlist.refresh-dynamic-groups',
        'data' => ['playlist_id' => $this->playlist->id],
        'queue_suffix' => '',
        'delay_seconds' => SyncDynamicGroups::REFRESH_DELAY_SECONDS,
    ]]);

    // Once the waiting refresh is due, the next save queues another
    $this->travel(SyncDynamicGroups::REFRESH_DELAY_SECONDS + 1)->seconds();
    SyncDynamicGroups::queueRefresh($this->playlist->id);

    expect(app(RustWorker::class)->pushed)->toHaveCount(2);
});
