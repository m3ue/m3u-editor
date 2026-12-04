<?php

namespace App\Jobs;

use App\Enums\SyncRunPhase;
use App\Logging\AlertsHandler;
use App\Models\Category;
use App\Models\Channel;
use App\Models\Group;
use App\Models\Playlist;
use App\Models\Series;
use App\Models\User;
use App\Services\GenreGroupReclassifyService;
use App\Services\RustWorker;
use App\Services\SyncPipelineService;
use App\Services\TmdbService;
use App\Settings\GeneralSettings;
use App\Support\DvrLibraryFallback;
use Filament\Notifications\Notification;
use Illuminate\Bus\Batch;
use Illuminate\Bus\Batchable;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Database\Eloquent\Builder;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Support\Carbon;
use Illuminate\Support\Collection;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Cache;
use Illuminate\Support\Facades\Log;
use Illuminate\Support\Str;

/**
 * Job to fetch full TMDB metadata (plot, artwork, cast, genres, seasons/episodes)
 * plus TMDB/TVDB/IMDB IDs for VOD channels and Series.
 * Can process a single item or a batch of items.
 */
class FetchTmdbIds implements ShouldQueue
{
    use Batchable, Queueable;

    public const BATCH_CHUNK_SIZE = 100;

    /**
     * Series cost far more per item than movies (one TMDB lookup per series plus its
     * season and episode data), so they are split into smaller chunks to stay well
     * inside the per-job timeout.
     */
    public const SERIES_BATCH_CHUNK_SIZE = 50;

    protected bool $autoCreateGroups = false;

    protected GeneralSettings $settings;

    protected const BATCH_STATS_TTL_HOURS = 6;

    /**
     * Days after which a series' episodes are looked up on TMDB again, even when no new
     * episodes have been added, so recently aired episodes TMDB lacked get picked up.
     */
    protected const EPISODE_RECHECK_DAYS = 7;

    public int $batchChunkSize = self::BATCH_CHUNK_SIZE;

    public $tries = 1;

    public $timeout = 60 * 15; // 15 minutes per chunk

    protected int $foundCount = 0;

    protected int $notFoundCount = 0;

    protected int $skippedCount = 0;

    protected int $errorCount = 0;

    /**
     * Create a new job instance.
     *
     * @param  Collection|array|null  $vodChannelIds  VOD channel IDs to process (legacy support)
     * @param  Collection|array|null  $seriesIds  Series IDs to process (legacy support)
     * @param  int|null  $vodPlaylistId  Playlist ID for VOD channels
     * @param  int|null  $seriesPlaylistId  Playlist ID for series
     * @param  bool  $allVodPlaylists  Process all VOD from all user playlists
     * @param  bool  $allSeriesPlaylists  Process all series from all user playlists
     * @param  bool  $overwriteExisting  Whether to overwrite existing IDs
     * @param  User|null  $user  The user to notify upon completion
     * @param  Collection|array|null  $vodGroupIds  VOD group IDs to process (merged parents expand to children)
     * @param  Collection|array|null  $seriesCategoryIds  Series category IDs to process (merged parents expand to children)
     * @param  bool  $backfillEnrichment  Hold every item to the on-demand bar (see processVodChannel()), so items whose
     *                                    provider already supplied a plot/cover still get TMDB cast_list/clearlogo/etc.
     */
    public function __construct(
        public Collection|array|null $vodChannelIds = null,
        public Collection|array|null $seriesIds = null,
        public ?int $vodPlaylistId = null,
        public ?int $seriesPlaylistId = null,
        public bool $allVodPlaylists = false,
        public bool $allSeriesPlaylists = false,
        public bool $overwriteExisting = false,
        public string $lookupScope = 'enabled',
        public ?User $user = null,
        public bool $isChunkJob = false,
        public bool $sendCompletionNotification = true,
        public array $postCompletionJobs = [],
        public ?int $syncRunId = null,
        public ?SyncRunPhase $completionPhase = null,
        public Collection|array|null $vodGroupIds = null,
        public Collection|array|null $seriesCategoryIds = null,
        public bool $backfillEnrichment = false,
    ) {
        // Legacy support: convert Collections to arrays
        if ($this->vodChannelIds instanceof Collection) {
            $this->vodChannelIds = $this->vodChannelIds->toArray();
        }
        if ($this->seriesIds instanceof Collection) {
            $this->seriesIds = $this->seriesIds->toArray();
        }
        if ($this->vodGroupIds instanceof Collection) {
            $this->vodGroupIds = $this->vodGroupIds->toArray();
        }
        if ($this->seriesCategoryIds instanceof Collection) {
            $this->seriesCategoryIds = $this->seriesCategoryIds->toArray();
        }
    }

    /**
     * Execute the job.
     */
    public function handle(TmdbService $tmdb): void
    {
        Log::info('FetchTmdbIds: Starting job', [
            'vodPlaylistId' => $this->vodPlaylistId,
            'seriesPlaylistId' => $this->seriesPlaylistId,
            'allVodPlaylists' => $this->allVodPlaylists,
            'allSeriesPlaylists' => $this->allSeriesPlaylists,
            'user_id' => $this->user?->id,
            'overwriteExisting' => $this->overwriteExisting,
            'vodGroupIds' => $this->vodGroupIds,
            'seriesCategoryIds' => $this->seriesCategoryIds,
        ]);

        $this->settings = app(GeneralSettings::class);
        $this->autoCreateGroups = (bool) $this->settings->tmdb_auto_create_groups;

        if (! $tmdb->isConfigured()) {
            Log::warning('FetchTmdbIds: TMDB API key not configured');
            $this->notifyUser('TMDB Metadata Fetch Failed', 'TMDB API key is not configured. Please add your API key in Settings.', 'danger');

            // Still advance the pipeline so downstream phases (FindReplace, ChannelMerge, etc.) run.
            if ($this->syncRunId && $this->completionPhase) {
                app(SyncPipelineService::class)->completePhase($this->syncRunId, $this->completionPhase);
            } elseif (! empty($this->postCompletionJobs)) {
                Bus::chain($this->postCompletionJobs)->dispatch();
            }

            return;
        }

        if ($this->handOffToRustWorker($tmdb)) {
            return;
        }

        if (! $this->isChunkJob && $this->shouldRunAsBatchedChunks()) {
            $this->dispatchBatchedChunks();

            return;
        }

        // Process VOD channels (new playlist-based or legacy ID-based)
        if ($this->vodPlaylistId || $this->allVodPlaylists || ! empty($this->vodChannelIds) || ! empty($this->vodGroupIds)) {
            $this->processVodChannels($tmdb);
        }

        // Process Series (new playlist-based or legacy ID-based)
        if ($this->seriesPlaylistId || $this->allSeriesPlaylists || ! empty($this->seriesIds) || ! empty($this->seriesCategoryIds)) {
            $this->processSeries($tmdb);
        }

        // Reclassify non-genre-matching groups for any touched playlist that opted in.
        // Only on the non-chunk inline path - chunk jobs would re-run this against the
        // same playlist. The batched path triggers it from the Batch::finally() callback
        // exactly once at the true end.
        if (! $this->isChunkJob) {
            $this->reclassifyGroupsForTouchedPlaylists();
        }

        if ($this->isChunkJob) {
            $this->recordBatchStats();
        }

        // Send completion notification
        if ($this->sendCompletionNotification) {
            $this->sendCompletionNotification();
        }

        // Dispatch downstream jobs after inline processing completes (non-chunk root jobs only)
        if (! $this->isChunkJob) {
            if ($this->syncRunId && $this->completionPhase) {
                app(SyncPipelineService::class)->completePhase($this->syncRunId, $this->completionPhase);
            } elseif (! empty($this->postCompletionJobs)) {
                Bus::chain($this->postCompletionJobs)->dispatch();
            }
        }
    }

    /**
     * The Rust worker's options for this lookup (`playlist.fetch-tmdb-ids`): a single playlist's
     * VOD channels or series (the sync pipeline's phases) as a playlist run, any other scope as
     * the VOD channel and series ids buildVodQuery() and buildSeriesQuery() resolve it to.
     *
     * @return array<string, mixed>
     */
    public function rustOptions(TmdbService $tmdb): array
    {
        $settings = app(GeneralSettings::class);
        $options = [
            'user_id' => $this->user?->id,
            'lookup_scope' => $this->lookupScope,
            'overwrite_existing' => $this->overwriteExisting,
            'backfill_enrichment' => $this->backfillEnrichment,
            'auto_create_groups' => (bool) $settings->tmdb_auto_create_groups,
            'vod_name_filter_enabled' => (bool) ($settings->vod_stream_file_sync_name_filter_enabled ?? false),
            'vod_name_filter_patterns' => array_values((array) ($settings->vod_stream_file_sync_name_filter_patterns ?? [])),
            'series_name_filter_enabled' => (bool) ($settings->stream_file_sync_name_filter_enabled ?? false),
            'series_name_filter_patterns' => array_values((array) ($settings->stream_file_sync_name_filter_patterns ?? [])),
            'tmdb' => $tmdb->rustConfig(),
            'confidence_threshold' => (int) ($settings->tmdb_confidence_threshold ?? 70),
        ];

        if ($this->isPlaylistRun()) {
            return [
                'kind' => $this->vodPlaylistId !== null ? 'vod' : 'series',
                'playlist_id' => $this->vodPlaylistId ?? $this->seriesPlaylistId,
                ...$options,
            ];
        }

        return [
            'channel_ids' => $this->buildVodQuery()?->orderBy('id')->pluck('id')->map(fn ($id): int => (int) $id)->all() ?? [],
            'series_ids' => $this->buildSeriesQuery()?->orderBy('id')->pluck('id')->map(fn ($id): int => (int) $id)->all() ?? [],
            ...$options,
        ];
    }

