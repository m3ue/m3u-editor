<?php

/**
 * A queued playlist duplication hands the copy to the Rust worker when it's enabled; the
 * worker's PlaylistDuplicated callback sends the PHP job's notifications.
 */

use App\Jobs\DuplicatePlaylist;
use App\Jobs\RustWorker\PlaylistDuplicated;
use App\Models\Playlist;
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
    $this->playlist = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create(['name' => 'Source']));
    $this->callbackJob = function (): QueueJob {
        $job = Mockery::mock(QueueJob::class);
        $job->shouldReceive('delete')->once();

        return $job;
    };
});

it('hands a queued duplication to the Rust worker with the copy\'s name', function () {
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('isEnabled')->andReturnTrue();
    $worker->shouldReceive('push')->once()->withArgs(fn (string $name, array $data): bool => $name === 'playlist.duplicate'
        && $data['options'] === ['playlist_id' => $this->playlist->id, 'name' => 'Source (Copy)'])
        ->andReturn('id');
    app()->instance(RustWorker::class, $worker);

    $job = new DuplicatePlaylist($this->playlist);
    $job->setJob(Mockery::mock(QueueJob::class));
    $job->handle();

    expect(Playlist::count())->toBe(1);
});

it('notifies when the Rust copy finished or failed', function () {
    (new PlaylistDuplicated)->handle(($this->callbackJob)(), ['result' => ['playlist_id' => 9, 'name' => 'Source (Copy)'], 'context' => ['playlist_id' => $this->playlist->id]]);
    (new PlaylistDuplicated)->failed(($this->callbackJob)(), ['result' => ['message' => 'boom'], 'context' => ['playlist_id' => $this->playlist->id]]);

    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => $notification->data['body'] === '"Source" has been duplicated successfully, new playlist: "Source (Copy)"');
    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => $notification->data['body'] === 'boom');
});
