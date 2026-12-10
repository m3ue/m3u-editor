<?php

/**
 * CopyAttributesToPlaylist hands its writes and their finish to the Rust worker (the
 * copy-attributes parity suite checks the writes).
 */

use App\Jobs\CopyAttributesToPlaylist;
use App\Models\Playlist;
use App\Models\User;
use App\Services\RustWorker;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Notification;

beforeEach(function () {
    Bus::fake();
    Notification::fake();
    $this->user = User::factory()->create();
    $this->source = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create(['name' => 'Old']));
    $this->target = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create(['name' => 'New']));
});

it('hands an attribute copy to the Rust worker with its mapping', function () {
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('push')->once()->withArgs(fn (string $name, array $data): bool => $name === 'playlist.copy-attributes'
        && $data['options']['mapping'] === [
            ['source' => 'name', 'targets' => ['name_custom', 'name'], 'fallback' => true],
            ['source' => 'logo_internal', 'targets' => ['logo'], 'fallback' => false],
        ]
        && $data['options']['match_attributes'] === ['stream_id']
        && $data['options']['migration'] === null
        && $data['context'] === ['source_id' => $this->source->id, 'target_id' => $this->target->id, 'migration_mode' => false])
        ->andReturn('id');
    app()->instance(RustWorker::class, $worker);

    (new CopyAttributesToPlaylist($this->source, $this->target->id, ['name', 'logo'], ['stream_id']))->handle();
});
