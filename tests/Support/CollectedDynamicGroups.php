<?php

namespace Tests\Support;

use App\Jobs\SyncDynamicGroups;
use App\Models\Playlist;
use App\Services\TmdbService;

/**
 * Runs SyncDynamicGroups over the rules' TMDB ids as the Rust worker's collected sync does
 * (checked against the PHP collection by the dynamic-groups parity suite), collecting them
 * through TmdbService instead, so tests can fake TMDB as before.
 */
class CollectedDynamicGroups
{
    public static function sync(SyncDynamicGroups $job): void
    {
        $playlist = Playlist::find($job->playlistId);
        $tmdb = app(TmdbService::class);

        $ids = [];
        if ($playlist !== null && $tmdb->isConfigured()) {
            foreach (SyncDynamicGroups::rustRules($playlist) as $rule) {
                $ids[$rule['index']] = array_map(
                    fn (array $item): string => (string) ($item['tmdb_id'] ?? 0),
                    $tmdb->collectDynamicGroupResults($rule['type'], $rule['source'], $rule['params']),
                );
            }
        }

        $job->collectedTmdbIds = $ids;
        $job->handle();
    }
}
