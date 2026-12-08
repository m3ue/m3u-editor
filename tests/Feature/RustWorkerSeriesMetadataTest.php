<?php

/**
 * ProcessM3uImportSeriesEpisodes' hand-off to the Rust worker (a playlist's eligible series, every
 * playlist of the user's, or named series), and the callback that completes or fails it. The Rust side's writes are checked against the PHP jobs
 * by the recorded parity runs against a fake Xtream panel.
 */

use App\Enums\Status;
use App\Enums\SyncRunPhase;
use App\Enums\SyncRunStatus;
use App\Jobs\CheckSeriesImportProgress;
use App\Jobs\FetchTmdbIds;
use App\Jobs\ProcessM3uImportSeriesEpisodes;
use App\Jobs\RustWorker\SeriesMetadataFetched;
use App\Jobs\SyncSeriesStrmFiles;
use App\Models\Category;
use App\Models\Playlist;
use App\Models\Series;
use App\Models\SyncRun;
use App\Models\User;
use App\Services\RustWorker;
use App\Services\SyncPipelineService;
use App\Services\XtreamService;
use App\Settings\GeneralSettings;
use Filament\Notifications\DatabaseNotification;
use Illuminate\Contracts\Queue\Job as QueueJob;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Notification;

beforeEach(function () {
    Bus::fake();
    Notification::fake();

    $this->user = User::factory()->create();
    $this->playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create([
        'xtream' => true,
        'xtream_config' => ['url' => 'http://provider.test', 'username' => 'user', 'password' => 'pass'],
        'preserve_series_metadata' => true,
    ]));
    $category = Category::factory()->create(['user_id' => $this->user->id, 'playlist_id' => $this->playlist->id]);
    Series::factory()->count(2)->create([
        'user_id' => $this->user->id,
        'playlist_id' => $this->playlist->id,
        'category_id' => $category->id,
        'enabled' => true,
        'last_metadata_fetch' => null,
    ]);
    $this->run = SyncRun::factory()->create([
        'playlist_id' => $this->playlist->id,
        'status' => SyncRunStatus::Running->value,
        'phases' => [SyncRunPhase::SeriesMetadata->value, SyncRunPhase::SyncCompleted->value],
        'phase_statuses' => [],
        'context' => ['playlist_id' => $this->playlist->id],
        'finished_at' => null,
    ]);
    $this->callback = function (string $stage, array $result): void {
        $job = Mockery::mock(QueueJob::class);
        $job->shouldReceive('delete')->once();

        (new SeriesMetadataFetched)->handle($job, [
            'playlist_id' => $this->playlist->id,
            'stage' => $stage,
            'result' => $result,
            'context' => ['sync_run_id' => $this->run->id, 'total' => 2, 'notify' => true, 'overwrite_existing' => false, 'sync_stream_files' => false, 'started_at' => microtime(true)],
        ]);
    };
});

it('hands the series batches of a sync run to the Rust worker', function () {
    $this->mock(RustWorker::class, function ($mock) {
        $mock->shouldReceive('isEnabled')->andReturnTrue();
        $mock->shouldReceive('fetchSeriesMetadata')->once()->withArgs(
            fn (Playlist $playlist, array $options, array $context): bool => $options['total'] === 2
                && $options['preserve_series_metadata'] === true
                && $context['sync_run_id'] === $this->run->id
                && $context['total'] === 2
        );
    });

    (new ProcessM3uImportSeriesEpisodes(playlist_id: $this->playlist->id, user_id: $this->user->id, syncRunId: $this->run->id))
        ->handle(app(RustWorker::class));

    Bus::assertNotDispatched(ProcessM3uImportSeriesEpisodes::class);
});

