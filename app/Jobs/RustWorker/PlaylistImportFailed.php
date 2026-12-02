<?php

namespace App\Jobs\RustWorker;

use App\Jobs\ProcessM3uImport;
use App\Models\Playlist;
use Exception;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Storage;

/**
 * Pushed onto the `import` queue by the Rust worker's playlist import jobs when they fail:
 * reports the failure the way ProcessM3uImport (or its chain's `->catch()`) would.
 */
class PlaylistImportFailed
{
    /**
     * @param  array{playlist_id: int, batch_no: string, deferred?: array<string, mixed>, result: array{kind: string, message?: string, error?: string}, context: array<string, mixed>}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $playlist = Playlist::find($data['playlist_id']);
        if ($playlist === null) {
            $job->delete();

            return;
        }

        Storage::disk('local')->delete("{$playlist->folder_path}/rust-import-{$data['batch_no']}.jsonl");
        PlaylistImportDeferred::apply($playlist, $data['deferred'] ?? []);

        $result = $data['result'];
        match ($result['kind']) {
            'send_error' => ProcessM3uImport::reportImportError($playlist, $result['message'], $result['error'] ?? ''),
            'invalid_file' => ProcessM3uImport::reportInvalidPlaylistFile($playlist),
            'm3u_exception' => ProcessM3uImport::reportM3uException($playlist, $result['message'], $data['context']['sync_run_id'] ?? null),
            // The PHP job itself would have died here: only its failed() alert runs
            'fatal' => ProcessM3uImport::sendImportFailedAlert($playlist, $result['message']),
            'chain' => ProcessM3uImport::handleImportChainFailure($playlist, $data['context']['sync_run_id'] ?? null, new Exception($result['message'])),
            default => ProcessM3uImport::reportXtreamException($playlist, $result['message']),
        };

        $job->delete();
    }
}
