<?php

/**
 * Tests for the FireStreamFilesSyncedEvent job and its integration
 * into the VOD and series STRM sync pipeline chains.
 */

use App\Enums\Status;
use App\Jobs\CheckSeriesImportProgress;
use App\Jobs\FetchTmdbIds;
use App\Jobs\FireStreamFilesSyncedEvent;
use App\Jobs\SyncSeriesStrmFiles;
use App\Jobs\SyncVodStrmFiles;
use App\Models\Playlist;
use App\Models\PostProcess;
use App\Models\User;
use App\Services\RustWorker;
use App\Settings\GeneralSettings;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Bus;
use Tests\Support\RecordingRustWorker;

uses(RefreshDatabase::class);

/**
 * The post process runs handed to the Rust worker (`post-process.run`) so far.
 *
 * @return list<array<string, mixed>>
 */
function fireStreamFilesPostProcessRuns(): array
{
    $worker = app(RustWorker::class);
    assert($worker instanceof RecordingRustWorker);

    return array_values(array_map(
        fn (array $pushed): array => $pushed['data'],
        array_filter($worker->pushed, fn (array $pushed): bool => $pushed['job'] === 'post-process.run'),
    ));
}

beforeEach(function () {
    Bus::fake();

    $this->user = User::factory()->create();
    $this->playlist = Playlist::factory()->for($this->user)->createQuietly([
        'status' => Status::Completed,
    ]);
});

// ──────────────────────────────────────────────────────────────────────────────
// FireStreamFilesSyncedEvent - queues the Rust post process run for matching records
// ──────────────────────────────────────────────────────────────────────────────

it('queues a post process run for each enabled vod_stream_files_synced post-process', function () {
    $pp1 = PostProcess::factory()->create([
        'user_id' => $this->user->id,
        'event' => 'vod_stream_files_synced',
        'enabled' => true,
        'metadata' => ['local' => 'url', 'path' => 'https://example.com/hook'],
    ]);
    $pp2 = PostProcess::factory()->create([
        'user_id' => $this->user->id,
        'event' => 'vod_stream_files_synced',
        'enabled' => true,
        'metadata' => ['local' => 'url', 'path' => 'https://example.com/hook2'],
    ]);

    $this->playlist->postProcesses()->attach([$pp1->id, $pp2->id]);

    (new FireStreamFilesSyncedEvent($this->playlist, 'vod_stream_files_synced'))->handle();

    expect(fireStreamFilesPostProcessRuns())->toHaveCount(2);
});

it('queues a post process run for each enabled series_stream_files_synced post-process', function () {
    $pp = PostProcess::factory()->create([
        'user_id' => $this->user->id,
        'event' => 'series_stream_files_synced',
        'enabled' => true,
        'metadata' => ['local' => 'url', 'path' => 'https://example.com/hook'],
    ]);

    $this->playlist->postProcesses()->attach($pp->id);

    (new FireStreamFilesSyncedEvent($this->playlist, 'series_stream_files_synced'))->handle();

    expect(fireStreamFilesPostProcessRuns())->toHaveCount(1);
});

it('does not queue a post process run for disabled stream_files_synced post-processes', function () {
    $pp = PostProcess::factory()->create([
        'user_id' => $this->user->id,
        'event' => 'vod_stream_files_synced',
        'enabled' => false,
        'metadata' => ['local' => 'url', 'path' => 'https://example.com/hook'],
    ]);

    $this->playlist->postProcesses()->attach($pp->id);

    (new FireStreamFilesSyncedEvent($this->playlist, 'vod_stream_files_synced'))->handle();

    expect(fireStreamFilesPostProcessRuns())->toBeEmpty();
});

it('does not queue a post process run for a different event type', function () {
    $pp = PostProcess::factory()->create([
        'user_id' => $this->user->id,
        'event' => 'vod_stream_files_synced',
        'enabled' => true,
        'metadata' => ['local' => 'url', 'path' => 'https://example.com/hook'],
    ]);

    $this->playlist->postProcesses()->attach($pp->id);

    // Fire series event — should NOT run the VOD post-process
    (new FireStreamFilesSyncedEvent($this->playlist, 'series_stream_files_synced'))->handle();

    expect(fireStreamFilesPostProcessRuns())->toBeEmpty();
});

it('does not queue a post process run for synced post-processes', function () {
    $pp = PostProcess::factory()->create([
        'user_id' => $this->user->id,
        'event' => 'synced',
        'enabled' => true,
        'metadata' => ['local' => 'url', 'path' => 'https://example.com/hook'],
    ]);

    $this->playlist->postProcesses()->attach($pp->id);

    (new FireStreamFilesSyncedEvent($this->playlist))->handle();

    expect(fireStreamFilesPostProcessRuns())->toBeEmpty();
});

it('dispatches nothing when the playlist has no post-processes', function () {
    (new FireStreamFilesSyncedEvent($this->playlist))->handle();

    expect(fireStreamFilesPostProcessRuns())->toBeEmpty();
});

// ──────────────────────────────────────────────────────────────────────────────
// CheckSeriesImportProgress — dispatches SyncSeriesStrmFiles (event fires from inside it)
// ──────────────────────────────────────────────────────────────────────────────

