<?php

/**
 * A custom playlist's processing rules go to the Rust worker, which sends the notification
 * itself (rust-worker/src/custom_playlist/). Its add/detach jobs and duplicates are covered by
 * rust-worker/tests/custom_playlist_items.rs and custom_playlist_duplicate.rs.
 */

use App\Jobs\RunCustomPlaylistProcessing;
use App\Models\CustomPlaylist;
use App\Models\User;
use App\Services\RustWorker;
use Illuminate\Support\Facades\Bus;

beforeEach(function () {
    Bus::fake();
    $this->user = User::factory()->create();
    $this->custom = CustomPlaylist::factory()->for($this->user)->create();
});

it('hands a custom playlist\'s processing rules to the Rust worker', function () {
    $this->custom->updateQuietly(['processing_config' => [
        ['enabled' => true, 'action' => 'recount', 'type' => 'live', 'start' => 5],
        ['enabled' => false, 'action' => 'sort_alpha'],
    ]]);
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('isEnabled')->andReturnTrue();
    $worker->shouldReceive('push')->once()->withArgs(fn (string $name, array $data): bool => $name === 'custom-playlist.processing'
        && $data['options']['uuid'] === $this->custom->uuid
        && $data['options']['rules'] === [['enabled' => true, 'action' => 'recount', 'type' => 'live', 'start' => 5]])
        ->andReturn('id');
    app()->instance(RustWorker::class, $worker);

    (new RunCustomPlaylistProcessing($this->custom->fresh()))->handle();
});
