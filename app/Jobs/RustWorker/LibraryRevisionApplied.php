<?php

namespace App\Jobs\RustWorker;

use App\Jobs\RefreshMediaServerLibraryJob;
use App\Models\MediaServerIntegration;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Bus;

/**
 * Pushed onto the `default` queue by the Rust app once the Xtream API's m3u_editor_sync_result
 * applied a published revision whose mapping asks for a refresh: refreshes the Emby library
 * quietly, as the editor's own handler does.
 */
class LibraryRevisionApplied
{
    /**
     * @param  array{integration_id: int}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $integration = MediaServerIntegration::find($data['integration_id']);

        if ($integration !== null) {
            Bus::dispatch(new RefreshMediaServerLibraryJob($integration, notify: false));
        }

        $job->delete();
    }
}