it('chains SyncSeriesStrmFiles when series STRM sync is enabled', function () {
    $mock = Mockery::mock(GeneralSettings::class);
    $mock->tmdb_auto_lookup_on_import = false;
    app()->instance(GeneralSettings::class, $mock);

    (new CheckSeriesImportProgress(
        currentOffset: 0,
        totalSeries: 0,
        notify: false,
        playlist_id: $this->playlist->id,
        user_id: $this->user->id,
        sync_stream_files: true,
    ))->handle(app(GeneralSettings::class));

    Bus::assertChained([SyncSeriesStrmFiles::class]);
    Bus::assertNotDispatched(FireStreamFilesSyncedEvent::class);
});

it('does not dispatch SyncSeriesStrmFiles when series STRM sync is disabled', function () {
    $mock = Mockery::mock(GeneralSettings::class);
    $mock->tmdb_auto_lookup_on_import = false;
    app()->instance(GeneralSettings::class, $mock);

    (new CheckSeriesImportProgress(
        currentOffset: 0,
        totalSeries: 0,
        notify: false,
        playlist_id: $this->playlist->id,
        user_id: $this->user->id,
        sync_stream_files: false,
    ))->handle(app(GeneralSettings::class));

    Bus::assertNotDispatched(SyncSeriesStrmFiles::class);
    Bus::assertNotDispatched(FireStreamFilesSyncedEvent::class);
});

it('chains TMDB fetch before SyncSeriesStrmFiles', function () {
    $mock = Mockery::mock(GeneralSettings::class);
    $mock->tmdb_auto_lookup_on_import = true;
    app()->instance(GeneralSettings::class, $mock);

    (new CheckSeriesImportProgress(
        currentOffset: 0,
        totalSeries: 0,
        notify: false,
        playlist_id: $this->playlist->id,
        user_id: $this->user->id,
        sync_stream_files: true,
    ))->handle(app(GeneralSettings::class));

    // FetchTmdbIds is dispatched directly with SyncSeriesStrmFiles in postCompletionJobs
    // so it fires after all TMDB chunk jobs complete — not chained alongside them.
    Bus::assertDispatched(FetchTmdbIds::class, function (FetchTmdbIds $job): bool {
        return count($job->postCompletionJobs) === 1
            && $job->postCompletionJobs[0] instanceof SyncSeriesStrmFiles;
    });
});

// ──────────────────────────────────────────────────────────────────────────────
// SyncSeriesStrmFiles::finishSync() - dispatches FireStreamFilesSyncedEvent at terminal
// ──────────────────────────────────────────────────────────────────────────────

it('SyncSeriesStrmFiles cleanup dispatches FireStreamFilesSyncedEvent for the playlist', function () {
    $mock = Mockery::mock(GeneralSettings::class);
    $mock->default_series_stream_file_setting_id = null;
    $mock->stream_file_sync_enabled = false;
    app()->instance(GeneralSettings::class, $mock);

    (new SyncSeriesStrmFiles(
        notify: false,
        playlist_id: $this->playlist->id,
        user_id: $this->user->id,

    ))->finishSync(app(GeneralSettings::class));

    Bus::assertDispatched(FireStreamFilesSyncedEvent::class, function (FireStreamFilesSyncedEvent $job): bool {
        return $job->playlist->id === $this->playlist->id;
    });
});

it('SyncSeriesStrmFiles cleanup does not dispatch FireStreamFilesSyncedEvent when all_playlists is true', function () {
    $mock = Mockery::mock(GeneralSettings::class);
    $mock->default_series_stream_file_setting_id = null;
    $mock->stream_file_sync_enabled = false;
    app()->instance(GeneralSettings::class, $mock);

    (new SyncSeriesStrmFiles(
        notify: false,
        all_playlists: true,
        user_id: $this->user->id,

    ))->finishSync(app(GeneralSettings::class));

    Bus::assertNotDispatched(FireStreamFilesSyncedEvent::class);
});

// ──────────────────────────────────────────────────────────────────────────────
// SyncVodStrmFiles::finishSync() - dispatches FireStreamFilesSyncedEvent at terminal
// ──────────────────────────────────────────────────────────────────────────────

it('SyncVodStrmFiles cleanup dispatches FireStreamFilesSyncedEvent for the playlist', function () {
    $mock = Mockery::mock(GeneralSettings::class);
    $mock->default_vod_stream_file_setting_id = null;
    $mock->vod_stream_file_sync_location = null;
    app()->instance(GeneralSettings::class, $mock);

    (new SyncVodStrmFiles(
        notify: false,
        playlist: $this->playlist,

    ))->finishSync(app(GeneralSettings::class));

    Bus::assertDispatched(FireStreamFilesSyncedEvent::class, function (FireStreamFilesSyncedEvent $job): bool {
        return $job->playlist->id === $this->playlist->id;
    });
});

it('SyncVodStrmFiles cleanup does not dispatch FireStreamFilesSyncedEvent when all_playlists is true', function () {
    $mock = Mockery::mock(GeneralSettings::class);
    $mock->default_vod_stream_file_setting_id = null;
    $mock->vod_stream_file_sync_location = null;
    app()->instance(GeneralSettings::class, $mock);

    (new SyncVodStrmFiles(
        notify: false,
        all_playlists: true,
        user_id: $this->user->id,

    ))->finishSync(app(GeneralSettings::class));

    Bus::assertNotDispatched(FireStreamFilesSyncedEvent::class);
});
