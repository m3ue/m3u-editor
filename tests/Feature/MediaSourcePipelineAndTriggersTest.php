<?php

use App\Jobs\RustWorker\MediaSourcesMatched;
use App\Models\Playlist;
use App\Models\User;
use App\Services\RustWorker;
use App\Services\SyncPipelineService;
use Illuminate\Contracts\Queue\Job as QueueJob;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Cache;
use Illuminate\Support\Facades\Http;

uses(RefreshDatabase::class);

beforeEach(function () {
    // NOTE: no Event::fake() here: a full event fake swallows Eloquent model
    // events, and the toggle test asserts on the Playlist::updated listener.
    config()->set('cache.default', 'array');
    Cache::flush();
    Bus::fake();
    Http::preventStrayRequests();

    $this->user = User::factory()->create();
});

it('skips STRM regeneration when matches are unchanged or the pipeline owns it', function (array $result, ?int $runId) {
    $playlist = Playlist::factory()->for($this->user)->createQuietly([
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
