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
    app()->instance(GeneralSettings::class, $settings);

    $this->tmdb = Mockery::mock(TmdbService::class);
    $this->tmdb->shouldReceive('isConfigured')->andReturn(true);
});

it('alerts for a failed TMDB lookup', function () {
    $alerts = Mockery::mock(AlertService::class);
    $alerts->shouldReceive('isEnabled')->andReturn(true);
    $alerts->shouldReceive('send')->once()->with(Mockery::on(
        fn (string $message) => str_contains($message, 'FetchTmdbIds job failed')
    ));
    app()->instance(AlertService::class, $alerts);
    config(['logging.default' => 'alerts']);

    (new FetchTmdbIds(seriesIds: [1]))->failed(new RuntimeException('Metadata job timed out'));
});

it('alerts for failed jobs', function (string $name, ?string $batchId) {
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
