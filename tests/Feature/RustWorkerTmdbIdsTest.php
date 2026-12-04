<?php

/**
 * FetchTmdbIds' hand-off to the Rust worker (the sync pipeline's VOD/Series TMDB phases as
 * playlist runs, any other scope as ids), and the callback that finishes it. The Rust side's
 * matching and writes are checked against the PHP job by the tmdb parity suite.
 */

use App\Enums\SyncRunPhase;
use App\Enums\SyncRunStatus;
use App\Jobs\FetchTmdbIds;
use App\Jobs\RustWorker\TmdbIdsFetched;
use App\Jobs\SyncSeriesStrmFiles;
use App\Models\Channel;
use App\Models\Playlist;
use App\Models\Series;
use App\Models\SyncRun;
use App\Models\User;
use App\Services\RustWorker;
use App\Services\SyncPipelineService;
use App\Services\TmdbService;
use App\Settings\GeneralSettings;
use Filament\Notifications\DatabaseNotification;
use Illuminate\Contracts\Queue\Job as QueueJob;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Notification;

beforeEach(function () {
    Bus::fake();
    Notification::fake();

    $settings = new GeneralSettings;
    $settings->tmdb_api_key = 'fake-api-key';
    $settings->tmdb_language = 'en-US';
    $settings->tmdb_rate_limit = 40;
    $settings->tmdb_confidence_threshold = 75;
    $settings->tmdb_auto_create_groups = false;
    app()->instance(GeneralSettings::class, $settings);
    app()->instance(TmdbService::class, new TmdbService($settings));

    $this->user = User::factory()->create();
    $this->playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create());
    $this->run = SyncRun::factory()->create([
        'playlist_id' => $this->playlist->id,
        'status' => SyncRunStatus::Running->value,
        'phases' => [SyncRunPhase::VodTmdb->value, SyncRunPhase::SyncCompleted->value],
        'phase_statuses' => [],
        'context' => ['playlist_id' => $this->playlist->id],
        'finished_at' => null,
    ]);
    $this->job = fn (int $count) => tap(Mockery::mock(QueueJob::class), fn ($job) => $job->shouldReceive('delete')->times($count));
});

it('hands a sync run\'s VOD lookup to the Rust worker', function () {
    Channel::factory()->count(2)->for($this->playlist)->create(['user_id' => $this->user->id, 'is_vod' => true, 'enabled' => true]);
    $this->mock(RustWorker::class, function ($mock) {
        $mock->shouldReceive('isEnabled')->andReturnTrue();
        $mock->shouldReceive('fetchTmdbIds')->once()->withArgs(
            fn (array $options, array $context): bool => $options['kind'] === 'vod'
                && $options['playlist_id'] === $this->playlist->id
                && $options['tmdb']['api_key'] === 'fake-api-key'
                && $options['confidence_threshold'] === 75
                && $context['batched'] === false
                && $context['completion_phase'] === SyncRunPhase::VodTmdb->value
        );
    });

    (new FetchTmdbIds(vodPlaylistId: $this->playlist->id, user: $this->user, sendCompletionNotification: false, syncRunId: $this->run->id, completionPhase: SyncRunPhase::VodTmdb))
        ->handle(app(TmdbService::class));

    Bus::assertNothingBatched();
});

it('hands a lookup outside the pipeline over as ids, with what follows it', function () {
    $channels = Channel::factory()->count(2)->for($this->playlist)->create(['user_id' => $this->user->id, 'is_vod' => true, 'enabled' => true]);
    $series = Series::factory()->for($this->playlist)->create(['user_id' => $this->user->id, 'enabled' => true]);
    $worker = app(RustWorker::class);
    $next = new SyncSeriesStrmFiles(notify: false, series_ids: [$series->id]);

    (new FetchTmdbIds(vodChannelIds: $channels->modelKeys(), seriesIds: [$series->id], user: $this->user, postCompletionJobs: [$next]))
        ->handle(app(TmdbService::class));

    expect($worker->pushed)->toHaveCount(1);
    ['options' => $options, 'context' => $context] = $worker->pushed[0]['data'];
    expect($options['channel_ids'])->toBe($channels->pluck('id')->sort()->values()->all())
        ->and($options['series_ids'])->toBe([$series->id])
        ->and($options)->not->toHaveKey('kind')
        ->and($context['sync_run_id'])->toBeNull()
        ->and($context['completion_phase'])->toBeNull()
        ->and($context['vod_playlist_ids'])->toBe([$this->playlist->id])
        ->and($context['series_playlist_ids'])->toBe([$this->playlist->id])
        ->and(unserialize(base64_decode($context['post_completion']))[0])->toBeInstanceOf(SyncSeriesStrmFiles::class);
});

