<?php

namespace App\Jobs;

use App\Enums\SyncRunPhase;
use App\Models\Channel;
use App\Models\MediaServerIntegration;
use App\Models\Playlist;
use App\Models\StreamFileSetting;
use App\Models\StrmFileMapping;
use App\Models\User;
use App\Services\NfoService;
use App\Services\PlaylistService;
use App\Services\RustWorker;
use App\Services\SyncPipelineService;
use App\Services\VodFileNameService;
use App\Settings\GeneralSettings;
use Filament\Notifications\Notification;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Support\Collection;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Log;

class SyncVodStrmFiles implements ShouldQueue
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
     * Batch size for processing VOD STRM files.
     * Smaller batches = less memory but more jobs.
     */
    public const BATCH_SIZE = 50;

    /**
     * Create a new job instance.
     *
     * @param  array<int>|null  $channel_ids  Optional list of explicit Channel IDs to sync.
     *                                        When provided, batches and cleanup/refresh are scoped to these IDs only.
     *                                        This avoids dispatching N independent jobs (and N media server refreshes)
     *                                        when bulk-syncing a user-selected subset of VOD channels.
     */
    public function __construct(
        public bool $notify = true,
        public ?Channel $channel = null,
        public ?Collection $channels = null,
        public ?Playlist $playlist = null,
        public bool $all_playlists = false,
        public ?int $playlist_id = null,
        public ?int $user_id = null,
        public ?int $batchOffset = null,
        public ?int $totalBatches = null,
        public ?int $currentBatch = null,
        public bool $isCleanupJob = false,
        public ?array $channel_ids = null,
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
            // Cache the global StreamFileSetting if configured
            $globalStreamFileSetting = $settings->default_vod_stream_file_setting_id
                ? StreamFileSetting::find($settings->default_vod_stream_file_setting_id)
                : null;

            // Single-channel mode
            if ($this->channel) {
                $this->channel->load('group', 'streamFileSetting', 'playlist.user', 'customPlaylist.user');
                $channels = collect([$this->channel]);
                $this->syncChannels($channels, $settings, $globalStreamFileSetting, skipCleanup: false);
                $this->dispatchMediaServerRefresh($globalStreamFileSetting, $channels);

                return;
            }

            // Explicit channels mode
            if ($this->channels) {
                if ($this->channels->isEmpty()) {
                    return;
                }

                $this->syncChannels($this->channels, $settings, $globalStreamFileSetting, skipCleanup: false);
                $this->dispatchMediaServerRefresh($globalStreamFileSetting, $this->channels);

                return;
            }

            // Special cleanup job - runs after all batch jobs
            if ($this->isCleanupJob) {
                $this->performGlobalCleanup($settings);

                return;
            }

            // Batch processing mode
            if ($this->batchOffset !== null) {
                $this->processBatch($settings, $globalStreamFileSetting);

                return;
            }

            // Initial dispatch of a whole playlist outside the sync pipeline: the Rust worker
            // syncs, and its StrmFilesSynced runs this job's cleanup. Like the batch chain this
            // job queues, the sync runs after handle() returns.
            $rustWorker = app(RustWorker::class);
            if ($this->resolvePlaylistId() !== null && ! $this->all_playlists && empty($this->channel_ids) && $rustWorker->canHandOff($this)) {
                $rustWorker->syncVodStrmFiles($this, [
                    'sync_run_id' => $this->syncRunId,
                    'completion_phase' => $this->completionPhase?->value,
                    'notify' => $this->notify,
                ]);

                return;
            }

            // Initial dispatch - calculate and dispatch batches
            $this->dispatchBatches();
        } catch (\Throwable $e) {
            // Log full exception with stack trace so failures are visible in logs
            Log::error('STRM Sync: Unhandled exception in SyncVodStrmFiles::handle', [
                'message' => $e->getMessage(),
                'trace' => $e->getTraceAsString(),
            ]);

            // Re-throw to allow job retry semantics to continue
            throw $e;
        }
    }

    /**
     * Dispatch first chain of batch jobs.
     */
    private function dispatchBatches(): void
    {
        $totalCount = $this->getBaseChannelsQuery()->count();

        if ($totalCount === 0) {
            Log::info('STRM Sync: No VOD channels to process');

            // Cleanup must still run with zero enabled channels - e.g. disabling the
            // last enabled VOD at this location leaves its tracked file/mapping behind
            // otherwise, since there's no batch left to carry the cleanup chain forward.
            // CheckVodStrmProgress treats totalChannels=0 as already complete and
            // dispatches cleanup immediately.
            dispatch(new CheckVodStrmProgress(
                currentOffset: 0,
                totalChannels: 0,
                notify: $this->notify,
                all_playlists: $this->all_playlists,
                playlist_id: $this->resolvePlaylistId(),
                user_id: $this->resolveUserId(),
                needsCleanup: true,
                channel_ids: $this->channel_ids,
                syncRunId: $this->syncRunId,
                completionPhase: $this->completionPhase,
            ));

            return;
        }

        $batchSize = self::BATCH_SIZE;
        $totalBatches = (int) ceil($totalCount / $batchSize);
        $jobsPerChain = CheckVodStrmProgress::JOBS_PER_CHAIN;

        Log::info('STRM Sync: Starting chain-based VOD dispatch', [
            'total_vod_channels' => $totalCount,
            'batch_size' => $batchSize,
            'total_batches' => $totalBatches,
            'jobs_per_chain' => $jobsPerChain,
        ]);

        $jobs = [];
        $jobsInFirstChain = min($jobsPerChain, $totalBatches);

        for ($batch = 0; $batch < $jobsInFirstChain; $batch++) {
            $offset = $batch * $batchSize;

            $jobs[] = new self(
                notify: false,
                all_playlists: $this->all_playlists,
                playlist_id: $this->resolvePlaylistId(),
                user_id: $this->resolveUserId(),
                batchOffset: $offset,
                totalBatches: $totalBatches,
                currentBatch: $batch + 1,
                channel_ids: $this->channel_ids,
            );
        }

        // Add checker job at the end of the chain
        $jobs[] = new CheckVodStrmProgress(
            currentOffset: min($jobsInFirstChain * $batchSize, $totalCount),
            totalChannels: $totalCount,
            notify: $this->notify,
            all_playlists: $this->all_playlists,
            playlist_id: $this->resolvePlaylistId(),
            user_id: $this->resolveUserId(),
            needsCleanup: true,
            channel_ids: $this->channel_ids,
            syncRunId: $this->syncRunId,
            completionPhase: $this->completionPhase,
        );

        Bus::chain($jobs)->dispatch();
    }

    /**
     * Process a specific batch of channels.
     */
    private function processBatch(GeneralSettings $settings, ?StreamFileSetting $globalStreamFileSetting): void
    {
        $startTime = microtime(true);
        $processedCount = 0;

        Log::debug("STRM Sync: Processing VOD batch {$this->currentBatch}/{$this->totalBatches}", [
            'offset' => $this->batchOffset,
        ]);

        $channelIds = $this->getBaseChannelsQuery()
            ->orderBy('id')
            ->skip($this->batchOffset)
            ->take(self::BATCH_SIZE)
            ->pluck('id')
            ->toArray();

        foreach (array_chunk($channelIds, 25) as $chunkIds) {
            $channelChunk = Channel::query()
                ->whereIn('id', $chunkIds)
                ->with(['group', 'group.streamFileSetting', 'streamFileSetting', 'playlist.user', 'customPlaylist.user'])
                ->get();

            $this->syncChannels($channelChunk, $settings, $globalStreamFileSetting, skipCleanup: true);
            $processedCount += $channelChunk->count();

            unset($channelChunk);
            gc_collect_cycles();
        }

        $duration = round(microtime(true) - $startTime, 2);
        Log::debug("STRM Sync: VOD batch {$this->currentBatch}/{$this->totalBatches} completed in {$duration}s", [
            'processed' => $processedCount,
        ]);
    }

    /**
     * Process and sync a collection of VOD channels.
     */
    private function syncChannels(Collection $channels, GeneralSettings $settings, ?StreamFileSetting $globalStreamFileSetting, bool $skipCleanup = false): void
    {
        // Prefer media-server sources: batch-eager-load the match relations
        // when the toggle is on for any playlist in the batch (one query),
        // so the "original" url branch below never queries per channel.
        // Batched jobs can mix playlists, so check every channel, not just
        // the first. (Single-channel mode passes a plain support Collection,
        // which has no batch eager loading to do.)
        if ($channels instanceof \Illuminate\Database\Eloquent\Collection
            && $channels->contains(fn ($channel) => $channel->playlist?->prefer_media_server_sources)) {
            $channels->loadMissing('mediaSourceMatch.mediaChannel');
        }

        // PERFORMANCE OPTIMIZATION: Bulk load all existing mappings for these channels in
        // one query. Resolve each channel's own effective sync_location first (a per-channel
        // Location Override can differ from the global default) and bulk-load mappings across
        // every distinct location actually in play, keyed by location. A cache keyed by just
        // the global location would miss every overridden channel and make syncFileWithCache()
        // below wrongly treat its existing mapping as not found, creating a duplicate.
        $resolvedSettingsByChannelId = [];
        foreach ($channels as $channel) {
            $resolvedSettingsByChannelId[$channel->id] = $this->resolveVodSyncSettings($channel, $settings, $globalStreamFileSetting);
        }

        $mappingCacheByLocation = [];
        if ($channels->count() > 1) {
            $syncLocationsInPlay = collect($resolvedSettingsByChannelId)
                ->pluck('sync_location')
                ->filter()
                ->map(fn (string $location): string => rtrim($location, '/'))
                ->filter()
                ->unique()
                ->values()
                ->all();

            if (! empty($syncLocationsInPlay)) {
                $channelIds = $channels->pluck('id')->toArray();
                $mappingCacheByLocation = StrmFileMapping::bulkLoadForSyncablesAcrossLocations(
                    Channel::class,
                    $channelIds,
                    $syncLocationsInPlay
                );
            }
        }

        // NFO service instance (lazy-loaded per channel if needed)
        $nfoService = null;

        // Loop through each channel and sync
        foreach ($channels as $channel) {
            // Resolve settings with priority chain: Channel > Group > Global Profile > Legacy Settings
            $sync_settings = $resolvedSettingsByChannelId[$channel->id];

            // Initialize NFO service if needed for this channel
            if (($sync_settings['generate_nfo'] ?? false) && ! $nfoService) {
                $nfoService = app(NfoService::class);
            }
            if (! $sync_settings['enabled'] ?? false) {
                continue;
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
                            ->title("Error sync .strm files for VOD channel \"{$channel->title}\"")
                            ->body("Sync location \"{$path}\" does not exist.")
                            ->broadcast($channel->user)
                            ->sendToDatabase($channel->user);
                    } else {
                        Log::error("Error sync .strm files for VOD channel \"{$channel->title}\": Sync location \"{$path}\" does not exist.");
                    }

                    return;
                }

                // If directory was created, attempt to restore files from DB mappings
                $restored = StrmFileMapping::restoreForSyncLocation($syncLocation);
                Log::info('STRM Sync: Created missing sync location and restored files', ['sync_location' => $syncLocation, 'restored' => $restored]);
            }

            // Get path structure and replacement character settings
            $pathStructure = $sync_settings['path_structure'] ?? ['group'];
            $replaceChar = $sync_settings['replace_char'] ?? 'space';
            $cleanSpecialChars = $sync_settings['clean_special_chars'] ?? false;
            $filenameMetadata = $sync_settings['filename_metadata'] ?? [];
            $folderMetadata = $sync_settings['folder_metadata'] ?? [];
            $tmdbIdFormat = $sync_settings['tmdb_id_format'] ?? 'square';
            $removeConsecutiveChars = $sync_settings['remove_consecutive_chars'] ?? false;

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

            // Create the group folder if enabled
            $groupModel = $channel->relationLoaded('group')
                ? $channel->getRelation('group')
                : $channel->group()->first();

            // Resolve StreamFileSetting for Trash Guide naming (channel → group → global default)
            $streamFileSetting = $channel->streamFileSetting
                ?? $groupModel?->streamFileSetting
                ?? $globalStreamFileSetting;

            if (in_array('group', $pathStructure)) {
                // Note: $channel->group is a string column (not a relation) containing the group name
                // Use the group column value directly, or fall back to the related Group model
                $groupName = $channel->group ?? $groupModel?->name ?? $groupModel?->name_internal ?? 'Uncategorized';
                $groupName = $applyNameFilter($groupName);
                $groupFolder = $cleanSpecialChars
                    ? PlaylistService::makeFilesystemSafe($groupName, $replaceChar)
                    : PlaylistService::makeFilesystemSafe($groupName);
                $groupPath = $path.'/'.$groupFolder;
                if (! is_dir($groupPath)) {
                    mkdir($groupPath, 0777, true);
                }
                $path = $groupPath;
            }

            // Build the filename (apply name filtering to title)
            $title = $channel->title_custom ?? $channel->title;
            $title = $applyNameFilter($title);
            $fileName = $title;

            // Track if title folder is created (for TMDB ID placement logic)
            $titleFolderCreated = in_array('title', $pathStructure);

            // Create the VOD Title folder if enabled (with Trash Guides format support)
            if ($titleFolderCreated) {
                $titleFolder = $title;

                // Add year to folder name if configured in folder_metadata
                if (in_array('year', $folderMetadata) && ! empty($channel->year) && strpos($titleFolder, "({$channel->year})") === false) {
                    $titleFolder .= " ({$channel->year})";
                }

                // Add TMDB/IMDB ID to folder name if configured in folder_metadata
                if (in_array('tmdb_id', $folderMetadata)) {
                    $tmdbId = $channel->getTmdbId();
                    $imdbId = $channel->getImdbId();

                    $tmdbId = is_scalar($tmdbId) ? $tmdbId : null;
                    $imdbId = is_scalar($imdbId) ? $imdbId : null;

                    $bracket = $tmdbIdFormat === 'curly' ? ['{', '}'] : ['[', ']'];
                    if (! empty($tmdbId)) {
                        $titleFolder .= " {$bracket[0]}tmdb-{$tmdbId}{$bracket[1]}";
                    } elseif (! empty($imdbId)) {
                        $titleFolder .= " {$bracket[0]}imdb-{$imdbId}{$bracket[1]}";
                    }
                }

                $titleFolder = $cleanSpecialChars
                    ? PlaylistService::makeFilesystemSafe($titleFolder, $replaceChar)
                    : PlaylistService::makeFilesystemSafe($titleFolder);
                $titlePath = $path.'/'.$titleFolder;
                if (! is_dir($titlePath)) {
                    mkdir($titlePath, 0777, true);
                }

                $path = $titlePath;
            }

            // Add year to filename if configured in filename_metadata
            if (in_array('year', $filenameMetadata) && ! empty($channel->year)) {
                // Only add year if it's not already in the title
                if (strpos($fileName, "({$channel->year})") === false) {
                    $fileName .= " ({$channel->year})";
                }
            }

            // Trash Guide naming: append edition + quality/video/audio/hdr bracket
            // additively (after year, before TMDB id and group). Provider-driven only —
            // missing stream_stats / edition simply produce no extras.
            if ($streamFileSetting && $streamFileSetting->trash_guide_naming_enabled) {
                try {
                    $extras = app(VodFileNameService::class)
                        ->generateMovieExtras($channel, $streamFileSetting);
                    if ($extras !== '') {
                        $fileName .= ' '.$extras;
                    }
                } catch (\Throwable $e) {
                    Log::warning("Trash Guide extras build failed for channel {$channel->id}: ".$e->getMessage());
                }
            }

            // Add TMDB/IMDB ID to filename if configured in filename_metadata
            // (When a title folder exists, TMDB ID belongs in folder_metadata instead)
            if (in_array('tmdb_id', $filenameMetadata)) {
                // Check multiple possible locations for IDs (priority: TMDB > IMDB)
                $tmdbId = $channel->info['tmdb_id']
                    ?? $channel->info['tmdb']
                    ?? $channel->movie_data['tmdb_id']
                    ?? $channel->movie_data['tmdb']
                    ?? null;
                $imdbId = $channel->info['imdb_id']
                    ?? $channel->info['imdb']
                    ?? $channel->movie_data['imdb_id']
                    ?? $channel->movie_data['imdb']
                    ?? null;
                // Ensure IDs are scalar values (not arrays)
                $tmdbId = is_scalar($tmdbId) ? $tmdbId : null;
                $imdbId = is_scalar($imdbId) ? $imdbId : null;

                $bracket = $tmdbIdFormat === 'curly' ? ['{', '}'] : ['[', ']'];
                if (! empty($tmdbId)) {
                    $fileName .= " {$bracket[0]}tmdb-{$tmdbId}{$bracket[1]}";
                } elseif (! empty($imdbId)) {
                    $fileName .= " {$bracket[0]}imdb-{$imdbId}{$bracket[1]}";
                }
            }

            // Add group suffix to filename if enabled
            if (in_array('group', $filenameMetadata)) {
                $groupSuffix = $channel->group ?? $groupModel?->name ?? $groupModel?->name_internal ?? 'Uncategorized';
                $groupSuffix = $applyNameFilter($groupSuffix);
                $fileName .= " - {$groupSuffix}";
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
            $filePath = $path.'/'.$fileName;

            // Generate the url
            $useOriginalUrl = ($sync_settings['url_type'] ?? 'proxy') === 'original';
            if ($useOriginalUrl) {
                $url = $channel->url_custom ?? $channel->url;

                // Prefer media-server sources: when matched, write the media
                // item's signed URL instead. No availability check here: the
                // file is static and stream-start applies its own fallback.
                if ($channel->playlist?->prefer_media_server_sources) {
                    $mediaChannel = $channel->mediaSourceMatch?->mediaChannel;

                    if ($mediaChannel?->enabled) {
                        $url = $mediaChannel->url;
                    }
                }
            } else {
                $playlist = $this->playlist ?? $channel->getEffectivePlaylist();
                $extension = $channel->container_extension ?? 'mkv';
                $url = rtrim("/movie/{$playlist->user->name}/{$playlist->getInternalAuthPassword()}/".$channel->id.'.'.$extension, '.');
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

            // Use intelligent sync with this channel's own location's pre-loaded cache -
            // handles create, rename, and URL updates. Capture the returned mapping so the
            // NFO generator can use it for hash optimization, since the cache was built
            // before this sync and won't contain newly-created entries.
            $channelMapping = StrmFileMapping::syncFileWithCache(
                $channel,
                $syncLocation,
                $filePath,
                $url,
                $pathOptions,
                $mappingCacheByLocation[$syncLocation] ?? null
            );

            // Generate movie NFO file if enabled (pass mapping for hash optimization).
            // Checked against this channel's own resolved setting, not merely whether
            // $nfoService has been lazily instantiated yet - that service instance is
            // shared/reused across the whole chunk once any earlier channel needed it,
            // so checking its truthiness alone would also generate NFOs for a later,
            // explicitly NFO-disabled channel.
            if (($sync_settings['generate_nfo'] ?? false) && $nfoService) {
                $nfoOptions = [
                    'name_filter_enabled' => $nameFilterEnabled,
                    'name_filter_patterns' => $nameFilterPatterns,
                ];
                $nfoService->generateMovieNfo($channel, $filePath, $channelMapping, $nfoOptions);
            }

            // Track sync location for deferred cleanup
            if (! in_array($syncLocation, $this->processedSyncLocations, true)) {
                $this->processedSyncLocations[] = $syncLocation;
            }
        }

        if (! $skipCleanup) {
            $this->performCleanup();
        }
    }

    /**
     * Perform cleanup for all processed sync locations.
     */
    private function performCleanup(): void
    {
        foreach ($this->processedSyncLocations as $syncLocation) {
            StrmFileMapping::cleanupOrphaned(Channel::class, $syncLocation);
            StrmFileMapping::cleanupEmptyDirectoriesInLocation($syncLocation);
        }
    }

    /**
     * Perform global cleanup after all batches complete.
     */
    private function performGlobalCleanup(GeneralSettings $settings): void
    {
        $startTime = microtime(true);

        Log::info('STRM Sync: Starting global VOD cleanup');

        $playlistId = $this->resolvePlaylistId();
        $userId = $this->resolveUserId();

        $syncLocations = StrmFileMapping::query()
            ->where('syncable_type', Channel::class)
            ->whereHasMorph('syncable', [Channel::class], function ($q) use ($userId, $playlistId) {
                if ($userId) {
                    $q->where('user_id', $userId);
                }
                if (! $this->all_playlists && $playlistId) {
                    $q->where('playlist_id', $playlistId);
                }
                if ($this->channel?->id) {
                    $q->where('id', $this->channel->id);
                }
                if ($this->channel_ids !== null) {
                    $q->whereIntegerInRaw('id', $this->channel_ids);
                }
            })
            ->distinct()
            ->pluck('sync_location')
            ->toArray();

        foreach ($syncLocations as $syncLocation) {
            StrmFileMapping::cleanupOrphaned(Channel::class, $syncLocation);
            StrmFileMapping::cleanupEmptyDirectoriesInLocation($syncLocation);
        }

        $duration = round(microtime(true) - $startTime, 2);
        Log::info('STRM Sync: Global VOD cleanup completed', [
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
        $this->dispatchMediaServerRefreshForBulk($settings);

        if ($this->notify && $this->resolveUserId()) {
            $user = User::find($this->resolveUserId());
            if ($user) {
                Notification::make()
                    ->success()
                    ->title('STRM File Sync Completed')
                    ->body('All VOD STRM files have been synced.')
                    ->broadcast($user)
                    ->sendToDatabase($user);
            }
        }

        // Fire vod_stream_files_synced post-processes for the specific playlist
        $playlistId = $this->resolvePlaylistId();
        if (! $this->all_playlists && $playlistId) {
            $playlist = $this->playlist ?? Playlist::find($playlistId);
            if ($playlist) {
                dispatch(new FireStreamFilesSyncedEvent($playlist, 'vod_stream_files_synced'));
            }
        }

        // Advance the pipeline now that all cleanup work (orphan removal, media-server
        // refresh, post-process events) has completed.
        if ($this->syncRunId && $this->completionPhase) {
            app(SyncPipelineService::class)->completePhase($this->syncRunId, $this->completionPhase);
        }
    }

    /**
     * What the Rust worker needs to sync this playlist's VOD STRM files
     * (`strm_sync::VodOptions`): the settings and URLs that come from PHP services.
     *
     * @return array<string, mixed>
     */
    public function rustOptions(GeneralSettings $settings): array
    {
        $playlist = $this->playlist ?? Playlist::findOrFail($this->resolvePlaylistId());
        $owner = User::findOrFail($playlist->user_id);

        return [
            'playlist_id' => $playlist->id,
            'user_id' => $this->resolveUserId(),
            'global_setting_id' => $settings->default_vod_stream_file_setting_id,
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
                'enabled' => $settings->vod_stream_file_sync_enabled ?? false,
                'url_type' => 'proxy',
                'include_season' => $settings->vod_stream_file_sync_include_season ?? true,
                'path_structure' => $settings->vod_stream_file_sync_path_structure ?? ['group'],
                'filename_metadata' => $settings->vod_stream_file_sync_filename_metadata ?? [],
                'tmdb_id_format' => $settings->vod_stream_file_sync_tmdb_id_format ?? 'square',
                'clean_special_chars' => $settings->vod_stream_file_sync_clean_special_chars ?? false,
                'remove_consecutive_chars' => $settings->vod_stream_file_sync_remove_consecutive_chars ?? false,
                'replace_char' => $settings->vod_stream_file_sync_replace_char ?? 'space',
                'name_filter_enabled' => false,
                'name_filter_patterns' => [],
                'generate_nfo' => $settings->vod_stream_file_sync_generate_nfo ?? false,
            ],
            'legacy_sync_location' => $settings->vod_stream_file_sync_location ?? null,
            'proxy_url_prefix' => PlaylistService::getBaseUrl("/movie/{$owner->name}/{$playlist->getInternalAuthPassword()}/"),
            'prefer_media_server_sources' => (bool) $playlist->prefer_media_server_sources,
        ];
    }

    /**
     * Dispatch media server refresh jobs for bulk VOD sync.
     */
    protected function dispatchMediaServerRefreshForBulk(GeneralSettings $settings): void
    {
        $integrationIds = collect();
        $playlistId = $this->resolvePlaylistId();
        $userId = $this->resolveUserId();

        if ($settings->default_vod_stream_file_setting_id) {
            $globalStreamFileSetting = StreamFileSetting::find($settings->default_vod_stream_file_setting_id);
            if ($globalStreamFileSetting?->refresh_media_server && $globalStreamFileSetting?->media_server_integration_id) {
                $integrationIds->push([
                    'id' => $globalStreamFileSetting->media_server_integration_id,
                    'delay' => $globalStreamFileSetting->refresh_delay_seconds ?? 5,
                ]);
            }
        }

        $channelStreamFileSettings = StreamFileSetting::query()
            ->forVod()
            ->where('refresh_media_server', true)
            ->whereNotNull('media_server_integration_id')
            ->whereHas('channels', function ($query) use ($playlistId, $userId) {
                $query->where('is_vod', true)->where('enabled', true);
                if ($userId) {
                    $query->where('user_id', $userId);
                }
                if (! $this->all_playlists && $playlistId) {
                    $query->where('playlist_id', $playlistId);
                }
                if ($this->channel_ids !== null) {
                    $query->whereIntegerInRaw('id', $this->channel_ids);
                }
            })
            ->get();

        foreach ($channelStreamFileSettings as $streamFileSetting) {
            if (! $integrationIds->contains('id', $streamFileSetting->media_server_integration_id)) {
                $integrationIds->push([
                    'id' => $streamFileSetting->media_server_integration_id,
                    'delay' => $streamFileSetting->refresh_delay_seconds ?? 5,
                ]);
            }
        }

        $groupStreamFileSettings = StreamFileSetting::query()
            ->forVod()
            ->where('refresh_media_server', true)
            ->whereNotNull('media_server_integration_id')
            ->whereHas('groups', function ($query) use ($playlistId, $userId) {
                if ($userId) {
                    $query->where('user_id', $userId);
                }
                if (! $this->all_playlists && $playlistId) {
                    $query->where('playlist_id', $playlistId);
                }
                if ($this->channel_ids !== null) {
                    $query->whereHas('channels', function ($q) {
                        $q->whereIntegerInRaw('id', $this->channel_ids);
                    });
                }
            })
            ->get();

        foreach ($groupStreamFileSettings as $streamFileSetting) {
            if (! $integrationIds->contains('id', $streamFileSetting->media_server_integration_id)) {
                $integrationIds->push([
                    'id' => $streamFileSetting->media_server_integration_id,
                    'delay' => $streamFileSetting->refresh_delay_seconds ?? 5,
                ]);
            }
        }

        foreach ($integrationIds as $integrationData) {
            $integration = MediaServerIntegration::find($integrationData['id']);
            if ($integration) {
                RefreshMediaServerLibraryJob::dispatch($integration, $this->notify)
                    ->delay(now()->addSeconds($integrationData['delay']));
            }
        }
    }

    /**
     * Build base query for VOD channels within current sync scope.
     */
    private function getBaseChannelsQuery()
    {
        $playlistId = $this->resolvePlaylistId();
        $userId = $this->resolveUserId();

        return Channel::query()
            ->where('is_vod', true)
            ->where('enabled', true)
            ->when($userId, function ($query) use ($userId) {
                $query->where('user_id', $userId);
            })
            ->when(! $this->all_playlists && $playlistId, function ($query) use ($playlistId) {
                $query->where('playlist_id', $playlistId);
            })
            ->when($this->channel_ids !== null, function ($query) {
                $query->whereIntegerInRaw('id', $this->channel_ids);
            });
    }

    private function resolvePlaylistId(): ?int
    {
        return $this->playlist_id ?? $this->playlist?->id;
    }

    private function resolveUserId(): ?int
    {
        return $this->user_id ?? $this->playlist?->user_id;
    }

    /**
     * Dispatch media server refresh jobs for any StreamFileSettings that have refresh enabled.
     */
    protected function dispatchMediaServerRefresh(?StreamFileSetting $globalStreamFileSetting, $channels): void
    {
        $integrationIds = collect();

        // Check global setting
        if ($globalStreamFileSetting?->refresh_media_server && $globalStreamFileSetting?->media_server_integration_id) {
            $integrationIds->push([
                'id' => $globalStreamFileSetting->media_server_integration_id,
                'delay' => $globalStreamFileSetting->refresh_delay_seconds ?? 5,
            ]);
        }

        // Check channel-level and group-level settings
        foreach ($channels as $channel) {
            $streamFileSetting = $channel->streamFileSetting;

            // Check group-level if no channel-level setting
            if (! $streamFileSetting && $channel->relationLoaded('group')) {
                $groupModel = $channel->getRelation('group');
                $streamFileSetting = $groupModel?->streamFileSetting;
            }

            if ($streamFileSetting?->refresh_media_server && $streamFileSetting?->media_server_integration_id) {
                // Only add if not already in the collection
                if (! $integrationIds->contains('id', $streamFileSetting->media_server_integration_id)) {
                    $integrationIds->push([
                        'id' => $streamFileSetting->media_server_integration_id,
                        'delay' => $streamFileSetting->refresh_delay_seconds ?? 5,
                    ]);
                }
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
     * Resolve sync settings with priority chain: Channel > Group > Global Profile > Legacy Settings
     */
    protected function resolveVodSyncSettings(Channel $channel, GeneralSettings $settings, ?StreamFileSetting $globalStreamFileSetting): array
    {
        // Priority 1: Channel-level StreamFileSetting
        $streamFileSetting = $channel->streamFileSetting;

        // Priority 2: Group-level StreamFileSetting
        if (! $streamFileSetting) {
            // Note: $channel->group is a string column (not a relation) containing the group name
            //       Use the related Group model if loaded instead
            $groupModel = $channel->relationLoaded('group')
                ? $channel->getRelation('group')
                : $channel->group()->first();

            if ($groupModel) {
                $streamFileSetting = $groupModel->streamFileSetting;
            }
        }

        // Priority 3: Global StreamFileSetting
        if (! $streamFileSetting) {
            $streamFileSetting = $globalStreamFileSetting;
        }

        // If we have a StreamFileSetting model, use its settings
        if ($streamFileSetting) {
            $sync_settings = $streamFileSetting->toSyncSettings();

            // Allow channel-level sync_location override
            if ($channel->sync_location) {
                $sync_settings['sync_location'] = $channel->sync_location;
            }

            return $sync_settings;
        }

        // Priority 4: Legacy settings from GeneralSettings (backwards compatibility)
        $legacy_sync_settings = $channel->sync_settings ?? [];

        $global_sync_settings = [
            'enabled' => $settings->vod_stream_file_sync_enabled ?? false,
            'url_type' => 'proxy',
            'include_season' => $settings->vod_stream_file_sync_include_season ?? true,
            'sync_location' => $channel->sync_location ?? $settings->vod_stream_file_sync_location ?? null,
            'path_structure' => $settings->vod_stream_file_sync_path_structure ?? ['group'],
            'filename_metadata' => $settings->vod_stream_file_sync_filename_metadata ?? [],
            'tmdb_id_format' => $settings->vod_stream_file_sync_tmdb_id_format ?? 'square',
            'clean_special_chars' => $settings->vod_stream_file_sync_clean_special_chars ?? false,
            'remove_consecutive_chars' => $settings->vod_stream_file_sync_remove_consecutive_chars ?? false,
            'replace_char' => $settings->vod_stream_file_sync_replace_char ?? 'space',
            'name_filter_enabled' => false, // Use Stream File Setting for name filtering configuration; legacy settings do not support name filtering
            'name_filter_patterns' => [], // Use Stream File Setting for name filtering configuration; legacy settings do not support name filtering
            'generate_nfo' => $settings->vod_stream_file_sync_generate_nfo ?? false,
        ];

        // Merge global settings with channel-specific legacy settings
        return array_merge($global_sync_settings, $legacy_sync_settings);
    }
}
