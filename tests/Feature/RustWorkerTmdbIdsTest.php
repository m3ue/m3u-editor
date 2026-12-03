<?php

/**
 * The opt-in hand-off of the sync pipeline's VOD/Series TMDB phases to the Rust worker, and the
 * callback that finishes them. The Rust side's matching and writes are checked against the PHP
 * job by the recorded parity runs against a fake TMDB server.
 */

use App\Enums\SyncRunPhase;
use App\Enums\SyncRunStatus;
use App\Jobs\FetchTmdbIds;
use App\Jobs\RustWorker\TmdbIdsFetched;
use App\Models\Channel;
use App\Models\Playlist;
use App\Models\SyncRun;
use App\Models\User;
use App\Services\RustWorker;
use App\Services\SyncPipelineService;
use App\Services\TmdbService;
use App\Settings\GeneralSettings;
use Filament\Notifications\DatabaseNotification;
use Illuminate\Contracts\Queue\Job as QueueJob;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Http;
use Illuminate\Support\Facades\Notification;
use Illuminate\Support\Facades\RateLimiter;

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

it('keeps the PHP lookup outside the sync pipeline', function () {
    Channel::factory()->count(2)->for($this->playlist)->create(['user_id' => $this->user->id, 'is_vod' => true, 'enabled' => true]);
    $this->mock(RustWorker::class, function ($mock) {
        $mock->shouldReceive('isEnabled')->andReturnTrue();
        $mock->shouldNotReceive('fetchTmdbIds');
    });
    Http::fake(['*' => Http::response(['results' => []])]);
    RateLimiter::shouldReceive('tooManyAttempts')->andReturnFalse();
    RateLimiter::shouldReceive('hit')->andReturn(1);

    (new FetchTmdbIds(vodPlaylistId: $this->playlist->id, user: $this->user, sendCompletionNotification: false))
        ->handle(app(TmdbService::class));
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
