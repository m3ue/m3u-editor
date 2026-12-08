<?php

/**
 * Unmerges hand their work to the Rust worker, which sends the notification itself
 * (rust-worker/src/playlist/unmerge.rs).
 */

use App\Jobs\UnmergeChannels;
use App\Jobs\UnmergeEpisodes;
use App\Models\User;
use App\Services\RustWorker;
use Illuminate\Support\Facades\Bus;

beforeEach(function () {
    Bus::fake();
    $this->user = User::factory()->create();
});

it('hands queued unmerges to the Rust worker with their scope', function (object $job, array $options) {
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('isEnabled')->andReturnTrue();
    $worker->shouldReceive('push')->once()->withArgs(fn (string $name, array $data): bool => $name === 'unmerge'
        && $data['options'] === array_merge(['kind' => $options['kind'], 'user_id' => $this->user->id], $options)
        && $data['context']['job'] === $job::class)
        ->andReturn('id');
    app()->instance(RustWorker::class, $worker);

    $job->handle();
})->with([
    'a group\'s channels' => fn () => [new UnmergeChannels($this->user, groupId: 4), ['kind' => 'channels', 'playlist_id' => null, 'group_id' => 4, 'reactivate' => false]],
    'a playlist\'s episodes' => fn () => [new UnmergeEpisodes($this->user, playlistId: 3, reactivateEpisodes: true), ['kind' => 'episodes', 'playlist_id' => 3, 'reactivate' => true]],
]);
