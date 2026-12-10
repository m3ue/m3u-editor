<?php

/**
 * Probes and STRM syncs queued outside the sync pipeline, and ad-hoc media source rebuilds,
 * hand their work to the Rust worker when it's enabled, and its callbacks finish
 * them as the PHP orchestrators would (no phase to complete).
 */

use App\Jobs\ProbeChannelStreams;
use App\Jobs\SyncSeriesStrmFiles;
use App\Jobs\SyncVodStrmFiles;
use App\Models\Channel;
use App\Models\Playlist;
use App\Models\Series;
use App\Models\User;
use App\Services\RustWorker;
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
});

it('hands a probe of named channels to the Rust worker without a playlist', function () {
    ($this->worker)()->shouldReceive('probeLiveStreams')->once()->withArgs(fn (?Playlist $playlist, ProbeChannelStreams $probe, array $context): bool => $playlist === null
        && $context === ['sync_run_id' => null, 'channel_ids' => [7, 9]]
        && $probe->rustOptions(null)['playlist_id'] === 0
        && $probe->rustOptions(null)['channel_ids'] === [7, 9]);

    ($this->queued)(new ProbeChannelStreams(channelIds: [7, 9]))->handle();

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
