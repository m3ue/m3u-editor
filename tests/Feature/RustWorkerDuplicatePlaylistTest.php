<?php

/**
 * A playlist duplication hands the copy to the Rust worker, which sends the notifications
 * itself (rust-worker/src/playlist/duplicate.rs).
 */

use App\Jobs\DuplicatePlaylist;
use App\Models\Playlist;
use App\Models\User;
use App\Services\RustWorker;
use Illuminate\Support\Facades\Bus;

beforeEach(function () {
    Bus::fake();
    $this->user = User::factory()->create();
    $this->playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create(['name' => 'Source']));
});

it('hands a queued duplication to the Rust worker with the copy\'s name', function () {
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('isEnabled')->andReturnTrue();
    $worker->shouldReceive('push')->once()->withArgs(fn (string $name, array $data): bool => $name === 'playlist.duplicate'
        && $data['options'] === ['playlist_id' => $this->playlist->id, 'name' => 'Source (Copy)'])
        ->andReturn('id');
    app()->instance(RustWorker::class, $worker);

    (new DuplicatePlaylist($this->playlist))->handle();

    expect(Playlist::count())->toBe(1);
});
