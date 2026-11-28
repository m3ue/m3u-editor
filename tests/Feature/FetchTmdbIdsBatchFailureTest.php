<?php

use App\Enums\SyncRunPhase;
use App\Jobs\FetchTmdbIds;
use App\Listeners\AlertOnJobFailed;
use App\Logging\AlertsHandler;
use App\Models\Channel;
use App\Models\Playlist;
use App\Models\Series;
use App\Models\User;
use App\Services\AlertService;
use App\Services\SyncPipelineService;
use App\Services\TmdbService;
use App\Settings\GeneralSettings;
use Illuminate\Bus\Batch;
use Illuminate\Bus\PendingBatch;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Log\Events\MessageLogged;
use Illuminate\Queue\Events\JobFailed;
use Illuminate\Queue\Queue;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Cache;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Log;
use Illuminate\Support\Facades\Notification;

beforeEach(function () {
    Bus::fake();
    Http::preventStrayRequests();
    Notification::fake();

    $this->user = User::factory()->create();
    $this->playlist = Playlist::factory()->for($this->user)->create();
    $settings = app(GeneralSettings::class);
    $settings->alerts_on_job_failed = true;
    $settings->tmdb_series_batch_size = 5;
    app()->instance(GeneralSettings::class, $settings);

    $this->tmdb = Mockery::mock(TmdbService::class);
    $this->tmdb->shouldReceive('isConfigured')->andReturn(true);
});

it('uses the configured series batch size and preserves the lookup options', function (int $seriesCount, int $vodCount, int $limit, ?int $configuredLimit, int $expectedSeriesLimit) {
    app(GeneralSettings::class)->tmdb_series_batch_size = $configuredLimit;
    $series = Series::factory()->count($seriesCount)->for($this->user)->for($this->playlist)->create();
    $channels = Channel::factory()->count($vodCount)->for($this->user)->for($this->playlist)->create(['is_vod' => true]);
    $job = new FetchTmdbIds(
        seriesIds: $series->modelKeys(),
        vodChannelIds: $channels->modelKeys(),
        user: $this->user,
        overwriteExisting: true,
        lookupScope: 'both',
        backfillEnrichment: true,
    );
    $job->batchChunkSize = $limit;

    $job->handle($this->tmdb);

    Bus::assertBatched(function (PendingBatch $batch) use ($series, $channels, $limit, $expectedSeriesLimit) {
        $seriesJobs = $batch->jobs->filter(fn (FetchTmdbIds $job) => ! empty($job->seriesIds));
        $vodJobs = $batch->jobs->filter(fn (FetchTmdbIds $job) => ! empty($job->vodChannelIds));

        expect($seriesJobs->pluck('seriesIds')->flatten()->all())->toBe($series->modelKeys())
            ->and($vodJobs->pluck('vodChannelIds')->flatten()->all())->toBe($channels->modelKeys());

        foreach ($batch->jobs as $child) {
            expect($child->isChunkJob)->toBeTrue()
                ->and($child->sendCompletionNotification)->toBeFalse()
                ->and($child->overwriteExisting)->toBeTrue()
                ->and($child->lookupScope)->toBe('both')
                ->and($child->backfillEnrichment)->toBeTrue();
        }

        foreach ($seriesJobs as $child) {
            expect(count($child->seriesIds))->toBeLessThanOrEqual($expectedSeriesLimit);
        }

        foreach ($vodJobs as $child) {
            expect(count($child->vodChannelIds))->toBeLessThanOrEqual($limit);
        }

        return true;
    });
})->with([
    'ten per job' => [11, 0, 100, 10, 10],
    'twenty-five per job' => [51, 0, 100, 25, 25],
    'original default of one hundred' => [101, 0, 100, 100, 100],
    'one per job' => [2, 0, 100, 1, 1],
    'mixed series and movies' => [6, 3, 100, 5, 5],
    'caller supplied smaller chunks' => [3, 0, 2, 25, 2],
    'movies retain their existing chunk size' => [0, 101, 100, 25, 25],
    'invalid zero is bounded safely' => [2, 0, 100, 0, 1],
    'invalid large value is bounded safely' => [101, 0, 100, 1000, 100],
    'null retains the original default' => [101, 0, 100, null, 100],
]);

it('keeps a single series inline rather than creating a batch', function () {
    $series = Series::factory()->for($this->user)->for($this->playlist)->create();
    $job = Mockery::mock(FetchTmdbIds::class, [
        null, [$series->id],
    ])->makePartial()->shouldAllowMockingProtectedMethods();
    $job->shouldReceive('processSingleSeries')->once();
    $job->shouldReceive('sendCompletionNotification')->once();

    $job->handle($this->tmdb);

    Bus::assertNothingBatched();
});

