<?php

namespace App\Jobs;

use App\Enums\SyncRunPhase;
use App\Models\MediaServerIntegration;
use App\Models\Playlist;
use App\Models\Series;
use App\Models\StreamFileSetting;
use App\Models\User;
use App\Services\PlaylistService;
use App\Services\RustWorker;
use App\Services\SyncPipelineService;
use App\Settings\GeneralSettings;
use Filament\Notifications\Notification;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;

class SyncSeriesStrmFiles implements ShouldQueue
{
    use Queueable;

    /**
     * Do not retry on failure (e.g. upstream server unreachable).
     */
    public int $tries = 1;

    /**
     * Create a new job instance.
     *
     * @param  array<int>|null  $series_ids  Optional list of explicit Series IDs to sync.
     *                                       When provided, the sync, its cleanup and refresh are scoped to these IDs only.
     *                                       This avoids dispatching N independent jobs (and N media server refreshes)
     *                                       when bulk-syncing a user-selected subset of series.
     */
    public function __construct(
        public ?Series $series = null,
        public bool $notify = true,
        public bool $all_playlists = false,
        public ?int $playlist_id = null,
        public ?int $user_id = null,
        public ?array $series_ids = null,
        public ?int $syncRunId = null,
        public ?SyncRunPhase $completionPhase = null,
    ) {
        // Run file synces on the dedicated queue
        $this->onQueue('file_sync');
    }

    /**
     * Hand the sync to the Rust worker: one run per playlist the series belong to (a whole
     * playlist, or the selected series of each). Its StrmFilesSynced finishes each run with
     * finishSync().
     */
    public function handle(): void
    {
        $rustWorker = app(RustWorker::class);
        foreach ($this->rustRuns() as $playlistId => [$userId, $seriesIds]) {
            $run = new self(
                notify: $this->notify,
                playlist_id: $playlistId,
                user_id: $userId,
                series_ids: $seriesIds,
                syncRunId: $this->syncRunId,
                completionPhase: $this->completionPhase,
            );
            $rustWorker->syncSeriesStrmFiles($run, [
                'sync_run_id' => $this->syncRunId,
                'completion_phase' => $this->completionPhase?->value,
                'notify' => $this->notify,
                'series_ids' => $seriesIds,
            ]);
        }
    }

    /**
     * The Rust runs this sync needs: playlist id => [its owner, the series ids to sync or null
     * for all of the playlist's series].
     *
     * @return array<int, array{0: int, 1: list<int>|null}>
     */
    private function rustRuns(): array
    {
        $selected = $this->series !== null ? [$this->series->id] : $this->series_ids;

        if ($selected !== null) {
            $runs = [];
            foreach (array_chunk(array_map('intval', $selected), 10000) as $chunk) {
                Series::query()
                    ->whereIntegerInRaw('id', $chunk)
                    ->when($this->user_id, fn ($query, int $userId) => $query->where('user_id', $userId))
                    ->toBase()
                    ->orderBy('id')
                    ->get(['id', 'playlist_id', 'user_id'])
                    ->each(function (object $row) use (&$runs): void {
                        $runs[(int) $row->playlist_id][0] = (int) $row->user_id;
                        $runs[(int) $row->playlist_id][1][] = (int) $row->id;
                    });
            }

            return $runs;
        }

        if ($this->all_playlists) {
            return Playlist::where('user_id', $this->user_id)->orderBy('id')->pluck('id')
                ->mapWithKeys(fn (int $id): array => [$id => [(int) $this->user_id, null]])->all();
        }

        if ($this->playlist_id === null) {
            return [];
        }

        $userId = $this->user_id ?? Playlist::whereKey($this->playlist_id)->value('user_id');

        return $userId === null ? [] : [$this->playlist_id => [(int) $userId, null]];
    }

    /**
     * The rest of the global cleanup once orphans are gone: refresh media servers, notify,
     * fire the playlist's post-processes and advance the pipeline. Also run by the Rust
     * worker's callback (StrmFilesSynced), which did the sync and cleanup.
     */
    public function finishSync(GeneralSettings $settings): void
    {
        // Trigger media server library refresh if configured
        $this->dispatchMediaServerRefresh($settings);

        // Notify user
        if ($this->notify && $this->user_id) {
            $user = User::find($this->user_id);
            if ($user) {
                Notification::make()
                    ->success()
                    ->title('STRM File Sync Completed')
                    ->body('All series STRM files have been synced.')
                    ->broadcast($user)
                    ->sendToDatabase($user);
            }
        }

        // Fire series_stream_files_synced post-processes for the specific playlist
        if (! $this->all_playlists && $this->playlist_id) {
            $playlist = Playlist::find($this->playlist_id);
            if ($playlist) {
                dispatch(new FireStreamFilesSyncedEvent($playlist, 'series_stream_files_synced'));
            }
        }

        // Advance the pipeline now that all cleanup work (orphan removal, media-server
        // refresh, post-process events) has completed.
        if ($this->syncRunId && $this->completionPhase) {
            app(SyncPipelineService::class)->completePhase($this->syncRunId, $this->completionPhase);
        }
    }

