<?php

/**
 * Queued unmerges hand their work to the Rust worker when it's enabled; the worker's Unmerged
 * callback sends the PHP job's notification.
 */

use App\Jobs\RustWorker\Unmerged;
use App\Jobs\UnmergeChannels;
use App\Jobs\UnmergeEpisodes;
use App\Models\User;
use App\Services\RustWorker;
use Filament\Notifications\DatabaseNotification;
use Illuminate\Contracts\Queue\Job as QueueJob;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Notification;

beforeEach(function () {
    Bus::fake();
    Notification::fake();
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

    $job->setJob(Mockery::mock(QueueJob::class));
    $job->handle();
})->with([
    'a group\'s channels' => fn () => [new UnmergeChannels($this->user, groupId: 4), ['kind' => 'channels', 'playlist_id' => null, 'group_id' => 4, 'reactivate' => false]],
    'a playlist\'s episodes' => fn () => [new UnmergeEpisodes($this->user, playlistId: 3, reactivateEpisodes: true), ['kind' => 'episodes', 'playlist_id' => 3, 'reactivate' => true]],
]);

it('sends the job\'s notification with the reactivated count', function () {
    $queueJob = Mockery::mock(QueueJob::class);
    $queueJob->shouldReceive('delete')->once();

    (new Unmerged)->handle($queueJob, [
        'result' => ['reactivated' => 5],
        'context' => ['job' => UnmergeChannels::class, 'user_id' => $this->user->id, 'playlist_id' => 3, 'group_id' => null],
    ]);

    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => $notification->data['body']
        === 'Channels in the specified playlist have been unmerged successfully. 5 channel(s) were reactivated.');
});
