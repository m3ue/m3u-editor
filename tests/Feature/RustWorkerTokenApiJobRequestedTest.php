<?php

use App\Jobs\RustWorker\TokenApiJobRequested;
use App\Jobs\SyncPlexDvrJob;
use App\Models\MediaServerIntegration;
use Illuminate\Contracts\Queue\Job;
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

it('ignores an unknown token API job', function () {
    (new TokenApiJobRequested)->handle($this->queueJob, ['job' => 'other', 'data' => []]);

    Queue::assertNothingPushed();
});
