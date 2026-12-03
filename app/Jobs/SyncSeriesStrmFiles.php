<?php

namespace App\Jobs;

use App\Enums\SyncRunPhase;
use App\Models\Episode;
use App\Models\MediaServerIntegration;
use App\Models\Playlist;
use App\Models\Series;
use App\Models\StreamFileSetting;
use App\Models\StrmFileMapping;
use App\Models\User;
use App\Services\NfoService;
use App\Services\PlaylistService;
use App\Services\RustWorker;
use App\Services\SerieFileNameService;
use App\Services\SyncPipelineService;
use App\Settings\GeneralSettings;
use Filament\Notifications\Notification;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Log;

class SyncSeriesStrmFiles implements ShouldQueue
{
    use Queueable;

    /**
     * Do not retry on failure (e.g. upstream server unreachable).
     */
    public int $tries = 1;

    /**
     * Track sync locations that were processed for deferred cleanup
     */
    protected array $processedSyncLocations = [];

    /**
     * Batch size for processing series STRM files.
     * Smaller batches = less memory but more jobs.
     */
    public const BATCH_SIZE = 50;

    /**
     * Create a new job instance.
     *
     * @param  array<int>|null  $series_ids  Optional list of explicit Series IDs to sync.
     *                                       When provided, batches and cleanup/refresh are scoped to these IDs only.
     *                                       This avoids dispatching N independent jobs (and N media server refreshes)
     *                                       when bulk-syncing a user-selected subset of series.
     */
    public function __construct(
        public ?Series $series = null,
        public bool $notify = true,
        public bool $all_playlists = false,
        public ?int $playlist_id = null,
        public ?int $user_id = null,
        public ?int $batchOffset = null,
        public ?int $totalBatches = null,
        public ?int $currentBatch = null,
        public bool $isCleanupJob = false,
        public ?array $series_ids = null,
        public ?int $syncRunId = null,
        public ?SyncRunPhase $completionPhase = null,
    ) {
        // Run file synces on the dedicated queue
        $this->onQueue('file_sync');
    }

    /**
     * Execute the job.
     */
    public function handle(GeneralSettings $settings): void
    {
        // Track sync locations for cleanup at the end
        $this->processedSyncLocations = [];

        try {
            // Get all the series episodes
            $series = $this->series;
            if ($series) {
                $this->fetchMetadataForSeries($series, $settings);

                // A disabled series, or one without enabled episodes, writes
                // nothing, so also clean where its existing files live.
                $this->trackExistingSyncLocations($series);

                // For single series sync, cleanup immediately
                $this->performCleanup();

                // Trigger media server refresh for single series sync
                $this->dispatchSingleSeriesMediaServerRefresh($series, $settings);
            } elseif ($this->isCleanupJob) {
                // Special cleanup job - runs after all batch jobs
                $this->performGlobalCleanup($settings);
            } elseif ($this->batchOffset !== null) {
                // Batch processing mode
                $this->processBatch($settings);
            } elseif ($this->playlist_id !== null && $this->user_id !== null && ! $this->all_playlists && empty($this->series_ids) && app(RustWorker::class)->canHandOff($this)) {
                // Initial dispatch of a whole playlist outside the sync pipeline: the Rust worker
                // syncs, and its StrmFilesSynced runs this job's cleanup. Like the batch chain
                // this job queues, the sync runs after handle() returns.
                app(RustWorker::class)->syncSeriesStrmFiles($this, [
                    'sync_run_id' => $this->syncRunId,
                    'completion_phase' => $this->completionPhase?->value,
                    'notify' => $this->notify,
                ]);
            } else {
                // Initial dispatch - calculate and dispatch batches
                $this->dispatchBatches($settings);
            }
        } catch (\Throwable $e) {
            // Log full exception with stack trace so failures are visible in logs
            Log::error('STRM Sync: Unhandled exception in SyncSeriesStrmFiles::handle', [
                'message' => $e->getMessage(),
                'trace' => $e->getTraceAsString(),
            ]);

            // Re-throw to allow job retry semantics to continue as before
            throw $e;
        }
    }