    /**
     * One playlist's VOD channels or series, and nothing else.
     */
    protected function isPlaylistRun(): bool
    {
        return ($this->vodPlaylistId !== null) !== ($this->seriesPlaylistId !== null)
            && ! $this->allVodPlaylists && ! $this->allSeriesPlaylists
            && empty($this->vodChannelIds) && empty($this->seriesIds)
            && empty($this->vodGroupIds) && empty($this->seriesCategoryIds);
    }

    /**
     * A sync pipeline phase's lookup runs on the Rust worker when it's enabled: it covers one
     * playlist's VOD channels or series, and TmdbIdsFetched finishes the phase as this job
     * (or its batch) would.
     */
    protected function handOffToRustWorker(TmdbService $tmdb): bool
    {
        $rustWorker = app(RustWorker::class);
        if ($this->isChunkJob || ! $this->syncRunId || ! $this->completionPhase || ! $this->isPlaylistRun() || ! $rustWorker->isEnabled()) {
            return false;
        }

        $isVod = $this->vodPlaylistId !== null;
        $count = ($isVod ? $this->buildVodQuery() : $this->buildSeriesQuery())?->count() ?? 0;
        if ($count === 0) {
            return false;
        }

        $batched = $this->shouldRunAsBatchedChunks();
        $rustWorker->fetchTmdbIds($this->rustOptions($tmdb), [
            'sync_run_id' => $this->syncRunId,
            'completion_phase' => $this->completionPhase->value,
            'batched' => $batched,
            'send_completion_notification' => $this->sendCompletionNotification,
            'user_id' => $this->user?->id,
        ]);

        if ($batched) {
            $chunks = $isVod ? (int) ceil($count / $this->batchChunkSize) : (int) ceil($count / $this->seriesChunkSize());
            $this->notifyUser(
                'TMDB Metadata Fetch Started',
                "Large lookup split into {$chunks} jobs and queued for processing. You will receive a notification when the batch is complete.",
                'info'
            );
        }

        return true;
    }

    /**
     * The completion notification the batch's finally() (or a single job) sends.
     *
     * @param  array{found: int, not_found: int, skipped: int, errors: int}  $stats
     */
    public static function notifyBatchCompleted(?User $user, array $stats, int $failedChunks = 0): void
    {
        if ($user === null) {
            return;
        }

        $total = $stats['found'] + $stats['not_found'] + $stats['skipped'] + $stats['errors'];
        $body = sprintf(
            'Found: %d | Not found: %d | Skipped (already had IDs): %d | Errors: %d',
            $stats['found'],
            $stats['not_found'],
            $stats['skipped'],
            $stats['errors']
        );
        if ($failedChunks > 0) {
            $body .= " | Failed chunks: {$failedChunks}";
        }

        $notification = Notification::make()
            ->title("TMDB Metadata Fetch Complete ({$total} processed)")
            ->body($body);
        $failedChunks > 0 || $stats['errors'] > 0 ? $notification->warning() : $notification->success();
        $notification->broadcast($user)->sendToDatabase($user);
    }

    /**
     * Determine whether this run should be split into multiple chunk jobs.
     */
    protected function shouldRunAsBatchedChunks(): bool
    {
        $vodCount = $this->buildVodQuery()?->count() ?? 0;
        $seriesCount = $this->buildSeriesQuery()?->count() ?? 0;

        return ($vodCount + $seriesCount) > $this->batchChunkSize
            || $seriesCount > $this->seriesChunkSize();
    }

    /**
     * Maximum number of series per chunk job, never more than the overall chunk size.
     */
    protected function seriesChunkSize(): int
    {
        return min($this->batchChunkSize, self::SERIES_BATCH_CHUNK_SIZE);
    }

    /**
     * Dispatch child chunk jobs in a Laravel batch to avoid long-running single jobs.
     */
    protected function dispatchBatchedChunks(): void
    {
        $jobs = collect();

        $this->queueVodChunkJobs($jobs);
        $this->queueSeriesChunkJobs($jobs);

        if ($jobs->isEmpty()) {
            if ($this->sendCompletionNotification) {
                $this->sendCompletionNotification();
            }

            if ($this->syncRunId && $this->completionPhase) {
                app(SyncPipelineService::class)->completePhase($this->syncRunId, $this->completionPhase);
            } elseif (! empty($this->postCompletionJobs)) {
                Bus::chain($this->postCompletionJobs)->dispatch();
            }

            return;
        }

        $chunkCount = $jobs->count();
        $userId = $this->user?->id;
        $postCompletionJobs = $this->postCompletionJobs;
        $syncRunId = $this->syncRunId;
        $completionPhase = $this->completionPhase;
        $vodPlaylistIds = $this->resolveTouchedVodPlaylistIds();
        $seriesPlaylistIds = $this->resolveTouchedSeriesPlaylistIds();

        Bus::batch($jobs->all())
            ->name(self::batchName($vodPlaylistIds, $seriesPlaylistIds))
            ->onConnection('redis') // force to use redis connection
            ->onQueue('import')
            ->allowFailures()
            ->finally(function (Batch $batch) use ($userId, $postCompletionJobs, $syncRunId, $completionPhase, $vodPlaylistIds, $seriesPlaylistIds): void {
                $stats = self::readBatchStats($batch->id);
                $failedJobs = $batch->failedJobs;

                if ($failedJobs > 0) {
                    Log::error('TMDB metadata batch failed', [
                        'batch_id' => $batch->id,
                        'batch_name' => $batch->name,
                        'failed_chunks' => $failedJobs,
                        'total_chunks' => $batch->totalJobs,
                        'completed_chunk_stats' => $stats,
                        'vod_playlist_ids' => $vodPlaylistIds,
                        'series_playlist_ids' => $seriesPlaylistIds,
                    ]);
                }

                self::clearBatchStats($batch->id);

                if ($userId) {
                    $user = User::find($userId);

                    if ($user) {
                        $total = $stats['found'] + $stats['not_found'] + $stats['skipped'] + $stats['errors'];

                        $body = sprintf(
                            'Found: %d | Not found: %d | Skipped (already had IDs): %d | Errors: %d',
                            $stats['found'],
                            $stats['not_found'],
                            $stats['skipped'],
                            $stats['errors']
                        );

                        if ($failedJobs > 0) {
                            $body .= " | Failed chunks: {$failedJobs}";
                        }

                        $notification = Notification::make()
                            ->title("TMDB Metadata Fetch Complete ({$total} processed)")
                            ->body($body);

                        if ($failedJobs > 0 || $stats['errors'] > 0) {
                            $notification->warning();
                        } else {
                            $notification->success();
                        }

                        $notification
                            ->broadcast($user)
                            ->sendToDatabase($user);

                    }
                }

                // Run the reclassify pass once per playlist per run, at the true end.
                // Playlist IDs were resolved and captured as plain arrays *before* this
                // closure was built - never capture $this/the job instance here, Laravel
                // serializes this closure (batch callbacks can run in another process)
                // and the job's GeneralSettings property isn't serializable.
                self::reclassifyGroupsForPlaylistIds($vodPlaylistIds, $seriesPlaylistIds);

                if ($syncRunId && $completionPhase) {
                    app(SyncPipelineService::class)->completePhase($syncRunId, $completionPhase);
                } elseif (! empty($postCompletionJobs)) {
                    Bus::chain($postCompletionJobs)->dispatch();
                }
            })
            ->dispatch();

        $this->notifyUser(
            'TMDB Metadata Fetch Started',
            "Large lookup split into {$chunkCount} jobs and queued for processing. You will receive a notification when the batch is complete.",
            'info'
        );
    }

    /**
     * Queue chunk jobs for VOD channels.
     */
    protected function queueVodChunkJobs(Collection $jobs): void
    {
        $query = $this->buildVodQuery();

        if (! $query) {
            return;
        }

        $query->select('id')
            ->orderBy('id')
            ->chunkById($this->batchChunkSize, function (Collection $channels) use ($jobs): void {
                $ids = $channels->pluck('id')->all();

                if (empty($ids)) {
                    return;
                }

                $jobs->push(new self(
                    vodChannelIds: $ids,
                    seriesIds: null,
                    overwriteExisting: $this->overwriteExisting,
                    lookupScope: $this->lookupScope,
                    user: $this->user,
                    isChunkJob: true,
                    sendCompletionNotification: false,
                    backfillEnrichment: $this->backfillEnrichment,
                ));
            });
    }

    /**
     * Queue chunk jobs for series.
     */
    protected function queueSeriesChunkJobs(Collection $jobs): void
    {
        $query = $this->buildSeriesQuery();

        if (! $query) {
            return;
        }

        $query->select('id')
            ->orderBy('id')
            ->chunkById($this->seriesChunkSize(), function (Collection $seriesChunk) use ($jobs): void {
                $ids = $seriesChunk->pluck('id')->all();

                if (empty($ids)) {
                    return;
                }

                $jobs->push(new self(
                    vodChannelIds: null,
                    seriesIds: $ids,
                    overwriteExisting: $this->overwriteExisting,
                    lookupScope: $this->lookupScope,
                    user: $this->user,
                    isChunkJob: true,
                    sendCompletionNotification: false,
                    backfillEnrichment: $this->backfillEnrichment,
                ));
            });
    }

