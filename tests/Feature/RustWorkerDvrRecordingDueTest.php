<?php

use App\Jobs\RustWorker\DvrRecordingDue;
use App\Jobs\StartDvrRecording;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Queue;

it('queues the start of a recording the Rust app scheduled already due', function () {
    Queue::fake();
    $queueJob = Mockery::mock(Job::class);
    $queueJob->shouldReceive('delete')->once();

    (new DvrRecordingDue)->handle($queueJob, ['recording_id' => 42]);

    Queue::assertPushedOn('dvr', StartDvrRecording::class, fn (StartDvrRecording $job): bool => $job->recordingId === 42 && ! $job->resume);
});
