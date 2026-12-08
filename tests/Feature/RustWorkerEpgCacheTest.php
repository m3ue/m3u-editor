<?php

/**
 * The hand-off of GenerateEpgCache's XMLTV parse to the Rust worker, and the handlers the worker
 * queues back (App\Jobs\RustWorker). The Rust build itself is covered by rust-worker's own
 * tests and the epg-cache parity suite.
 */

use App\Enums\Status;
use App\Jobs\GenerateEpgCache;
use App\Jobs\RustWorker\EpgCacheGenerated;
use App\Jobs\RustWorker\EpgCacheGenerationFailed;
use App\Jobs\RustWorker\EpgDvrProgrammesPopulated;
use App\Models\Epg;
use App\Models\User;
use App\Services\EpgCacheService;
use App\Services\RustWorker;
use Filament\Notifications\DatabaseNotification;
use Illuminate\Contracts\Queue\Job as QueueJob;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Notification;
use Illuminate\Support\Facades\Redis;
use Illuminate\Support\Facades\Storage;

beforeEach(function () {
    Bus::fake();
    Notification::fake();
    Storage::fake('local');

    $this->guidePath = base_path('tests/Fixtures/epg-cache-parity/guide.xml');
    $this->epg = Epg::factory()->for(User::factory())->createQuietly([
        'url' => $this->guidePath,
        'uploads' => null,
        'is_cached' => true,
        'cache_progress' => 100,
    ]);
    $this->cacheDir = "epg-cache/{$this->epg->uuid}/v2";
});

it('hands the cache parse to the Rust worker without touching the cache files', function () {
    Storage::disk('local')->put("{$this->cacheDir}/metadata.json", '{"stale":true}');
    $this->mock(RustWorker::class, function ($mock) {
        $mock->shouldReceive('runPostProcesses');
        $mock->shouldReceive('generateEpgCache')->once()->withArgs(
            fn (Epg $epg, string $file, string $cacheRoot, array $plan, bool $notify) => $epg->is($this->epg)
                && $file === $this->guidePath
                && $cacheRoot === Storage::disk('local')->path("epg-cache/{$this->epg->uuid}")
                && $plan['progress_ceiling'] === 99
                && $plan['has_dvr'] === false
                && $notify === true
        )->andReturn('job-id');
    });

    (new GenerateEpgCache($this->epg->uuid, notify: true))->handle(app(EpgCacheService::class));

    $epg = $this->epg->fresh();
    expect($epg->status)->toBe(Status::Processing)
        ->and($epg->processing_phase)->toBe('cache')
        ->and($epg->is_cached)->toBeFalse()
        ->and($epg->cache_progress)->toEqual(0)
        // The worker clears the files itself, under its per-EPG build lock
        ->and(Storage::disk('local')->get("{$this->cacheDir}/metadata.json"))->toBe('{"stale":true}');
});

it('fails the cache without a hand-off when the XMLTV file is missing', function () {
    $this->epg->updateQuietly(['url' => '/nonexistent/guide.xml']);

    (new GenerateEpgCache($this->epg->uuid))->handle(app(EpgCacheService::class));

    expect($this->epg->fresh()->status)->toBe(Status::Failed)
        ->and(app(RustWorker::class)->pushed)->toBe([]);
});

it('pushes the cache job with the app timezone and build plan', function () {
    config(['services.rust_worker.queue' => 'rust']);
    $connection = Mockery::mock();
    Redis::shouldReceive('connection')->with('rust-worker')->andReturn($connection);
    $connection->shouldReceive('command')->once()->withArgs(function (string $command, array $parameters): bool {
        $payload = json_decode($parameters[7], true);

        return $command === 'eval'
            && $parameters[2] === 'queues:{rust}'
            && $payload['job'] === 'epg.generate-cache'
            && $payload['data']['uuid'] === $this->epg->uuid
            && $payload['data']['timezone'] === date_default_timezone_get()
            && $payload['data']['cache_root'] === '/cache/root'
            && $payload['data']['progress_ceiling'] === 60
            && $payload['data']['total_channels'] === 7
            && $payload['data']['context'] === ['has_dvr' => true, 'notify' => false, 'started_at' => 1.5];
    });

    (new RustWorker)->generateEpgCache($this->epg, '/data/guide.xml', '/cache/root', [
        'has_dvr' => true,
        'progress_ceiling' => 60,
        'total_channels' => 7,
        'total_programmes' => 100,
    ], false, 1.5);
});

