<?php

namespace App\Jobs\RustWorker;

use App\Exceptions\XtreamRateLimitedException;
use App\Jobs\CheckSeriesImportProgress;
use App\Jobs\FetchTmdbIds;
use App\Jobs\ProcessM3uImportSeriesEpisodes;
use App\Jobs\SyncSeriesStrmFiles;
use App\Models\Playlist;
use App\Models\Series;
use App\Models\User;
use App\Services\XtreamService;
use App\Settings\GeneralSettings;
use Filament\Notifications\Notification;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Bus;
use RuntimeException;

/**
 * Pushed onto the `import` queue by the Rust worker once it fetched a playlist's series metadata
 * for the sync pipeline (`playlist.fetch-series-metadata`): records a promoted fallback URL or
 * a rate-limit cooldown, then finishes like the last CheckSeriesImportProgress (notification,
 * playlist status, phase completion) or fails like a failed batch.
 *
 * A run of named series (the fetch actions) instead does what Series::fetchMetadata() does after
 * each fetch: the series' TMDB lookup and STRM sync, and the "Series Sync Completed" toast.
 */
class SeriesMetadataFetched
{
    /**
     * @param  array{playlist_id: int, stage: string, result: array<string, mixed>, context: array{sync_run_id: ?int, total?: int, notify: bool, overwrite_existing: bool, sync_stream_files: bool|null, started_at?: float, items?: bool, series_ids?: array<int>}}  $data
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

        if ($context['items'] ?? false) {
            if ($playlist !== null && $data['stage'] === 'completed') {
                $this->finishItems($playlist, $context, $result);
            }
            $job->delete();

            return;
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

    /**
     * @param  array<string, mixed>  $context
     * @param  array<string, mixed>  $result
     */
    private function finishItems(Playlist $playlist, array $context, array $result): void
    {
        $overwrite = (bool) ($context['overwrite_existing'] ?? false);
        $fetched = Series::query()
            ->whereIn('id', array_map('intval', $result['fetched_ids'] ?? []))
            ->where('enabled', true)
            ->orderBy('id')
            ->pluck('id')
            ->all();
        if ($fetched !== []) {
            $jobs = [];
            if (app(GeneralSettings::class)->tmdb_auto_lookup_on_import) {
                $jobs[] = new FetchTmdbIds(seriesIds: $fetched, overwriteExisting: $overwrite, sendCompletionNotification: false);
            }
            if ($context['sync_stream_files'] ?? false) {
                $jobs[] = new SyncSeriesStrmFiles(notify: false, series_ids: $fetched);
            }
            if ($jobs !== []) {
                Bus::chain($jobs)->dispatch();
            }
        }

        $user = User::find($playlist->user_id);
        $succeeded = array_map('intval', $result['succeeded_ids'] ?? []);
        if (! ($context['notify'] ?? false) || $user === null || $succeeded === []) {
            return;
        }

        $strmNote = app(GeneralSettings::class)->stream_file_sync_enabled
            ? ' .strm file sync is enabled, syncing now.'
            : ' .strm file sync is not enabled.';
        if (count($context['series_ids'] ?? []) === 1 && ($series = Series::find($succeeded[0])) !== null) {
            $episodeCount = $series->episodes()->count();
            $body = "Series sync completed successfully for \"{$series->name}\". Imported {$episodeCount} episodes.".$strmNote;
        } else {
            $body = __('Series sync completed successfully for :count series.', ['count' => count($succeeded)]).$strmNote;
        }

        Notification::make()
            ->success()
            ->title('Series Sync Completed')
            ->body($body)
            ->broadcast($user)
            ->sendToDatabase($user);
    }
}
