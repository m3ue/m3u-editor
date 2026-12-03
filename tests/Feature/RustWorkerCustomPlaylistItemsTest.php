<?php

/**
 * Custom playlist add/detach jobs queued from the tables hand their chunks to the Rust worker
 * when it's enabled (the tags still resolved in PHP); the worker's callback sends the batch's
 * notification.
 */

use App\Jobs\AddItemsToCustomPlaylist;
use App\Jobs\AddItemsToCustomPlaylistChunk;
use App\Jobs\DetachItemsFromCustomPlaylist;
use App\Jobs\DuplicateCustomPlaylist;
use App\Jobs\RunCustomPlaylistProcessing;
use App\Jobs\RustWorker\CustomPlaylistDuplicated;
use App\Jobs\RustWorker\CustomPlaylistItemsProcessed;
use App\Jobs\RustWorker\CustomPlaylistProcessed;
use App\Models\CustomPlaylist;
use App\Models\User;
use App\Services\RustWorker;
use Filament\Notifications\DatabaseNotification;
use Illuminate\Contracts\Queue\Job as QueueJob;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Notification;
use Spatie\Tags\Tag;

beforeEach(function () {
    Bus::fake();
    Notification::fake();
    $this->user = User::factory()->create();
    $this->custom = CustomPlaylist::factory()->for($this->user)->create();
    $this->worker = function (Closure $check) {
        $mock = Mockery::mock(RustWorker::class)->makePartial();
        $mock->shouldReceive('isEnabled')->andReturnTrue();
        $mock->shouldReceive('push')->once()->withArgs(fn (string $name, array $data): bool => $name === 'custom-playlist.items' && $check($data))->andReturn('id');
        app()->instance(RustWorker::class, $mock);
    };
});

it('hands an add job\'s chunks to the Rust worker with the tag it created', function () {
    ($this->worker)(function (array $data): bool {
        $tag = Tag::findFromString('Favorites', $this->custom->uuid);

        return $data['options']['chunks'] === [['kind' => 'add', 'custom_playlist_id' => $this->custom->id, 'item_ids' => [3, 4], 'tag_id' => $tag->id, 'type' => 'channel']]
            && $data['options']['playlist_tag_ids'] === [$tag->id]
            && $data['context']['userId'] === $this->user->id;
    });

    $job = new AddItemsToCustomPlaylist($this->user->id, [3, 4], $this->custom->id, ['mode' => 'create', 'new_category' => 'Favorites']);
    $job->setJob(Mockery::mock(QueueJob::class));
    $job->handle();

    Bus::assertNothingBatched();
});

it('hands a detach job\'s chunks to the Rust worker', function () {
    ($this->worker)(fn (array $data): bool => $data['options']['chunks'][0]['kind'] === 'detach' && $data['options']['chunks'][0]['type'] === 'series');

    $job = new DetachItemsFromCustomPlaylist($this->user->id, [7], $this->custom->id, 'series');
    $job->setJob(Mockery::mock(QueueJob::class));
    $job->handle();
});

it('keeps the batch for an inline run', function () {
    (new AddItemsToCustomPlaylist($this->user->id, [3], $this->custom->id, ['mode' => 'select']))->handle();

    Bus::assertBatched(fn ($batch): bool => $batch->jobs->first() instanceof AddItemsToCustomPlaylistChunk);
});

it('notifies with the failed chunk count', function () {
    $queueJob = Mockery::mock(QueueJob::class);
    $queueJob->shouldReceive('delete')->once();

    (new CustomPlaylistItemsProcessed)->handle($queueJob, [
        'result' => ['total' => 3, 'failed' => 1],
        'context' => ['userId' => $this->user->id, 'completedTitle' => 'Done', 'completedBody' => 'All added', 'failedTitle' => 'Failed'],
    ]);

    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => $notification->data['body'] === '1 of 3 chunks failed to process. Check the logs for details.');
});

it('hands a custom playlist\'s processing rules to the Rust worker and notifies when they ran', function () {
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

    $job = new RunCustomPlaylistProcessing($this->custom->fresh());
    $job->setJob(Mockery::mock(QueueJob::class));
    $job->handle();

    $queueJob = Mockery::mock(QueueJob::class);
    $queueJob->shouldReceive('delete')->once();
    (new CustomPlaylistProcessed)->handle($queueJob, ['result' => ['sort_rules' => 0, 'renumber_rules' => 1, 'completed_in' => 0.2], 'context' => ['custom_playlist_id' => $this->custom->id]]);

    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => $notification->data['body'] === "Ran 1 renumber rule for \"{$this->custom->name}\" in 0.2s.");
});

it('hands a duplication\'s links to the Rust worker once the copy and its tags exist, and removes the copy when they failed', function () {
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

    $job = new DuplicateCustomPlaylist($this->custom);
    $job->setJob(Mockery::mock(QueueJob::class));
    $job->handle();

    $copy = CustomPlaylist::findOrFail($pushed['options']['copy_id']);
    $copyTag = Tag::findFromString('News', $copy->uuid);
    expect($pushed['options']['group_tags'])->toBe([[$tag->id, $copyTag->id]])
        ->and($pushed['options']['source_uuid'])->toBe($this->custom->uuid);

    $queueJob = Mockery::mock(QueueJob::class);
    $queueJob->shouldReceive('delete')->once();
    (new CustomPlaylistDuplicated)->failed($queueJob, ['result' => ['message' => 'boom'], 'context' => ['source_id' => $this->custom->id, 'copy_id' => $copy->id]]);

    expect(CustomPlaylist::find($copy->id))->toBeNull()
        ->and(Tag::find($copyTag->id))->toBeNull();
    Notification::assertSentTo($this->user, DatabaseNotification::class, fn (DatabaseNotification $notification): bool => $notification->data['body'] === 'boom');
});