    /**
     * Apply the configured scope filter (enabled / new / both) to a query.
     */
    protected function applyScopeFilter(Builder $query): void
    {
        match ($this->lookupScope) {
            'new' => $query->where('new', true),
            'both' => $query->where(fn ($q) => $q->where('enabled', true)->orWhere('new', true)),
            default => $query->where('enabled', true),
        };
    }

    /**
     * Expand merged group/category IDs to include their child IDs, since merged
     * parents never own channels/series directly.
     *
     * @param  class-string<Group|Category>  $model
     * @param  array<int>  $ids
     * @return array<int>
     */
    protected function expandMergedIds(string $model, array $ids): array
    {
        $childIds = $model::query()->whereIn('parent_id', $ids)->pluck('id')->all();

        return array_values(array_unique(array_merge($ids, $childIds)));
    }

    /**
     * Build filtered VOD query based on job arguments.
     */
    protected function buildVodQuery(): ?Builder
    {
        $query = Channel::query()->where('is_vod', true);

        // Use playlist-based filtering if provided
        if ($this->vodPlaylistId) {
            $query->where('playlist_id', $this->vodPlaylistId)
                ->when($this->user, fn ($q) => $q->where('user_id', $this->user->id));
            $this->applyScopeFilter($query);
        } elseif ($this->allVodPlaylists && $this->user) {
            $query->whereHas('playlist', function ($q) {
                $q->where('user_id', $this->user->id);
            });
            $this->applyScopeFilter($query);
        } elseif (! empty($this->vodGroupIds)) {
            $query->whereIn('group_id', $this->expandMergedIds(Group::class, $this->vodGroupIds))
                ->when($this->user, fn ($q) => $q->where('user_id', $this->user->id));
            $this->applyScopeFilter($query);
        } elseif (! empty($this->vodChannelIds)) {
            // Legacy: direct ID array support
            $query->whereIn('id', $this->vodChannelIds)
                ->when($this->user, fn ($q) => $q->where('user_id', $this->user->id));
        } else {
            return null; // No criteria specified
        }

        // Per-record skip logic in processItem() decides what to skip vs retry
        // (records with IDs + complete metadata are skipped there). The previous
        // DB filter excluded records with last_metadata_fetch set but no ID,
        // making them un-retriable without overwrite — which the user expects
        // to be retryable on subsequent runs.

        return $query;
    }

    /**
     * Build filtered series query based on job arguments.
     */
    protected function buildSeriesQuery(): ?Builder
    {
        $query = Series::query();

        // Use playlist-based filtering if provided
        if ($this->seriesPlaylistId) {
            $query->where('playlist_id', $this->seriesPlaylistId)
                ->when($this->user, fn ($q) => $q->where('user_id', $this->user->id));
            $this->applyScopeFilter($query);
        } elseif ($this->allSeriesPlaylists && $this->user) {
            $query->where('user_id', $this->user->id);
            $this->applyScopeFilter($query);
        } elseif (! empty($this->seriesCategoryIds)) {
            $query->whereIn('category_id', $this->expandMergedIds(Category::class, $this->seriesCategoryIds))
                ->when($this->user, fn ($q) => $q->where('user_id', $this->user->id));
            $this->applyScopeFilter($query);
        } elseif (! empty($this->seriesIds)) {
            // Legacy: direct ID array support
            $query->whereIn('id', $this->seriesIds)
                ->when($this->user, fn ($q) => $q->where('user_id', $this->user->id));
        } else {
            return null; // No criteria specified
        }

        // Per-record skip logic in processSeries() decides what to skip vs retry
        // (series with IDs + metadata are skipped there). The previous DB
        // filter excluded series with last_metadata_fetch set but no ID,
        // making them un-retriable without overwrite — which the user expects
        // to be retryable on subsequent runs.

        return $query;
    }

    /**
     * Process VOD channels to fetch TMDB IDs.
     */
    protected function processVodChannels(TmdbService $tmdb): void
    {
        $query = $this->buildVodQuery();

        if (! $query) {
            return;
        }

        $count = $query->count();
        Log::info('FetchTmdbIds: Processing VOD channels', [
            'playlist_id' => $this->vodPlaylistId,
            'user_id' => $this->user?->id,
            'count' => $count,
        ]);

        // chunkById() rather than cursor(): cursor() holds an open read statement on
        // the SQLite connection, blocking the per-row update() with "database is locked".
        $query->chunkById(100, function ($channels) use ($tmdb) {
            foreach ($channels as $channel) {
                if (! $channel instanceof Channel) {
                    continue;
                }

                try {
                    $this->processVodChannel($tmdb, $channel, $this->backfillEnrichment);
                } catch (\Exception $e) {
                    $this->errorCount++;
                    Log::error('FetchTmdbIds: Error processing VOD channel', [
                        'channel_id' => $channel->id,
                        'error' => $e->getMessage(),
                    ]);
                }
            }
        });
    }

