<?php

namespace App\Jobs\RustWorker;

use App\Jobs\PostProcessDvrRecording;
use App\Models\DvrRecording;
use Illuminate\Contracts\Queue\Job;

/**
 * Pushed onto the `default` queue by the Rust app after m3u-proxy's DVR callback: a recording
 * whose broadcast ended goes to post-processing, and one whose broadcast failed tells the TV
 * app (DvrCallbackController's handleRecordingStopped() and handleBroadcastFailed()).
 */
class DvrRecordingStopped
{
    /**
     * @param  array{recording_id: int, failed: bool}  $data
     */
    public function handle(Job $job, array $data): void
    {
        if ($data['failed']) {
            DvrRecording::find((int) $data['recording_id'])?->notifyTv(__('Recording Failed'), 'danger');
        } else {
            PostProcessDvrRecording::dispatch((int) $data['recording_id'])->onQueue('dvr-post');
        }

        $job->delete();
    }
}
