<?php

namespace App\Jobs\RustWorker;

use App\Jobs\ProcessM3uImportSeriesEpisodes;
use App\Models\Playlist;
use App\Models\Series;
use App\Services\XtreamService;
use Illuminate\Contracts\Queue\Job;
use Illuminate\Support\Facades\Log;

/**
 * Pushed onto the `default` queue by the Rust worker once it imported a category's series
 * for SyncXtreamSeries (`xtream.sync-series`): records a promoted fallback URL or a
 * rate-limit cooldown, then queues each enabled series' episodes, as the PHP job does.
 */
class XtreamSeriesSynced
{
    /**
     * @param  array{result: array{enabled_series_ids: list<int>, rate_limited: bool, cooldown_started: bool, promoted_url: ?string}, context: array{playlist_id: int, category_id: int}}  $data
     */
    public function handle(Job $job, array $data): void
    {
        $result = $data['result'];
        $playlist = Playlist::find($data['context']['playlist_id']);
        if ($playlist !== null) {
            self::recordProviderOutcome($playlist, $result);
        }

        foreach (Series::whereKey($result['enabled_series_ids'])->get()->sortBy(fn (Series $series): int|false => array_search($series->id, $result['enabled_series_ids'], true)) as $series) {
            dispatch(new ProcessM3uImportSeriesEpisodes($series));
        }

        $job->delete();
    }

    /**
     * The import failed before any series (the category listing): the PHP job would fail.
     *
     * @param  array{result: array{message: string}, context: array{playlist_id: int, category_id: int}}  $data
     */
    public function failed(Job $job, array $data): void
    {
        Log::error("Rust worker series import failed for playlist {$data['context']['playlist_id']} category {$data['context']['category_id']}: {$data['result']['message']}");
        $job->delete();
    }

    /**
     * @param  array{cooldown_started?: bool, promoted_url?: ?string}  $result
     */
    private static function recordProviderOutcome(Playlist $playlist, array $result): void
    {
        if (filled($result['promoted_url'] ?? null)) {
            $playlist->promoteXtreamUrl((string) $result['promoted_url']);
        }

        if ($result['cooldown_started'] ?? false) {
            $xtream = app(XtreamService::class)->init($playlist);
            if ($xtream instanceof XtreamService) {
                $xtream->startRateLimitCooldown();
            }
        }
    }
}
