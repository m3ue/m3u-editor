<?php

namespace App\Jobs\RustWorker;

use App\Jobs\BuildEpgMapCandidatesJob;
use App\Jobs\DownloadCachedContentFile;
use App\Jobs\FetchTmdbIds;
use App\Jobs\GenerateEpgCache;
use App\Jobs\MapPlaylistChannelsToEpg;
use App\Jobs\MatchMediaServerSources;
use App\Jobs\ProcessEpgImport;
use App\Jobs\ProcessM3uImport;
use App\Jobs\ProcessM3uImportSeries;
use App\Jobs\ProcessVodChannels;
use App\Jobs\QueueDynamicGroupCacheDownloads;
use App\Jobs\RefreshMediaServerLibraryJob;
use App\Jobs\SyncPlexDvrJob;
use App\Models\Epg;
use App\Models\MediaServerIntegration;
use App\Models\Playlist;
use App\Models\User;
use App\Panel\DvrRecordings\RetryDvrRecordings;
use App\Panel\Networks\GenerateNetworkSchedules;
use App\Panel\PanelAction;
use App\Panel\QueuedPanelAction;
use App\Services\RustWorker;
use Exception;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Bus;

/**
 * Pushed onto the `default` queue by the Rust app's panel API when an action it served
 * hands work to the editor's jobs: a playlist import in the sync run the action started,
 * a media server library sync, a playlist's series or VOD metadata fetch, a TMDB fetch, an
 * EPG import, cache build, mapping or candidate build, or a Plex DVR sync. Delayed work
 * comes back here too, once the worker has held it for the delay (`editor.request-job`). The worker's jobs
 * use it too: a media server library refresh after a STRM sync, or the rest of the PHP job
 * chain a run took over (`resume_chain`), that chain's catch callbacks when the run failed
 * (`fail_chain`), or the jobs a TMDB lookup runs once it finished (`dispatch_chain`).
 */
