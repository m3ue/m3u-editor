<?php

namespace App\Jobs;

use App\Enums\SyncRunPhase;
use App\Models\Playlist;
use App\Services\RustWorker;
use App\Services\SyncPipelineService;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Support\Facades\Log;
use Throwable;

class ProbeChannelStreams
{
    use Queueable;

    public $tries = 1;

    public $timeout = 60 * 60;

    public $deleteWhenMissingModels = true;

    /**
     * @param  int|null  $playlistId  Probe all enabled live channels for this playlist
     * @param  array<int>|null  $channelIds  Probe specific channel IDs (overrides playlistId)
     * @param  bool  $onlyUnprobed  When true and dispatching by playlistId, only probe channels
     *                              that have never been probed (stream_stats_probed_at IS NULL).
     *                              Defaults to true so auto-probe runs after sync stay incremental.
     *                              Manual re-probe via the channel UI passes explicit channelIds
     *                              and bypasses this filter.
     * @param  bool  $includeDisabled  When true and dispatching by playlistId, include disabled
     *                                 channels while still honoring probe_enabled.
     */
    public function __construct(
        public ?int $playlistId = null,
        public ?array $channelIds = null,
        public bool $onlyUnprobed = true,
        public bool $includeDisabled = false,
        public ?int $syncRunId = null,
    ) {}

    /**
     * Execute the job, completing a tracked live probe phase when the hand-off throws.
     */
    public function handle(): void
    {
        try {
            $this->probe();
        } catch (Throwable $exception) {
            // Run inline, so the queue no longer calls failed() for it
            $this->failed($exception);

            throw $exception;
        }
    }

    /**
     * Hand the live probe to the Rust worker.
     */
    private function probe(): void
    {
        if (! $this->channelIds && ! $this->playlistId) {
            Log::warning('ProbeChannelStreams: No playlist or channel IDs provided.');
            $this->completeLiveProbePhaseIfTracked();

            return;
        }

        // The Rust worker picks and probes the channels (named ones bypass probe_enabled, never
        // AIOStreams content), notifies and completes the phase
        $rustWorker = app(RustWorker::class);
        $rustWorker->probeLiveStreams($this->playlistId ? Playlist::find($this->playlistId) : null, $this, [
            'sync_run_id' => $this->syncRunId,
            'channel_ids' => $this->channelIds ?: null,
        ]);
    }

    /**
     * What the Rust worker needs to run this probe for a playlist (`stream_probe::LiveOptions`).
     *
     * @return array<string, mixed>
     */
    public function rustOptions(?Playlist $playlist): array
    {
        return [
            'playlist_id' => $playlist->id ?? 0,
            'channel_ids' => $this->channelIds ?: null,
            'only_unprobed' => $this->onlyUnprobed,
            'include_disabled' => $this->includeDisabled,
            'probe_timeout' => (int) ($playlist->probe_timeout ?? 15),
            'use_batching' => (bool) ($playlist->probe_use_batching ?? false),
            'batch_concurrency' => (int) config('horizon.defaults.m3u-editor-queue.maxProcesses', 12),
            'throttle' => RustWorker::providerThrottle(),
        ];
    }

    /**
     * Mark the LiveProbe phase complete if this dispatch is part of a tracked SyncRun.
     * Used by early-return paths (no channels, dispatch failure) so the pipeline
     * doesn't stall waiting for a probe finish that will never run.
     */
    private function completeLiveProbePhaseIfTracked(): void
    {
        if ($this->syncRunId) {
            app(SyncPipelineService::class)->completePhase($this->syncRunId, SyncRunPhase::LiveProbe);
        }
    }

    /**
     * Handle a job failure.
     */
    public function failed(Throwable $exception): void
    {
        Log::error("ProbeChannelStreams orchestrator failed: {$exception->getMessage()}");
        $this->completeLiveProbePhaseIfTracked();
    }
}
