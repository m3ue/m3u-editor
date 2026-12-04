<?php

namespace App\Jobs\RustWorker;

use App\Jobs\Middleware\SkipIfSyncReset;
use App\Jobs\ProcessEpgImport;
use App\Jobs\ProcessEpgImportComplete;
use App\Models\Epg;
use Carbon\Carbon;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Log;
use Illuminate\Support\Facades\Storage;
use Throwable;

/**
 * Pushed onto the `import` queue by the Rust worker's `epg.import-channels` job once it has
 * imported an EPG's channels: installs the download as the guide file and runs
 * ProcessEpgImportComplete.
 *
 * The worker pushes a raw `Class@method` payload, so this is a plain handler rather than a
 * queued job class, and it deletes its own queue job.
 */
class EpgChannelsImported
{
    /**
     * @param  array{epg_id: int, user_id: int, batch_no: string, channels: int, programmes: int, context: array{download_path: ?string, queued_at: float, started_at: float}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $context = $data['context'];
        $epg = Epg::find($data['epg_id']);

        // Like the PHP chain's SkipIfSyncReset guard: a reset after queueing drops the rest
        if ($epg === null || (new SkipIfSyncReset(Epg::class, $epg->id, $context['queued_at']))->wasReset()) {
            Log::info('Skipping Rust EPG import completion: the EPG was deleted or its sync was reset', ['epg_id' => $data['epg_id']]);
            if ($context['download_path'] !== null) {
                Storage::disk('local')->delete($context['download_path']);
            }
            $job->delete();

            return;
        }

        try {
            // The download parsed as XMLTV, so it becomes the EPG's guide file
            if ($context['download_path'] !== null) {
                Storage::disk('local')->move($context['download_path'], $epg->file_path);
            }

            (new ProcessEpgImportComplete(
                $data['user_id'],
                $epg->id,
                $data['batch_no'],
                Carbon::createFromTimestamp($context['started_at']),
            ))->handle();
        } catch (Throwable $e) {
            (new ProcessEpgImport($epg))->failImport($e->getMessage());
            $job->fail($e);

            return;
        }

        $job->delete();
    }
}
