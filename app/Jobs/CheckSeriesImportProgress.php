<?php

namespace App\Jobs;

use App\Enums\Status;
use App\Enums\SyncRunPhase;
use App\Models\Playlist;
use App\Models\SyncRun;
use App\Models\User;
use App\Services\SyncPipelineService;
use App\Settings\GeneralSettings;
use Filament\Notifications\Notification;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Support\Facades\Log;
use Illuminate\Support\Str;
use Throwable;

/**
 * Finishes a playlist's series metadata run once the Rust worker fetched it (see
 * App\Jobs\RustWorker\SeriesMetadataFetched): completes the sync pipeline phase, or queues
 * the TMDB lookup and STRM sync itself, notifies and marks the playlist completed.
 */
class CheckSeriesImportProgress
{
    use Queueable;

    public $tries = 1;

    /**
     * How many batch jobs the "Series Sync Started" toast counts per chain.
     */
    public const JOBS_PER_CHAIN = 10;

    public function __construct(
        public int $currentOffset,
        public int $totalSeries,
        public bool $notify = true,
        public bool $all_playlists = false,
        public ?int $playlist_id = null,
        public bool $overwrite_existing = false,
        public ?int $user_id = null,
        public ?bool $sync_stream_files = true,
        public ?float $startedAt = null,
        public ?int $syncRunId = null,
    ) {
        // Track start time on first checker
        if ($this->startedAt === null) {
            $this->startedAt = microtime(true);
        }
    }

    /**
     * Execute the job, failing the playlist and its sync run when the completion throws.
     */
    public function handle(GeneralSettings $settings): void
    {
        try {
            $this->complete($settings);
        } catch (Throwable $exception) {
            // Run inline, so the queue no longer calls failed() for it
            $this->failed($exception);

            throw $exception;
        }
    }

    private function complete(GeneralSettings $settings): void
    {
        Log::info('Series Import: All metadata batches complete', [
            'total_series' => $this->totalSeries,
            'sync_stream_files' => $this->sync_stream_files,
        ]);

        // Pipeline path: hand off to SyncPipelineService.
        if ($this->syncRunId) {
            Log::info('Series Import: Handing off to SyncPipeline. run='.$this->syncRunId);
            app(SyncPipelineService::class)->completePhase($this->syncRunId, SyncRunPhase::SeriesMetadata);
        } else {
            // Legacy path - build and dispatch post-metadata chain manually.
            $strmJob = $this->sync_stream_files
                ? new SyncSeriesStrmFiles(
                    series: null,
                    notify: true,
                    all_playlists: $this->all_playlists,
                    playlist_id: $this->playlist_id,
                    user_id: $this->user_id,
                )
                : null;

            if ($settings->tmdb_auto_lookup_on_import) {
                Log::info('Series Import: Queuing bulk TMDB fetch for playlist');
                FetchTmdbIds::dispatch(
                    seriesPlaylistId: $this->playlist_id,
                    overwriteExisting: $this->overwrite_existing,
                    user: $this->user_id ? User::find($this->user_id) : null,
                    sendCompletionNotification: false,
                    postCompletionJobs: $strmJob ? [$strmJob] : [],
                );
            } elseif ($strmJob) {
                Log::info('Series Import: Queuing STRM sync');
                dispatch($strmJob);
            }
        }

        // Send completion notification
        if ($this->notify && $this->user_id) {
            $user = User::find($this->user_id);
            if ($user) {
                $duration = round(microtime(true) - $this->startedAt, 2);
                $minutes = floor($duration / 60);
                $seconds = $duration % 60;
                $timeStr = $minutes > 0
                    ? "{$minutes} minute(s) and ".round($seconds, 0).' second(s)'
                    : round($seconds, 1).' second(s)';

                Notification::make()
                    ->success()
                    ->title('Series Metadata Sync Complete')
                    ->body("Successfully processed {$this->totalSeries} series in {$timeStr}.")
                    ->broadcast($user)
                    ->sendToDatabase($user);
            }
        }

        if ($this->playlist_id) {
            $playlist = Playlist::find($this->playlist_id);
            if ($playlist) {
                $playlist->update([
                    'processing' => [
                        ...$playlist->processing ?? [],
                        'series_processing' => false,
                    ],
                    'status' => Status::Completed,
                    'series_progress' => 100,
                ]);
            }
        }
    }

    /**
     * Mirrors ProcessM3uImportSeriesEpisodes::failed() - if this checker job itself
     * dies (rather than one of the batch jobs before it), the pipeline must still
     * be failed explicitly instead of being left stuck in series_metadata.
     */
    public function failed(?Throwable $exception): void
    {
        Log::error('CheckSeriesImportProgress failed', [
            'playlist_id' => $this->playlist_id,
            'sync_run_id' => $this->syncRunId,
            'current_offset' => $this->currentOffset,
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
                app(SyncPipelineService::class)->fail($run, 'Series metadata progress check failed: '.($exception?->getMessage() ?? 'unknown error'));
            }
        }
    }
}
