<?php

namespace App\Jobs;

use App\Enums\SyncRunPhase;
use App\Models\Playlist;
use App\Services\RustWorker;
use App\Services\SyncPipelineService;
use Illuminate\Contracts\Queue\ShouldBeUnique;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Support\Facades\Log;
use Throwable;

/**
 * Rebuild a playlist's media_source_matches rows (provider items keyed to
 * same-user Emby/Jellyfin/Plex/local media items by external IDs) on the
 * Rust worker (`playlist.media-source-match`), which serializes rebuilds per
 * playlist; App\Jobs\RustWorker\MediaSourcesMatched completes the pipeline
 * phase, or queues the STRM refresh an ad-hoc rebuild that changed calls for.
 *
 * Runs from the sync pipeline (after TMDB IDs are populated, before STRM),
 * from a completed media-server sync, and when the playlist toggle flips.
 *
 * uniqueId() separates pipeline runs from ad-hoc dispatches: an ad-hoc
 * rebuild holding the unique lock must not silently drop the pipeline's job,
 * whose phase would then never complete.
 */
class MatchMediaServerSources implements ShouldBeUnique, ShouldQueue
{
    use Queueable;

    public function __construct(
        public int $playlistId,
        public ?int $syncRunId = null,
        public ?SyncRunPhase $completionPhase = null,
    ) {}

    /**
     * Pipeline-scheduled runs dedupe against other runs of the same sync
     * only, never against an ad-hoc rebuild, whose lock would otherwise
     * silently drop this job and strand the SyncRun phase.
     */
    public function uniqueId(): string
    {
        return 'match-media-server-sources-'.$this->playlistId.':'.($this->syncRunId ?? 'adhoc');
    }

    /**
     * Execute the job. A playlist that's gone still completes the pipeline
     * phase, so the SyncRun timeline can advance past MediaSourceMatch.
     */
    public function handle(RustWorker $rustWorker): void
    {
        $playlist = Playlist::find($this->playlistId);
        if ($playlist === null) {
            Log::warning("MatchMediaServerSources: playlist {$this->playlistId} not found");
            $this->completePipelinePhase();

            return;
        }

        $rustWorker->matchMediaSources($playlist, ['sync_run_id' => $this->completionPhase !== null ? $this->syncRunId : null]);
    }

    /**
     * Completes the pipeline phase when the hand-off itself failed.
     * completePhase() is idempotent.
     */
    public function failed(Throwable $exception): void
    {
        Log::error('MatchMediaServerSources: job failed', [
            'playlist_id' => $this->playlistId,
            'error' => $exception->getMessage(),
        ]);

        $this->completePipelinePhase();
    }

    private function completePipelinePhase(): void
    {
        if ($this->syncRunId !== null && $this->completionPhase !== null) {
            app(SyncPipelineService::class)->completePhase(
                $this->syncRunId,
                $this->completionPhase,
            );
        }
    }
}
