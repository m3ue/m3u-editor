<?php

/**
 * Probes, STRM syncs, series metadata fetches and ad-hoc media source rebuilds queued outside the
 * sync pipeline hand their work to the Rust worker when it's enabled, and its callbacks finish
 * them as the PHP orchestrators would (no phase to complete).
 */

use App\Jobs\MatchMediaServerSources;
use App\Jobs\ProbeChannelStreams;
use App\Jobs\ProbeStreams;
use App\Jobs\ProcessM3uImportSeriesEpisodes;
use App\Jobs\RustWorker\MediaSourcesMatched;
use App\Jobs\RustWorker\StrmFilesSynced;
use App\Jobs\SyncSeriesStrmFiles;
use App\Jobs\SyncVodStrmFiles;
use App\Models\Channel;
use App\Models\Playlist;
use App\Models\Series;
use App\Models\User;
use App\Services\RustWorker;
use App\Services\SyncPipelineService;
use App\Settings\GeneralSettings;
use Illuminate\Contracts\Queue\Job as QueueJob;
use Illuminate\Support\Facades\Bus;

beforeEach(function () {
    Bus::fake();

    $this->user = User::factory()->create();
    $this->playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create());
    $this->queued = function (object $job): object {
        $job->setJob(Mockery::mock(QueueJob::class));

        return $job;
    };
    $this->worker = function () {
        $mock = Mockery::mock(RustWorker::class)->makePartial();
        $mock->shouldReceive('isEnabled')->andReturnTrue();
        app()->instance(RustWorker::class, $mock);

        return $mock;
    };
    $this->callbackJob = function (): QueueJob {
        $job = Mockery::mock(QueueJob::class);
        $job->shouldReceive('delete')->once();

        return $job;
    };
});

it('hands a probe of named channels to the Rust worker without a playlist', function () {
    ($this->worker)()->shouldReceive('probeLiveStreams')->once()->withArgs(fn (?Playlist $playlist, ProbeChannelStreams $probe, array $context): bool => $playlist === null
        && $context === ['sync_run_id' => null, 'channel_ids' => [7, 9]]
        && $probe->rustOptions(null)['playlist_id'] === 0
        && $probe->rustOptions(null)['channel_ids'] === [7, 9]);

    ($this->queued)(new ProbeChannelStreams(channelIds: [7, 9]))->handle();

    Bus::assertNothingDispatched();
});

it('hands a playlist\'s VOD probe to the Rust worker', function () {
    ($this->worker)()->shouldReceive('probeVodStreams')->once()->withArgs(fn (Playlist $playlist, ProbeStreams $probe, array $context): bool => $playlist->is($this->playlist)
        && $context === ['sync_run_id' => null]);

    ($this->queued)(new ProbeStreams(playlistId: $this->playlist->id))->handle();

    Bus::assertNothingDispatched();
});

it('hands a playlist-wide STRM sync to the Rust worker, and a filtered one per playlist with its ids', function () {
    $movie = Channel::factory()->for($this->playlist)->for($this->user)->create(['is_vod' => true]);
    $series = Series::factory()->create(['user_id' => $this->user->id, 'playlist_id' => $this->playlist->id]);
    $worker = ($this->worker)();
    $worker->shouldReceive('syncVodStrmFiles')->once()->withArgs(fn (SyncVodStrmFiles $sync, array $context): bool => $context === ['sync_run_id' => null, 'completion_phase' => null, 'notify' => true, 'channel_ids' => null]);
    $worker->shouldReceive('syncSeriesStrmFiles')->once()->withArgs(fn (SyncSeriesStrmFiles $sync, array $context): bool => $context === ['sync_run_id' => null, 'completion_phase' => null, 'notify' => false, 'series_ids' => null]);
    $worker->shouldReceive('syncVodStrmFiles')->once()->withArgs(fn (SyncVodStrmFiles $sync, array $context): bool => $context['channel_ids'] === [$movie->id] && $sync->playlist_id === $this->playlist->id);
    $worker->shouldReceive('syncSeriesStrmFiles')->once()->withArgs(fn (SyncSeriesStrmFiles $sync, array $context): bool => $context['series_ids'] === [$series->id] && $sync->playlist_id === $this->playlist->id);

    ($this->queued)(new SyncVodStrmFiles(playlist: $this->playlist))->handle();
    ($this->queued)(new SyncSeriesStrmFiles(notify: false, playlist_id: $this->playlist->id, user_id: $this->user->id))->handle();
    ($this->queued)(new SyncVodStrmFiles(playlist: $this->playlist, channel_ids: [$movie->id]))->handle();
    ($this->queued)(new SyncSeriesStrmFiles(playlist_id: $this->playlist->id, user_id: $this->user->id, series_ids: [$series->id]))->handle();
});

it('queues the playlist\'s auto-probe after a STRM sync queued outside the pipeline', function () {
    $this->playlist->updateQuietly(['auto_probe_vod_streams' => true]);
    $this->mock(SyncPipelineService::class)->shouldNotReceive('completePhase');

    (new StrmFilesSynced)->handle(($this->callbackJob)(), [
        'playlist_id' => $this->playlist->id,
        'kind' => 'vod',
        'stage' => 'completed',
        'result' => ['total' => 3],
        'context' => ['sync_run_id' => null, 'completion_phase' => null, 'notify' => false],
    ]);

    Bus::assertDispatched(ProbeStreams::class, fn (ProbeStreams $probe): bool => $probe->playlistId === $this->playlist->id && ! $probe->isSeriesProbe);
});

it('hands a playlist\'s series metadata fetch to the Rust worker without aborting on a failed series', function () {
    Series::factory()->create(['user_id' => $this->user->id, 'playlist_id' => $this->playlist->id, 'enabled' => true]);
    ($this->worker)()->shouldReceive('fetchSeriesMetadata')->once()->withArgs(fn (Playlist $playlist, array $options, array $context): bool => $playlist->is($this->playlist)
        && $options['overwrite_existing'] === true
        && $options['abort_on_failure'] === false
        && $options['preserve_series_metadata'] === false
        && $context['sync_run_id'] === null
        && $context['total'] === 1);

    ($this->queued)(new ProcessM3uImportSeriesEpisodes(playlist_id: $this->playlist->id, overwrite_existing: true, user_id: $this->user->id))
        ->handle(app(GeneralSettings::class));
});

it('hands an ad-hoc media source rebuild to the Rust worker, which refreshes STRM files when it changed', function () {
    ($this->worker)()->shouldReceive('matchMediaSources')->once()->withArgs(fn (Playlist $playlist, array $context): bool => $playlist->is($this->playlist)
        && $context === ['sync_run_id' => null]);
    ($this->queued)(new MatchMediaServerSources($this->playlist->id))->handle();

    $this->playlist->updateQuietly(['auto_sync_vod_stream_files' => true]);
    $this->mock(SyncPipelineService::class)->shouldNotReceive('completePhase');
    (new MediaSourcesMatched)->handle(($this->callbackJob)(), [
        'playlist_id' => $this->playlist->id,
        'kind' => 'media_source_match',
        'result' => ['rebuilt' => ['movies' => 1, 'episodes' => 0, 'changed' => true]],
        'context' => ['sync_run_id' => null],
    ]);

    Bus::assertDispatched(SyncVodStrmFiles::class);
});