it('sends one batch failure alert and advances the pipeline without a UI recipient', function () {
    $series = Series::factory()->count(11)->for($this->user)->for($this->playlist)->create();
    $root = new FetchTmdbIds(
        seriesIds: $series->modelKeys(),
        syncRunId: 123,
        completionPhase: SyncRunPhase::SeriesTmdb,
    );
    $root->handle($this->tmdb);

    $pending = null;
    Bus::assertBatched(function (PendingBatch $batch) use (&$pending) {
        $pending = $batch;

        return true;
    });

    $batch = Mockery::mock(Batch::class)->makePartial();
    $batch->id = 'tmdb-test-batch';
    $batch->name = $pending->name;
    $batch->failedJobs = 2;
    $batch->totalJobs = 3;
    Cache::put('tmdb-lookup:batch:tmdb-test-batch:found', 1);

    $pipeline = Mockery::mock(SyncPipelineService::class);
    $pipeline->shouldReceive('completePhase')->once()->with(123, SyncRunPhase::SeriesTmdb);
    app()->instance(SyncPipelineService::class, $pipeline);

    $alerts = Mockery::mock(AlertService::class);
    $alerts->shouldReceive('isEnabled')->andReturn(true);
    $alerts->shouldReceive('send')->once()->with(Mockery::on(
        fn (string $message) => str_contains($message, 'TMDB metadata batch failed')
            && str_contains($message, '"failed_chunks": 2')
            && str_contains($message, '"total_chunks": 3')
            && str_contains($message, 'tmdb-test-batch')
    ));
    app()->instance(AlertService::class, $alerts);
    config(['logging.default' => 'alerts']);

    $failures = [];
    Log::listen(function (MessageLogged $event) use (&$failures) {
        if ($event->message === 'FetchTmdbIds job failed') {
            $failures[] = $event->context;
        }
    });

    foreach ($pending->jobs->take(2) as $chunk) {
        $chunk->withBatchId($batch->id)->failed(new RuntimeException('Metadata job timed out'));

        $encoded = (new ReflectionMethod(Queue::class, 'createPayload'))
            ->invoke(app('queue')->connection('redis'), $chunk, 'import');
        $payload = json_decode($encoded, true, 512, JSON_THROW_ON_ERROR);
        expect(data_get($payload, 'data.batchId'))->toBe($batch->id);

        $queueJob = Mockery::mock(Job::class);
        $queueJob->shouldReceive('resolveName')->andReturn(FetchTmdbIds::class);
        $queueJob->shouldReceive('payload')->andReturn($payload);
        app(AlertOnJobFailed::class)->handle(new JobFailed('redis', $queueJob, new RuntimeException('Metadata job timed out')));
    }

    $pending->options['finally'][0]($batch);

    expect($failures)->toHaveCount(2);
    foreach ($failures as $context) {
        expect($context['batch_id'])->toBe($batch->id)
            ->and($context['series_count'])->toBe(5)
            ->and($context[AlertsHandler::SKIP_CONTEXT_KEY])->toBeTrue();
    }
    expect(Cache::has('tmdb-lookup:batch:tmdb-test-batch:found'))->toBeFalse();
    Notification::assertNothingSent();
});

it('still alerts for a standalone TMDB failure even if the chunk flag is set', function () {
    $alerts = Mockery::mock(AlertService::class);
    $alerts->shouldReceive('isEnabled')->andReturn(true);
    $alerts->shouldReceive('send')->once()->with(Mockery::on(
        fn (string $message) => str_contains($message, 'FetchTmdbIds job failed')
    ));
    app()->instance(AlertService::class, $alerts);
    config(['logging.default' => 'alerts']);

    (new FetchTmdbIds(seriesIds: [1], isChunkJob: true))->failed(new RuntimeException('Metadata job timed out'));
});

it('preserves generic failure alerts outside TMDB batches', function (string $name, ?string $batchId) {
    $alerts = Mockery::mock(AlertService::class);
    $alerts->shouldReceive('isEnabled')->andReturn(true);
    $alerts->shouldReceive('send')->once()->with(Mockery::on(
        fn (string $message) => str_contains($message, '[JOB FAILED]')
    ));
    app()->instance(AlertService::class, $alerts);

    $queueJob = Mockery::mock(Job::class);
    $queueJob->shouldReceive('resolveName')->andReturn($name);
    $queueJob->shouldReceive('payload')->andReturn(['data' => ['batchId' => $batchId]]);
    $queueJob->shouldReceive('getQueue')->andReturn('import');

    app(AlertOnJobFailed::class)->handle(new JobFailed('redis', $queueJob, new RuntimeException('Failed')));
})->with([
    'standalone TMDB' => [FetchTmdbIds::class, null],
    'another batched job' => ['App\\Jobs\\ProcessM3uImport', 'another-batch'],
]);
