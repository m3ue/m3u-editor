<?php

/**
 * The editor's side of recordings the Rust app cancels for Xtream clients:
 * DvrRecordingCancelled (the TV notification and the fallback post-processing).
 */

declare(strict_types=1);

use App\Jobs\PostProcessDvrRecording;
use App\Jobs\RustWorker\DvrRecordingCancelled;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Foundation\Testing\RefreshDatabase;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Queue;
use Illuminate\Support\Facades\Storage;

uses(RefreshDatabase::class);

beforeEach(function (): void {
    Queue::fake();
    Bus::fake();
    Storage::fake('dvr');
});

function rustWorkerDvrQueueJob(): Job
{
    $queueJob = Mockery::mock(Job::class);
    $queueJob->shouldReceive('delete')->once();

    return $queueJob;
}

it('queues the fallback post-processing for a cancelled recording that had footage', function (): void {
    (new DvrRecordingCancelled)->handle(rustWorkerDvrQueueJob(), ['recording_id' => 4242, 'post_process' => true]);

    Bus::assertDispatched(PostProcessDvrRecording::class, fn (PostProcessDvrRecording $job): bool => $job->recordingId === 4242
        && $job->queue === 'dvr-post'
        && $job->delay !== null);
});

it('queues nothing for a cancelled recording without footage', function (): void {
    (new DvrRecordingCancelled)->handle(rustWorkerDvrQueueJob(), ['recording_id' => 4242, 'post_process' => false]);

    Bus::assertNotDispatched(PostProcessDvrRecording::class);
});
