<?php

/**
 * Provider account calls outside an import (a category's series import, a URL health check)
 * hand their calls to the Rust worker when it's enabled; the callbacks store what came back
 * as the PHP jobs do. The worker stores account status and profile refreshes itself (see its
 * playlist::profiles unit tests).
 */

use App\Jobs\CheckXtreamDnsHealth;
use App\Jobs\ProcessM3uImportSeriesEpisodes;
use App\Jobs\RustWorker\XtreamSeriesSynced;
use App\Jobs\SyncXtreamSeries;
use App\Models\Playlist;
use App\Models\Series;
use App\Models\User;
use App\Services\RustWorker;
use App\Services\XtreamService;
use Illuminate\Contracts\Queue\Job as QueueJob;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Http;

beforeEach(function () {
    Bus::fake();
    Http::fake();
    config(['cache.default' => 'array']);

    $this->user = User::factory()->create();
    $this->playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create([
        'xtream' => true,
        'profiles_enabled' => true,
        'xtream_config' => ['url' => 'http://provider.test', 'username' => 'user', 'password' => 'pass', 'output' => 'ts'],
    ]));
    $this->worker = function (string $name, Closure $check) {
        $mock = Mockery::mock(RustWorker::class)->makePartial();
        $mock->shouldReceive('isEnabled')->andReturnTrue();
        $mock->shouldReceive('push')->once()->withArgs(fn (string $job, array $data): bool => $job === $name && $check($data))->andReturn('id');
        app()->instance(RustWorker::class, $mock);
    };
    $this->queued = function (object $job): object {
        $job->setJob(Mockery::mock(QueueJob::class));

        return $job;
    };
    $this->callbackJob = function (): QueueJob {
        $job = Mockery::mock(QueueJob::class);
        $job->shouldReceive('delete')->once();

        return $job;
    };
});

it('hands a category\'s series import to the Rust worker and queues the enabled series\' episodes', function () {
    $series = Series::factory()->create(['user_id' => $this->user->id, 'playlist_id' => $this->playlist->id, 'enabled' => true]);
    $xtream = Mockery::mock(XtreamService::class);
    $xtream->shouldReceive('init')->andReturnSelf();
    $xtream->shouldReceive('rustConnection')->andReturn(['server' => 'http://provider.test', 'username' => 'user', 'password' => 'pass']);
    $xtream->shouldReceive('isRateLimited')->andReturnFalse();
    ($this->worker)('xtream.sync-series', fn (array $data): bool => $data['options']['source_category_id'] === 7
        && $data['options']['series'] === [11, 12]
        && $data['options']['import_all'] === false
        && $data['options']['category_id'] !== null);
    ($this->queued)(new SyncXtreamSeries(playlist: $this->playlist->id, catId: 7, catName: 'Drama | Shows', series: [11, 12]))->handle($xtream);

    (new XtreamSeriesSynced)->handle(($this->callbackJob)(), [
        'result' => ['enabled_series_ids' => [$series->id], 'rate_limited' => false, 'cooldown_started' => false, 'promoted_url' => null],
        'context' => ['playlist_id' => $this->playlist->id, 'category_id' => 7],
    ]);

    Bus::assertDispatched(ProcessM3uImportSeriesEpisodes::class, fn (ProcessM3uImportSeriesEpisodes $job): bool => $job->playlistSeries?->is($series));
});

it('hands a URL health check to the Rust worker', function () {
    $this->playlist->updateQuietly(['xtream_fallback_urls' => ['http://backup.test/']]);
    ($this->worker)('xtream.dns-health', fn (array $data): bool => $data['playlist_id'] === $this->playlist->id
        && $data['options']['urls'] === ['http://provider.test', 'http://backup.test']
        && $data['options']['primary_url'] === 'http://provider.test');
    ($this->queued)(new CheckXtreamDnsHealth($this->playlist->id))->handle();
});
