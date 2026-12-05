<?php

namespace App\Jobs\RustWorker;

use App\Jobs\StartDvrRecording;
use Illuminate\Contracts\Queue\Job;

/**
 * Pushed onto the `default` queue by the Rust app when a rule it just scheduled has a
 * recording already due (its window has started): queues the recording's start on the `dvr`
 * queue, as DvrSchedulerService does for the rules it schedules itself.
 */
class DvrRecordingDue
{
    /**
     * @param  array{recording_id: int}  $data
     */
    public function handle(Job $job, array $data): void
    {
        StartDvrRecording::dispatch((int) $data['recording_id'])->onQueue('dvr');

        $job->delete();
    }
}
