<?php

namespace App\Jobs\RustWorker;

use App\Enums\SyncRunPhase;
use App\Jobs\ProbeChannelStreams;
use App\Jobs\ProbeChannelStreamsComplete;
use App\Jobs\ProbeStreams;
use App\Jobs\ProbeStreamsComplete;
use App\Models\Playlist;
use App\Services\SyncPipelineService;
use Carbon\Carbon;
use Illuminate\Contracts\Queue\Job;

/**
 * Pushed onto the `import` queue by the Rust worker as it probes a playlist's streams for a sync
 * pipeline probe phase (`playlist.probe-live-streams`, `playlist.probe-vod-streams`): sends the
 * started notification, then finishes with the PHP completion job (counts, notification and
 * phase completion) or, when nothing was due or the run failed, completes the phase.
 */
class StreamProbeProgress
{
    /**
     * @param  array{playlist_id: int, kind: string, stage: string, result: array<string, mixed>, context: array{sync_run_id?: ?int, channel_ids?: ?array<int>}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $playlist = Playlist::find($data['playlist_id']);
        $result = $data['result'];
        $runId = $data['context']['sync_run_id'] ?? null;
        $isLive = $data['kind'] === 'live';
        $phase = match ($data['kind']) {
            'live' => SyncRunPhase::LiveProbe,
            'series' => SyncRunPhase::SeriesProbe,
            default => SyncRunPhase::VodProbe,
        };

        match ($data['stage']) {
            'started' => $this->started($playlist, $isLive, (int) $result['total']),
            'completed' => $this->completed($data['playlist_id'], $data['kind'], $result, $runId, $data['context']['channel_ids'] ?? null),
            default => $this->finish($playlist, $isLive, $data['stage'] === 'failed' ? (string) $result['message'] : null, $phase, $runId),
        };

        $job->delete();
    }

    private function started(?Playlist $playlist, bool $isLive, int $total): void
    {
        $user = $playlist?->user;
        if ($user === null) {
            return;
        }

        $isLive ? ProbeChannelStreams::notifyStarted($user, $total) : ProbeStreams::notifyStarted($user, $total);
    }

    /**
     * @param  array<string, mixed>  $result
     */
    private function completed(int $playlistId, string $kind, array $result, ?int $runId, ?array $channelIds): void
    {
        $start = Carbon::parse($result['start']);

        if ($kind === 'live') {
            (new ProbeChannelStreamsComplete(
                // A probe of named channels has no playlist (sent as 0)
                playlistId: $playlistId ?: null,
                channelIds: $channelIds,
                total: (int) $result['total'],
                start: $start,
                syncRunId: $runId,
            ))->handle();

            return;
        }

        (new ProbeStreamsComplete(
            playlistId: $playlistId,
            total: (int) $result['total'],
            start: $start,
            syncRunId: $runId,
            isSeriesProbe: $kind === 'series',
            breakerSummary: $result['breaker'] ?? null,
        ))->handle();
    }

    /**
     * Nothing was due for probing, or the run failed: complete the phase, as the PHP
     * orchestrators do on their early returns, so the sync moves on.
     */
    private function finish(?Playlist $playlist, bool $isLive, ?string $failure, SyncRunPhase $phase, ?int $runId): void
    {
        if ($failure !== null) {
            $isLive
                ? ProbeChannelStreams::notifyUserOfFailure($playlist?->user_id, $failure)
                : ProbeStreams::notifyUserOfFailure($playlist?->user_id, $failure);
        }

        if ($runId !== null) {
            app(SyncPipelineService::class)->completePhase($runId, $phase);
        }
    }
}
