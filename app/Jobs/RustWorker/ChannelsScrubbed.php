<?php

namespace App\Jobs\RustWorker;

use App\Jobs\ProcessChannelScrubber;
use App\Jobs\ProcessChannelScrubberComplete;
use App\Jobs\SyncPlexDvrJob;
use Carbon\Carbon;
use Exception;
use Illuminate\Contracts\Queue\Job;

/**
 * Pushed onto the `import` queue by the Rust worker once it ran a Channel Scrubber's checks
 * (`channel-scrubber.scan`): queues ProcessChannelScrubberComplete, as the chunk batch's
 * `then()` (or the chain's last job) would. When the run failed, fails the scrubber as the
 * batch's `catch()` does.
 */
class ChannelsScrubbed
{
    /**
     * @param  array{result: array{dead: int, disabled: int, live: int, enabled_changed: bool}, context: array{scrubber_id: int, log_id: int, batch_no: string, start: string}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $context = $data['context'];

        // The Channel observer's sync for the channels the run enabled or disabled
        if ($data['result']['enabled_changed']) {
            SyncPlexDvrJob::dispatchIfConfigured(trigger: 'channel_observer');
        }

        dispatch(new ProcessChannelScrubberComplete(
            scrubberId: $context['scrubber_id'],
            logId: $context['log_id'],
            batchNo: $context['batch_no'],
            start: Carbon::parse($context['start']),
        ));
        $job->delete();
    }

    /**
     * @param  array{result: array{message: string}, context: array{scrubber_id: int}}  $data
     */
    public function failed(Job $job, array $data): void
    {
        ProcessChannelScrubber::handleScrubberFailure($data['context']['scrubber_id'], new Exception($data['result']['message']));
        $job->delete();
    }
}
