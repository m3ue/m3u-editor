<?php

/**
 * FetchTmdbIds' hand-off to the Rust worker (its scope, which the worker resolves and looks
 * up), and the callback that finishes it. The Rust side's
 * matching and writes are checked against the PHP job by the tmdb parity suite.
 */

use App\Enums\SyncRunPhase;
use App\Enums\SyncRunStatus;
use App\Jobs\FetchTmdbIds;
use App\Jobs\SyncSeriesStrmFiles;
use App\Models\Channel;
use App\Models\Playlist;
use App\Models\Series;
use App\Models\SyncRun;
use App\Models\User;
use App\Services\RustWorker;
use App\Services\TmdbService;
use App\Settings\GeneralSettings;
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

it('hands a sync run\'s VOD lookup to the Rust worker with its settings', function () {
    $worker = app(RustWorker::class);

    (new FetchTmdbIds(vodPlaylistId: $this->playlist->id, user: $this->user, sendCompletionNotification: false, syncRunId: $this->run->id, completionPhase: SyncRunPhase::VodTmdb))
        ->handle(app(TmdbService::class));

    expect($worker->pushed)->toHaveCount(1)
        ->and($worker->pushed[0]['job'])->toBe('playlist.lookup-tmdb-ids');
    ['scope' => $scope, 'options' => $options, 'context' => $context] = $worker->pushed[0]['data'];
    expect($scope['vod_playlist_id'])->toBe($this->playlist->id)
        ->and($scope['series_playlist_id'])->toBeNull()
        ->and($options['tmdb']['api_key'])->toBe('fake-api-key')
        ->and($options['confidence_threshold'])->toBe(75)
        ->and($context['completion_phase'])->toBe(SyncRunPhase::VodTmdb->value)
        ->and($context['sync_run_id'])->toBe($this->run->id);
    Bus::assertNothingBatched();
});

it('hands a lookup outside the pipeline over as its scope, with what follows it', function () {
    $channels = Channel::factory()->count(2)->for($this->playlist)->create(['user_id' => $this->user->id, 'is_vod' => true, 'enabled' => true]);
    $series = Series::factory()->for($this->playlist)->create(['user_id' => $this->user->id, 'enabled' => true]);
    $worker = app(RustWorker::class);
    $next = new SyncSeriesStrmFiles(notify: false, series_ids: [$series->id]);
    // Only what the code under test hands the worker, not the fixture playlists' imports
    app(RustWorker::class)->pushed = [];

    (new FetchTmdbIds(vodChannelIds: $channels->modelKeys(), seriesIds: [$series->id], user: $this->user, postCompletionJobs: [$next]))
        ->handle(app(TmdbService::class));

    expect($worker->pushed)->toHaveCount(1);
    ['scope' => $scope, 'options' => $options, 'context' => $context] = $worker->pushed[0]['data'];
    expect($scope['vod_channel_ids'])->toBe($channels->modelKeys())
        ->and($scope['series_ids'])->toBe([$series->id])
        ->and($scope['vod_playlist_id'])->toBeNull()
        ->and($options)->not->toHaveKey('channel_ids')
        ->and($options['user_id'])->toBe($this->user->id)
        ->and($context['sync_run_id'])->toBeNull()
        ->and($context['completion_phase'])->toBeNull()
        ->and($context['chain'])->toBeNull()
        ->and(unserialize(base64_decode($context['post_completion']))[0])->toBeInstanceOf(SyncSeriesStrmFiles::class);
});

it('leaves an empty lookup to the worker, which finishes it', function () {
    $worker = app(RustWorker::class);

    (new FetchTmdbIds(seriesIds: [999999], user: $this->user, postCompletionJobs: [new SyncSeriesStrmFiles(notify: false)]))->handle(app(TmdbService::class));

    expect($worker->pushed)->toHaveCount(1)
        ->and($worker->pushed[0]['data']['scope']['series_ids'])->toBe([999999]);
    Bus::assertNotDispatched(SyncSeriesStrmFiles::class);
});

it('hands the rest of its chain to the worker, which resumes it once the lookup ends', function () {
    $worker = app(RustWorker::class);
    $job = (new FetchTmdbIds(seriesIds: [999999], user: $this->user))->chain([new SyncSeriesStrmFiles(notify: false)]);

    $job->handle(app(TmdbService::class));

    $chain = $worker->pushed[0]['data']['context']['chain'];
    expect($chain)->toBeString()
        ->and(unserialize(unserialize(base64_decode($chain))['chained'][0]))->toBeInstanceOf(SyncSeriesStrmFiles::class)
        ->and($job->chained)->toBe([]);
});