    /**
     * Process a single VOD channel.
     *
     * Public so it can also be called synchronously and on-demand (outside of
     * this job's queue dispatch) - e.g. Xtream get_vod_info enriching a title
     * the first time it's viewed. Self-gating on existing tmdb_id/metadata,
     * so repeat calls after the first successful enrichment are cheap no-ops.
     *
     * $backfillEnrichment (on-demand Xtream path) also requires the related_tmdb
     * and tmdb_certification/studios sentinels, so a title whose provider already supplied
     * tmdb_id/plot/cover - or one enriched before cast_list/clearlogo/related_tmdb/
     * mpaa_rating/studios existed - still gets those fields filled once.
     */
    public function processVodChannel(TmdbService $tmdb, Channel $channel, bool $backfillEnrichment = false): void
    {
        $info = $channel->info ?? [];
        // A full TMDB details fetch always writes related_tmdb (even as []), so its presence
        // means TMDB has already been asked. Without this, titles TMDB has no poster or
        // overview for never satisfy plot + cover and are re-fetched on every sync.
        // A DVR recording's stand-in poster (see DvrLibraryFallback) doesn't count.
        $hasMetadata = (! empty($info['plot']) && ! DvrLibraryFallback::replaceable($info, 'cover_big'))
            || array_key_exists('related_tmdb', $info);

        // Media-server syncs (Plex/Emby) can leave plot/cover populated while
        // related_tmdb was never populated (media servers have no TMDB recommendations) -
        // treat that as incomplete so it still routes through TMDB below to
        // fill the gap, rather than being treated as fully enriched. Xtream-
        // native content isn't held to this stricter bar in the bulk job, so titles
        // enriched before related_tmdb existed keep their cheap no-op there.
        if ($hasMetadata && ($backfillEnrichment || ! empty($info['media_server_id']))) {
            $hasMetadata = array_key_exists('related_tmdb', $info);
        }

        // The on-demand path also backfills the US certification and studios once on
        // titles enriched before they existed. mpaa_rating can't be the sentinel (providers
        // send it, often blank), so the TMDB-only tmdb_certification/studios pair is.
        if ($hasMetadata && $backfillEnrichment) {
            $hasMetadata = array_key_exists('tmdb_certification', $info)
                && array_key_exists('studios', $info);
        }

        // Determine the best existing TMDB ID we have
        $tmdbId = $channel->getTmdbId();

        // If we have an ID AND metadata, and we're not overwriting, we can skip
        if ($tmdbId && $hasMetadata && ! $this->overwriteExisting) {
            // Ensure the ID is migrated to the dedicated column if it was only in legacy fields
            if (empty($channel->tmdb_id)) {
                $channel->update(['tmdb_id' => $tmdbId]);
            }

            // Check if genre/group needs TMDB enrichment (e.g., still set to library folder name).
            // Done once per genre: tmdb_genre_checked holds the genre left after TMDB's genres were
            // compared, so a genuine single-genre title isn't re-fetched from TMDB on every sync,
            // but one a provider refresh set back to a library name is checked again.
            $currentGenre = $info['genre'] ?? $channel->group ?? '';
            if (! empty($currentGenre) && ! str_contains($currentGenre, ',') && strlen($currentGenre) <= 20
                && ($info['tmdb_genre_checked'] ?? null) !== $currentGenre) {
                $details = $tmdb->getMovieDetailsWithTvFallback((int) $tmdbId, $info['tmdb_media_type'] ?? null);
                $genreUpdated = false;
                if ($details) {
                    $info['tmdb_genre_checked'] = $currentGenre;
                }
                if ($details && ! empty($details['genres'])) {
                    $tmdbGenres = is_string($details['genres'])
                        ? array_map('trim', explode(',', $details['genres']))
                        : (array) $details['genres'];

                    if (! in_array(trim($currentGenre), $tmdbGenres)) {
                        Log::info('FetchTmdbIds: VOD genre appears to be a library name, updating from TMDB', [
                            'channel_id' => $channel->id,
                            'current_genre' => $currentGenre,
                            'tmdb_genres' => $details['genres'],
                        ]);

                        $info['genre'] = $details['genres'];
                        $info['tmdb_genre_checked'] = $details['genres'];
                        $updateData = ['info' => $info];

                        if ($this->autoCreateGroups) {
                            $primaryGenre = $tmdbGenres[0] ?? null;
                            if ($primaryGenre) {
                                $group = Group::firstOrCreate(
                                    [
                                        'playlist_id' => $channel->playlist_id,
                                        'name' => $primaryGenre,
                                    ],
                                    [
                                        'name_internal' => $primaryGenre,
                                        'user_id' => $channel->user_id,
                                        'type' => 'vod',
                                    ]
                                );
                                $updateData['group'] = $primaryGenre;
                                $updateData['group_internal'] = $primaryGenre;
                                $updateData['group_id'] = $group->id;
                            }
                        }

                        $channel->update($updateData);
                        $genreUpdated = true;
                    }
                }
                if ($details && ! $genreUpdated) {
                    $channel->update(['info' => $info]);
                }
            }

            $this->skippedCount++;

            return;
        }

        // If previously attempted but no match was found, skip unless overwriting. Gated on
        // info['tmdb_search_failed'] rather than last_metadata_fetch: media-server syncs
        // (Plex/Emby) stamp last_metadata_fetch at sync time as an unrelated "synced from
        // the media server" marker (see SyncMediaServer::syncVodItem()), so using that field
        // here would make every media-server channel without a tmdb_id look like an already-
        // failed TMDB search and permanently block the on-demand enrichment this method exists
        // to drive.
        if (! $tmdbId && ! empty($info['tmdb_search_failed']) && ! $this->overwriteExisting) {
            $this->skippedCount++;

            return;
        }

        // A DVR movie's library title carries the air date ("Title (Nov 12, 2026)") so
        // repeat recordings stay apart; search by the recording's own title instead.
        $title = $this->cleanTitleForSearch($channel->title_custom
            ?? ($channel->dvr_recording_id ? $channel->dvrRecording?->title : null)
            ?? $channel->title
            ?? $channel->name);
        $year = $channel->year
            ?? $channel->info['year']
            ?? TmdbService::extractYearFromTitle($title);

        if (empty($title)) {
            $this->skippedCount++;

            return;
        }

        // If we already have tmdb_id but missing metadata, use it directly.
        // Otherwise (or when overwriting), search TMDB for the movie - overwrite is also how
        // a wrongly-matched ID gets corrected. But if that search comes back with no
        // confident match, fall back to the known ID instead of reporting "not found" and
        // discarding it: overwriteExisting means "let a search correct the ID", not "throw
        // away a perfectly good one when the search for a replacement happens to fail"
        // (issue #1647).
        if ($tmdbId && ! $this->overwriteExisting) {
            $result = [
                'tmdb_id' => $tmdbId,
                'imdb_id' => $channel->imdb_id ?? $info['imdb_id'] ?? null,
            ];
            Log::debug('FetchTmdbIds: Using existing TMDB ID to fetch metadata', [
                'channel_id' => $channel->id,
                'tmdb_id' => $tmdbId,
            ]);
        } else {
            // Search TMDB
            $result = $tmdb->searchMovie($title, $year);

            if (! $result && $tmdbId) {
                $result = [
                    'tmdb_id' => $tmdbId,
                    'imdb_id' => $channel->imdb_id ?? $info['imdb_id'] ?? null,
                ];
                Log::debug('FetchTmdbIds: Search found no confident match, falling back to existing TMDB ID', [
                    'channel_id' => $channel->id,
                    'tmdb_id' => $tmdbId,
                ]);
            }
        }

        if ($result && isset($result['tmdb_id'])) {
            // Update channel with found IDs - use dedicated columns
            $updateData = [
                'tmdb_id' => $result['tmdb_id'],
            ];

            if (! empty($result['imdb_id'])) {
                $updateData['imdb_id'] = $result['imdb_id'];
            }

            // Also update legacy info field for backward compatibility
            $info = $channel->info ?? [];
            $info['tmdb_id'] = $result['tmdb_id'];
            if (! empty($result['imdb_id'])) {
                $info['imdb_id'] = $result['imdb_id'];
            }

            // Fetch full movie details from TMDB to populate metadata, falling back to
            // the TV endpoint when this tmdb_id turns out to belong to a series (#1590).
            // Pass the media type from a previous fetch, if known, to skip straight to
            // the right endpoint instead of retrying the movie lookup every time.
            $details = $tmdb->getMovieDetailsWithTvFallback((int) $result['tmdb_id'], $info['tmdb_media_type'] ?? null);
            if ($details) {
                $info['tmdb_media_type'] = $details['media_type'] ?? 'movie';

                // Populate IMDB ID if missing
                if (! empty($details['imdb_id']) && empty($updateData['imdb_id'])) {
                    $updateData['imdb_id'] = $details['imdb_id'];
                    $info['imdb_id'] = $details['imdb_id'];
                }

                // Populate cover image if not already set (or only a DVR stand-in)
                if (! empty($details['poster_url']) && DvrLibraryFallback::replaceable($info, 'cover_big')) {
                    $info['cover_big'] = $details['poster_url'];
                    $info = DvrLibraryFallback::release($info, ['cover_big']);
                    if (DvrLibraryFallback::isFallback($info, 'movie_image')) {
                        $info['movie_image'] = $details['poster_url'];
                        $info = DvrLibraryFallback::release($info, ['movie_image']);
                    }
                }

                // Populate plot/description if not already set (or only a DVR stand-in)
                if (! empty($details['overview']) && DvrLibraryFallback::replaceable($info, 'plot')) {
                    $info['plot'] = $details['overview'];
                    $info = DvrLibraryFallback::release($info, ['plot']);
                }

                // Populate genre if not already set (treat 'Uncategorized' and a DVR stand-in as empty)
                if (! empty($details['genres']) && (DvrLibraryFallback::replaceable($info, 'genre') || ($info['genre'] ?? '') === 'Uncategorized')) {
                    $info['genre'] = $details['genres'];
                    $info = DvrLibraryFallback::release($info, ['genre']);

                    // Update the channel's group to match the primary TMDB genre
                    if ($this->autoCreateGroups) {
                        $primaryGenre = is_string($details['genres'])
                            ? explode(', ', $details['genres'])[0]
                            : (is_array($details['genres']) ? $details['genres'][0] : null);

                        if ($primaryGenre) {
                            if (empty($channel->group) || $channel->group === 'Uncategorized' || $channel->group_internal === 'Uncategorized') {
                                $group = Group::firstOrCreate(
                                    [
                                        'playlist_id' => $channel->playlist_id,
                                        'name' => $primaryGenre,
                                    ],
                                    [
                                        'name_internal' => $primaryGenre,
                                        'user_id' => $channel->user_id,
                                        'type' => 'vod',
                                    ]
                                );
                                $updateData['group'] = $primaryGenre;
                                $updateData['group_internal'] = $primaryGenre;
                                $updateData['group_id'] = $group->id;
                            }
                        }
                    }
                }

                // Populate release date if not already set
                if (! empty($details['release_date']) && empty($info['release_date'])) {
                    $info['release_date'] = $details['release_date'];
                }

                // Populate year from release date if not already set
                if (! empty($details['release_date']) && empty($channel->year)) {
                    $updateData['year'] = substr($details['release_date'], 0, 4);
                }

                // Populate rating if not already set, or refresh it when overwriting
                if (! empty($details['vote_average']) && (empty($info['rating']) || $this->overwriteExisting)) {
                    $info['rating'] = $details['vote_average'];
                }

                // Persist vote count alongside rating (used by Xtream resolution to gate low-vote scores)
                if (isset($details['vote_count'])) {
                    $info['vote_count'] = $details['vote_count'];
                }

                // Populate backdrop path
                if (! empty($details['backdrop_url'])) {
                    $info['backdrop_path'] = [$details['backdrop_url']];
                    $info = DvrLibraryFallback::release($info, ['backdrop_path']);
                }

                // Populate transparent title logo (clearlogo)
                if (! empty($details['logo_url']) && (DvrLibraryFallback::replaceable($info, 'clearlogo') || $this->overwriteExisting)) {
                    $info['clearlogo'] = $details['logo_url'];
                    $info = DvrLibraryFallback::release($info, ['clearlogo']);
                }

                // Populate cast if available
                if (! empty($details['cast'])) {
                    $info['cast'] = is_array($details['cast']) ? implode(', ', $details['cast']) : $details['cast'];
                }

                // Populate rich cast list (id/name/character/photo) for structured
                // client rendering (Xtream get_vod_info reads it straight from here).
                if (! empty($details['cast_list'])) {
                    $info['cast_list'] = $details['cast_list'];
                }

                // Populate "more like this" candidates (Xtream get_vod_info resolves
                // these against the playlist's own library at request time). Always
                // set the key, even to an empty array, so it also acts as a sentinel
                // marking that TMDB has been checked for recommendations - otherwise
                // a title with genuinely none would never satisfy $hasMetadata and
                // would be re-enriched on every request.
                $info['related_tmdb'] = $details['recommendations'] ?? [];

                // Populate director if available
                if (! empty($details['director'])) {
                    $info['director'] = is_array($details['director']) ? implode(', ', $details['director']) : $details['director'];
                }

                // Populate YouTube trailer if available
                if (! empty($details['youtube_trailer'])) {
                    $info['youtube_trailer'] = $details['youtube_trailer'];
                }

                // Populate US certification (PG-13, R, ...) if not already set, or refresh it when overwriting
                if (! empty($details['certification']) && (empty($info['mpaa_rating']) || $this->overwriteExisting)) {
                    $info['mpaa_rating'] = $details['certification'];
                }

                // Always set, even to null: TMDB's own certification doubles as the
                // "certification checked" sentinel for the on-demand backfill gate.
                $info['tmdb_certification'] = $details['certification'] ?? null;

                // Populate production companies (id/name/logo) - written to the movie .nfo
                // as <studio>. Always set, even to [], alongside tmdb_certification: the
                // pair is the on-demand backfill sentinel. When TMDB has none, a media
                // server's studios are kept.
                $info['studios'] = ($details['studios'] ?? []) ?: ($info['studios'] ?? []);

                // Populate duration from TMDB runtime (in minutes)
                if (! empty($details['runtime']) && (empty($info['duration_secs']) || ($info['duration_secs'] ?? 0) === 0)) {
                    $runtimeMinutes = (int) $details['runtime'];
                    $runtimeSeconds = $runtimeMinutes * 60;
                    $info['duration_secs'] = $runtimeSeconds;
                    $info['duration'] = gmdate('H:i:s', $runtimeSeconds);
                    $info['episode_run_time'] = $runtimeMinutes;
                }
            }

            // Update logo/logo_internal from TMDB poster if they're empty (or the
            // logo is a DVR recording's stand-in poster)
            if (! empty($info['cover_big']) && ! DvrLibraryFallback::isFallback($info, 'cover_big')
                && DvrLibraryFallback::replaceable($info, 'logo', $channel->logo)) {
                $updateData['logo'] = $info['cover_big'];
                $info = DvrLibraryFallback::release($info, ['logo']);
            }

            $updateData['info'] = $info;

            if (! empty($info['cover_big']) && empty($channel->logo_internal)) {
                $updateData['logo_internal'] = $info['cover_big'];
            }

            // Set last_metadata_fetch now that we've actually populated metadata
            $updateData['last_metadata_fetch'] = now();

            $channel->update($updateData);

            Log::info('FetchTmdbIds: Found TMDB ID for VOD channel', [
                'channel_id' => $channel->id,
                'title' => $title,
                'tmdb_id' => $result['tmdb_id'],
                'confidence' => $result['confidence'] ?? 'N/A',
            ]);

            $this->foundCount++;
        } else {
            // Mark as attempted so we don't keep re-processing on every sync cycle
            $info['tmdb_search_failed'] = true;
            $channel->update(['info' => $info, 'last_metadata_fetch' => now()]);

            Log::debug('FetchTmdbIds: No TMDB match found for VOD channel', [
                'channel_id' => $channel->id,
                'title' => $title,
                'year' => $year,
            ]);
            $this->notFoundCount++;
        }
    }