class PanelJobRequested
{
    /**
     * @param  array{job: string, data: array<string, mixed>}  $data  `job` is process_m3u_import, process_series, process_vod, fetch_tmdb_ids (`match_source_playlist_ids` chains a source match rebuild for each after the lookup), process_epg_import (`queued_at` for a delayed resync), generate_epg_cache, map_epg, build_epg_map_candidates, regenerate_network_schedule, queue_dynamic_group_cache_downloads, download_cached_content_file (a held-back download attempt), dvr_recording (`action` is retry, cancel, comskip or nfo), plex_dvr_sync, refresh_media_server_library, held_media_server_library_refresh (one queueAfter() held for its delay), resume_chain, fail_chain (`chain` and `message`), dispatch_chain or panel_action
     */
    public function handle(Job $job, array $data): void
    {
        $input = $data['data'];
        $playlist = fn (): ?Playlist => Playlist::find($input['playlist_id'] ?? null);

        match ($data['job']) {
            'process_m3u_import' => ($found = $playlist())
                ? Bus::dispatch(new ProcessM3uImport($found, force: true, syncRunId: (int) $input['sync_run_id']))
                : null,
            'process_series' => ($found = $playlist())
                ? Bus::dispatch(new ProcessM3uImportSeries($found, force: true, overwriteExisting: (bool) $input['overwrite_existing']))
                : null,
            'process_vod' => ($found = $playlist())
                ? Bus::dispatch(new ProcessVodChannels(playlist: $found, force: (bool) $input['overwrite_existing']))
                : null,
            'fetch_tmdb_ids' => Bus::dispatch(new FetchTmdbIds(
                vodChannelIds: $input['vod_channel_ids'] ?? null,
                seriesIds: $input['series_ids'] ?? null,
                vodPlaylistId: $input['vod_playlist_id'] ?? null,
                seriesPlaylistId: $input['series_playlist_id'] ?? null,
                allVodPlaylists: (bool) ($input['all_vod_playlists'] ?? false),
                allSeriesPlaylists: (bool) ($input['all_series_playlists'] ?? false),
                overwriteExisting: (bool) $input['overwrite_existing'],
                user: User::find($input['user_id']),
                postCompletionJobs: array_map(
                    fn (int $playlistId): MatchMediaServerSources => new MatchMediaServerSources($playlistId),
                    $input['match_source_playlist_ids'] ?? [],
                ),
                vodGroupIds: $input['vod_group_ids'] ?? null,
                seriesCategoryIds: $input['series_category_ids'] ?? null,
            )),
            'process_epg_import' => ($epg = Epg::find($input['epg_id'] ?? null))
                ? Bus::dispatch($this->epgImport($epg, $input['queued_at'] ?? null))
                : null,
            'generate_epg_cache' => Bus::dispatch(new GenerateEpgCache((string) $input['uuid'], notify: true)),
            'map_epg' => Bus::dispatch(new MapPlaylistChannelsToEpg(
                epg: (int) $input['epg_id'],
                playlist: $input['playlist_id'] ?? null,
                epgMapId: (int) $input['epg_map_id'],
            )),
            'build_epg_map_candidates' => Bus::dispatch(new BuildEpgMapCandidatesJob((int) $input['epg_map_id'])),
            'regenerate_network_schedule' => GenerateNetworkSchedules::queueRegeneration((int) $input['network_id'], (bool) $input['reset']),
            // dispatch(), not Bus::dispatch(): the job is unique until it runs
            'queue_dynamic_group_cache_downloads' => dispatch(new QueueDynamicGroupCacheDownloads((int) $input['dynamic_group_id'])),
            'download_cached_content_file' => Bus::dispatch(new DownloadCachedContentFile(
                (int) $input['cached_content_file_id'],
                (int) $input['exceptions'],
                $input['give_up_at'] ?? null,
            )),
            'dvr_recording' => RetryDvrRecordings::queueDvrJob((string) $input['action'], (int) $input['recording_id']),
            'plex_dvr_sync' => SyncPlexDvrJob::dispatchIfConfigured(trigger: $input['trigger']),
            // Unique per server for five minutes, as SyncVodStrmFiles queued it
            'refresh_media_server_library' => ($integration = MediaServerIntegration::find($input['integration_id'] ?? null))
                ? RefreshMediaServerLibraryJob::queueAfter($integration, (bool) $input['notify'], (int) $input['delay'])
                : null,
            'held_media_server_library_refresh' => ($integration = MediaServerIntegration::find($input['integration_id'] ?? null))
                ? RefreshMediaServerLibraryJob::queueHeld($integration, (bool) $input['notify'])
                : null,
            'resume_chain' => app(RustWorker::class)->resumeChain($input['chain'] ?? null),
            // A failed run outside the sync pipeline: the catch callbacks of the chain it took over
            'fail_chain' => app(RustWorker::class)->failChain($input['chain'] ?? null, new Exception((string) ($input['message'] ?? ''))),
            // A finished TMDB lookup's post-completion jobs (FetchTmdbIds' serialized list)
            'dispatch_chain' => filled($input['jobs'] ?? null)
                ? Bus::chain(unserialize(base64_decode((string) $input['jobs'])))->dispatch()
                : null,
            'panel_action' => $this->queuePanelAction($input),
            default => null,
        };

        $job->delete();
    }

    /**
     * A forced EPG import. A delayed resync (ProcessEpgImport::queueResync()) keeps the time
     * it was queued, so a reset while it waited drops it.
     */
    private function epgImport(Epg $epg, float|int|null $queuedAt): ProcessEpgImport
    {
        $import = new ProcessEpgImport($epg, force: true);
        if ($queuedAt !== null) {
            $import->queuedAt = (float) $queuedAt;
        }

        return $import;
    }

    /**
     * Run a queued panel action's `queue()` as its user.
     *
     * @param  array{path: string, user_id: int, input: array<string, mixed>}  $data
     */
    private function queuePanelAction(array $data): void
    {
        $action = PanelAction::all()[$data['path']] ?? null;
        $user = User::find($data['user_id']);
        if ($user && $action && is_subclass_of($action, QueuedPanelAction::class)) {
            app($action)->queue($user, $data['input']);
        }
    }
}
