<?php

namespace App\Jobs;

use App\Enums\SyncRunPhase;
use App\Models\Channel;
use App\Models\Playlist;
use App\Models\User;
use App\Services\RustWorker;
use App\Services\SyncPipelineService;
use Carbon\Carbon;
use Filament\Notifications\Notification;
use Illuminate\Bus\Batch;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Database\Eloquent\Model;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Support\Facades\Bus;
use Illuminate\Support\Facades\Log;
use Throwable;

class ProbeChannelStreams implements ShouldQueue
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
     * Execute the job.
     */
    public function handle(): void
    {
        $start = now();

        // notAioManaged() only, not eligibleForProbe(): explicit channelIds come from a manual
        // "probe these specific channels" bulk action that intentionally bypasses probe_enabled
        // (the per-channel toggle only gates automatic/playlist-driven probing below). AIOStreams
        // content must never be probed regardless of which path dispatched this job.
        $query = Channel::query()->notAioManaged();

        if ($this->channelIds) {
            $query->whereIn('id', $this->channelIds);
        } elseif ($this->playlistId) {
            $query->where('playlist_id', $this->playlistId)
                ->where('is_vod', false)
                ->where('probe_enabled', true);

            if (! $this->includeDisabled) {
                $query->where('enabled', true);
            }

            if ($this->onlyUnprobed) {
                $query->whereNull('stream_stats_probed_at');
            }
        } else {
            Log::warning('ProbeChannelStreams: No playlist or channel IDs provided.');
            $this->completeLiveProbePhaseIfTracked();

            return;
        }

        // Queued outside the sync pipeline: the Rust worker probes, and its StreamProbeProgress
        // notifies and runs ProbeChannelStreamsComplete. Like the chunk chain this job queues,
        // the probe runs after handle() returns, so the rest of a chain isn't held back.
        $rustWorker = app(RustWorker::class);
        if ($rustWorker->canHandOff($this)) {
            $rustWorker->probeLiveStreams($this->playlistId ? Playlist::find($this->playlistId) : null, $this, [
                'sync_run_id' => $this->syncRunId,
                'channel_ids' => $this->channelIds ?: null,
            ]);

            return;
        }

        $channelIds = $query->orderBy('id')->pluck('id')->toArray();
        $total = count($channelIds);

        if ($total === 0) {
            Log::info("ProbeChannelStreams: No probe-eligible channels found for playlist {$this->playlistId}.");
            $this->completeLiveProbePhaseIfTracked();

            return;
        }

        $playlist = $this->playlistId ? Playlist::find($this->playlistId) : null;
        $probeTimeout = $playlist?->probe_timeout ?? 15;
        $useBatching = (bool) ($playlist?->probe_use_batching ?? false);

        Log::info("ProbeChannelStreams: Starting. playlist={$this->playlistId}, total={$total}, batching=".($useBatching ? 'yes' : 'no'));

        // Notify user that probing has started.
        $user = $playlist?->user;
        if ($user) {
            self::notifyStarted($user, $total);
        }

        $chunkJobs = collect(array_chunk($channelIds, 50))
            ->map(fn (array $chunk) => new ProbeChannelStreamsChunk(
                channelIds: $chunk,
                probeTimeout: $probeTimeout,
            ))
            ->all();

        try {
            if ($useBatching) {
                $this->dispatchAsBatch($chunkJobs, $this->playlistId, $this->channelIds, $total, $start, $playlist);
            } else {
                $this->dispatchAsChain($chunkJobs, $this->playlistId, $this->channelIds, $total, $start, $playlist);
            }

            Log::info('ProbeChannelStreams: Dispatch complete.');
        } catch (Throwable $e) {
            Log::error("ProbeChannelStreams: Dispatch failed — {$e->getMessage()}", [
                'exception' => $e,
                'playlist_id' => $this->playlistId,
            ]);
            $this->notifyFailed($playlist, $e->getMessage());
            $this->completeLiveProbePhaseIfTracked();
        }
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

    public static function notifyStarted(Model $user, int $total): void
    {
        Notification::make()
            ->info()
            ->title(__('Stream probing started'))
            ->body(__('Probing :total channel(s). You will be notified when complete.', ['total' => $total]))
            ->broadcast($user)
            ->sendToDatabase($user);
    }

    /**
     * Mark the LiveProbe phase complete if this dispatch is part of a tracked SyncRun.
     * Used by early-return paths (no channels, dispatch failure) so the pipeline
     * doesn't stall waiting for ProbeChannelStreamsComplete that will never run.
     */
    private function completeLiveProbePhaseIfTracked(): void
    {
        if ($this->syncRunId) {
            app(SyncPipelineService::class)->completePhase($this->syncRunId, SyncRunPhase::LiveProbe);
        }
    }

    /**
     * Dispatch chunk jobs as a Bus::batch() so all chunks run in parallel.
     * ProbeChannelStreamsComplete is dispatched via the batch's then() callback.
     *
     * @param  array<ProbeChannelStreamsChunk>  $chunkJobs
     */
    private function dispatchAsBatch(
        array $chunkJobs,
        ?int $playlistId,
        ?array $channelIds,
        int $total,
        Carbon $start,
        ?Playlist $playlist,
    ): void {
        // Capture only a scalar so the closure does not bind $this (the running
        // job). $this carries an active RedisJob connection via InteractsWithQueue
        // which makes PHP hang when SerializableClosure tries to serialize it.
        $userId = $playlist?->user?->id;
        $syncRunId = $this->syncRunId;

        $batch = Bus::batch($chunkJobs)
            ->name($playlist ? "Probe Channel Streams: {$playlist->name}" : 'Probe Channel Streams')
            ->then(function () use ($playlistId, $channelIds, $total, $start, $syncRunId) {
                dispatch(new ProbeChannelStreamsComplete(
                    playlistId: $playlistId,
                    channelIds: $channelIds,
                    total: $total,
                    start: $start,
                    syncRunId: $syncRunId,
                ));
            })
            ->catch(function (Batch $batch, Throwable $e) use ($userId) {
                Log::error("ProbeChannelStreams batch failed: {$e->getMessage()}");
                self::notifyUserOfFailure($userId, $e->getMessage());
            })
            ->onConnection('redis')
            ->onQueue('import')
            ->allowFailures()
            ->dispatch();

        Log::info("ProbeChannelStreams: Batch dispatched. id={$batch->id}, total={$batch->totalJobs}");
    }

    /**
     * Dispatch chunk jobs as a Bus::chain() so chunks run one after another,
     * with ProbeChannelStreamsComplete appended as the final step.
     *
     * @param  array<ProbeChannelStreamsChunk>  $chunkJobs
     */
    private function dispatchAsChain(
        array $chunkJobs,
        ?int $playlistId,
        ?array $channelIds,
        int $total,
        Carbon $start,
        ?Playlist $playlist,
    ): void {
        $userId = $playlist?->user?->id;

        Bus::chain([
            ...$chunkJobs,
            new ProbeChannelStreamsComplete(
                playlistId: $playlistId,
                channelIds: $channelIds,
                total: $total,
                start: $start,
                syncRunId: $this->syncRunId,
            ),
        ])
            ->onConnection('redis')
            ->onQueue('import')
            ->catch(function (Throwable $e) use ($userId) {
                Log::error("ProbeChannelStreams chain failed: {$e->getMessage()}");
                self::notifyUserOfFailure($userId, $e->getMessage());
            })
            ->dispatch();

        Log::info('ProbeChannelStreams: Chain dispatched.');
    }

    /**
     * Notify the playlist owner of a probing failure.
     */
    private function notifyFailed(?Playlist $playlist, string $message): void
    {
        Log::error("ProbeChannelStreams failed: {$message}");
        self::notifyUserOfFailure($playlist?->user?->id, $message);
    }

    /**
     * Send a danger notification to a user by ID (safe for use inside closures
     * where $this cannot be serialized).
     */
    public static function notifyUserOfFailure(?int $userId, string $message): void
    {
        if (! $userId) {
            return;
        }

        $user = User::find($userId);
        if (! $user) {
            return;
        }

        Notification::make()
            ->danger()
            ->title(__('Stream probing failed'))
            ->body($message)
            ->broadcast($user)
            ->sendToDatabase($user);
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
