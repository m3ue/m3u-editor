<?php

use App\Enums\SyncRunPhase;
use App\Enums\SyncRunStatus;
use App\Jobs\FetchTmdbIds;
use App\Jobs\MatchMediaServerSources;
use App\Jobs\RustWorker\MediaSourcesMatched;
use App\Jobs\RustWorker\PanelJobRequested;
use App\Jobs\SyncSeriesStrmFiles;
use App\Jobs\SyncVodStrmFiles;
use App\Models\Channel;
use App\Models\Playlist;
use App\Models\SyncRun;
use App\Models\User;
use App\Services\RustWorker;
use App\Services\SyncPipelineService;
use App\Settings\GeneralSettings;
use Illuminate\Contracts\Queue\Job as QueueJob;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Cache;
use Illuminate\Support\Facades\Http;

uses(RefreshDatabase::class);

function mediaSourceMockPipelineSettings(bool $tmdb = false, string $lookupScope = 'enabled'): void
{
    $mock = Mockery::mock(GeneralSettings::class);
    $mock->tmdb_auto_lookup_on_import = $tmdb;
    $mock->tmdb_auto_lookup_all_new = $lookupScope;

    app()->instance(GeneralSettings::class, $mock);
}

function mediaSourcePlaylistWithVod(User $user, array $attrs = []): Playlist
{
    $playlist = Playlist::factory()->for($user)->create($attrs);
    Channel::factory()->for($playlist)->for($user)->create(['enabled' => true, 'is_vod' => true]);

    return $playlist;
}

beforeEach(function () {
    // NOTE: no Event::fake() here: a full event fake swallows Eloquent model
    // events, and the toggle test asserts on the Playlist::updated listener.
    //
    // The array cache store matters too: MatchMediaServerSources is
    // ShouldBeUnique, and PendingDispatch acquires its unique lock from the
    // cache BEFORE Bus::fake() sees the job. Redis locks persist across test
    // runs (the DB ids reset, the locks don't), silently dropping the second
    // and every later dispatch.
    config()->set('cache.default', 'array');
    Cache::flush();
    Bus::fake();
    Http::preventStrayRequests();

    $this->user = User::factory()->create();
    $this->service = app(SyncPipelineService::class);
});

it('includes MediaSourceMatch in the pipeline only when the toggle is on and the playlist has vod or series', function () {
    mediaSourceMockPipelineSettings();

    $on = mediaSourcePlaylistWithVod($this->user, ['prefer_media_server_sources' => true]);
    $off = mediaSourcePlaylistWithVod($this->user, ['prefer_media_server_sources' => false]);
    $empty = Playlist::factory()->for($this->user)->create(['prefer_media_server_sources' => true]);

    $runOn = $this->service->buildPipeline($on, app(GeneralSettings::class));
    $runOff = $this->service->buildPipeline($off, app(GeneralSettings::class));
    $runEmpty = $this->service->buildPipeline($empty, app(GeneralSettings::class));

    expect($runOn->phases)->toContain(SyncRunPhase::MediaSourceMatch->value)
        ->and($runOff->phases)->not->toContain(SyncRunPhase::MediaSourceMatch->value)
        ->and($runEmpty->phases)->not->toContain(SyncRunPhase::MediaSourceMatch->value);
});

it('places MediaSourceMatch after the TMDB phases and before the STRM phases', function () {
    mediaSourceMockPipelineSettings(tmdb: true);

    $playlist = Playlist::factory()->for($this->user)->create([
        'prefer_media_server_sources' => true,
        'auto_sync_vod_stream_files' => true,
        'auto_fetch_vod_metadata' => true,
    ]);
    Channel::factory()->for($playlist)->for($this->user)->create(['enabled' => true, 'is_vod' => true]);

    $run = $this->service->buildPipeline($playlist, app(GeneralSettings::class));
    $phases = $run->phases;

    expect($phases)->toContain(SyncRunPhase::MediaSourceMatch->value)
        ->and(array_search(SyncRunPhase::MediaSourceMatch->value, $phases))
        ->toBeGreaterThan(array_search(SyncRunPhase::VodTmdb->value, $phases))
        ->toBeLessThan(array_search(SyncRunPhase::VodStrm->value, $phases));
});

it('hands a pipeline-scheduled rebuild to the Rust worker with its run', function () {
    $playlist = Playlist::factory()->for($this->user)->create(['prefer_media_server_sources' => true]);
    $worker = app(RustWorker::class);

    (new MatchMediaServerSources($playlist->id, 42, SyncRunPhase::MediaSourceMatch))->handle($worker);

    expect($worker->pushed)->toHaveCount(1)
        ->and($worker->pushed[0]['job'])->toBe('playlist.media-source-match')
        ->and($worker->pushed[0]['data']['context'])->toBe(['sync_run_id' => 42]);
});

