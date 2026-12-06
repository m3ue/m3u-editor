<?php

namespace App\Jobs\RustWorker;

use App\Jobs\ProcessM3uImport;
use App\Jobs\ProcessM3uImportSeries;
use App\Jobs\ProcessVodChannels;
use App\Jobs\SyncMediaServer;
use App\Models\Playlist;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Bus;

/**
 * Pushed onto the `default` queue by the Rust app's panel API when an action it served
 * hands work to the editor's jobs: a playlist import in the sync run the action started,
 * a media server library sync, or a playlist's series or VOD metadata fetch.
 */
class PanelJobRequested
{
    /**
     * @param  array{job: string, data: array<string, mixed>}  $data  `job` is process_m3u_import, sync_media_server, process_series or process_vod
     */
    public function handle(Job $job, array $data): void
    {
        $input = $data['data'];
        $playlist = fn (): ?Playlist => Playlist::find($input['playlist_id'] ?? null);

        match ($data['job']) {
            'process_m3u_import' => ($found = $playlist())
                ? Bus::dispatch(new ProcessM3uImport($found, force: true, syncRunId: (int) $input['sync_run_id']))
                : null,
            'sync_media_server' => Bus::dispatch(new SyncMediaServer((int) $input['integration_id'])),
            'process_series' => ($found = $playlist())
                ? Bus::dispatch(new ProcessM3uImportSeries($found, force: true, overwriteExisting: (bool) $input['overwrite_existing']))
                : null,
            'process_vod' => ($found = $playlist())
                ? Bus::dispatch(new ProcessVodChannels(playlist: $found, force: (bool) $input['overwrite_existing']))
                : null,
            default => null,
        };

        $job->delete();
    }
}