    /**
     * Process Series to fetch TMDB/TVDB IDs.
     */
    protected function processSeries(TmdbService $tmdb): void
    {
        $query = $this->buildSeriesQuery();

        if (! $query) {
            return;
        }

        $count = $query->count();
        Log::info('FetchTmdbIds: Processing series', [
            'playlist_id' => $this->seriesPlaylistId,
            'user_id' => $this->user?->id,
            'count' => $count,
        ]);

        // chunkById() rather than cursor(): same reason as processVodChannels().
        $query->chunkById(100, function ($seriesChunk) use ($tmdb) {
            foreach ($seriesChunk as $series) {
                if (! $series instanceof Series) {
                    continue;
                }

                try {
                    $this->processSingleSeries($tmdb, $series, $this->backfillEnrichment);
                } catch (\Exception $e) {
                    $this->errorCount++;
                    Log::error('FetchTmdbIds: Error processing series', [
                        'series_id' => $series->id,
                        'error' => $e->getMessage(),
                    ]);
                }
            }
        });
    }

    /**
     * Process a single series.
     *
     * Public so it can also be called synchronously and on-demand (outside of
     * this job's queue dispatch) - e.g. Xtream get_series_info enriching a
     * series the first time it's viewed. Self-gating on existing tmdb_id/
     * metadata, so repeat calls after the first successful enrichment are
     * cheap no-ops.
     */
    public function processSingleSeries(TmdbService $tmdb, Series $series, bool $backfillEnrichment = false): void
    {
        // Resolve IDs from all storage locations (dedicated columns + legacy metadata array).
        ['tmdb' => $existingTmdbId, 'tvdb' => $existingTvdbId] = $series->getMovieDbIds();

        // Only skip if we have IDs AND the metadata is populated
        $seriesMetadataArr = is_array($series->metadata) ? $series->metadata : [];
        // related_tmdb is written by every full TMDB details fetch (see the VOD equivalent), so
        // series TMDB has no poster or overview for still count as enriched.
        // A DVR series' stand-in poster (see DvrLibraryFallback) doesn't count.
        $hasMetadata = (! empty($series->plot) && ! DvrLibraryFallback::replaceable($seriesMetadataArr, 'cover', $series->cover))
            || array_key_exists('related_tmdb', $seriesMetadataArr);

        // Media-server syncs (Plex/Emby) can leave plot/cover populated while
        // related_tmdbwas never populated (media servers have no TMDB recommendations) -
        // treat that as incomplete so it still routes through TMDB below to
        // fill the gap, rather than being treated as fully enriched. Xtream-
        // native content isn't held to this stricter bar, so titles enriched
        // before related_tmdb existed keep their cheap no-op.
        // $backfillEnrichment (on-demand Xtream path) holds every series to the same
        // bar, so provider-supplied plot/cover/tmdb_id still get cast_list/clearlogo filled.
        if ($hasMetadata && ($backfillEnrichment || ! empty($seriesMetadataArr['media_server_id']))) {
            $hasMetadata = array_key_exists('related_tmdb', $seriesMetadataArr);
        }

        // The on-demand path also backfills the US rating and networks once on series
        // enriched before they existed - both keys are always written, so their presence
        // marks the series as checked even when TMDB has neither.
        if ($hasMetadata && $backfillEnrichment) {
            $hasMetadata = array_key_exists('content_rating', $seriesMetadataArr)
                && array_key_exists('networks', $seriesMetadataArr);
        }

        if (($existingTvdbId || $existingTmdbId) && $hasMetadata && ! $this->overwriteExisting) {
            $needsEnrichment = false;

            // Check if episodes need TMDB data
            if ($existingTmdbId && $this->seriesEpisodesNeedEnrichment($series, $seriesMetadataArr)) {
                Log::info('FetchTmdbIds: Series metadata complete but episodes need enrichment', [
                    'series_id' => $series->id,
                    'tmdb_id' => $existingTmdbId,
                ]);
                $this->processSeriesEpisodes($tmdb, $series, (int) $existingTmdbId);
                $needsEnrichment = true;
            }

            // Check if genre needs TMDB enrichment (e.g., still set to library folder name)
            // A TMDB-enriched genre typically contains a comma (multiple genres) or matches known TMDB genres.
            // If the genre is a single short word that doesn't contain a comma, it's likely a library name placeholder.
            // Done once per genre (tmdb_genre_checked), as for VOD.
            if ($existingTmdbId && ! empty($series->genre) && ! str_contains($series->genre, ',') && strlen($series->genre) <= 20
                && ($seriesMetadataArr['tmdb_genre_checked'] ?? null) !== $series->genre) {
                // Fetch TMDB details to check if the current genre matches a TMDB genre
                $details = $tmdb->getTvSeriesDetails((int) $existingTmdbId);
                // Read after processSeriesEpisodes() above, which may have stamped tmdb_episodes_checked_at.
                $genreMetadata = is_array($series->metadata) ? $series->metadata : [];
                if ($details) {
                    $genreMetadata['tmdb_genre_checked'] = $series->genre;
                }
                $genreUpdate = $details ? ['metadata' => $genreMetadata] : [];
                if ($details && ! empty($details['genres'])) {
                    $tmdbGenres = is_string($details['genres'])
                        ? array_map('trim', explode(',', $details['genres']))
                        : (array) $details['genres'];
                    $currentGenreTrimmed = trim($series->genre);

                    // If the current genre is NOT one of the TMDB genres, it's a placeholder — update it
                    if (! in_array($currentGenreTrimmed, $tmdbGenres)) {
                        Log::info('FetchTmdbIds: Series genre appears to be a library name, updating from TMDB', [
                            'series_id' => $series->id,
                            'current_genre' => $series->genre,
                            'tmdb_genres' => $details['genres'],
                        ]);

                        $genreMetadata['tmdb_genre_checked'] = $details['genres'];
                        $updateData = ['genre' => $details['genres'], 'metadata' => $genreMetadata];

                        // Update category to match the primary TMDB genre
                        if ($this->autoCreateGroups) {
                            $primaryGenre = $tmdbGenres[0] ?? null;
                            if ($primaryGenre) {
                                $category = Category::firstOrCreate(
                                    [
                                        'playlist_id' => $series->playlist_id,
                                        'name' => $primaryGenre,
                                    ],
                                    [
                                        'name_internal' => $primaryGenre,
                                        'user_id' => $series->user_id,
                                    ]
                                );
                                $updateData['category_id'] = $category->id;
                                $updateData['source_category_id'] = $category->id;
                            }
                        }

                        $series->update($updateData);
                        $genreUpdate = [];
                        $needsEnrichment = true;
                    }
                }
                if (! empty($genreUpdate)) {
                    $series->update($genreUpdate);
                }
            }

            if (! $needsEnrichment) {
                Log::debug('FetchTmdbIds: Skipping series (already has IDs and metadata)', [
                    'series_id' => $series->id,
                    'name' => $series->name,
                    'existing_tmdb_id' => $existingTmdbId,
                    'existing_tvdb_id' => $existingTvdbId,
                    'overwrite_existing' => $this->overwriteExisting,
                ]);
            }
            $this->skippedCount++;

            return;
        }

        // Get name and year for search
        $name = $this->cleanTitleForSearch($series->name, true);
        $year = null;

        if ($series->release_date) {
            $year = (int) substr($series->release_date, 0, 4);
        }

        if (! $year) {
            $year = TmdbService::extractYearFromTitle($name);
        }

        if (empty($name)) {
            Log::debug('FetchTmdbIds: Skipping series (empty name)', [
                'series_id' => $series->id,
            ]);
            $this->skippedCount++;

            return;
        }

        // Previously searched with no match: skip unless overwriting, mirroring VOD's
        // info['tmdb_search_failed'] gate (last_metadata_fetch can't be used here because
        // media-server syncs stamp it too).
        if (! $existingTmdbId && ! empty($seriesMetadataArr['tmdb_search_failed']) && ! $this->overwriteExisting) {
            $this->skippedCount++;

            return;
        }

        // If we already have tmdb_id but missing metadata, use it directly
        // Otherwise, search TMDB for the series
        if ($existingTmdbId) {
            $result = [
                'tmdb_id' => $existingTmdbId,
                'tvdb_id' => $existingTvdbId,
                'imdb_id' => $series->imdb_id,
            ];
            Log::debug('FetchTmdbIds: Using existing TMDB ID to fetch series metadata', [
                'series_id' => $series->id,
                'tmdb_id' => $existingTmdbId,
            ]);
        } else {
            // Log search attempt
            Log::info('FetchTmdbIds: Searching TMDB for series', [
                'series_id' => $series->id,
                'name' => $name,
                'year' => $year,
                'release_date' => $series->release_date,
            ]);

            // Search TMDB
            $result = $tmdb->searchTvSeries($name, $year);
        }

        if ($result && isset($result['tmdb_id'])) {
            // Update series with found IDs - use dedicated columns
            $updateData = [
                'tmdb_id' => $result['tmdb_id'],
                'last_metadata_fetch' => now(),
            ];

            if (! empty($result['tvdb_id'])) {
                $updateData['tvdb_id'] = $result['tvdb_id'];
            }
            if (! empty($result['imdb_id'])) {
                $updateData['imdb_id'] = $result['imdb_id'];
            }

            // Also update legacy metadata field for backward compatibility
            $metadata = $series->metadata ?? [];
            $metadata['tmdb_id'] = $result['tmdb_id'];
            if (! empty($result['tvdb_id'])) {
                $metadata['tvdb_id'] = $result['tvdb_id'];
            }
            if (! empty($result['imdb_id'])) {
                $metadata['imdb_id'] = $result['imdb_id'];
            }
            $updateData['metadata'] = $metadata;

            // Fetch full series details from TMDB to populate metadata
            $details = $tmdb->getTvSeriesDetails($result['tmdb_id']);
            if ($details) {
                // Populate TVDB/IMDB ID if missing
                if (! empty($details['tvdb_id']) && empty($updateData['tvdb_id'])) {
                    $updateData['tvdb_id'] = $details['tvdb_id'];
                    $metadata['tvdb_id'] = $details['tvdb_id'];
                }
                if (! empty($details['imdb_id']) && empty($updateData['imdb_id'])) {
                    $updateData['imdb_id'] = $details['imdb_id'];
                    $metadata['imdb_id'] = $details['imdb_id'];
                }
                $updateData['metadata'] = $metadata;

                // Populate cover image if not already set (or only a DVR stand-in)
                if (! empty($details['poster_url']) && DvrLibraryFallback::replaceable($metadata, 'cover', $series->cover)) {
                    $updateData['cover'] = $details['poster_url'];
                    $metadata = DvrLibraryFallback::release($metadata, ['cover']);
                    $updateData['metadata'] = $metadata;
                }

                // Populate plot/description if not already set
                if (! empty($details['overview']) && empty($series->plot)) {
                    $updateData['plot'] = $details['overview'];
                }

                // Populate genre if not already set (treat 'Uncategorized' as empty)
                if (! empty($details['genres'])) {
                    if (empty($series->genre) || ($series->genre ?? '') === 'Uncategorized') {
                        $updateData['genre'] = $details['genres'];
                    }
                }

                // Update the series' category when it is missing or Uncategorized.
                if ($this->autoCreateGroups && ! empty($details['genres'])) {
                    $primaryGenre = is_string($details['genres'])
                        ? explode(', ', $details['genres'])[0]
                        : (is_array($details['genres']) ? $details['genres'][0] : null);

                    if ($primaryGenre) {
                        $currentCategory = $series->category_id ? Category::find($series->category_id) : null;

                        if (! $currentCategory || $currentCategory->name === 'Uncategorized') {
                            $category = Category::firstOrCreate(
                                [
                                    'playlist_id' => $series->playlist_id,
                                    'name' => $primaryGenre,
                                ],
                                [
                                    'name_internal' => $primaryGenre,
                                    'user_id' => $series->user_id,
                                ]
                            );
                            $updateData['category_id'] = $category->id;
                            $updateData['source_category_id'] = $category->id;
                        }
                    }
                }

                // Populate release date if not already set
                if (! empty($details['first_air_date']) && empty($series->release_date)) {
                    $updateData['release_date'] = $details['first_air_date'];
                }

                // Populate rating if not already set, or refresh it when overwriting
                if (! empty($details['vote_average']) && (empty($series->rating) || $this->overwriteExisting)) {
                    $updateData['rating'] = $details['vote_average'];
                }

                // Persist vote count alongside rating (used by Xtream resolution to gate low-vote scores)
                if (isset($details['vote_count'])) {
                    $metadata['vote_count'] = $details['vote_count'];
                    $updateData['metadata'] = $metadata;
                }

                // Populate backdrop path
                if (! empty($details['backdrop_url'])) {
                    $updateData['backdrop_path'] = json_encode([$details['backdrop_url']]);
                    $metadata = DvrLibraryFallback::release($metadata, ['backdrop_path']);
                    $updateData['metadata'] = $metadata;
                }

                // Populate transparent title logo (clearlogo)
                if (! empty($details['logo_url']) && (DvrLibraryFallback::replaceable($metadata, 'clearlogo') || $this->overwriteExisting)) {
                    $metadata['clearlogo'] = $details['logo_url'];
                    $metadata = DvrLibraryFallback::release($metadata, ['clearlogo']);
                    $updateData['metadata'] = $metadata;
                }

                // Populate cast if available
                if (! empty($details['cast'])) {
                    $updateData['cast'] = is_array($details['cast']) ? implode(', ', $details['cast']) : $details['cast'];
                }

                // Populate rich cast list (id/name/character/photo) for structured
                // client rendering (Xtream get_series_info reads it straight from here).
                if (! empty($details['cast_list'])) {
                    $metadata['cast_list'] = $details['cast_list'];
                    $updateData['metadata'] = $metadata;
                }

                // Populate US TV rating (TV-MA, TV-14, ...). Only TMDB writes it, so it's
                // always refreshed. Always set, even to null/[], alongside networks: the
                // pair doubles as the on-demand backfill sentinel.
                $metadata['content_rating'] = $details['certification'] ?? null;

                // Populate networks (id/name/logo) - written to tvshow.nfo as <studio>.
                // When TMDB has none, a media server's networks are kept.
                $metadata['networks'] = ($details['networks'] ?? []) ?: ($metadata['networks'] ?? []);

                // Populate "more like this" candidates (Xtream get_series_info resolves
                // these against the playlist's own library at request time). Always
                // set the key, even to an empty array, so it also acts as a sentinel
                // marking that TMDB has been checked for recommendations - otherwise
                // a series with genuinely none would never satisfy $hasMetadata and
                // would be re-enriched on every request.
                $metadata['related_tmdb'] = $details['recommendations'] ?? [];
                $updateData['metadata'] = $metadata;

                // Populate director if available
                if (! empty($details['director'])) {
                    $updateData['director'] = is_array($details['director']) ? implode(', ', $details['director']) : $details['director'];
                }

                // Populate YouTube trailer if available
                if (! empty($details['youtube_trailer'])) {
                    $updateData['youtube_trailer'] = $details['youtube_trailer'];
                }
            }

            $series->update($updateData);

            Log::info('FetchTmdbIds: Successfully found and saved IDs for series', [
                'series_id' => $series->id,
                'name' => $name,
                'tmdb_id' => $result['tmdb_id'],
                'tvdb_id' => $result['tvdb_id'] ?? null,
                'imdb_id' => $result['imdb_id'] ?? null,
                'confidence' => $result['confidence'] ?? 'N/A',
                'matched_name' => $result['name'] ?? null,
            ]);

            // Fetch and populate episode data from TMDB
            $this->processSeriesEpisodes($tmdb, $series, $result['tmdb_id']);

            $this->foundCount++;
        } else {
            // Mark as attempted so we don't keep re-processing on every sync cycle
            $metadata = is_array($series->metadata) ? $series->metadata : [];
            $metadata['tmdb_search_failed'] = true;
            $series->update(['metadata' => $metadata, 'last_metadata_fetch' => now()]);

            Log::warning('FetchTmdbIds: No TMDB match found for series', [
                'series_id' => $series->id,
                'name' => $name,
                'year' => $year,
                'release_date' => $series->release_date,
                'search_result' => $result,
            ]);
            $this->notFoundCount++;
        }
    }