it('fails the playlist and its sync run when the hand-off throws', function () {
    $this->mock(RustWorker::class, function ($mock) {
        $mock->shouldReceive('fetchSeriesMetadata')->once()->andThrow(new RuntimeException('Redis is down'));
        $mock->shouldReceive('runPostProcesses');
    });

    expect(fn () => (new ProcessM3uImportSeriesEpisodes(playlist_id: $this->playlist->id, user_id: $this->user->id, syncRunId: $this->run->id))
        ->handle(app(RustWorker::class)))->toThrow(RuntimeException::class, 'Redis is down');

    expect($this->playlist->fresh()->status)->toBe(Status::Failed)
        ->and($this->playlist->fresh()->errors)->toBe('Redis is down')
        ->and($this->run->fresh()->status)->toBe(SyncRunStatus::Failed->value);
});

it('hands every playlist of the user with series to fetch over in one run each', function () {
    $empty = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create(['xtream' => true, 'status' => Status::Pending]));
    $other = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create([
        'xtream' => true,
        'xtream_config' => ['url' => 'http://other.test', 'username' => 'u', 'password' => 'p'],
    ]));
    Series::factory()->create(['user_id' => $this->user->id, 'playlist_id' => $other->id, 'enabled' => true, 'last_metadata_fetch' => null]);
    $worker = app(RustWorker::class);

    (new ProcessM3uImportSeriesEpisodes(all_playlists: true, user_id: $this->user->id))->handle($worker);

    expect(collect($worker->pushed)->map(fn (array $pushed): array => [$pushed['data']['options']['playlist_id'], $pushed['data']['options']['total'], $pushed['data']['options']['abort_on_failure']])->all())
        ->toBe([[$this->playlist->id, 2, false], [$other->id, 1, false]])
        ->and($empty->fresh()->status)->not->toBe(Status::Completed);
});

it('hands named series over in one run per playlist', function () {
    $other = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create(['xtream' => true]));
    $otherSeries = Series::factory()->create(['user_id' => $this->user->id, 'playlist_id' => $other->id]);
    $ids = Series::query()->where('playlist_id', $this->playlist->id)->orderBy('id')->pluck('id')->all();
    $worker = app(RustWorker::class);

    (new ProcessM3uImportSeriesEpisodes(overwrite_existing: true, seriesIds: [$otherSeries->id, ...$ids]))->handle($worker);

    expect(collect($worker->pushed)->map(fn (array $pushed): array => [$pushed['data']['options']['playlist_id'], $pushed['data']['options']['series_ids'], $pushed['data']['context']['overwrite_existing']])->all())
        ->toBe([[$this->playlist->id, $ids, true], [$other->id, [$otherSeries->id], true]]);
});

it('hands a single series over as a named series', function () {
    $series = Series::query()->orderBy('id')->first();
    $worker = app(RustWorker::class);

    (new ProcessM3uImportSeriesEpisodes(playlistSeries: $series, notify: false, sync_stream_files: false))->handle($worker);

    expect($worker->pushed)->toHaveCount(1)
        ->and($worker->pushed[0]['data']['context'])->toBe(['sync_run_id' => null, 'items' => true, 'series_ids' => [$series->id], 'notify' => false, 'overwrite_existing' => false, 'sync_stream_files' => false]);
});

it('completes the phase and the playlist when every series was fetched', function () {
    $pipeline = Mockery::mock(SyncPipelineService::class);
    $pipeline->shouldReceive('completePhase')->once()->with($this->run->id, SyncRunPhase::SeriesMetadata);
    app()->instance(SyncPipelineService::class, $pipeline);

    ($this->callback)('completed', ['processed' => 2, 'failed_series' => null, 'rate_limited' => false, 'cooldown_started' => false, 'promoted_url' => null]);

    expect($this->playlist->fresh()->status)->toBe(Status::Completed)
        ->and($this->playlist->fresh()->series_progress)->toEqual(100);
});

it('fails the run with the series that could not be fetched', function () {
    ($this->callback)('completed', ['processed' => 1, 'failed_series' => ['id' => 42, 'name' => 'Lost'], 'rate_limited' => false, 'cooldown_started' => false, 'promoted_url' => null]);

    expect($this->run->fresh()->status)->toBe(SyncRunStatus::Failed->value)
        ->and($this->playlist->fresh()->errors)->toContain('Series metadata fetch failed for series 42 (Lost)');
});

