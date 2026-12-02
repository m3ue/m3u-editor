<?php

namespace App\Jobs\RustWorker;

use App\Jobs\Middleware\SkipIfSyncReset;
use App\Jobs\ProcessEpgImport;
use App\Models\Epg;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Storage;

/**
 * Pushed onto the `import` queue when the Rust worker's `epg.import-channels` job fails
 * permanently (including its "existing EPG data was kept" checks). Fails the EPG the same
 * way ProcessEpgImport does, with the same notifications and opt-in resync.
 */
class EpgChannelsImportFailed
{
    /**
     * @param  array{epg_id: int, error: string, context: array{download_path: ?string, queued_at: float, started_at: float}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $context = $data['context'];

        // A download that never became the guide file is dropped, as ProcessEpgImport does
        if ($context['download_path'] !== null) {
            Storage::disk('local')->delete($context['download_path']);
        }

        $epg = Epg::find($data['epg_id']);
        if ($epg !== null && ! (new SkipIfSyncReset(Epg::class, $epg->id, $context['queued_at']))->wasReset()) {
            (new ProcessEpgImport($epg))->failImport($data['error']);
        }

        $job->delete();
    }
}
