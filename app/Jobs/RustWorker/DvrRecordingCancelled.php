<?php

namespace App\Jobs\RustWorker;

use App\Jobs\PostProcessDvrRecording;
use App\Models\DvrRecording;
use Illuminate\Contracts\Queue\Job;

/**
 * Pushed onto the `default` queue by the Rust app after it cancelled a recording for an
 * Xtream client (DvrRecorderService::cancel()): the TV notification, and for a recording
 * that had footage, finalizeStop()'s fallback post-processing a minute on.
 */
class DvrRecordingCancelled
{
    /**
     * @param  array{recording_id: int, post_process: bool}  $data
     */
    public function handle(Job $job, array $data): void
    {
        DvrRecording::find((int) $data['recording_id'])?->notifyTv(__('Recording Cancelled'), 'warning');

        if ($data['post_process']) {
            PostProcessDvrRecording::dispatch((int) $data['recording_id'])
                ->onQueue('dvr-post')
                ->delay(now()->addSeconds(60));
        }

        $job->delete();
    }
}