    /**
     * Dispatch first chain of batch jobs.
     * Uses Bus::chain() with CheckSeriesStrmProgress to recursively process series.
     */
    private function dispatchBatches(GeneralSettings $settings): void
    {
        $totalCount = Series::query()
            ->where([
                ['enabled', true],
                ['user_id', $this->user_id],
            ])
            ->when($this->playlist_id, function ($query) {
                $query->where('playlist_id', $this->playlist_id);
            })
            ->when($this->series_ids !== null, function ($query) {
                $query->whereIntegerInRaw('id', $this->series_ids);
            })
            ->count();

        if ($totalCount === 0) {
            Log::info('STRM Sync: No series to process');

            // Cleanup must still run with zero enabled series - e.g. disabling the
            // last enabled series at this location leaves its tracked files/mappings
            // behind otherwise, since there's no batch left to carry the cleanup chain
            // forward. CheckSeriesStrmProgress treats totalSeries=0 as already complete
            // and dispatches cleanup immediately.
            dispatch(new CheckSeriesStrmProgress(
                currentOffset: 0,
                totalSeries: 0,
                notify: $this->notify,
                all_playlists: $this->all_playlists,
                playlist_id: $this->playlist_id,
                user_id: $this->user_id,
                needsCleanup: true,
                series_ids: $this->series_ids,
                syncRunId: $this->syncRunId,
                completionPhase: $this->completionPhase,
            ));

            return;
        }

        $batchSize = self::BATCH_SIZE;
        $totalBatches = (int) ceil($totalCount / $batchSize);
        $jobsPerChain = CheckSeriesStrmProgress::JOBS_PER_CHAIN;
        $totalChains = (int) ceil($totalBatches / $jobsPerChain);

        Log::info('STRM Sync: Starting chain-based dispatch', [
            'total_series' => $totalCount,
            'batch_size' => $batchSize,
            'total_batches' => $totalBatches,
            'jobs_per_chain' => $jobsPerChain,
            'total_chains' => $totalChains,
        ]);

        // Build first chain
        $jobs = [];
        $jobsInFirstChain = min($jobsPerChain, $totalBatches);

        for ($batch = 0; $batch < $jobsInFirstChain; $batch++) {
            $offset = $batch * $batchSize;

            $jobs[] = new self(
                series: null,
                notify: false,
                all_playlists: $this->all_playlists,
                playlist_id: $this->playlist_id,
                user_id: $this->user_id,
                batchOffset: $offset,
                totalBatches: $totalBatches,
                currentBatch: $batch + 1,
                series_ids: $this->series_ids,
            );
        }

        // Add checker job at the end of the chain
        // Last chain will trigger cleanup
        $jobs[] = new CheckSeriesStrmProgress(
            currentOffset: min($jobsInFirstChain * $batchSize, $totalCount),
            totalSeries: $totalCount,
            notify: $this->notify,
            all_playlists: $this->all_playlists,
            playlist_id: $this->playlist_id,
            user_id: $this->user_id,
            needsCleanup: true,
            series_ids: $this->series_ids,
            syncRunId: $this->syncRunId,
            completionPhase: $this->completionPhase,
        );

        // Dispatch the chain
        Bus::chain($jobs)->dispatch();
    }