    /**
     * Process Series episodes after fetching series TMDB data.
     */
    protected function processSeriesEpisodes(TmdbService $tmdb, Series $series, int $tmdbId): void
    {
        Log::info('FetchTmdbIds: Fetching episode data for series', [
            'series_id' => $series->id,
            'tmdb_id' => $tmdbId,
        ]);

        // Only seasons that exist locally can be enriched, so only those are looked up.
        // Specials (season 0) are skipped.
        $seasonRecords = $series->seasons()->orderBy('id')->get()->unique('season_number')->keyBy('season_number');
        $seasonNumbers = $seasonRecords->keys()
            ->merge($series->episodes()->reorder()->distinct()->pluck('season'))
            ->map(fn ($number) => (int) $number)
            ->filter(fn (int $number) => $number > 0)
            ->unique()
            ->sort()
            ->values()
            ->all();

        if ($seasonNumbers === []) {
            $this->markSeriesEpisodesChecked($series);

            return;
        }

        // Seasons TMDB does not list for this series are left out of the results.
        $seasonResults = $tmdb->getSeasonDetailsResults($tmdbId, $seasonNumbers);

        $episodeCount = 0;
        // A failed season fetch must not mark the series as checked, or it would be
        // skipped until new episodes arrive or the weekly re-check comes round.
        $allSeasonsFetched = true;

        foreach ($seasonResults as $seasonNumber => $seasonResult) {
            // A season TMDB lists but verifiably has no entry for counts as checked;
            // only a failed lookup is retried.
            if ($seasonResult['status'] === 'error') {
                $allSeasonsFetched = false;

                continue;
            }

            $seasonDetails = $seasonResult['payload'] ?? [];

            if (empty($seasonDetails['episodes'])) {
                continue;
            }

            $seasonRecord = $seasonRecords->get($seasonNumber);

            if ($seasonRecord) {
                $seasonUpdateData = [];

                if (! empty($seasonDetails['poster_path'])) {
                    if (empty($seasonRecord->cover) || $this->overwriteExisting) {
                        $seasonUpdateData['cover'] = 'https://image.tmdb.org/t/p/w500'.$seasonDetails['poster_path'];
                    }

                    if (empty($seasonRecord->cover_big) || $this->overwriteExisting) {
                        $seasonUpdateData['cover_big'] = 'https://image.tmdb.org/t/p/original'.$seasonDetails['poster_path'];
                    }
                }

                $seasonMetadata = $seasonRecord->metadata ?? [];
                if (! empty($seasonDetails['youtube_trailer']) && (empty($seasonMetadata['youtube_trailer']) || $this->overwriteExisting)) {
                    $seasonMetadata['youtube_trailer'] = $seasonDetails['youtube_trailer'];
                    $seasonUpdateData['metadata'] = $seasonMetadata;
                }

                if (! empty($seasonUpdateData)) {
                    $seasonRecord->update($seasonUpdateData);
                }
            }

            // Load the season's episodes once rather than querying for each TMDB episode.
            $seasonEpisodes = $series->episodes()
                ->where('season', $seasonNumber)
                ->orderBy('id')
                ->get()
                ->unique('episode_num')
                ->keyBy('episode_num');

            foreach ($seasonDetails['episodes'] as $episodeData) {
                $episodeNumber = $episodeData['episode_number'] ?? 0;

                $episode = $seasonEpisodes->get($episodeNumber);

                if ($episode) {
                    // Build update data - only update if field is empty or we're overwriting
                    $updateData = [];
                    $info = $episode->info ?? [];

                    if (! empty($episodeData['name']) && (empty($episode->title) || $this->overwriteExisting || $episode->title !== $episodeData['name'])) {
                        $updateData['title'] = $episodeData['name'];
                    }

                    if (! empty($episodeData['id'])) {
                        // Set the dedicated tmdb_id column
                        if (empty($episode->tmdb_id) || $this->overwriteExisting) {
                            $updateData['tmdb_id'] = $episodeData['id'];
                        }

                        // Also store in the info array for backward compatibility
                        if (empty($info['tmdb_id'] ?? null) || $this->overwriteExisting) {
                            $info['tmdb_id'] = $episodeData['id'];
                            $updateData['info'] = $info;
                        }
                    }

                    if (! empty($episodeData['overview'])) {
                        // A DVR episode's EPG description or "Recorded ..." note is a stand-in.
                        $plotIsFallback = DvrLibraryFallback::isFallback($info, 'plot');

                        // Set the dedicated plot column
                        if (empty($episode->plot) || $plotIsFallback || $this->overwriteExisting) {
                            $updateData['plot'] = $episodeData['overview'];
                        }

                        // Also store in the info array for backward compatibility
                        if (empty($info['plot'] ?? null) || $plotIsFallback || $this->overwriteExisting) {
                            $info['plot'] = $episodeData['overview'];
                            $info = DvrLibraryFallback::release($info, ['plot']);
                            $updateData['info'] = $info;
                        }
                    }

                    if (! empty($episodeData['still_path'])) {
                        // Use original size for better quality
                        $stillUrl = 'https://image.tmdb.org/t/p/original'.$episodeData['still_path'];

                        // Store in both the dedicated cover column and info array
                        if (empty($episode->cover) || $this->overwriteExisting) {
                            $updateData['cover'] = $stillUrl;
                        }

                        $info = $updateData['info'] ?? $episode->info ?? [];
                        $info['movie_image'] = $stillUrl;
                        $info = DvrLibraryFallback::release($info, ['movie_image']);
                        $updateData['info'] = $info;
                    }

                    if (! empty($episodeData['air_date'])) {
                        $info = $updateData['info'] ?? $episode->info ?? [];
                        $info['releasedate'] = $episodeData['air_date'];
                        $updateData['info'] = $info;
                    }

                    if (! empty($episodeData['vote_average'])) {
                        $info = $updateData['info'] ?? $episode->info ?? [];
                        $info['rating'] = $episodeData['vote_average'];
                        $updateData['info'] = $info;
                    }

                    if (isset($episodeData['vote_count'])) {
                        $info = $updateData['info'] ?? $episode->info ?? [];
                        $info['vote_count'] = $episodeData['vote_count'];
                        $updateData['info'] = $info;
                    }

                    // Populate duration from TMDB episode runtime (in minutes)
                    if (! empty($episodeData['runtime'])) {
                        $info = $updateData['info'] ?? $episode->info ?? [];
                        $existingDurationSecs = $info['duration_secs'] ?? 0;
                        if (empty($existingDurationSecs) || $existingDurationSecs === 0 || $this->overwriteExisting) {
                            $runtimeMinutes = (int) $episodeData['runtime'];
                            $runtimeSeconds = $runtimeMinutes * 60;
                            $info['duration_secs'] = $runtimeSeconds;
                            $info['duration'] = gmdate('H:i:s', $runtimeSeconds);
                            $updateData['info'] = $info;
                        }
                    }

                    if (! empty($updateData)) {
                        $episode->update($updateData);
                        $episodeCount++;
                    }
                }
            }
        }

        if ($allSeasonsFetched) {
            $this->markSeriesEpisodesChecked($series);
        }

        Log::info('FetchTmdbIds: Completed episode data fetch for series', [
            'series_id' => $series->id,
            'tmdb_id' => $tmdbId,
            'episodes_updated' => $episodeCount,
        ]);
    }

