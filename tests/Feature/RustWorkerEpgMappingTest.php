<?php

/**
 * A queued EPG mapping hands its chunks (exact and similarity matching) and channel updates to
 * the Rust worker when it's enabled; the worker's EpgChannelsMapped callback queues the
 * mapping's completion, guarded like the chain, or fails the map.
 */

use App\Enums\Status;
use App\Jobs\BuildEpgMapCandidatesJob;
use App\Jobs\MapEpgToChannelsComplete;
use App\Jobs\MapPlaylistChannelsToEpg;
use App\Jobs\MapPlaylistChannelsToEpgChunk;
use App\Jobs\Middleware\SkipIfSyncReset;
use App\Jobs\RustWorker\EpgChannelsMapped;
use App\Jobs\RustWorker\EpgMapCandidatesBuilt;
use App\Models\Channel;
use App\Models\Epg;
use App\Models\EpgMap;
use App\Models\Playlist;
use App\Models\User;
use App\Services\RustWorker;
use Illuminate\Contracts\Queue\Job as QueueJob;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Notification;

beforeEach(function () {
    Bus::fake();
    Notification::fake();

    $this->user = User::factory()->create();
    $this->epg = Epg::withoutEvents(fn () => Epg::factory()->for($this->user)->create());
    $this->playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create());
    $this->callbackJob = function (): QueueJob {
        $job = Mockery::mock(QueueJob::class);
        $job->shouldReceive('delete')->once();

        return $job;
    };
});

it('hands a queued mapping\'s chunks to the Rust worker', function () {
    $channels = Channel::factory()->count(3)->for($this->user)->for($this->playlist)->create(['is_vod' => false, 'epg_map_enabled' => true, 'epg_channel_id' => null]);
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('isEnabled')->andReturnTrue();
    $worker->shouldReceive('push')->once()->withArgs(fn (string $job, array $data): bool => $job === 'epg.map-channels'
        && $data['options']['epg_id'] === $this->epg->id
        && $data['options']['channel_ids'] === $channels->modelKeys()
        && $data['options']['total_channels'] === 3
        && (array) $data['options']['settings'] === ['skip_missing' => true]
        && $data['context']['map_id'] === $data['options']['map_id']
        && $data['context']['batch_no'] === EpgMap::find($data['options']['map_id'])->uuid)
        ->andReturn('id');
    app()->instance(RustWorker::class, $worker);

    $job = new MapPlaylistChannelsToEpg(epg: $this->epg->id, playlist: $this->playlist->id, settings: ['skip_missing' => true]);
    $job->setJob(Mockery::mock(QueueJob::class));
    $job->handle();

    Bus::assertNotDispatched(MapPlaylistChannelsToEpgChunk::class);
    expect(EpgMap::sole()->processing)->toBeTrue();
});

it('queues the guarded completion with the mapped count once the Rust run finished', function () {
    $map = EpgMap::factory()->create(['epg_id' => $this->epg->id, 'user_id' => $this->user->id]);

    (new EpgChannelsMapped)->handle(($this->callbackJob)(), [
        'result' => ['mapped' => 12, 'reset' => false],
        'context' => ['epg_id' => $this->epg->id, 'map_id' => $map->id, 'batch_no' => 'batch', 'channel_count' => 20, 'start' => '2026-12-03T08:00:00+00:00', 'queued_at' => 1796284800.5],
    ]);

    Bus::assertDispatched(MapEpgToChannelsComplete::class, fn (MapEpgToChannelsComplete $complete): bool => $complete->epg->is($this->epg)
        && $complete->mappedCount === 12
        && $complete->channelCount === 20
        && $complete->batchNo === 'batch'
        && collect($complete->middleware)->contains(fn (object $middleware): bool => $middleware instanceof SkipIfSyncReset));
});

it('fails the map when the Rust run failed', function () {
    $map = EpgMap::factory()->create(['epg_id' => $this->epg->id, 'user_id' => $this->user->id, 'status' => Status::Processing, 'processing' => true]);

    (new EpgChannelsMapped)->failed(($this->callbackJob)(), [
        'result' => ['message' => 'preg_replace(): Compilation failed'],
        'context' => ['epg_id' => $this->epg->id, 'map_id' => $map->id],
    ]);

    expect($map->refresh())
        ->status->toBe(Status::Failed)
        ->processing->toBeFalse()
        ->errors->toBe("Error processing \"{$map->name}\": preg_replace(): Compilation failed");
});

it('hands a queued candidate build to the Rust worker with the translated review reasons', function () {
    $map = EpgMap::factory()->create(['epg_id' => $this->epg->id, 'user_id' => $this->user->id, 'playlist_id' => $this->playlist->id, 'settings' => ['remove_quality_indicators' => true]]);
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('isEnabled')->andReturnTrue();
    $worker->shouldReceive('push')->once()->withArgs(fn (string $job, array $data): bool => $job === 'epg.build-map-candidates'
        && $data['options']['map_id'] === $map->id
        && $data['options']['playlist_id'] === $this->playlist->id
        && (array) $data['options']['settings'] === ['remove_quality_indicators' => true]
        && $data['options']['reasons']['exact'] === 'Exact normalized :field'
        && $data['context'] === ['map_id' => $map->id])
        ->andReturn('id');
    app()->instance(RustWorker::class, $worker);

    $build = new BuildEpgMapCandidatesJob($map->id);
    $build->setJob(Mockery::mock(QueueJob::class));
    $build->handle();

    expect($map->refresh()->candidates_building)->toBeTrue();
});

it('marks the review ready once the Rust build finished, and clears the flag when it failed', function () {
    $map = EpgMap::factory()->create(['epg_id' => $this->epg->id, 'user_id' => $this->user->id, 'candidates_building' => true]);

    (new EpgMapCandidatesBuilt)->handle(($this->callbackJob)(), ['result' => ['reviewed' => 0], 'context' => ['map_id' => $map->id]]);

    expect($map->refresh())
        ->candidates_building->toBeFalse()
        ->candidates_progress->toEqual(100)
        ->candidates_built_at->not->toBeNull();

    $map->update(['candidates_building' => true]);
    (new EpgMapCandidatesBuilt)->failed(($this->callbackJob)(), ['result' => ['message' => 'boom'], 'context' => ['map_id' => $map->id]]);

    expect($map->refresh()->candidates_building)->toBeFalse();
});
