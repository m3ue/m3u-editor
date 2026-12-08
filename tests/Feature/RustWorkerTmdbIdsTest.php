<?php

/**
 * FetchTmdbIds' hand-off to the Rust worker (the sync pipeline's VOD/Series TMDB phases as
 * playlist runs, any other scope as ids), and the callback that finishes it. The Rust side's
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

it('finishes an empty lookup straight away', function () {
    $worker = app(RustWorker::class);
    $next = new SyncSeriesStrmFiles(notify: false);

    (new FetchTmdbIds(seriesIds: [999999], user: $this->user, postCompletionJobs: [$next]))->handle(app(TmdbService::class));

    expect($worker->pushed)->toBe([]);
    Bus::assertChained([SyncSeriesStrmFiles::class]);
    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => str_contains(json_encode($notification->data), '(0 processed)'));
});
