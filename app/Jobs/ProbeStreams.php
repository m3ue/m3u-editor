<?php

namespace App\Jobs;

use App\Enums\SeriesProbeScope;
use App\Enums\SyncRunPhase;
use App\Models\Playlist;
use App\Models\User;
use App\Services\RustWorker;
use App\Services\SyncPipelineService;
use Filament\Notifications\Notification;
use Illuminate\Contracts\Queue\ShouldQueue;
use Illuminate\Database\Eloquent\Model;
use Illuminate\Foundation\Queue\Queueable;
use Illuminate\Support\Facades\Log;
use Throwable;

class ProbeStreams implements ShouldQueue
{
    use Queueable;

    public $tries = 1;

    public $timeout = 60 * 60;

    public $deleteWhenMissingModels = true;

    /**
     * @param  ?bool  $onlyUnprobed  When true, only probe VOD channels and episodes that are due
     *                               (see dueForProbe(): never probed, or a failed probe older
     *                               than the playlist's auto_probe_vod_streams_retry_failed_days).
     *                               Null defers to the playlist's auto_probe_vod_streams_only_unprobed
     *                               setting (default true). Manual re-probe via UI bulk actions
     *                               bypasses this filter by handing named items to RustWorker::probeItems()
     *                               directly with explicit IDs.
     * @param  ?bool  $includeDisabled  When true, include disabled VOD channels and episodes
     *                                  while still honoring probe_enabled. Null defers to the
     *                                  playlist's auto_probe_vod_streams_include_disabled setting
     *                                  (default false).
     * @param  bool  $isSeriesProbe  False probes the playlist's VOD channels, true probes its
     *                               series episodes (honoring auto_probe_series_scope).
     */
    public function __construct(
        public int $playlistId,
        public ?bool $onlyUnprobed = null,
        public ?bool $includeDisabled = null,
        public ?int $syncRunId = null,
        public bool $isSeriesProbe = false,
    ) {}

    public function handle(): void
    {
        $playlist = Playlist::find($this->playlistId);
        if (! $playlist) {
            Log::warning("ProbeStreams: Playlist {$this->playlistId} not found.");
            $this->completeProbePhaseIfTracked();

            return;
        }

        // The Rust worker picks and probes the VOD channels or episodes; its StreamProbeProgress
        // notifies and runs ProbeStreamsComplete
        $rustWorker = app(RustWorker::class);
        $rustWorker->probeVodStreams($playlist, $this, ['sync_run_id' => $this->syncRunId]);
    }

    /**
     * The playlist's probe settings, with this job's overrides.
     *
     * @return array{probeTimeout: int, useBatching: bool, onlyUnprobed: bool, includeDisabled: bool, retryFailedAfterDays: int, failureThreshold: int, seriesScope: SeriesProbeScope}
     */
    private function settings(Playlist $playlist): array
    {
        return [
            'probeTimeout' => (int) ($playlist->probe_timeout ?? 15),
            'useBatching' => (bool) ($playlist->probe_use_batching ?? false),
            'onlyUnprobed' => $this->onlyUnprobed ?? (bool) ($playlist->auto_probe_vod_streams_only_unprobed ?? true),
            'includeDisabled' => $this->includeDisabled ?? (bool) ($playlist->auto_probe_vod_streams_include_disabled ?? false),
            'retryFailedAfterDays' => max(0, (int) ($playlist->auto_probe_vod_streams_retry_failed_days ?? 7)),
            'failureThreshold' => (int) ($playlist->auto_probe_vod_streams_failure_threshold ?? 0),
            'seriesScope' => $playlist->auto_probe_series_scope ?? SeriesProbeScope::All,
        ];
    }

    /**
     * What the Rust worker needs to run this probe (`stream_probe::VodOptions`).
     *
     * @return array<string, mixed>
     */
    public function rustOptions(Playlist $playlist): array
    {
        $settings = $this->settings($playlist);

        return [
            'playlist_id' => $playlist->id,
            'is_series_probe' => $this->isSeriesProbe,
            'only_unprobed' => $settings['onlyUnprobed'],
            'include_disabled' => $settings['includeDisabled'],
            'retry_failed_after_days' => $settings['retryFailedAfterDays'],
            'failure_threshold' => $settings['failureThreshold'],
            'series_group_column' => $settings['seriesScope']->groupColumn(),
            'probe_timeout' => $settings['probeTimeout'],
            'use_batching' => $settings['useBatching'],
            'batch_concurrency' => (int) config('horizon.defaults.m3u-editor-queue.maxProcesses', 12),
            'throttle' => RustWorker::providerThrottle(),
        ];
    }

    public static function notifyStarted(Model $user, int $total): void
    {
        Notification::make()
            ->info()
            ->title(__('VOD stream probing started'))
            ->body(__('Probing :total VOD channel(s) and episode(s). You will be notified when complete.', ['total' => $total]))
            ->broadcast($user)
            ->sendToDatabase($user);
    }

    private function completeProbePhaseIfTracked(): void
    {
        if ($this->syncRunId) {
            $phase = $this->isSeriesProbe ? SyncRunPhase::SeriesProbe : SyncRunPhase::VodProbe;
            app(SyncPipelineService::class)->completePhase($this->syncRunId, $phase);
        }
    }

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
            ->title(__('VOD stream probing failed'))
            ->body($message)
            ->broadcast($user)
            ->sendToDatabase($user);
    }

    public function failed(Throwable $exception): void
    {
        Log::error("ProbeStreams orchestrator failed: {$exception->getMessage()}");
    }
}
