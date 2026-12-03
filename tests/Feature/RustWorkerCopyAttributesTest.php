<?php

/**
 * A queued CopyAttributesToPlaylist hands its writes to the Rust worker when it's enabled (a
 * dry run, which its caller reads back, stays in PHP); PlaylistAttributesCopied finishes it.
 */

use App\Jobs\CopyAttributesToPlaylist;
use App\Jobs\RustWorker\PlaylistAttributesCopied;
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
    $this->source = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create(['name' => 'Old']));
    $this->target = Playlist::withoutEvents(fn () => Playlist::factory()->for($this->user)->create(['name' => 'New']));
});

it('hands a queued attribute copy to the Rust worker with its mapping', function () {
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('isEnabled')->andReturnTrue();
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

    $job = new CopyAttributesToPlaylist($this->source, $this->target->id, ['name', 'logo'], ['stream_id']);
    $job->setJob(Mockery::mock(QueueJob::class));
    expect($job->handle())->toBe(0);
});

it('keeps a dry run in PHP', function () {
    $worker = Mockery::mock(RustWorker::class)->makePartial();
    $worker->shouldReceive('isEnabled')->andReturnTrue();
    $worker->shouldNotReceive('push');
    app()->instance(RustWorker::class, $worker);

    $job = new CopyAttributesToPlaylist($this->source, $this->target->id, [], ['stream_id'], migrationMode: true, resolvedMap: [], dryRun: true);
    $job->setJob(Mockery::mock(QueueJob::class));
    $job->handle();

    expect($job->report['matched'])->toBe(0);
});

it('notifies once the Rust worker wrote the copy', function () {
    $queueJob = Mockery::mock(QueueJob::class);
    $queueJob->shouldReceive('delete')->once();

    (new PlaylistAttributesCopied)->handle($queueJob, [
        'result' => ['results' => 4, 'updated' => 3, 'created' => 1, 'duplicate_match_keys' => 0, 'report' => null, 'tag_candidates' => []],
        'context' => ['source_id' => $this->source->id, 'target_id' => $this->target->id, 'migration_mode' => false],
    ]);

    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => $notification->data['body'] === '"Old" settings have been copied successfully. 4 channels updated on target "New".');
});