    /**
     * Process a specific batch of series.
     */
    private function processBatch(GeneralSettings $settings): void
    {
        $startTime = microtime(true);
        $processedCount = 0;

        Log::debug("STRM Sync: Processing batch {$this->currentBatch}/{$this->totalBatches}", [
            'offset' => $this->batchOffset,
        ]);

        // Get series IDs for this batch
        $seriesIds = Series::query()
            ->where([
                ['enabled', true],
                ['user_id', $this->user_id],
            ])
            ->when($this->playlist_id, function ($query) {
                $query->where('playlist_id', $this->playlist_id);
            })
            ->when($this->series_ids !== null, function ($query) {
                $query->whereIntegerInRaw('id', $this->series_ids);
            })
            ->orderBy('id')
            ->skip($this->batchOffset)
            ->take(self::BATCH_SIZE)
            ->pluck('id')
            ->toArray();

        // Process in smaller chunks for memory
        foreach (array_chunk($seriesIds, 10) as $chunkIds) {
            $seriesChunk = Series::query()
                ->whereIn('id', $chunkIds)
                ->with(['enabled_episodes', 'playlist.user', 'user', 'category', 'streamFileSetting', 'category.streamFileSetting'])
                ->get();

            foreach ($seriesChunk as $series) {
                if (! $series instanceof Series) {
                    continue;
                }

                $this->fetchMetadataForSeries($series, $settings, skipCleanup: true);
                $processedCount++;
            }

            // Memory cleanup
            unset($seriesChunk);
            gc_collect_cycles();
        }

        $duration = round(microtime(true) - $startTime, 2);
        Log::debug("STRM Sync: Batch {$this->currentBatch}/{$this->totalBatches} completed in {$duration}s", [
            'processed' => $processedCount,
        ]);
    }