    /**
     * Whether a series has episodes still worth looking up on TMDB.
     *
     * Episodes TMDB has no entry for keep a null tmdb_id forever, so after a check only
     * episodes added since then count - plus a weekly re-check, as TMDB fills in
     * recently aired episodes over time.
     *
     * @param  array<string, mixed>  $metadata
     */
    protected function seriesEpisodesNeedEnrichment(Series $series, array $metadata): bool
    {
        $query = $series->episodes()->whereNull('tmdb_id');

        $checkedAt = ! empty($metadata['tmdb_episodes_checked_at'])
            ? Carbon::parse($metadata['tmdb_episodes_checked_at'])
            : null;

        if ($checkedAt && $checkedAt->gt(now()->subDays(self::EPISODE_RECHECK_DAYS))) {
            $query->where('created_at', '>', $checkedAt);
        }

        return $query->exists();
    }

    /**
     * Record when a series' episodes were last looked up on TMDB.
     */
    protected function markSeriesEpisodesChecked(Series $series): void
    {
        $metadata = is_array($series->metadata) ? $series->metadata : [];
        $metadata['tmdb_episodes_checked_at'] = now()->toIso8601String();
        $series->update(['metadata' => $metadata]);
    }

    protected function cleanTitleForSearch(?string $title, bool $isSeries = false): string
    {
        $title = $title ?? '';

        $enabled = $isSeries
            ? ($this->settings->stream_file_sync_name_filter_enabled ?? false)
            : ($this->settings->vod_stream_file_sync_name_filter_enabled ?? false);
        $patterns = $isSeries
            ? ($this->settings->stream_file_sync_name_filter_patterns ?? [])
            : ($this->settings->vod_stream_file_sync_name_filter_patterns ?? []);

        if ($enabled && ! empty($patterns)) {
            foreach ($patterns as $pattern) {
                $title = str_replace($pattern, '', $title);
            }
        }

        // Strip leading numbering ("123. " / "123) ") that remains after prefix removal.
        // Requires whitespace after the separator so "3.10 to Yuma" is not mangled.
        $title = preg_replace('/^\s*\d+[\.\)]\s+/', '', $title) ?? $title;

        return trim($title);
    }

