<?php

namespace App\Services\WatchHistory;

use App\Models\ViewerWatchProgress;
use App\Models\WatchHistoryIntegration;
use App\Services\RustWorker;

/**
 * Sends Playlist Auth watch progress to the Trakt / SIMKL / MDBList accounts
 * attached to the auth. Clients save progress every few seconds, but SIMKL
 * forbids timer-based events, so each save only (re)arms a delayed push in the
 * Rust app (`watch-history.push-progress`), which sends it once the row has
 * been quiet for QUIET_SECONDS. A client that scrobbles to a provider itself
 * (M3U TV signed in to Trakt on the device) names it in `client_scrobblers`
 * and is skipped for that provider.
 */
class WatchHistoryScrobbler
{
    /**
     * How long a progress row must go without a save before it's pushed.
     */
    public const QUIET_SECONDS = 60;

    public function __construct(private RustWorker $rustWorker) {}

    /**
     * Queue a push of $progress to every pushing account attached to the
     * viewer's Playlist Auth, except the providers the client handles.
     *
     * @param  list<string>  $clientProviders
     */
    public function queue(ViewerWatchProgress $progress, ?int $playlistAuthId, array $clientProviders = []): void
    {
        if (! $playlistAuthId || ! in_array($progress->content_type, ['vod', 'episode'], true)) {
            return;
        }

        $integrations = WatchHistoryIntegration::query()
            ->pushing()
            ->whereHas('playlistAuths', fn ($query) => $query->whereKey($playlistAuthId))
            ->get(['id', 'provider']);

        foreach ($integrations as $integration) {
            if (in_array($integration->provider->value, $clientProviders, true)) {
                continue;
            }

            $this->rustWorker->pushWatchHistoryProgress($integration->id, $progress->id);
        }
    }

    /**
     * Read the `client_scrobblers` request value: a comma separated string
     * (how M3U TV sends form fields) or an array of provider names.
     *
     * @return list<string>
     */
    public static function parseClientProviders(mixed $value): array
    {
        $values = is_array($value) ? $value : explode(',', (string) $value);

        return array_values(array_filter(array_map(
            fn ($provider): string => strtolower(trim((string) $provider)),
            $values,
        )));
    }
}