it('records the cooldown and fails the run when the account is rate limited', function () {
    ($this->callback)('completed', ['processed' => 0, 'failed_series' => null, 'rate_limited' => true, 'cooldown_started' => true, 'promoted_url' => null]);

    expect($this->run->fresh()->status)->toBe(SyncRunStatus::Failed->value)
        ->and(app(XtreamService::class)->init(playlist: $this->playlist)->isRateLimited())->toBeTrue();
});

it('sends named series as one run outside the pipeline', function () {
    $ids = Series::query()->orderBy('id')->pluck('id')->all();
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('push')->once()->withArgs(fn (string $name, array $data): bool => $name === 'playlist.fetch-series-metadata'
        && $data['options']['series_ids'] === $ids
        && $data['options']['total'] === 2
        && $data['options']['abort_on_failure'] === false
        && $data['options']['preserve_series_metadata'] === true
        && $data['context'] === ['sync_run_id' => null, 'items' => true, 'series_ids' => $ids, 'notify' => true, 'overwrite_existing' => false, 'sync_stream_files' => true])
        ->andReturn('id');

    $worker->fetchSeriesMetadataItems($this->playlist, array_reverse($ids), false, true, true);
});

describe('named series', function () {
    beforeEach(function () {
        $this->itemsCallback = function (array $seriesIds, array $result, bool $notify = true, bool $syncStreamFiles = true): void {
            $job = Mockery::mock(QueueJob::class);
            $job->shouldReceive('delete')->once();

            (new SeriesMetadataFetched)->handle($job, [
                'playlist_id' => $this->playlist->id,
                'stage' => 'completed',
                'result' => $result + ['processed' => count($seriesIds), 'failed_series' => null, 'rate_limited' => false, 'cooldown_started' => false, 'promoted_url' => null],
                'context' => ['sync_run_id' => null, 'items' => true, 'series_ids' => $seriesIds, 'notify' => $notify, 'overwrite_existing' => false, 'sync_stream_files' => $syncStreamFiles],
            ]);
        };
    });

    it('queues the fetched series TMDB lookup and STRM sync and sends the single series toast', function () {
        GeneralSettings::fake(['tmdb_auto_lookup_on_import' => true, 'stream_file_sync_enabled' => false]);
        $series = Series::query()->orderBy('id')->first();

        ($this->itemsCallback)([$series->id], ['succeeded_ids' => [$series->id], 'fetched_ids' => [$series->id]]);

        Bus::assertChained([
            fn (FetchTmdbIds $job): bool => $job->seriesIds === [$series->id],
            fn (SyncSeriesStrmFiles $job): bool => $job->series_ids === [$series->id],
        ]);
        Bus::assertNotDispatched(CheckSeriesImportProgress::class);
        Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => str_contains(json_encode($notification->data), 'Series sync completed successfully for \"'.$series->name.'\". Imported 0 episodes. .strm file sync is not enabled.'));
    });

    it('summarizes several series and leaves fresh and disabled ones alone', function () {
        GeneralSettings::fake(['tmdb_auto_lookup_on_import' => true, 'stream_file_sync_enabled' => true]);
        [$first, $second] = Series::query()->orderBy('id')->get()->all();
        $second->updateQuietly(['enabled' => false]);

        ($this->itemsCallback)([$first->id, $second->id], ['succeeded_ids' => [$first->id, $second->id], 'fetched_ids' => [$second->id]], syncStreamFiles: false);

        Bus::assertNothingDispatched();
        Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => str_contains(json_encode($notification->data), 'Series sync completed successfully for 2 series. .strm file sync is enabled, syncing now.'));
    });

    it('stays quiet when asked to', function () {
        GeneralSettings::fake(['tmdb_auto_lookup_on_import' => false, 'stream_file_sync_enabled' => false]);
        $series = Series::query()->orderBy('id')->first();

        ($this->itemsCallback)([$series->id], ['succeeded_ids' => [$series->id], 'fetched_ids' => []], notify: false);

        Notification::assertNothingSent();
    });
});
