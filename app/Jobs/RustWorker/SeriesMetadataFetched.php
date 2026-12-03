<?php

namespace App\Jobs\RustWorker;

use App\Exceptions\XtreamRateLimitedException;
use App\Jobs\CheckSeriesImportProgress;
use App\Jobs\ProcessM3uImportSeriesEpisodes;
use App\Models\Playlist;
use App\Services\XtreamService;
use App\Settings\GeneralSettings;
use Illuminate\Contracts\Queue\Job;
use RuntimeException;

/**
 * Pushed onto the `import` queue by the Rust worker once it fetched a playlist's series metadata
 * for the sync pipeline (`playlist.fetch-series-metadata`): records a promoted fallback URL or
 * a rate-limit cooldown, then finishes like the last CheckSeriesImportProgress (notification,
 * playlist status, phase completion) or fails like a failed batch.
 */
class SeriesMetadataFetched
{
    /**
     * @param  array{playlist_id: int, stage: string, result: array<string, mixed>, context: array{sync_run_id: ?int, total: int, notify: bool, overwrite_existing: bool, sync_stream_files: bool|null, started_at: float}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $playlist = Playlist::find($data['playlist_id']);
        $result = $data['result'];
        $context = $data['context'];
        $batchJob = new ProcessM3uImportSeriesEpisodes(
            notify: (bool) $context['notify'],
            playlist_id: $data['playlist_id'],
            overwrite_existing: (bool) $context['overwrite_existing'],
            user_id: $playlist?->user_id,
            syncRunId: $context['sync_run_id'] ?? null,
        );

        if ($playlist !== null && $data['stage'] === 'completed') {
            if (filled($result['promoted_url'] ?? null)) {
                $playlist->promoteXtreamUrl((string) $result['promoted_url']);
            }
            if ($result['cooldown_started'] ?? false) {
                $xtream = app(XtreamService::class)->init(playlist: $playlist, retryLimit: 5);
                if ($xtream) {
                    $xtream->startRateLimitCooldown();
                }
            }
        }

        if ($data['stage'] === 'failed') {
            $batchJob->failed(new RuntimeException((string) ($result['message'] ?? 'Series metadata sync failed')));
        } elseif ($result['rate_limited'] ?? false) {
            $batchJob->failed(new XtreamRateLimitedException(now()->addMinutes(15)->toImmutable()));
        } elseif (($result['failed_series'] ?? null) !== null) {
            $series = $result['failed_series'];
            $batchJob->failed(new RuntimeException(
                "Series metadata fetch failed for series {$series['id']} ({$series['name']}) on playlist {$data['playlist_id']}. Aborting sync run {$context['sync_run_id']}."
            ));
        } else {
            (new CheckSeriesImportProgress(
                currentOffset: (int) $context['total'],
                totalSeries: (int) $context['total'],
                notify: (bool) $context['notify'],
                playlist_id: $data['playlist_id'],
                overwrite_existing: (bool) $context['overwrite_existing'],
                user_id: $playlist?->user_id,
                sync_stream_files: $context['sync_stream_files'],
                startedAt: (float) $context['started_at'],
                syncRunId: $context['sync_run_id'] ?? null,
            ))->handle(app(GeneralSettings::class));
        }

        $job->delete();
    }
}
