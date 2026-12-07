<?php

namespace App\Jobs\RustWorker;

use App\Jobs\FetchTmdbIds;
use App\Jobs\ProcessM3uImport;
use App\Jobs\ProcessM3uImportSeries;
use App\Jobs\ProcessVodChannels;
use App\Jobs\SyncMediaServer;
use App\Jobs\SyncPlexDvrJob;
use App\Models\Playlist;
use App\Models\User;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Bus;

/**
 * Pushed onto the `default` queue by the Rust app's panel API when an action it served
 * hands work to the editor's jobs: a playlist import in the sync run the action started,
 * a media server library sync, a playlist's series or VOD metadata fetch, a TMDB fetch, or a Plex DVR sync.
 */
class PanelJobRequested
{
    /**
     * @param  array{job: string, data: array<string, mixed>}  $data  `job` is process_m3u_import, sync_media_server, process_series, process_vod, fetch_tmdb_ids or plex_dvr_sync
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
            'fetch_tmdb_ids' => Bus::dispatch(new FetchTmdbIds(
                vodPlaylistId: $input['vod_playlist_id'] ?? null,
                seriesPlaylistId: $input['series_playlist_id'] ?? null,
                overwriteExisting: (bool) $input['overwrite_existing'],
                user: User::find($input['user_id']),
                vodGroupIds: $input['vod_group_ids'] ?? null,
                seriesCategoryIds: $input['series_category_ids'] ?? null,
            )),
            'plex_dvr_sync' => SyncPlexDvrJob::dispatchIfConfigured(trigger: $input['trigger']),
            default => null,
        };

        $job->delete();
    }
}