it('completes the MediaSourceMatch phase when the playlist is gone', function () {
    $playlist = Playlist::factory()->for($this->user)->create(['prefer_media_server_sources' => true]);
    $run = SyncRun::factory()->create([
        'playlist_id' => $playlist->id,
        'status' => SyncRunStatus::Running->value,
        'phases' => [SyncRunPhase::MediaSourceMatch->value, SyncRunPhase::SyncCompleted->value],
        'context' => ['playlist_id' => $playlist->id],
    ]);
    $worker = app(RustWorker::class);

    (new MatchMediaServerSources(999999, $run->id, SyncRunPhase::MediaSourceMatch))->handle($worker);

    expect($worker->pushed)->toHaveCount(1)
        ->and($worker->pushed[0]['job'])->toBe('sync.complete-phase')
        ->and($worker->pushed[0]['data'])->toBe(['sync_run_id' => $run->id, 'phase' => 'media_source_match']);
});

it('completes the MediaSourceMatch phase when the job fails outside handle()', function () {
    $playlist = Playlist::factory()->for($this->user)->create(['prefer_media_server_sources' => true]);
    $run = SyncRun::factory()->create([
        'playlist_id' => $playlist->id,
        'status' => SyncRunStatus::Running->value,
        'phases' => [SyncRunPhase::MediaSourceMatch->value, SyncRunPhase::SyncCompleted->value],
        'context' => ['playlist_id' => $playlist->id],
    ]);

    // Timeout kill or retryUntil() expiry: handle()'s finally never ran.
    (new MatchMediaServerSources($playlist->id, $run->id, SyncRunPhase::MediaSourceMatch))
        ->failed(new RuntimeException('timed out'));

    expect(app(RustWorker::class)->pushed)->toBe([
        ['job' => 'sync.complete-phase', 'data' => ['sync_run_id' => $run->id, 'phase' => 'media_source_match'], 'queue_suffix' => '', 'delay_seconds' => 0],
    ]);
});

it('skips STRM regeneration when matches are unchanged or the pipeline owns it', function (array $result, ?int $runId) {
    $playlist = Playlist::factory()->for($this->user)->create([
        'prefer_media_server_sources' => true,
        'auto_sync_vod_stream_files' => true,
        'auto_sync_series_stream_files' => true,
    ]);
    $pipeline = Mockery::mock(SyncPipelineService::class);
    $pipeline->shouldReceive('completePhase')->times($runId === null ? 0 : 1);
    app()->instance(SyncPipelineService::class, $pipeline);
    $job = Mockery::mock(QueueJob::class);
    $job->shouldReceive('delete')->once();

    (new MediaSourcesMatched)->handle($job, [
        'playlist_id' => $playlist->id,
        'kind' => 'media_source_match',
        'result' => $result,
        'context' => ['sync_run_id' => $runId],
    ]);

    Bus::assertNotDispatched(SyncVodStrmFiles::class);
    Bus::assertNotDispatched(SyncSeriesStrmFiles::class);
    expect(app(RustWorker::class)->pushed)->toBe([]);
})->with([
    'unchanged' => [['rebuilt' => ['movies' => 1, 'episodes' => 1, 'changed' => false]], null],
    'pipeline' => [['rebuilt' => ['movies' => 1, 'episodes' => 1, 'changed' => true]], 42],
    'failed' => [['error' => 'boom'], null],
]);

it('dispatches the job when the playlist toggle changes', function () {
    $playlist = Playlist::factory()->for($this->user)->create(['prefer_media_server_sources' => false]);

    $playlist->update(['prefer_media_server_sources' => true]);

    Bus::assertDispatched(MatchMediaServerSources::class, fn (MatchMediaServerSources $j) => $j->playlistId === $playlist->id);

    Bus::fake();
    $playlist->update(['name' => 'unrelated change']);
    Bus::assertNotDispatched(MatchMediaServerSources::class);
});

it('chains a source match rebuild for each playlist the worker names after its TMDB lookup', function () {
    $queueJob = Mockery::mock(QueueJob::class);
    $queueJob->shouldReceive('delete')->once();

    (new PanelJobRequested)->handle($queueJob, ['job' => 'fetch_tmdb_ids', 'data' => [
        'vod_playlist_id' => 11, 'series_playlist_id' => null, 'overwrite_existing' => false,
        'user_id' => $this->user->id, 'match_source_playlist_ids' => [21, 22],
    ]]);

    Bus::assertDispatched(FetchTmdbIds::class, fn (FetchTmdbIds $job): bool => $job->vodPlaylistId === 11
        && collect($job->postCompletionJobs)->map(fn (MatchMediaServerSources $match): int => $match->playlistId)->all() === [21, 22]);
});

it('does not dedupe pipeline runs against ad-hoc rebuilds', function () {
    $pipelineJob = new MatchMediaServerSources(7, 42, SyncRunPhase::MediaSourceMatch);
    $otherPipelineJob = new MatchMediaServerSources(7, 99, SyncRunPhase::MediaSourceMatch);
    $adhocJob = new MatchMediaServerSources(7);

    expect($pipelineJob->uniqueId())->toBe('match-media-server-sources-7:42')
        ->and($otherPipelineJob->uniqueId())->toBe('match-media-server-sources-7:99')
        ->and($adhocJob->uniqueId())->toBe('match-media-server-sources-7:adhoc')
        ->and($pipelineJob->uniqueId())->not->toBe($adhocJob->uniqueId());
});