    /**
     * Perform global cleanup after all batches complete.
     */
    private function performGlobalCleanup(GeneralSettings $settings): void
    {
        $startTime = microtime(true);

        Log::info('STRM Sync: Starting global cleanup');

        // Get all unique sync locations for this user/playlist
        $syncLocations = StrmFileMapping::query()
            ->where('syncable_type', Episode::class)
            ->whereHasMorph('syncable', [Episode::class], function ($q) {
                $q->where('user_id', $this->user_id);
                if ($this->playlist_id) {
                    $q->where('playlist_id', $this->playlist_id);
                }
                if ($this->series?->id) {
                    $q->where('series_id', $this->series->id);
                }
                if ($this->series_ids !== null) {
                    $q->whereIntegerInRaw('series_id', $this->series_ids);
                }
            })
            ->distinct()
            ->pluck('sync_location')
            ->toArray();

        foreach ($syncLocations as $syncLocation) {
            StrmFileMapping::cleanupOrphaned(Episode::class, $syncLocation);
            StrmFileMapping::cleanupEmptyDirectoriesInLocation($syncLocation);
        }

        $duration = round(microtime(true) - $startTime, 2);
        Log::info('STRM Sync: Global cleanup completed', [
            'sync_locations' => count($syncLocations),
            'duration_seconds' => $duration,
        ]);

        $this->finishSync($settings);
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
        ];
    }

    protected function dispatchSingleSeriesMediaServerRefresh(Series $series, GeneralSettings $settings): void
    {
        // Check series-level StreamFileSetting first
        $streamFileSetting = $series->streamFileSetting;

        // Fall back to category-level
        if (! $streamFileSetting && $series->category) {
            $streamFileSetting = $series->category->streamFileSetting;
        }

        // Fall back to global setting
        if (! $streamFileSetting && $settings->default_series_stream_file_setting_id) {
            $streamFileSetting = StreamFileSetting::find($settings->default_series_stream_file_setting_id);
        }

        // Dispatch refresh if configured
        if ($streamFileSetting?->refresh_media_server && $streamFileSetting?->media_server_integration_id) {
            $integration = MediaServerIntegration::find($streamFileSetting->media_server_integration_id);
            if ($integration) {
                RefreshMediaServerLibraryJob::dispatch($integration, $this->notify)
                    ->delay(now()->addSeconds($streamFileSetting->refresh_delay_seconds ?? 5));
            }
        }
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

    /**
     * Add the sync locations holding this series' existing episode files, so
     * cleanup reaches them even when this run wrote no files for the series.
     */
    private function trackExistingSyncLocations(Series $series): void
    {
        $locations = StrmFileMapping::query()
            ->where('syncable_type', Episode::class)
            ->whereIn('syncable_id', Episode::query()->select('id')->where('series_id', $series->id))
            ->distinct()
            ->pluck('sync_location')
            ->all();

        $this->processedSyncLocations = array_values(array_unique([
            ...$this->processedSyncLocations,
            ...$locations,
        ]));
    }

    /**
     * Perform cleanup for all processed sync locations.
     * This should be called ONCE at the end of processing, not per-series.
     */
    private function performCleanup(): void
    {
        foreach ($this->processedSyncLocations as $syncLocation) {
            // Clean up orphaned files for disabled/deleted episodes
            StrmFileMapping::cleanupOrphaned(
                Episode::class,
                $syncLocation
            );

            // Clean up empty directories after orphaned cleanup
            StrmFileMapping::cleanupEmptyDirectoriesInLocation($syncLocation);
        }
    }

    /**
     * Process a single series and sync its STRM files.
     *
     * @param  Series  $series  The series to process
     * @param  GeneralSettings  $settings  Application settings
     * @param  bool  $skipCleanup  If true, skip cleanup (for bulk mode where cleanup happens at end)
     */
    private function fetchMetadataForSeries(Series $series, $settings, bool $skipCleanup = false): void
    {
        if (! $series->enabled) {
            return;  // Skip processing for disabled series
        }

        // Only load relations if not already loaded (bulk mode pre-loads them)
        if (! $series->relationLoaded('enabled_episodes')) {
            $series->load('enabled_episodes', 'playlist', 'user', 'category', 'streamFileSetting', 'category.streamFileSetting');
        }

        $playlist = $series->playlist;
        try {
            // Resolve settings with priority chain: Series > Category > Global Profile > Legacy Settings
            $sync_settings = $this->resolveSeriesSyncSettings($series, $settings);

            // Check if sync is enabled
            if (! $sync_settings['enabled'] ?? false) {
                if ($this->notify) {
                    Notification::make()
                        ->danger()
                        ->title("Error sync .strm files for series \"{$series->name}\"")
                        ->body('Sync is not enabled for this series.')
                        ->broadcast($series->user)
                        ->sendToDatabase($series->user);
                }

                return;
            }

            // Get the series episodes
            $episodes = $series->enabled_episodes;

            // Prefer media-server sources: batch-eager-load the match
            // relations when the toggle is on (one query), so the "original"
            // url branch below never queries per episode. Toggle off = zero.
            if ($series->playlist?->prefer_media_server_sources) {
                $episodes->loadMissing('mediaSourceMatch.mediaEpisode');
            }

            // Check if there are any episodes
            if ($episodes->isEmpty()) {
                if ($this->notify) {
                    Notification::make()
                        ->danger()
                        ->title("Error sync .strm files for series \"{$series->name}\"")
                        ->body('No episodes found for this series. Try processing it first.')
                        ->broadcast($series->user)
                        ->sendToDatabase($series->user);
                }

                return;
            }

            // Get the path info - store original sync location for tracking
            $syncLocation = rtrim($sync_settings['sync_location'], '/');
            $path = $syncLocation;
            if (! is_dir($path)) {
                // Attempt to create the base sync location and restore files from mappings
                if (! @mkdir($path, 0755, true)) {
                    if ($this->notify) {
                        Notification::make()
                            ->danger()
                            ->title("Error sync .strm files for series \"{$series->name}\"")
                            ->body("Sync location \"{$path}\" does not exist.")
                            ->broadcast($series->user)
                            ->sendToDatabase($series->user);
                    } else {
                        Log::error("Error sync .strm files for series \"{$series->name}\": Sync location \"{$path}\" does not exist.");
                    }

                    return;
                }

                // If directory was created, attempt to restore files from DB mappings
                $restored = StrmFileMapping::restoreForSyncLocation($syncLocation);
                Log::info('STRM Sync: Created missing sync location and restored files', ['sync_location' => $syncLocation, 'restored' => $restored]);
            }

            // PERFORMANCE OPTIMIZATION: Bulk load all existing mappings for this series' episodes
            // This reduces N queries (one per episode) to 1 query per series
            $episodeIds = $episodes->pluck('id')->toArray();
            $mappingCache = StrmFileMapping::bulkLoadForSyncables(
                Episode::class,
                $episodeIds,
                $syncLocation
            );

            // Get path structure and replacement character settings
            $pathStructure = $sync_settings['path_structure'] ?? ['category', 'series', 'season'];
            $replaceChar = $sync_settings['replace_char'] ?? 'space';
            $cleanSpecialChars = $sync_settings['clean_special_chars'] ?? false;
            $tmdbIdFormat = $sync_settings['tmdb_id_format'] ?? 'square';

            // Get filename metadata settings early so folder/episode naming can respect TMDB target settings
            $filenameMetadata = $sync_settings['filename_metadata'] ?? [];
            $tmdbIdApplyTo = $sync_settings['tmdb_id_apply_to'] ?? 'episodes';
            $tmdbEnabled = in_array('tmdb_id', $filenameMetadata, true);
            $applyTmdbToSeriesFolder = $tmdbEnabled && in_array($tmdbIdApplyTo, ['series', 'both'], true);
            $applyTmdbToEpisodes = $tmdbEnabled && in_array($tmdbIdApplyTo, ['episodes', 'both'], true);

            // Get name filtering settings
            $nameFilterEnabled = $sync_settings['name_filter_enabled'] ?? false;
            $nameFilterPatterns = $sync_settings['name_filter_patterns'] ?? [];

            // Helper function to apply name filtering
            $applyNameFilter = function ($name) use ($nameFilterEnabled, $nameFilterPatterns) {
                if (! $nameFilterEnabled || empty($nameFilterPatterns)) {
                    return $name;
                }
                foreach ($nameFilterPatterns as $pattern) {
                    $name = str_replace($pattern, '', $name);
                }

                return trim($name);
            };

            // Resolved unconditionally: the filename-metadata branch below needs it
            // independently of whether "category" is also selected as a folder
            // component - the form offers them as separate settings.
            $category = $series->category;

            // See if the category is enabled, if not, skip, else create the folder
            if (in_array('category', $pathStructure)) {
                // Create the category folder
                // Remove any special characters from the category name
                $catName = $category?->name ?? $category?->name_internal ?? 'Uncategorized';
                // Apply name filtering
                $catName = $applyNameFilter($catName);
                $cleanName = $cleanSpecialChars
                    ? PlaylistService::makeFilesystemSafe($catName, $replaceChar)
                    : PlaylistService::makeFilesystemSafe($catName);
                $path .= '/'.$cleanName;
            }

            // See if the series is enabled, if not, skip, else create the folder
            if (in_array('series', $pathStructure)) {
                // Create the series folder with Trash Guides format support
                // Remove any special characters from the series name
                $seriesName = $applyNameFilter($series->name);
                $seriesFolder = $seriesName;

                // Add year to folder name if available
                if (! empty($series->release_date)) {
                    $year = substr($series->release_date, 0, 4);
                    if (strpos($seriesFolder, "({$year})") === false) {
                        $seriesFolder .= " ({$year})";
                    }
                }

                // Add TVDB/TMDB/IMDB ID to folder name for Trash Guides compatibility.
                // TMDB is only included in series folder names when explicitly enabled via tmdb_id_apply_to.
                // Check dedicated columns first, then fall back to metadata JSON for legacy support
                $ids = $series->getMovieDbIds();
                $tvdbId = $ids['tvdb'] ?? null;
                $tmdbId = $ids['tmdb'] ?? null;
                $imdbId = $ids['imdb'] ?? null;

                // Ensure IDs are scalar values (not arrays)
                $tvdbId = is_scalar($tvdbId) ? $tvdbId : null;
                $tmdbId = is_scalar($tmdbId) ? $tmdbId : null;
                $imdbId = is_scalar($imdbId) ? $imdbId : null;

                // Determine bracket style based on settings
                $bracket = $tmdbIdFormat === 'curly' ? ['{', '}'] : ['[', ']'];

                // When applying TMDB ID to the series folder and the series has no IDs,
                // fall back to the first episode's TMDB ID
                if ($applyTmdbToSeriesFolder && empty($tvdbId) && empty($tmdbId) && empty($imdbId)) {
                    $firstEpisode = $episodes->first();
                    if ($firstEpisode) {
                        $epInfo = $firstEpisode->info ?? [];
                        $fallbackTmdb = $firstEpisode->tmdb_id ?? $epInfo['tmdb_id'] ?? $epInfo['tmdb'] ?? null;
                        $tmdbId = \is_scalar($fallbackTmdb) ? $fallbackTmdb : null;
                    }
                }

                // Add TMDB/TVDB/IMDB ID to series folder name if enabled and available (TMDB only if tmdb_id_apply_to includes series)
                if ($applyTmdbToSeriesFolder) {
                    if (! empty($tmdbId)) {
                        $seriesFolder .= " {$bracket[0]}tmdb-{$tmdbId}{$bracket[1]}";
                    } elseif (! empty($tvdbId)) {
                        $seriesFolder .= " {$bracket[0]}tvdb-{$tvdbId}{$bracket[1]}";
                    } elseif (! empty($imdbId)) {
                        $seriesFolder .= " {$bracket[0]}imdb-{$imdbId}{$bracket[1]}";
                    }
                }

                $cleanName = $cleanSpecialChars
                    ? PlaylistService::makeFilesystemSafe($seriesFolder, $replaceChar)
                    : PlaylistService::makeFilesystemSafe($seriesFolder);
                $path .= '/'.$cleanName;
            }

            // Track the series folder path for tvshow.nfo generation
            $seriesFolderPath = $path;

            // Get filename metadata settings
            $removeConsecutiveChars = $sync_settings['remove_consecutive_chars'] ?? false;

            // NFO generation setting - instantiate service once if needed
            $generateNfo = $sync_settings['generate_nfo'] ?? false;
            $nfoService = null;

            // Early NFO generation for series-level tvshow.nfo
            if ($generateNfo) {
                $nfoService = app(NfoService::class);
                // Generate tvshow.nfo for the series if NFO generation is enabled
                // This should be at the series folder level (or base path if no series folder)
                // Pass name filter settings for consistent title filtering
                $nfoService->generateSeriesNfo($series, $seriesFolderPath, null, $nameFilterEnabled, $nameFilterPatterns);
            }

            // Cache frequently accessed values to avoid repeated property lookups in the episode loop
            $seriesReleaseDate = $series->release_date;
            $seriesMetadata = $series->metadata ?? [];
            $playlistUser = $playlist?->user;
            $playlistPassword = $playlist?->getInternalAuthPassword();

            if (! $playlistUser || ! $playlistPassword) {
                Log::warning('STRM Sync: Series has no associated playlist user, skipping episode URL generation', [
                    'series_id' => $series->id,
                    'playlist_id' => $series->playlist_id,
                ]);

                return;
            }

            // Resolve StreamFileSetting for Trash Guide naming (series → category → global default)
            $streamFileSetting = $series->streamFileSetting
                ?? $series->category?->streamFileSetting
                ?? ($settings->default_series_stream_file_setting_id
                    ? StreamFileSetting::find($settings->default_series_stream_file_setting_id)
                    : null);

            // Loop through each episode
            foreach ($episodes as $ep) {
                // Legacy filename generation (single code path; Trash Guide adds extras additively below)
                // Setup episode prefix
                $season = $ep->season;
                $num = str_pad($ep->episode_num, 2, '0', STR_PAD_LEFT);
                $prefx = 'S'.str_pad($season, 2, '0', STR_PAD_LEFT)."E{$num}";

                // Build the base filename (apply name filtering to episode title)
                $episodeTitle = $applyNameFilter($ep->title);
                $fileName = "{$prefx} - {$episodeTitle}";

                // Add metadata to filename
                if (in_array('year', $filenameMetadata) && ! empty($seriesReleaseDate)) {
                    $year = substr($seriesReleaseDate, 0, 4);
                    $fileName .= " ({$year})";
                }

                // Trash Guide naming: append quality/video/audio/hdr bracket additively
                // (provider-driven only, missing stream_stats → no extras)
                if ($streamFileSetting?->trash_guide_naming_enabled) {
                    try {
                        $extras = app(SerieFileNameService::class)->generateEpisodeExtras($ep, $streamFileSetting);
                        if ($extras !== '') {
                            $fileName .= ' '.$extras;
                        }
                    } catch (\Throwable $e) {
                        Log::warning("Trash Guide series extras build failed for episode {$ep->id}: ".$e->getMessage());
                    }
                }

                if ($applyTmdbToEpisodes) {
                    $tmdbId = $ep->info['tmdb_id'] ?? $seriesMetadata['tmdb_id'] ?? null;
                    // Ensure ID is a scalar value (not an array)
                    $tmdbId = is_scalar($tmdbId) ? $tmdbId : null;
                    if (! empty($tmdbId)) {
                        $bracket = $tmdbIdFormat === 'curly' ? ['{', '}'] : ['[', ']'];
                        $fileName .= " {$bracket[0]}tmdb-{$tmdbId}{$bracket[1]}";
                    }
                }

                // Add category suffix to filename if enabled
                if (in_array('category', $filenameMetadata)) {
                    $catSuffix = $category?->name ?? $category?->name_internal ?? 'Uncategorized';
                    $catSuffix = $applyNameFilter($catSuffix);
                    $fileName .= " - {$catSuffix}";
                }

                // Clean the filename
                $fileName = $cleanSpecialChars
                    ? PlaylistService::makeFilesystemSafe($fileName, $replaceChar)
                    : PlaylistService::makeFilesystemSafe($fileName);

                // Remove consecutive replacement characters if enabled
                if ($removeConsecutiveChars && $replaceChar !== 'remove') {
                    $char = match ($replaceChar) {
                        'space' => ' ',
                        'dash' => '-',
                        'underscore' => '_',
                        default => '.',
                    };
                    $fileName = preg_replace('/'.preg_quote($char, '/').'{2,}/', $char, $fileName);
                }

                // Ensure the filename (with extension) does not exceed 255 bytes.
                $fileName = PlaylistService::truncateFilename($fileName, '.strm');

                $fileName = "{$fileName}.strm";

                // Build the season folder path
                if (in_array('season', $pathStructure)) {
                    $seasonPath = $path.'/Season '.str_pad($season, 2, '0', STR_PAD_LEFT);
                    $filePath = $seasonPath.'/'.$fileName;
                } else {
                    $filePath = $path.'/'.$fileName;
                }

                // Generate the url (use cached playlist properties to avoid object access in loop)
                $useOriginalUrl = ($sync_settings['url_type'] ?? 'proxy') === 'original';
                if ($useOriginalUrl) {
                    $url = $ep->url;

                    // Prefer media-server sources: when matched, write the
                    // media item's signed URL instead. No availability check
                    // here: the file is static and stream-start applies its
                    // own fallback.
                    if ($series->playlist?->prefer_media_server_sources) {
                        $mediaEpisode = $ep->mediaSourceMatch?->mediaEpisode;

                        if ($mediaEpisode?->enabled) {
                            $url = $mediaEpisode->url;
                        }
                    }
                } else {
                    $containerExtension = $ep->container_extension ?? 'mp4';
                    $url = rtrim("/series/{$playlistUser->name}/{$playlistPassword}/".$ep->id.'.'.$containerExtension, '.');
                    $url = PlaylistService::getBaseUrl($url);
                }

                // Build path options for tracking changes
                $pathOptions = [
                    'path_structure' => $pathStructure,
                    'filename_metadata' => $filenameMetadata,
                    'tmdb_id_format' => $tmdbIdFormat,
                    'clean_special_chars' => $cleanSpecialChars,
                    'replace_char' => $replaceChar,
                    'remove_consecutive_chars' => $removeConsecutiveChars,
                    'name_filter_enabled' => $nameFilterEnabled,
                    'name_filter_patterns' => $nameFilterPatterns,
                ];

                // Use intelligent sync with pre-loaded cache - handles create, rename, and URL updates
                // Capture the returned mapping so the NFO generator can use it for hash optimization,
                // since $mappingCache was built before this sync and won't contain newly-created entries.
                $episodeMapping = StrmFileMapping::syncFileWithCache(
                    $ep,
                    $syncLocation,
                    $filePath,
                    $url,
                    $pathOptions,
                    $mappingCache
                );

                // Generate episode NFO file if enabled (pass mapping for hash optimization)
                // Pass name filter settings for consistent title filtering
                if ($nfoService) {
                    $nfoService->generateEpisodeNfo($ep, $series, $filePath, $episodeMapping, $nameFilterEnabled, $nameFilterPatterns);
                }
            }

            // Track this sync location for deferred cleanup (bulk mode)
            // or immediate cleanup (single series mode)
            if (! in_array($syncLocation, $this->processedSyncLocations)) {
                $this->processedSyncLocations[] = $syncLocation;
            }

            // Notify the user
            if ($this->notify) {
                Notification::make()
                    ->success()
                    ->title("Sync .strm files for series \"{$series->name}\"")
                    ->body("Sync completed for series \"{$series->name}\".")
                    ->broadcast($series->user)
                    ->sendToDatabase($series->user);
            }
        } catch (\Exception $e) {
            Notification::make()
                ->danger()
                ->title("Error sync .strm files for series \"{$series->name}\"")
                ->body("Error: {$e->getMessage()}")
                ->broadcast($series->user)
                ->sendToDatabase($series->user);
            // Also log exception with stack trace for easier debugging
            Log::error('STRM Sync: Exception during fetchMetadataForSeries', [
                'series_id' => $series->id ?? null,
                'message' => $e->getMessage(),
                'trace' => $e->getTraceAsString(),
            ]);
        }
    }

    /**
     * Resolve sync settings with priority chain: Series > Category > Global Profile > Legacy Settings
     */
    protected function resolveSeriesSyncSettings(Series $series, GeneralSettings $settings): array
    {
        // Priority 1: Series-level StreamFileSetting
        $streamFileSetting = $series->streamFileSetting;

        // Priority 2: Category-level StreamFileSetting
        if (! $streamFileSetting && $series->category) {
            $streamFileSetting = $series->category->streamFileSetting;
        }

        // Priority 3: Global StreamFileSetting from GeneralSettings
        if (! $streamFileSetting && $settings->default_series_stream_file_setting_id) {
            $streamFileSetting = StreamFileSetting::find($settings->default_series_stream_file_setting_id);
        }

        // If we have a StreamFileSetting model, use its settings
        if ($streamFileSetting) {
            $sync_settings = $streamFileSetting->toSyncSettings();

            // Allow series-level sync_location override
            if ($series->sync_location) {
                $sync_settings['sync_location'] = $series->sync_location;
            }

            return $sync_settings;
        }

        // Priority 4: Legacy settings from GeneralSettings (backwards compatibility)
        $legacy_sync_settings = $series->sync_settings ?? [];

        $global_sync_settings = [
            'enabled' => $settings->stream_file_sync_enabled ?? false,
            'url_type' => 'proxy',
            'include_category' => $settings->stream_file_sync_include_category ?? true,
            'include_series' => $settings->stream_file_sync_include_series ?? true,
            'include_season' => $settings->stream_file_sync_include_season ?? true,
            'sync_location' => $series->sync_location ?? $settings->stream_file_sync_location ?? null,
            'path_structure' => $settings->stream_file_sync_path_structure ?? ['category', 'series', 'season'],
            'filename_metadata' => $settings->stream_file_sync_filename_metadata ?? [],
            'tmdb_id_format' => $settings->stream_file_sync_tmdb_id_format ?? 'square',
            'tmdb_id_apply_to' => 'episodes',
            'clean_special_chars' => $settings->stream_file_sync_clean_special_chars ?? false,
            'remove_consecutive_chars' => $settings->stream_file_sync_remove_consecutive_chars ?? false,
            'replace_char' => $settings->stream_file_sync_replace_char ?? 'space',
            'name_filter_enabled' => false, // Use Stream File Setting for name filtering configuration; legacy settings do not support name filtering
            'name_filter_patterns' => [], // Use Stream File Setting for name filtering configuration; legacy settings do not support name filtering
            'generate_nfo' => $settings->stream_file_sync_generate_nfo ?? false,
        ];

        // Merge global settings with series-specific legacy settings
        return array_merge($global_sync_settings, $legacy_sync_settings);
    }
}