    /**
     * Dispatch media server refresh for a single series sync.
     */
    /**
     * What the Rust worker needs to sync this playlist's series STRM files
     * (`strm_sync::SeriesOptions`): the settings and URLs that come from PHP services.
     *
     * @return array<string, mixed>
     */
    public function rustOptions(GeneralSettings $settings): array
    {
        $playlist = Playlist::findOrFail($this->playlist_id);
        $owner = User::find($playlist->user_id);
        $password = $playlist->getInternalAuthPassword();

        return [
            'playlist_id' => $playlist->id,
            'user_id' => $this->user_id,
            'global_setting_id' => $settings->default_series_stream_file_setting_id,
            'stream_file_settings' => StreamFileSetting::all()
                ->mapWithKeys(fn (StreamFileSetting $setting): array => [(string) $setting->id => $setting->toSyncSettings()])
                ->all() ?: new \stdClass,
            // The naming services read these from the model, where null means the defaults
            'naming_settings' => StreamFileSetting::all()
                ->mapWithKeys(fn (StreamFileSetting $setting): array => [(string) $setting->id => [
                    'trash_movie_components' => $setting->trash_movie_components,
                    'trash_episode_components' => $setting->trash_episode_components,
                    'group_versions' => $setting->group_versions,
                ]])
                ->all() ?: new \stdClass,
            'legacy_settings' => [
                'enabled' => $settings->stream_file_sync_enabled ?? false,
                'url_type' => 'proxy',
                'include_category' => $settings->stream_file_sync_include_category ?? true,
                'include_series' => $settings->stream_file_sync_include_series ?? true,
                'include_season' => $settings->stream_file_sync_include_season ?? true,
                'path_structure' => $settings->stream_file_sync_path_structure ?? ['category', 'series', 'season'],
                'filename_metadata' => $settings->stream_file_sync_filename_metadata ?? [],
                'tmdb_id_format' => $settings->stream_file_sync_tmdb_id_format ?? 'square',
                'tmdb_id_apply_to' => 'episodes',
                'clean_special_chars' => $settings->stream_file_sync_clean_special_chars ?? false,
                'remove_consecutive_chars' => $settings->stream_file_sync_remove_consecutive_chars ?? false,
                'replace_char' => $settings->stream_file_sync_replace_char ?? 'space',
                'name_filter_enabled' => false,
                'name_filter_patterns' => [],
                'generate_nfo' => $settings->stream_file_sync_generate_nfo ?? false,
            ],
            'legacy_sync_location' => $settings->stream_file_sync_location ?? null,
            'proxy_url_prefix' => $owner && $password
                ? PlaylistService::getBaseUrl("/series/{$owner->name}/{$password}/")
                : null,
            'prefer_media_server_sources' => (bool) $playlist->prefer_media_server_sources,
            'series_ids' => $this->series_ids,
        ];
    }

    /**
     * Dispatch media server refresh jobs for any StreamFileSettings that have refresh enabled.
     */
    protected function dispatchMediaServerRefresh(GeneralSettings $settings): void
    {
        $integrationIds = collect();

        // Check global series StreamFileSetting
        if ($settings->default_series_stream_file_setting_id) {
            $globalStreamFileSetting = StreamFileSetting::find($settings->default_series_stream_file_setting_id);
            if ($globalStreamFileSetting?->refresh_media_server && $globalStreamFileSetting?->media_server_integration_id) {
                $integrationIds->push([
                    'id' => $globalStreamFileSetting->media_server_integration_id,
                    'delay' => $globalStreamFileSetting->refresh_delay_seconds ?? 5,
                ]);
            }
        }

        // Get all series-level and category-level StreamFileSettings for this user that have refresh enabled
        $seriesStreamFileSettings = StreamFileSetting::query()
            ->where('type', 'series')
            ->where('refresh_media_server', true)
            ->whereNotNull('media_server_integration_id')
            ->whereHas('series', function ($query) {
                $query->where('user_id', $this->user_id);
                if ($this->playlist_id) {
                    $query->where('playlist_id', $this->playlist_id);
                }
                if ($this->series_ids !== null) {
                    $query->whereIntegerInRaw('id', $this->series_ids);
                }
            })
            ->get();

        foreach ($seriesStreamFileSettings as $streamFileSetting) {
            if (! $integrationIds->contains('id', $streamFileSetting->media_server_integration_id)) {
                $integrationIds->push([
                    'id' => $streamFileSetting->media_server_integration_id,
                    'delay' => $streamFileSetting->refresh_delay_seconds ?? 5,
                ]);
            }
        }

        // Also check category-level settings
        $categoryStreamFileSettings = StreamFileSetting::query()
            ->where('type', 'series')
            ->where('refresh_media_server', true)
            ->whereNotNull('media_server_integration_id')
            ->whereHas('categories', function ($query) {
                $query->where('user_id', $this->user_id);
                if ($this->playlist_id) {
                    $query->where('playlist_id', $this->playlist_id);
                }
                if ($this->series_ids !== null) {
                    $query->whereHas('series', function ($q) {
                        $q->whereIntegerInRaw('id', $this->series_ids);
                    });
                }
            })
            ->get();

        foreach ($categoryStreamFileSettings as $streamFileSetting) {
            if (! $integrationIds->contains('id', $streamFileSetting->media_server_integration_id)) {
                $integrationIds->push([
                    'id' => $streamFileSetting->media_server_integration_id,
                    'delay' => $streamFileSetting->refresh_delay_seconds ?? 5,
                ]);
            }
        }

        // Dispatch refresh jobs for each unique integration
        foreach ($integrationIds as $integrationData) {
            $integration = MediaServerIntegration::find($integrationData['id']);
            if ($integration) {
                RefreshMediaServerLibraryJob::dispatch($integration, $this->notify)
                    ->delay(now()->addSeconds($integrationData['delay']));
            }
        }
    }
}