it('runs what follows a lookup outside the pipeline, and notifies when asked', function () {
    $next = new SyncSeriesStrmFiles(notify: false, series_ids: [1]);

    (new TmdbIdsFetched)->handle(($this->job)(1), [
        'playlist_id' => 0,
        'stage' => 'completed',
        'result' => ['found' => 1, 'not_found' => 0, 'skipped' => 0, 'errors' => 0],
        'context' => ['sync_run_id' => null, 'completion_phase' => null, 'batched' => false, 'send_completion_notification' => true, 'user_id' => $this->user->id, 'vod_playlist_ids' => [], 'series_playlist_ids' => [$this->playlist->id], 'post_completion' => base64_encode(serialize([$next]))],
    ]);

    Bus::assertChained([SyncSeriesStrmFiles::class]);
    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => str_contains(json_encode($notification->data), 'TMDB Metadata Fetch Complete (1 processed)'));
});

it('skips what follows a small failed lookup outside the pipeline', function () {
    (new TmdbIdsFetched)->handle(($this->job)(1), [
        'playlist_id' => 0,
        'stage' => 'failed',
        'result' => ['message' => 'database gone'],
        'context' => ['sync_run_id' => null, 'completion_phase' => null, 'batched' => false, 'send_completion_notification' => false, 'user_id' => $this->user->id, 'vod_playlist_ids' => [], 'series_playlist_ids' => [], 'post_completion' => base64_encode(serialize([new SyncSeriesStrmFiles(notify: false)]))],
    ]);

    Bus::assertNothingDispatched();
});

it('finishes an empty lookup straight away', function () {
    $worker = app(RustWorker::class);
    $next = new SyncSeriesStrmFiles(notify: false);

    (new FetchTmdbIds(seriesIds: [999999], user: $this->user, postCompletionJobs: [$next]))->handle(app(TmdbService::class));

    expect($worker->pushed)->toBe([]);
    Bus::assertChained([SyncSeriesStrmFiles::class]);
    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => str_contains(json_encode($notification->data), '(0 processed)'));
});

it('reports a batched lookup and completes the phase', function () {
    $pipeline = Mockery::mock(SyncPipelineService::class);
    $pipeline->shouldReceive('completePhase')->once()->with($this->run->id, SyncRunPhase::VodTmdb);
    app()->instance(SyncPipelineService::class, $pipeline);

    (new TmdbIdsFetched)->handle(($this->job)(1), [
        'playlist_id' => $this->playlist->id,
        'stage' => 'completed',
        'result' => ['found' => 3, 'not_found' => 1, 'skipped' => 2, 'errors' => 0],
        'context' => ['sync_run_id' => $this->run->id, 'completion_phase' => SyncRunPhase::VodTmdb->value, 'batched' => true, 'send_completion_notification' => false, 'user_id' => $this->user->id],
    ]);

    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => str_contains(json_encode($notification->data), 'TMDB Metadata Fetch Complete (6 processed)'));
});

it('stays quiet for a small lookup that asked for no notification', function () {
    $pipeline = Mockery::mock(SyncPipelineService::class);
    $pipeline->shouldReceive('completePhase')->once();
    app()->instance(SyncPipelineService::class, $pipeline);

    (new TmdbIdsFetched)->handle(($this->job)(1), [
        'playlist_id' => $this->playlist->id,
        'stage' => 'completed',
        'result' => ['found' => 1, 'not_found' => 0, 'skipped' => 0, 'errors' => 0],
        'context' => ['sync_run_id' => $this->run->id, 'completion_phase' => SyncRunPhase::VodTmdb->value, 'batched' => false, 'send_completion_notification' => false, 'user_id' => $this->user->id],
    ]);

    Notification::assertNothingSent();
});

it('notifies a failed lookup and still completes the phase', function () {
    $pipeline = Mockery::mock(SyncPipelineService::class);
    $pipeline->shouldReceive('completePhase')->once();
    app()->instance(SyncPipelineService::class, $pipeline);

    (new TmdbIdsFetched)->handle(($this->job)(1), [
        'playlist_id' => $this->playlist->id,
        'stage' => 'failed',
        'result' => ['message' => 'database gone'],
        'context' => ['sync_run_id' => $this->run->id, 'completion_phase' => SyncRunPhase::SeriesTmdb->value, 'batched' => false, 'send_completion_notification' => false, 'user_id' => $this->user->id],
    ]);

    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => str_contains(json_encode($notification->data), 'database gone'));
});
