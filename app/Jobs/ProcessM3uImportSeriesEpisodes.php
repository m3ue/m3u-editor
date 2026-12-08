<?php

namespace App\Jobs;

use App\Enums\Status;
use App\Enums\SyncRunPhase;
use App\Models\Playlist;
use App\Models\Series;
use App\Models\SyncRun;
use App\Models\User;
use App\Services\RustWorker;
use App\Services\SyncPipelineService;
use Filament\Notifications\Notification;
use Illuminate\Database\Eloquent\Builder;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Support\Facades\Log;
use Illuminate\Support\Str;
use Throwable;

/**
 * Fetch series metadata from the Xtream provider on the Rust worker
 * (`playlist.fetch-series-metadata`): a playlist's eligible series (the sync pipeline's phase,
 * a playlist's import, the fetch-all action; every playlist of the user's for "all playlists"),
 * or named series (the fetch actions and failover repairs, one run per playlist).
 */
class ProcessM3uImportSeriesEpisodes
{
    use Queueable;

    // Don't retry the job on failure
    public $tries = 1;

    /**
     * Batch size for processing series (the "Series Sync Started" toast counts them).
     */
    public const BATCH_SIZE = 100;

    /**
     * Create a new job instance.
     *
     * @param  array<int>|null  $seriesIds  named series (the fetch actions), in place of $playlistSeries
     */
    public function __construct(
        public ?Series $playlistSeries = null,
        public bool $notify = true,
        public bool $all_playlists = false,
        public ?int $playlist_id = null,
        public bool $overwrite_existing = false,
        public ?int $user_id = null,
        public ?bool $sync_stream_files = true,
        public ?int $syncRunId = null,
        public ?array $seriesIds = null,
    ) {}

    /**
     * Series that still need a provider metadata fetch: enabled series, plus disabled
     * series linked as a failover for another playlist's series, so their episodes
     * exist to fail over to.
     *
     * @return Builder<Series>
     */
    public static function eligibleSeriesQuery(?int $userId, ?int $playlistId, bool $overwriteExisting): Builder
    {
        return Series::query()
            ->where('user_id', $userId)
            ->where(fn (Builder $query) => $query
                ->where('enabled', true)
                ->orWhere(fn (Builder $linked) => $linked->linkedAsFailover()))
            ->when($playlistId, fn (Builder $query) => $query->where('playlist_id', $playlistId))
            ->needsMetadataRefresh($overwriteExisting);
    }

    /**
     * Execute the job, failing the playlist and its sync run when the hand-off throws.
     */
    public function handle(RustWorker $rustWorker): void
    {
        try {
            $this->fetch($rustWorker);
        } catch (Throwable $exception) {
            // Run inline, so the queue no longer calls failed() for it
            $this->failed($exception);

            throw $exception;
        }
    }

    /**
     * Hand the series metadata fetch to the Rust worker.
     */
    private function fetch(RustWorker $rustWorker): void
    {
        $seriesIds = $this->seriesIds ?? ($this->playlistSeries ? [$this->playlistSeries->id] : null);
        if ($seriesIds !== null) {
            $this->fetchNamedSeries($rustWorker, $seriesIds);

            return;
        }

        if ($this->playlist_id !== null && ! $this->all_playlists) {
            $playlist = Playlist::find($this->playlist_id);
            if ($playlist !== null) {
                $this->fetchPlaylist($rustWorker, $playlist, $this->syncRunId);
            }

            return;
        }

        // Every playlist of the user's with series to fetch, one run each
        $playlists = Playlist::query()->where('user_id', $this->user_id)->orderBy('id')->get();
        foreach ($playlists as $playlist) {
            if (self::eligibleSeriesQuery($this->user_id, $playlist->id, $this->overwrite_existing)->exists()) {
                $this->fetchPlaylist($rustWorker, $playlist, null);
            }
        }
    }

    /**
     * One Rust run per playlist of the named series (each has its own provider).
     *
     * @param  array<int>  $seriesIds
     */
    private function fetchNamedSeries(RustWorker $rustWorker, array $seriesIds): void
    {
        $byPlaylist = Series::query()
            ->whereIn('id', $seriesIds)
            ->whereNotNull('playlist_id')
            ->orderBy('id')
            ->get(['id', 'playlist_id'])
            ->groupBy('playlist_id');

        foreach ($byPlaylist as $playlistId => $series) {
            $playlist = Playlist::find($playlistId);
            if ($playlist === null) {
                continue;
            }

            $rustWorker->fetchSeriesMetadataItems(
                $playlist,
                $series->pluck('id')->all(),
                $this->overwrite_existing,
                $this->notify,
                (bool) $this->sync_stream_files,
            );
        }
    }

