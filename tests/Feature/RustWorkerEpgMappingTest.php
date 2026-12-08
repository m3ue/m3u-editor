<?php

/**
 * An EPG mapping hands its matching (exact and similarity) and channel updates to the Rust
 * worker, which completes (or fails) the map itself. The candidate build is handed over the
 * same way.
 */

use App\Jobs\BuildEpgMapCandidatesJob;
use App\Jobs\MapPlaylistChannelsToEpg;
use App\Models\Channel;
use App\Models\Epg;
use App\Models\EpgMap;
use App\Models\Playlist;
use App\Models\User;
use App\Services\RustWorker;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Notification;

beforeEach(function () {
    Bus::fake();
    Notification::fake();

    $this->user = User::factory()->create();
    $this->epg = Epg::withoutEvents(fn () => Epg::factory()->for($this->user)->create());
    $this->playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create());
});

it('hands a mapping\'s channels to the Rust worker', function () {
    $channels = Channel::factory()->count(3)->for($this->user)->for($this->playlist)->create(['is_vod' => false, 'epg_map_enabled' => true, 'epg_channel_id' => null]);
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('push')->once()->withArgs(fn (string $job, array $data): bool => $job === 'epg.map-channels'
        && $data['options']['epg_id'] === $this->epg->id
        && $data['options']['channel_ids'] === $channels->modelKeys()
        && $data['options']['total_channels'] === 3
        && (array) $data['options']['settings'] === ['skip_missing' => true]
        && $data['context']['map_id'] === $data['options']['map_id']
        && $data['context']['batch_no'] === EpgMap::find($data['options']['map_id'])->uuid)
        ->andReturn('id');
    app()->instance(RustWorker::class, $worker);

    (new MapPlaylistChannelsToEpg(epg: $this->epg->id, playlist: $this->playlist->id, settings: ['skip_missing' => true]))->handle();

    expect(EpgMap::sole()->processing)->toBeTrue();
});

it('hands a candidate build to the Rust worker with the translated review reasons', function () {
    $map = EpgMap::factory()->create(['epg_id' => $this->epg->id, 'user_id' => $this->user->id, 'playlist_id' => $this->playlist->id, 'settings' => ['remove_quality_indicators' => true]]);
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('push')->once()->withArgs(fn (string $job, array $data): bool => $job === 'epg.build-map-candidates'
        && $data['options']['map_id'] === $map->id
        && $data['options']['playlist_id'] === $this->playlist->id
        && (array) $data['options']['settings'] === ['remove_quality_indicators' => true]
        && $data['options']['reasons']['exact'] === 'Exact normalized :field'
        && $data['context'] === ['map_id' => $map->id])
        ->andReturn('id');
    app()->instance(RustWorker::class, $worker);

    (new BuildEpgMapCandidatesJob($map->id))->handle();

    expect($map->refresh()->candidates_building)->toBeTrue();
});