it('finishes the cache the worker built', function () {
    Storage::disk('local')->put("{$this->cacheDir}/channels.json", '{"a":{"id":"a","display_name":"A","icon":"","lang":"en"}}');
    $this->epg->updateQuietly(['status' => Status::Processing, 'processing_phase' => 'cache', 'is_cached' => false]);
    $job = Mockery::mock(QueueJob::class);
    $job->shouldReceive('delete')->once();

    (new EpgCacheGenerated)->handle($job, [
        'epg_id' => $this->epg->id,
        'stats' => [
            'channels' => 1,
            'programmes' => 12,
            'date_count' => 2,
            'date_range' => ['min_date' => '2026-01-01', 'max_date' => '2026-01-02'],
            'duplicates_removed' => 1,
        ],
        'context' => ['has_dvr' => false, 'notify' => true, 'started_at' => microtime(true) - 3],
    ]);

    $epg = $this->epg->fresh();
    $metadata = json_decode(Storage::disk('local')->get("{$this->cacheDir}/metadata.json"), true);
    expect($epg->status)->toBe(Status::Completed)
        ->and($epg->is_cached)->toBeTrue()
        ->and($epg->cache_progress)->toEqual(100)
        ->and($epg->processing_phase)->toBeNull()
        ->and($epg->cache_time)->toBeGreaterThanOrEqual(3)
        ->and($epg->channel_count)->toBe(1)
        ->and($epg->programme_count)->toBe(12)
        ->and($metadata['total_programmes'])->toBe(12)
        ->and($metadata['programme_date_range'])->toBe(['min_date' => '2026-01-01', 'max_date' => '2026-01-02']);
    Notification::assertSentTo($epg->user, DatabaseNotification::class);
});

it('fails the cache like the PHP build when the worker reports a failure', function () {
    $this->epg->updateQuietly(['status' => Status::Processing, 'processing_phase' => 'cache', 'is_cached' => false]);
    $job = Mockery::mock(QueueJob::class);
    $job->shouldReceive('delete')->once();

    (new EpgCacheGenerationFailed)->handle($job, [
        'epg_id' => $this->epg->id,
        'error' => 'No such file or directory (os error 2)',
        'context' => ['has_dvr' => false, 'notify' => false, 'started_at' => microtime(true)],
    ]);

    $epg = $this->epg->fresh();
    expect($epg->status)->toBe(Status::Failed)
        ->and($epg->is_cached)->toBeFalse()
        ->and($epg->cache_progress)->toEqual(100)
        ->and($epg->processing_phase)->toBeNull();
    Notification::assertSentTo($epg->user, DatabaseNotification::class);
});

it('sends the DVR programmes to the worker after finishing the cache metadata', function () {
    Storage::disk('local')->put("{$this->cacheDir}/programmes.sqlite", 'store');
    $this->epg->updateQuietly(['status' => Status::Processing, 'processing_phase' => 'cache', 'is_cached' => false]);
    $context = ['has_dvr' => true, 'notify' => true, 'started_at' => microtime(true) - 3];
    $this->mock(RustWorker::class, function ($mock) use ($context) {
        $mock->shouldReceive('runPostProcesses');
        $mock->shouldReceive('populateDvrProgrammes')->once()->withArgs(
            fn (Epg $epg, string $store, int $total, array $passed) => $epg->is($this->epg)
                && $store === Storage::disk('local')->path("{$this->cacheDir}/programmes.sqlite")
                && $total === 12
                && $passed === $context
        )->andReturn('job-id');
    });
    $job = Mockery::mock(QueueJob::class);
    $job->shouldReceive('delete')->once();

    (new EpgCacheGenerated)->handle($job, [
        'epg_id' => $this->epg->id,
        'stats' => ['channels' => 1, 'programmes' => 12, 'date_count' => 1, 'date_range' => ['min_date' => null, 'max_date' => null], 'duplicates_removed' => 0],
        'context' => $context,
    ]);

    // The metadata is written; the cache completes once the DVR rows are in
    $epg = $this->epg->fresh();
    expect($epg->is_cached)->toBeTrue()
        ->and($epg->cache_progress)->toEqual(60)
        ->and($epg->status)->toBe(Status::Processing)
        ->and(Storage::disk('local')->exists("{$this->cacheDir}/metadata.json"))->toBeTrue();
    Notification::assertNothingSent();
});

it('completes the cache once the worker has populated the DVR programmes', function () {
    $this->epg->updateQuietly(['status' => Status::Processing, 'processing_phase' => 'cache', 'is_cached' => true, 'cache_progress' => 99]);
    $job = Mockery::mock(QueueJob::class);
    $job->shouldReceive('delete')->once();

    (new EpgDvrProgrammesPopulated)->handle($job, [
        'epg_id' => $this->epg->id,
        'inserted' => 10,
        'skipped' => 2,
        'context' => ['has_dvr' => true, 'notify' => true, 'started_at' => microtime(true) - 5],
    ]);

    $epg = $this->epg->fresh();
    expect($epg->status)->toBe(Status::Completed)
        ->and($epg->cache_progress)->toEqual(100)
        ->and($epg->processing_phase)->toBeNull()
        ->and($epg->cache_time)->toBeGreaterThanOrEqual(5);
    Notification::assertSentTo($epg->user, DatabaseNotification::class);
});

it('only completes the progress when the DVR programmes were repopulated on their own', function () {
    $this->epg->updateQuietly(['status' => Status::Completed, 'is_cached' => true, 'cache_progress' => 60, 'cache_time' => 12.5]);
    $job = Mockery::mock(QueueJob::class);
    $job->shouldReceive('delete')->once();

    (new EpgDvrProgrammesPopulated)->handle($job, [
        'epg_id' => $this->epg->id,
        'inserted' => 10,
        'skipped' => 0,
        'context' => ['has_dvr' => true, 'notify' => false, 'started_at' => microtime(true), 'standalone' => true],
    ]);

    $epg = $this->epg->fresh();
    expect($epg->cache_progress)->toEqual(100)
        ->and($epg->cache_time)->toEqual(12.5);
    Bus::assertNothingDispatched();
});