    /**
     * A playlist's eligible series, finished by App\Jobs\RustWorker\SeriesMetadataFetched.
     */
    private function fetchPlaylist(RustWorker $rustWorker, Playlist $playlist, ?int $syncRunId): void
    {
        // Count total series to process. Series whose metadata is already
        // fresh (last_metadata_fetch after the provider's last_modified, and
        // episodes exist) are excluded entirely - see
        // Series::isMetadataFresh()/scopeNeedsMetadataRefresh().
        $totalCount = self::eligibleSeriesQuery($this->user_id, $playlist->id, $this->overwrite_existing)
            ->count();

        if ($totalCount === 0) {
            Log::info('Series Sync: No series to process');

            $playlist->update([
                'processing' => [
                    ...$playlist->processing ?? [],
                    'series_processing' => false,
                ],
                'status' => Status::Completed,
                'series_progress' => 100,
            ]);

            // Advance the pipeline so the run is not left stuck in running.
            if ($syncRunId) {
                app(SyncPipelineService::class)->completePhase($syncRunId, SyncRunPhase::SeriesMetadata);
            }

            return;
        }

        $rustWorker->fetchSeriesMetadata($playlist, [
            'playlist_id' => $playlist->id,
            'user_id' => $this->user_id,
            'total' => $totalCount,
            'preserve_series_metadata' => ! $this->overwrite_existing && (bool) $playlist->preserve_series_metadata,
            'overwrite_existing' => $this->overwrite_existing,
            // A pipeline sync run aborts on the first series it could not fetch
            'abort_on_failure' => $syncRunId !== null,
        ], [
            'sync_run_id' => $syncRunId,
            'total' => $totalCount,
            'notify' => $this->notify,
            'overwrite_existing' => $this->overwrite_existing,
            'sync_stream_files' => $this->sync_stream_files,
            'started_at' => microtime(true),
        ]);
        $this->notifySyncStarted($totalCount);
    }

    /**
     * Notify user that sync has started.
     */
    private function notifySyncStarted(int $totalCount): void
    {
        $jobsPerChain = CheckSeriesImportProgress::JOBS_PER_CHAIN;
        $totalChains = (int) ceil(ceil($totalCount / self::BATCH_SIZE) / $jobsPerChain);

        if ($this->user_id) {
            $user = User::find($this->user_id);
            if ($user) {
                Notification::make()
                    ->info()
                    ->title('Series Sync Started')
                    ->body("Processing {$totalCount} series in {$totalChains} chain(s) of {$jobsPerChain} jobs each...")
                    ->broadcast($user)
                    ->sendToDatabase($user);
            }
        }
    }

    /**
     * Fails the playlist and its sync run: when this job dies, and when the Rust worker's run
     * failed, stopped on a series it could not fetch or hit a rate limit
     * (App\Jobs\RustWorker\SeriesMetadataFetched), so the SyncRun never sits in the
     * series_metadata phase forever.
     */
    public function failed(?Throwable $exception): void
    {
        Log::error('ProcessM3uImportSeriesEpisodes failed', [
            'playlist_id' => $this->playlist_id,
            'sync_run_id' => $this->syncRunId,
            'error' => $exception?->getMessage(),
        ]);

        if ($this->playlist_id) {
            $playlist = Playlist::find($this->playlist_id);
            if ($playlist) {
                $playlist->update([
                    'processing' => [
                        ...$playlist->processing ?? [],
                        'series_processing' => false,
                    ],
                    'status' => Status::Failed,
                    'errors' => $exception ? Str::limit($exception->getMessage(), 255) : 'Series metadata sync failed',
                ]);
            }
        }

        if ($this->syncRunId) {
            $run = SyncRun::find($this->syncRunId);
            if ($run) {
                app(SyncPipelineService::class)->fail($run, 'Series metadata batch failed: '.($exception?->getMessage() ?? 'unknown error'));
            }
        }
    }
}
