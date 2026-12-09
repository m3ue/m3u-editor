<?php

/**
 * A custom playlist's processing rules and duplications go to the Rust worker, which sends the
 * notification itself (rust-worker/src/custom_playlist/). Its add/detach jobs are covered by
 * rust-worker/tests/custom_playlist_items.rs.
 */

use App\Jobs\DuplicateCustomPlaylist;
use App\Jobs\RunCustomPlaylistProcessing;
use App\Models\CustomPlaylist;
use App\Models\User;
use App\Services\RustWorker;
use Illuminate\Support\Facades\Bus;
use Spatie\Tags\Tag;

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

it('hands a duplication\'s links to the Rust worker once the copy and its tags exist', function () {
    $tag = Tag::findOrCreate('News', $this->custom->uuid);
    $this->custom->attachTag($tag);
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('isEnabled')->andReturnTrue();
    $pushed = null;
    $worker->shouldReceive('push')->once()->withArgs(function (string $name, array $data) use (&$pushed): bool {
        $pushed = $data;

        return $name === 'custom-playlist.duplicate-items';
    })->andReturn('id');
    app()->instance(RustWorker::class, $worker);

    (new DuplicateCustomPlaylist($this->custom))->handle();

    $copy = CustomPlaylist::findOrFail($pushed['options']['copy_id']);
    $copyTag = Tag::findFromString('News', $copy->uuid);
    expect($pushed['options']['group_tags'])->toBe([[$tag->id, $copyTag->id]])
        ->and($pushed['options']['source_uuid'])->toBe($this->custom->uuid)
        ->and($pushed['context']['copy_name'])->toBe($copy->name);
});
