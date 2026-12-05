<?php

use App\Jobs\EnrichDvrMetadata;
use App\Jobs\IntegrateDvrRecordingToVod;
use App\Jobs\ProcessComskipOnRecording;
use App\Jobs\RustWorker\DvrRecordingJobRequested;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Queue;

it('queues the recording job the Rust DVR API asked for', function (string $name, string $class, string $queue) {
    Queue::fake();
    $queueJob = Mockery::mock(Job::class);
    $queueJob->shouldReceive('delete')->once();

    (new DvrRecordingJobRequested)->handle($queueJob, ['job' => $name, 'recording_id' => 42]);

    Queue::assertPushedOn($queue, $class, fn ($job): bool => $job->recordingId === 42);
})->with([
    'library integration' => ['integrate', IntegrateDvrRecordingToVod::class, 'dvr-post'],
    'metadata enrichment' => ['enrich', EnrichDvrMetadata::class, 'dvr-meta'],
    'commercial detection' => ['comskip', ProcessComskipOnRecording::class, 'dvr-post'],
]);

it('ignores an unknown recording job', function () {
    Queue::fake();
    $queueJob = Mockery::mock(Job::class);
    $queueJob->shouldReceive('delete')->once();

    (new DvrRecordingJobRequested)->handle($queueJob, ['job' => 'other', 'recording_id' => 42]);

    Queue::assertNothingPushed();
});
