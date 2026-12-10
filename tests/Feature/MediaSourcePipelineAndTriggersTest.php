<?php

use App\Enums\SyncRunPhase;
use App\Jobs\RustWorker\MediaSourcesMatched;
use App\Models\Channel;
use App\Models\Playlist;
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

    expect(app(RustWorker::class)->pushed)->toBe([]);
})->with([
    'unchanged' => [['rebuilt' => ['movies' => 1, 'episodes' => 1, 'changed' => false]], null],
    'pipeline' => [['rebuilt' => ['movies' => 1, 'episodes' => 1, 'changed' => true]], 42],
    'failed' => [['error' => 'boom'], null],
]);

it('rebuilds the matches when the playlist toggle changes', function () {
    $playlist = Playlist::factory()->for($this->user)->create(['prefer_media_server_sources' => false]);

    $playlist->update(['prefer_media_server_sources' => true]);
    $playlist->update(['name' => 'unrelated change']);

    expect(app(RustWorker::class)->followUps())->toBe([['step' => 'match_sources', 'playlist_id' => $playlist->id]]);
});
