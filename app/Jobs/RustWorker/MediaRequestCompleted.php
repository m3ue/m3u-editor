<?php

namespace App\Jobs\RustWorker;

use App\Models\MediaRequest;
use App\Services\ContentRequestService;
use Illuminate\Contracts\Queue\Job;

/**
 * Pushed onto the `default` queue by the Rust app once the Xtream API's request_status moved an
 * approved content request to completed: broadcasts the change and notifies the requester, as
 * the editor's own completeRequest() does.
 */
class MediaRequestCompleted
{
    /**
     * @param  array{request_id: int}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $request = MediaRequest::find($data['request_id']);

        if ($request !== null) {
            app(ContentRequestService::class)->announceTransition($request, 'Request Completed', 'success');
        }

        $job->delete();
    }
}