    /**
     * Send completion notification to user.
     */
    protected function sendCompletionNotification(): void
    {
        $total = $this->foundCount + $this->notFoundCount + $this->skippedCount + $this->errorCount;

        $body = sprintf(
            'Found: %d | Not found: %d | Skipped (already had IDs): %d | Errors: %d',
            $this->foundCount,
            $this->notFoundCount,
            $this->skippedCount,
            $this->errorCount
        );

        $title = "TMDB Metadata Fetch Complete ({$total} processed)";

        $this->notifyUser($title, $body, $this->errorCount > 0 ? 'warning' : 'success');
    }

    /**
     * Notify the user.
     */
    protected function notifyUser(string $title, string $body, string $type = 'success'): void
    {
        if (! $this->user) {
            return;
        }

        $notification = Notification::make()
            ->title($title)
            ->body($body);

        match ($type) {
            'success' => $notification->success(),
            'warning' => $notification->warning(),
            'danger' => $notification->danger(),
            default => $notification->info(),
        };

        $notification
            ->broadcast($this->user)
            ->sendToDatabase($this->user);
    }

    /**
     * Record chunk counters to cache for batch-level completion summary.
     */
    protected function recordBatchStats(): void
    {
        $batchId = $this->batch()?->id;

        if (! $batchId) {
            return;
        }

        self::incrementBatchStat($batchId, 'found', $this->foundCount);
        self::incrementBatchStat($batchId, 'not_found', $this->notFoundCount);
        self::incrementBatchStat($batchId, 'skipped', $this->skippedCount);
        self::incrementBatchStat($batchId, 'errors', $this->errorCount);
    }

    /**
     * Label for the chunk batch so the Live Queue shows which playlists it covers.
     * Capped well under the job_batches.name column length (255).
     *
     * @param  array<int>  $vodPlaylistIds
     * @param  array<int>  $seriesPlaylistIds
     */
    protected static function batchName(array $vodPlaylistIds, array $seriesPlaylistIds): string
    {
        $playlistNames = Playlist::query()
            ->whereIn('id', array_unique([...$vodPlaylistIds, ...$seriesPlaylistIds]))
            ->orderBy('name')
            ->pluck('name')
            ->implode(', ');

        return Str::limit($playlistNames === '' ? 'TMDB Metadata' : "TMDB Metadata: {$playlistNames}", 200);
    }

    /**
     * VOD playlist IDs touched by this job's current scope. Plain int array - safe to
     * capture into a closure that Laravel will serialize (e.g. a Bus::batch()->finally()
     * callback), unlike capturing $this/the job instance itself.
     *
     * Derives the IDs from buildVodQuery() so every scope is covered: whole-playlist,
     * all-playlists, and the group- / channel-ID scoped runs (FetchTmdbIdsForGroupsAction).
     *
     * @return array<int>
     */
    protected function resolveTouchedVodPlaylistIds(): array
    {
        if ($this->vodPlaylistId) {
            return [(int) $this->vodPlaylistId];
        }

        $vodQuery = $this->buildVodQuery();

        return $vodQuery
            ? (clone $vodQuery)->distinct()->pluck('playlist_id')->map(fn ($id): int => (int) $id)->all()
            : [];
    }

    /**
     * Series playlist IDs touched by this job's current scope. See resolveTouchedVodPlaylistIds().
     *
     * @return array<int>
     */
    protected function resolveTouchedSeriesPlaylistIds(): array
    {
        if ($this->seriesPlaylistId) {
            return [(int) $this->seriesPlaylistId];
        }

        $seriesQuery = $this->buildSeriesQuery();

        return $seriesQuery
            ? (clone $seriesQuery)->distinct()->pluck('playlist_id')->map(fn ($id): int => (int) $id)->all()
            : [];
    }

    /**
     * Reclassify non-genre-matching VOD groups / Series categories for every playlist
     * touched by this job that has either `reclassify_vod_groups_to_tmdb_genres` or
     * `reclassify_series_categories_to_tmdb_genres` enabled.
     *
     * Reads the playlist column fresh (NOT a constructor arg) so the chunk-job path -
     * which forwards only `overwriteExisting` + `lookupScope` to child jobs - still
     * triggers the reclassify exactly once per playlist per run.
     *
     * Only safe to call from the non-batched inline path. The batched-chunk path must
     * use self::reclassifyGroupsForPlaylistIds() with IDs resolved and captured as plain
     * arrays *before* Bus::batch()->finally() - never capture $this/the job instance
     * into that closure, Laravel serializes it and something under GeneralSettings
     * throws "Serialization of 'WeakMap' is not allowed" when it does.
     */
    protected function reclassifyGroupsForTouchedPlaylists(): void
    {
        self::reclassifyGroupsForPlaylistIds($this->resolveTouchedVodPlaylistIds(), $this->resolveTouchedSeriesPlaylistIds());
    }

    /**
     * Each playlist's reclassify pass is wrapped so a failure (a TMDB error, a DB
     * constraint) is logged and skipped rather than thrown: this runs *before*
     * completePhase() / Bus::chain($postCompletionJobs) on both the inline and the
     * Bus::batch()->finally() paths, so an uncaught exception here would strand the
     * whole sync pipeline (VodStrm, ProbeStreams, EPG, ChannelMerge, FindReplace).
     *
     * @param  array<int>  $vodPlaylistIds
     * @param  array<int>  $seriesPlaylistIds
     */
    public static function reclassifyGroupsForPlaylistIds(array $vodPlaylistIds, array $seriesPlaylistIds): void
    {
        foreach (Playlist::query()->whereIn('id', $vodPlaylistIds)->where('reclassify_vod_groups_to_tmdb_genres', true)->get() as $playlist) {
            try {
                GenreGroupReclassifyService::reclassifyVodGroups($playlist);
            } catch (\Throwable $e) {
                Log::error('FetchTmdbIds: VOD genre reclassify failed, continuing', [
                    'playlist_id' => $playlist->id,
                    'error' => $e->getMessage(),
                ]);
            }
        }

        foreach (Playlist::query()->whereIn('id', $seriesPlaylistIds)->where('reclassify_series_categories_to_tmdb_genres', true)->get() as $playlist) {
            try {
                GenreGroupReclassifyService::reclassifyCategories($playlist);
            } catch (\Throwable $e) {
                Log::error('FetchTmdbIds: Series genre reclassify failed, continuing', [
                    'playlist_id' => $playlist->id,
                    'error' => $e->getMessage(),
                ]);
            }
        }
    }

    /**
     * Read aggregated chunk counters for the provided batch.
     *
     * @return array{found:int,not_found:int,skipped:int,errors:int}
     */
    protected static function readBatchStats(string $batchId): array
    {
        return [
            'found' => (int) Cache::get(self::batchStatKey($batchId, 'found'), 0),
            'not_found' => (int) Cache::get(self::batchStatKey($batchId, 'not_found'), 0),
            'skipped' => (int) Cache::get(self::batchStatKey($batchId, 'skipped'), 0),
            'errors' => (int) Cache::get(self::batchStatKey($batchId, 'errors'), 0),
        ];
    }

    /**
     * Increment a cached batch counter.
     */
    protected static function incrementBatchStat(string $batchId, string $metric, int $value): void
    {
        if ($value <= 0) {
            return;
        }

        $key = self::batchStatKey($batchId, $metric);
        $ttl = now()->addHours(self::BATCH_STATS_TTL_HOURS);

        Cache::add($key, 0, $ttl);
        Cache::increment($key, $value);
        Cache::put($key, Cache::get($key, 0), $ttl);
    }

    /**
     * Remove cached counters for a completed batch.
     */
    protected static function clearBatchStats(string $batchId): void
    {
        Cache::forget(self::batchStatKey($batchId, 'found'));
        Cache::forget(self::batchStatKey($batchId, 'not_found'));
        Cache::forget(self::batchStatKey($batchId, 'skipped'));
        Cache::forget(self::batchStatKey($batchId, 'errors'));
    }

    /**
     * Build cache key for batch stats metric.
     */
    protected static function batchStatKey(string $batchId, string $metric): string
    {
        return "tmdb-lookup:batch:{$batchId}:{$metric}";
    }

    /**
     * Handle job failure.
     */
    public function failed(\Throwable $exception): void
    {
        $batchedChunk = $this->isChunkJob && $this->batchId !== null;

        Log::error('FetchTmdbIds job failed', [
            'error' => $exception->getMessage(),
            'vod_playlist_id' => $this->vodPlaylistId,
            'series_playlist_id' => $this->seriesPlaylistId,
            'all_vod_playlists' => $this->allVodPlaylists,
            'all_series_playlists' => $this->allSeriesPlaylists,
            'batch_id' => $this->batchId,
            'job_id' => $this->job?->uuid(),
            'vod_count' => count($this->vodChannelIds ?? []),
            'series_count' => count($this->seriesIds ?? []),
            AlertsHandler::SKIP_CONTEXT_KEY => $batchedChunk,
        ]);

        if ($batchedChunk) {
            return;
        }

        $this->notifyUser(
            'TMDB Metadata Fetch Failed',
            'An error occurred while fetching TMDB metadata: '.$exception->getMessage(),
            'danger'
        );
    }
}
