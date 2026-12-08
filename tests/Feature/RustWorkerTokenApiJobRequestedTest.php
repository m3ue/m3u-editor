<?php

use App\Jobs\AddItemsToCustomPlaylist;
use App\Jobs\DetachItemsFromCustomPlaylist;
use App\Jobs\RustWorker\TokenApiJobRequested;
use App\Jobs\SyncPlexDvrJob;
use App\Models\MediaServerIntegration;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Queue;

beforeEach(function () {
    Queue::fake();
    $this->queueJob = Mockery::mock(Job::class);
    $this->queueJob->shouldReceive('delete')->once();
});

it('queues the Plex DVR sync the Rust token API asked for', function () {
    MediaServerIntegration::factory()->create([
        'type' => 'plex',
        'enabled' => true,
        'plex_management_enabled' => true,
        'plex_dvr_id' => '12',
        'plex_dvr_tuners' => [],
    ]);

    (new TokenApiJobRequested)->handle($this->queueJob, ['job' => 'plex_dvr_sync', 'data' => []]);

    Queue::assertPushed(SyncPlexDvrJob::class, fn (SyncPlexDvrJob $job): bool => $job->trigger === 'channel_observer');
});

it('skips the Plex DVR sync without an eligible integration', function () {
    (new TokenApiJobRequested)->handle($this->queueJob, ['job' => 'plex_dvr_sync', 'data' => []]);

    Queue::assertNothingPushed();
});

it('runs the custom playlist attach the Rust token API asked for', function () {
    Bus::fake([AddItemsToCustomPlaylist::class]);

    (new TokenApiJobRequested)->handle($this->queueJob, ['job' => 'custom_playlist_attach', 'data' => [
        'user_id' => 3, 'item_ids' => [11, 12], 'custom_playlist_id' => 5, 'data' => ['mode' => 'select', 'category' => 'Sports'],
    ]]);

    Bus::assertDispatched(AddItemsToCustomPlaylist::class, fn (AddItemsToCustomPlaylist $job): bool => $job->userId === 3
        && $job->itemIds === [11, 12]
        && $job->customPlaylistId === 5
        && $job->data === ['mode' => 'select', 'category' => 'Sports']
        && $job->type === 'channel');
});

it('runs the custom playlist detach the Rust token API asked for', function () {
    Bus::fake([DetachItemsFromCustomPlaylist::class]);

    (new TokenApiJobRequested)->handle($this->queueJob, ['job' => 'custom_playlist_detach', 'data' => [
        'user_id' => 3, 'item_ids' => [11], 'custom_playlist_id' => 5,
    ]]);

    Bus::assertDispatched(DetachItemsFromCustomPlaylist::class, fn (DetachItemsFromCustomPlaylist $job): bool => $job->userId === 3
        && $job->itemIds === [11]
        && $job->customPlaylistId === 5
        && $job->type === 'channel');
});

it('ignores an unknown token API job', function () {
    (new TokenApiJobRequested)->handle($this->queueJob, ['job' => 'other', 'data' => []]);

    Queue::assertNothingPushed();
});
